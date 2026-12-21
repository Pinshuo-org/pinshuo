//! The "vocabulary" page of the settings panel: list, add, remove and batch-add voice hotwords and voice terms.
//!
//! The read/write rules all live in the `vocabulary` module of `pinshuo-config` (decision 0038): the command-line `pinshuo voice-hotword`, `voice-term` and this page write
//! the same files (`hotwords/*.txt` and `voice-terms/*.txt` in the vocabulary directory), and the Gateway rereads them by modification time, so a change takes effect on the next utterance.
//! This file only does the panel's own work: it arranges the lists into the JSON QML needs, splits the text typed into the input box into the arguments the library accepts, and states the result in one sentence.
//! No Qt dependency; has unit tests.
//!
//! Conventions (same as the command line):
//! - Adding writes only the `cli.txt` in each sub-directory, and skips anything already in any file; removing can change any `*.txt` and removes only the matching lines.
//! - Batch add is **validated as a whole: if there is any error, nothing is written**; errors are listed by line number.
//! - Vocabulary is the user's data: error messages carry only line numbers and reasons, and are not written to the log.

use pinshuo_config::vocabulary::{HotwordAdded, Vocabulary, CLI_FILE};
use pinshuo_config::ConfigError;
use serde_json::{json, Value};

/// The two vocabulary keys shown on the panel (also `entry.key` of the `list` row in QML).
pub const HOTWORDS: &str = "hotwords";
pub const TERMS: &str = "terms";

/// Result of one operation; `Model` turns it into one sentence on the status bar.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Wrote the file (the status bar flashes "saved"; the toolbar and others carry on as usual).
    pub saved: bool,
    /// What to say to the user. `None` is a plain "saved"; when there is something to say, the status bar is red even if `saved` is true (for example, written but ambiguous).
    pub message: Option<String>,
}

impl Outcome {
    fn saved() -> Self {
        Outcome { saved: true, message: None }
    }
    fn saved_with(message: String) -> Self {
        Outcome { saved: true, message: Some(message) }
    }
    fn nothing(message: String) -> Self {
        Outcome { saved: false, message: Some(message) }
    }
    fn error(e: ConfigError) -> Self {
        Outcome::nothing(format!("保存失败：{}", explain(&e)))
    }
}

/// The configuration crate words its errors in English; the panel shows the ones a person can cause in Chinese.
/// An error that is not recognised is shown as the crate wrote it.
fn explain(e: &ConfigError) -> String {
    let ConfigError::InvalidEntry { what, reason } = e else {
        return e.to_string();
    };
    let what = match *what {
        "hotword" => "热词",
        "correct form" => "正确写法",
        "misrecognized form" => "误识别写法",
        _ => return e.to_string(),
    };
    let reason = match reason.as_str() {
        "must not be empty" => "不能为空".to_string(),
        "must not contain whitespace (pinyin follows the whitespace)" => "不能含空白（空白之后是拼音）".to_string(),
        "must not contain # (a comment follows it)" => "不能含 #（# 之后是注释）".to_string(),
        "must not contain | or a newline" => "不能含 | 或换行".to_string(),
        "must not start with # (the line would be treated as a comment)" => "不能以 # 开头（整行会被当成注释）".to_string(),
        "give at least one" => "至少给一个".to_string(),
        other => match other.strip_suffix(" is the same as the correct form") {
            Some(same) => format!("「{same}」和正确写法相同"),
            None => return e.to_string(),
        },
    };
    format!("{what}{reason}")
}

/// The two lists shown on the panel (JSON, for QML): hotwords `[{id,text,sub,file}]`, terms `[{id,text,wrongs,file}]`.
/// Most recently added first: the command line and the panel both append to the end of `cli.txt`, so entries from other files (Taijie's and so on) come first and `cli.txt` last, and then the whole thing is reversed.
/// Terms are merged by their correct spelling; one correct spelling spread over several lines is listed once.
/// If it cannot be read (permissions etc.), returns an empty list and an error text.
pub fn lists_json(vocab: &Vocabulary) -> (Value, Value, Option<String>) {
    let mut error = None;
    let hotwords = match vocab.voice_hotwords() {
        Ok(mut list) => {
            list.sort_by_key(|h| h.file == CLI_FILE); // stable sort: the order within other files is unchanged
            list.into_iter()
                .rev()
                .map(|h| json!({"id": h.word, "text": h.word, "sub": h.pinyin.unwrap_or_default(), "file": h.file}))
                .collect()
        }
        Err(e) => {
            error = Some(e.to_string());
            Vec::new()
        }
    };
    let mut merged: Vec<(String, Vec<String>, String)> = Vec::new();
    match vocab.terms() {
        Ok(mut list) => {
            list.sort_by_key(|t| t.file == CLI_FILE);
            for t in list {
                match merged.iter_mut().find(|(c, _, _)| *c == t.correct) {
                    Some((_, wrongs, _)) => {
                        for w in t.wrong {
                            if !wrongs.iter().any(|x| x.eq_ignore_ascii_case(&w)) {
                                wrongs.push(w);
                            }
                        }
                    }
                    None => merged.push((t.correct, t.wrong, t.file)),
                }
            }
        }
        Err(e) => error = error.or(Some(e.to_string())),
    }
    let terms = merged
        .into_iter()
        .rev()
        .map(|(correct, wrongs, file)| json!({"id": correct, "text": correct, "wrongs": wrongs, "file": file}))
        .collect();
    (Value::Array(hotwords), Value::Array(terms), error)
}

/// Misrecognized spellings typed in the input box: separated by commas, enumeration commas, semicolons or `|`; surrounding whitespace and empty items are removed.
pub fn split_wrongs(text: &str) -> Vec<String> {
    text.split(|c: char| matches!(c, ',' | '，' | '、' | ';' | '；' | '|' | '\n' | '\r'))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn add_hotword(vocab: &Vocabulary, text: &str) -> Outcome {
    let word = text.trim();
    match vocab.add_voice_hotword(word) {
        Ok(HotwordAdded::Added) => Outcome::saved(),
        Ok(HotwordAdded::AlreadyPresent { .. }) => Outcome::nothing(format!("「{word}」已经在热词里了")),
        Err(e) => Outcome::error(e),
    }
}

pub fn add_term(vocab: &Vocabulary, correct: &str, wrong_text: &str) -> Outcome {
    let correct = correct.trim();
    let wrongs = split_wrongs(wrong_text);
    match vocab.add_term(correct, &wrongs) {
        Ok(done) => term_outcome(correct, &done),
        Err(e) => Outcome::error(e),
    }
}

fn term_outcome(correct: &str, done: &pinshuo_config::vocabulary::TermAdded) -> Outcome {
    if let Some((wrong, other)) = done.ambiguous.first() {
        return Outcome::saved_with(format!("已保存，但「{wrong}」也对应「{other}」；Gateway 对有歧义的写法不替换"));
    }
    if done.added.is_empty() {
        return Outcome::nothing(format!("「{correct}」的这些误识别写法已经都有了"));
    }
    Outcome::saved()
}

pub fn remove_hotword(vocab: &Vocabulary, word: &str) -> Outcome {
    match vocab.remove_voice_hotword(word) {
        Ok(files) if files.is_empty() => Outcome::nothing(format!("热词里没有「{word}」(可能已被别处删掉)")),
        Ok(_) => Outcome::saved(),
        Err(e) => Outcome::error(e),
    }
}

/// Removes one term (`wrong` is `None`) or one of its misrecognized spellings.
pub fn remove_term(vocab: &Vocabulary, correct: &str, wrong: Option<&str>) -> Outcome {
    match vocab.remove_term(correct, wrong) {
        Ok(files) if files.is_empty() => Outcome::nothing(format!("术语里没有「{correct}」(可能已被别处删掉)")),
        Ok(_) => Outcome::saved(),
        Err(e) => Outcome::error(e),
    }
}

/// Batch add: one per line. A hotword line is `word [pinyin]` (the pinyin is not read; `#` starts a comment); a term line is `correct spelling | misrecognized spelling [| another]`.
/// Every line is checked first; if any line is invalid, nothing is written.
pub fn import(vocab: &Vocabulary, key: &str, text: &str) -> Outcome {
    match key {
        HOTWORDS => import_hotwords(vocab, text),
        TERMS => import_terms(vocab, text),
        _ => Outcome::nothing("不认识的词表".into()),
    }
}

/// Lists at most this many errors; the rest are summed up as "N more".
const SHOWN_ERRORS: usize = 3;

fn report(problems: &[String]) -> Outcome {
    let shown: Vec<&str> = problems.iter().take(SHOWN_ERRORS).map(String::as_str).collect();
    let more = problems.len().saturating_sub(SHOWN_ERRORS);
    let tail = if more > 0 { format!("；还有 {more} 处") } else { String::new() };
    Outcome::nothing(format!("没有添加：{}{tail}（一条都没有写入）", shown.join("；")))
}

fn import_hotwords(vocab: &Vocabulary, text: &str) -> Outcome {
    let mut words: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if let Some(word) = line.split_whitespace().next() {
            if !words.iter().any(|w| w == word) {
                words.push(word.to_owned());
            }
        }
    }
    if words.is_empty() {
        return Outcome::nothing("没有可添加的热词：一行写一个词".into());
    }
    let mut added = 0usize;
    for word in &words {
        match vocab.add_voice_hotword(word) {
            Ok(HotwordAdded::Added) => added += 1,
            Ok(HotwordAdded::AlreadyPresent { .. }) => {}
            Err(e) => return Outcome::error(e),
        }
    }
    if added == 0 {
        return Outcome::nothing("这些热词已经都有了".into());
    }
    Outcome::saved()
}

fn import_terms(vocab: &Vocabulary, text: &str) -> Outcome {
    let mut parsed: Vec<(String, Vec<String>)> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let n = index + 1;
        let parts: Vec<&str> = line.split('|').map(str::trim).collect();
        if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
            problems.push(format!("第 {n} 行要写成 正确写法 | 误识别写法"));
            continue;
        }
        if let Some(same) = parts[1..].iter().find(|w| **w == parts[0]) {
            problems.push(format!("第 {n} 行：误识别写法「{same}」和正确写法相同"));
            continue;
        }
        parsed.push((parts[0].to_owned(), parts[1..].iter().map(|s| s.to_string()).collect()));
    }
    if !problems.is_empty() {
        return report(&problems);
    }
    if parsed.is_empty() {
        return Outcome::nothing("没有可添加的术语：一行写 正确写法 | 误识别写法".into());
    }
    let mut added = 0usize;
    let mut warning: Option<String> = None;
    for (correct, wrongs) in &parsed {
        match vocab.add_term(correct, wrongs) {
            Ok(done) => {
                added += done.added.len();
                if warning.is_none() {
                    if let Some((wrong, other)) = done.ambiguous.first() {
                        warning = Some(format!("已保存，但「{wrong}」也对应「{other}」；Gateway 对有歧义的写法不替换"));
                    }
                }
            }
            Err(e) => return Outcome::error(e),
        }
    }
    match (added, warning) {
        (0, _) => Outcome::nothing("这些术语已经都有了".into()),
        (_, Some(w)) => Outcome::saved_with(w),
        _ => Outcome::saved(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn vocab() -> (tempfile::TempDir, Vocabulary) {
        let d = tempfile::tempdir().unwrap();
        let v = Vocabulary::new(d.path().join("vocabulary"));
        (d, v)
    }

    fn put(v: &Vocabulary, rel: &str, text: &str) {
        let p = v.dir().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn read(v: &Vocabulary, rel: &str) -> String {
        fs::read_to_string(v.dir().join(rel)).unwrap()
    }

    #[test]
    fn wrong_spellings_split_on_commas_bars_and_newlines() {
        assert_eq!(split_wrongs("哈基code，hagi code|  哈吉 、\n 哈给;"), ["哈基code", "hagi code", "哈吉", "哈给"]);
        assert!(split_wrongs(" , ;|").is_empty());
    }

    #[test]
    fn lists_show_the_newest_first_and_merge_terms_by_their_correct_spelling() {
        let (_d, v) = vocab();
        put(&v, "hotwords/a.txt", "# 注释\n拼说 pin shuo\n万象\n");
        put(&v, "hotwords/cli.txt", "台阶\n拼说\n");
        put(&v, "voice-terms/a.txt", "HagiCode | 哈基code\n");
        put(&v, "voice-terms/cli.txt", "Gateway | 盖特维\nHagiCode | hagi code | 哈基CODE\n");
        let (hot, terms, err) = lists_json(&v);
        assert_eq!(err, None);
        let words: Vec<&str> = hot.as_array().unwrap().iter().map(|h| h["text"].as_str().unwrap()).collect();
        assert_eq!(words, ["台阶", "万象", "拼说"], "each word is listed once; the most recent file first");
        assert_eq!(hot[2]["sub"], "pin shuo", "the pinyin written by Taijie is listed as-is");
        let t: Vec<(&str, Vec<&str>)> = terms
            .as_array()
            .unwrap()
            .iter()
            .map(|t| (t["id"].as_str().unwrap(), t["wrongs"].as_array().unwrap().iter().map(|w| w.as_str().unwrap()).collect()))
            .collect();
        assert_eq!(t, [("Gateway", vec!["盖特维"]), ("HagiCode", vec!["哈基code", "hagi code"])], "merged by correct spelling; misrecognized spellings deduplicated case-insensitively");
    }

    #[test]
    fn what_was_added_through_cli_txt_comes_first_even_when_another_file_sorts_after_it() {
        let (_d, v) = vocab();
        put(&v, "hotwords/taijie.txt", "拼说\n万象\n");
        put(&v, "hotwords/cli.txt", "台阶\n雾凇\n");
        put(&v, "voice-terms/taijie.txt", "拼说 | 品说\n");
        put(&v, "voice-terms/cli.txt", "HagiCode | 哈基code\n");
        let (hot, terms, _) = lists_json(&v);
        let words: Vec<&str> = hot.as_array().unwrap().iter().map(|h| h["text"].as_str().unwrap()).collect();
        assert_eq!(words, ["雾凇", "台阶", "万象", "拼说"]);
        let correct: Vec<&str> = terms.as_array().unwrap().iter().map(|t| t["text"].as_str().unwrap()).collect();
        assert_eq!(correct, ["HagiCode", "拼说"]);
    }

    #[test]
    fn an_empty_or_missing_directory_is_two_empty_lists() {
        let (_d, v) = vocab();
        let (hot, terms, err) = lists_json(&v);
        assert_eq!((hot, terms, err), (json!([]), json!([]), None));
    }

    #[test]
    fn adding_a_hotword_writes_cli_txt_and_refuses_duplicates_and_bad_words() {
        let (_d, v) = vocab();
        assert_eq!(add_hotword(&v, "  拼说 "), Outcome::saved());
        assert_eq!(read(&v, "hotwords/cli.txt"), "拼说\n");
        let again = add_hotword(&v, "拼说");
        assert!(!again.saved && again.message.unwrap().contains("已经在热词里"));
        let spaced = add_hotword(&v, "拼 说");
        assert!(!spaced.saved && spaced.message.unwrap().contains("空白"));
        assert!(!add_hotword(&v, "   ").saved);
        assert_eq!(read(&v, "hotwords/cli.txt"), "拼说\n", "a failed add does not change the file");
    }

    #[test]
    fn removing_a_hotword_keeps_the_other_lines_and_reports_a_word_that_is_gone() {
        let (_d, v) = vocab();
        put(&v, "hotwords/a.txt", "# 头\r\n拼说 pin shuo\r\n万象\r\n");
        assert_eq!(remove_hotword(&v, "拼说"), Outcome::saved());
        assert_eq!(read(&v, "hotwords/a.txt"), "# 头\r\n万象\r\n");
        let gone = remove_hotword(&v, "拼说");
        assert!(!gone.saved && gone.message.unwrap().contains("没有「拼说」"));
    }

    #[test]
    fn adding_a_term_takes_several_wrong_spellings_and_warns_about_ambiguity() {
        let (_d, v) = vocab();
        assert_eq!(add_term(&v, "HagiCode", "哈基code，hagi code"), Outcome::saved());
        assert_eq!(read(&v, "voice-terms/cli.txt"), "HagiCode | 哈基code | hagi code\n");
        let part = add_term(&v, "HagiCode", "Hagi Code, 哈给扣");
        assert!(part.saved && part.message.is_none(), "saved if at least one entry is new");
        assert_eq!(read(&v, "voice-terms/cli.txt"), "HagiCode | 哈基code | hagi code\nHagiCode | 哈给扣\n", "not written twice when it differs only in case from an existing entry");
        let none = add_term(&v, "HagiCode", "hagi code");
        assert!(!none.saved && none.message.unwrap().contains("已经都有了"));
        let ambiguous = add_term(&v, "Hagicode", "hagi code");
        assert!(ambiguous.saved);
        let message = ambiguous.message.unwrap();
        assert!(message.contains("也对应「HagiCode」") && message.contains("不替换"), "{message}");
        let same = add_term(&v, "Gateway", "Gateway");
        assert!(!same.saved && same.message.unwrap().contains("相同"));
        let empty = add_term(&v, "Gateway", " ， ");
        assert!(!empty.saved && empty.message.unwrap().contains("至少给一个"));
    }

    #[test]
    fn removing_one_wrong_spelling_or_the_whole_term() {
        let (_d, v) = vocab();
        put(&v, "voice-terms/a.txt", "# 头\nHagiCode | 哈基code | hagi code\nGateway | 盖特维\n");
        assert_eq!(remove_term(&v, "HagiCode", Some("HAGI CODE")), Outcome::saved(), "misrecognized spellings are case-insensitive");
        assert_eq!(read(&v, "voice-terms/a.txt"), "# 头\nHagiCode | 哈基code\nGateway | 盖特维\n");
        assert_eq!(remove_term(&v, "HagiCode", None), Outcome::saved());
        assert_eq!(read(&v, "voice-terms/a.txt"), "# 头\nGateway | 盖特维\n");
        assert!(!remove_term(&v, "HagiCode", None).saved);
    }

    #[test]
    fn bulk_hotwords_take_the_first_word_of_each_line_and_skip_comments_and_known_words() {
        let (_d, v) = vocab();
        put(&v, "hotwords/a.txt", "万象\n");
        let text = "# 我的词\n拼说 pin shuo\n万象\n台阶 # 旁注\n\n拼说\n";
        assert_eq!(import(&v, HOTWORDS, text), Outcome::saved());
        assert_eq!(read(&v, "hotwords/cli.txt"), "拼说\n台阶\n", "existing words are skipped and a duplicate is written once");
        let again = import(&v, HOTWORDS, text);
        assert!(!again.saved && again.message.unwrap().contains("已经都有了"));
        assert!(import(&v, HOTWORDS, "# 只有注释\n\n").message.unwrap().contains("没有可添加"));
    }

    #[test]
    fn bulk_terms_are_checked_line_by_line_and_nothing_is_written_when_one_is_bad() {
        let (_d, v) = vocab();
        let bad = "HagiCode | 哈基code\n坏的一行\nGateway | Gateway\nA | B |\n# 注释\nX | y\n";
        let out = import(&v, TERMS, bad);
        assert!(!out.saved);
        let message = out.message.unwrap();
        assert!(message.contains("第 2 行") && message.contains("第 3 行") && message.contains("第 4 行"), "{message}");
        assert!(message.contains("一条都没有写入"), "{message}");
        assert!(!v.dir().join("voice-terms/cli.txt").exists(), "with any error, no file is created");
        let many: String = (1..=6).map(|i| format!("坏{i}\n")).collect();
        assert!(import(&v, TERMS, &many).message.unwrap().contains("还有 3 处"));

        let good = "# 术语\nHagiCode | 哈基code | hagi code\nGateway | 盖特维\n";
        assert_eq!(import(&v, TERMS, good), Outcome::saved());
        assert_eq!(read(&v, "voice-terms/cli.txt"), "HagiCode | 哈基code | hagi code\nGateway | 盖特维\n");
        let again = import(&v, TERMS, good);
        assert!(!again.saved && again.message.unwrap().contains("已经都有了"));
    }

    #[test]
    fn bulk_terms_report_an_ambiguous_spelling_after_saving() {
        let (_d, v) = vocab();
        put(&v, "voice-terms/a.txt", "HagiCode | hagi code\n");
        let out = import(&v, TERMS, "Hagicode | hagi code\n");
        assert!(out.saved && out.message.unwrap().contains("也对应「HagiCode」"));
    }

    #[test]
    fn an_unknown_list_is_refused() {
        let (_d, v) = vocab();
        assert!(!import(&v, "lexicon", "x").saved);
    }
}
