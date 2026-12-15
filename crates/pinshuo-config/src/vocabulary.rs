//! 词表:两份用户词表的列出、添加、删除(决策 0008、0038)。格式和读法以 Gateway 为准(`gateway/src/vocabulary.rs`):
//!
//! | 词表 | 目录 | 每行 |
//! | --- | --- | --- |
//! | 语音热词 | `hotwords/*.txt` | `词 [拼音]`,`#` 之后是注释。识别时偏向的词;拼音 Gateway 不读;台阶输入法共用这个目录 |
//! | 语音术语 | `voice-terms/*.txt` | `正确写法 \| 误识别写法 [\| 另一种误识别]`,`#` 开头的行是注释。把误识别写法替换成正确写法 |
//!
//! 约定:
//! - 添加只写 `cli.txt`(两个子目录各一个),不碰别的文件;已经在任何文件里的不重复添加。
//! - 删除可以改任何 `*.txt`,但只删匹配的行(或术语行里匹配的那个误识别写法),别的行原样保留,包括注释和换行方式。
//! - 写文件都走临时文件加改名,Gateway 按修改时间重读,下一段语音生效,不用重启。
//! - 词表目录可能是台阶输入法共用的(见 [`crate::paths::vocabulary_dir_from`]),改它也会影响台阶。

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ConfigError;

/// 语音热词的目录名(Gateway 和台阶输入法读的那个)。
pub const HOTWORDS_DIR: &str = "hotwords";
pub const VOICE_TERMS_DIR: &str = "voice-terms";
/// 命令行添加的词写进的文件名。
pub const CLI_FILE: &str = "cli.txt";

/// 一个语音热词。台阶写的行可能带拼音,照列,Gateway 不读它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotword {
    pub word: String,
    pub pinyin: Option<String>,
    /// 来自哪个文件(不含目录)。
    pub file: String,
}

/// 一条语音术语:正确写法和它的误识别写法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub correct: String,
    pub wrong: Vec<String>,
    pub file: String,
}

/// 添加语音热词的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotwordAdded {
    Added,
    /// 已经有了(在 `file` 里),没有改动。
    AlreadyPresent {
        file: String,
    },
}

/// 添加术语的结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TermAdded {
    /// 新写入的误识别写法。
    pub added: Vec<String>,
    /// 已经有同样的映射,没有重复写。
    pub existing: Vec<String>,
    /// 写了,但这个误识别写法也映射到别的正确写法:Gateway 对有歧义的写法整条丢弃,不替换。(误识别写法, 另一个正确写法)
    pub ambiguous: Vec<(String, String)>,
}

/// 词表目录。
#[derive(Debug, Clone)]
pub struct Vocabulary {
    dir: PathBuf,
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> ConfigError + '_ {
    move |source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// 子目录里的全部 `*.txt`,按文件名排序(与 Gateway 同)。目录不存在是空。
fn txt_files(dir: &Path) -> Result<Vec<PathBuf>, ConfigError> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(ConfigError::Io {
                path: dir.to_path_buf(),
                source,
            })
        }
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "txt") && p.is_file())
        .collect();
    files.sort();
    Ok(files)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn read_text(path: &Path) -> Option<String> {
    // 读不了的文件跳过(与 Gateway 一致)。
    fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// 一行热词:`词 [拼音]`。注释和空行是 `None`。
fn parse_hotword_line(raw: &str) -> Option<(String, Option<String>)> {
    let line = raw.split('#').next().unwrap_or("").trim();
    let mut parts = line.splitn(2, char::is_whitespace);
    let word = parts.next().filter(|w| !w.is_empty())?;
    let pinyin = parts.next().map(str::trim).filter(|p| !p.is_empty());
    Some((word.to_string(), pinyin.map(str::to_string)))
}

/// 一行术语:`正确 | 误识别 [| 误识别…]`。格式不对的行(与 Gateway 一样)是 `None`。
fn parse_term_line(raw: &str) -> Option<(String, Vec<String>)> {
    let line = raw.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let parts: Vec<&str> = line.split('|').map(str::trim).collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some((
        parts[0].to_string(),
        parts[1..].iter().map(|s| s.to_string()).collect(),
    ))
}

fn fold(text: &str) -> String {
    text.to_ascii_lowercase()
}

fn check_hotword_word(word: &str) -> Result<(), ConfigError> {
    let bad = |reason: &str| ConfigError::InvalidEntry {
        what: "热词",
        reason: reason.to_string(),
    };
    if word.is_empty() {
        return Err(bad("不能是空的"));
    }
    if word.chars().any(|c| c.is_whitespace()) {
        return Err(bad("不能含空白(空白之后是拼音)"));
    }
    if word.contains('#') {
        return Err(bad("不能含 #(它之后是注释)"));
    }
    Ok(())
}

fn check_term_field(what: &'static str, text: &str, first: bool) -> Result<(), ConfigError> {
    let bad = |reason: &str| ConfigError::InvalidEntry {
        what,
        reason: reason.to_string(),
    };
    if text.trim().is_empty() {
        return Err(bad("不能是空的"));
    }
    if text.contains(['|', '\n', '\r']) {
        return Err(bad("不能含 | 或换行"));
    }
    if first && text.trim_start().starts_with('#') {
        return Err(bad("不能以 # 开头(那一行会被当成注释)"));
    }
    Ok(())
}

impl Vocabulary {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// 用进程环境里的词表目录(见 [`crate::paths::vocabulary_dir`])。
    pub fn from_env() -> Result<Self, ConfigError> {
        crate::paths::vocabulary_dir()
            .map(Self::new)
            .ok_or(ConfigError::NoDirectory {
                what: "词表目录",
                hint:
                    "设置 PINSHUO_VOCABULARY_DIR、XDG_DATA_HOME 或 HOME,或用 --vocabulary-dir 指定",
            })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn files(&self, sub: &str) -> Result<Vec<PathBuf>, ConfigError> {
        txt_files(&self.dir.join(sub))
    }

    /// 全部语音热词,按文件名和行序;同一个词只列第一次出现的(Gateway 也是这样去重)。台阶的行可能带拼音,照列。
    pub fn voice_hotwords(&self) -> Result<Vec<Hotword>, ConfigError> {
        let mut out: Vec<Hotword> = Vec::new();
        for path in self.files(HOTWORDS_DIR)? {
            let Some(text) = read_text(&path) else {
                continue;
            };
            for raw in text.lines() {
                if let Some((word, pinyin)) = parse_hotword_line(raw) {
                    if !out.iter().any(|h| h.word == word) {
                        out.push(Hotword {
                            word,
                            pinyin,
                            file: file_name(&path),
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    /// 添加语音热词。已经有了(在任何文件里)就不重复。
    pub fn add_voice_hotword(&self, word: &str) -> Result<HotwordAdded, ConfigError> {
        check_hotword_word(word)?;
        if let Some(found) = self.voice_hotwords()?.into_iter().find(|h| h.word == word) {
            return Ok(HotwordAdded::AlreadyPresent { file: found.file });
        }
        self.append_lines(HOTWORDS_DIR, &[word.to_string()])?;
        Ok(HotwordAdded::Added)
    }

    /// 删除语音热词(精确匹配,不管带不带拼音),别的行原样保留。返回改动了的文件;没有这个词返回空。
    pub fn remove_voice_hotword(&self, word: &str) -> Result<Vec<String>, ConfigError> {
        let mut changed = Vec::new();
        for path in self.files(HOTWORDS_DIR)? {
            let Some(text) = read_text(&path) else {
                continue;
            };
            let mut kept = String::with_capacity(text.len());
            let mut dropped = false;
            for raw in text.split_inclusive('\n') {
                if parse_hotword_line(raw).is_some_and(|(w, _)| w == word) {
                    dropped = true;
                } else {
                    kept.push_str(raw);
                }
            }
            if dropped {
                crate::write_atomic(&path, &kept)?;
                changed.push(file_name(&path));
            }
        }
        Ok(changed)
    }

    /// 全部术语行(同一个正确写法在不同行各列一次)。
    pub fn terms(&self) -> Result<Vec<Term>, ConfigError> {
        let mut out = Vec::new();
        for path in self.files(VOICE_TERMS_DIR)? {
            let Some(text) = read_text(&path) else {
                continue;
            };
            for raw in text.lines() {
                if let Some((correct, wrong)) = parse_term_line(raw) {
                    out.push(Term {
                        correct,
                        wrong,
                        file: file_name(&path),
                    });
                }
            }
        }
        Ok(out)
    }

    /// 在 `sub/cli.txt` 末尾追加若干行。
    fn append_lines(&self, sub: &str, lines: &[String]) -> Result<(), ConfigError> {
        let path = self.dir.join(sub).join(CLI_FILE);
        let mut text = match fs::read(&path) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(io_err(&path)(e)),
        };
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        crate::write_atomic(&path, &text)
    }

    /// 添加术语:`correct` 的若干误识别写法。同样的映射(误识别写法不分 ASCII 大小写)已经有就不重复写。
    pub fn add_term(&self, correct: &str, wrong: &[String]) -> Result<TermAdded, ConfigError> {
        check_term_field("正确写法", correct, true)?;
        if wrong.is_empty() {
            return Err(ConfigError::InvalidEntry {
                what: "误识别写法",
                reason: "至少给一个".to_string(),
            });
        }
        for w in wrong {
            check_term_field("误识别写法", w, false)?;
        }
        let correct = correct.trim();
        let existing = self.terms()?;
        let mut outcome = TermAdded::default();
        let mut fresh: Vec<String> = Vec::new();
        for w in wrong.iter().map(|w| w.trim()) {
            let key = fold(w);
            if key == fold(correct) && w == correct {
                // 与正确写法相同的行没有意义,Gateway 也会丢掉。
                return Err(ConfigError::InvalidEntry {
                    what: "误识别写法",
                    reason: format!("{w} 和正确写法相同"),
                });
            }
            let same = existing
                .iter()
                .any(|t| t.correct == correct && t.wrong.iter().any(|x| fold(x) == key));
            if same || fresh.iter().any(|x| fold(x) == key) {
                outcome.existing.push(w.to_string());
                continue;
            }
            if let Some(other) = existing
                .iter()
                .find(|t| t.correct != correct && t.wrong.iter().any(|x| fold(x) == key))
            {
                outcome
                    .ambiguous
                    .push((w.to_string(), other.correct.clone()));
            }
            fresh.push(w.to_string());
            outcome.added.push(w.to_string());
        }
        if !fresh.is_empty() {
            self.append_lines(
                VOICE_TERMS_DIR,
                &[format!("{correct} | {}", fresh.join(" | "))],
            )?;
        }
        Ok(outcome)
    }

    /// 删除术语。`wrong` 为 `None`:删掉 `correct` 的全部行;给了:只去掉这个误识别写法(不分 ASCII 大小写),
    /// 一行里没有别的误识别写法了就整行删掉。返回改动了的文件;没有匹配返回空。
    pub fn remove_term(
        &self,
        correct: &str,
        wrong: Option<&str>,
    ) -> Result<Vec<String>, ConfigError> {
        let correct = correct.trim();
        let wrong_key = wrong.map(|w| fold(w.trim()));
        let mut changed = Vec::new();
        for path in self.files(VOICE_TERMS_DIR)? {
            let Some(text) = read_text(&path) else {
                continue;
            };
            let mut kept = String::with_capacity(text.len());
            let mut touched = false;
            for raw in text.split_inclusive('\n') {
                let Some((c, ws)) = parse_term_line(raw).filter(|(c, _)| c == correct) else {
                    kept.push_str(raw);
                    continue;
                };
                match &wrong_key {
                    None => touched = true,
                    Some(key) => {
                        let left: Vec<&String> = ws.iter().filter(|x| fold(x) != *key).collect();
                        if left.len() == ws.len() {
                            kept.push_str(raw);
                        } else {
                            touched = true;
                            if !left.is_empty() {
                                let joined = left
                                    .iter()
                                    .map(|s| s.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" | ");
                                kept.push_str(&format!("{c} | {joined}\n"));
                            }
                        }
                    }
                }
            }
            if touched {
                crate::write_atomic(&path, &kept)?;
                changed.push(file_name(&path));
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn empty_or_missing_directory_is_an_empty_vocabulary() {
        let (_d, v) = vocab();
        assert!(v.voice_hotwords().unwrap().is_empty());
        assert!(v.terms().unwrap().is_empty());
    }

    #[test]
    fn voice_hotwords_parse_like_the_gateway() {
        let (_d, v) = vocab();
        put(
            &v,
            "hotwords/a.txt",
            "# 注释\n拼说 pin shuo  # 尾注\n\n台阶\n拼说\n",
        );
        put(&v, "hotwords/b.txt", "热词 reci\n");
        put(&v, "hotwords/ignore.md", "不读\n");
        let list = v.voice_hotwords().unwrap();
        let words: Vec<&str> = list.iter().map(|h| h.word.as_str()).collect();
        assert_eq!(
            words,
            ["拼说", "台阶", "热词"],
            "按文件和行序,重复的只列一次,"
        );
        assert_eq!(list[0].pinyin.as_deref(), Some("pin shuo"));
        assert_eq!(list[1].pinyin, None);
        assert_eq!(list[2].file, "b.txt");
    }

    #[test]
    fn add_voice_hotword_writes_only_cli_txt_and_does_not_duplicate() {
        let (_d, v) = vocab();
        put(&v, "hotwords/a.txt", "拼说 pin shuo\n");
        assert_eq!(
            v.add_voice_hotword("拼说").unwrap(),
            HotwordAdded::AlreadyPresent {
                file: "a.txt".into()
            }
        );
        assert!(!v.dir().join("hotwords/cli.txt").exists());
        assert_eq!(v.add_voice_hotword("万象").unwrap(), HotwordAdded::Added);
        assert_eq!(v.add_voice_hotword("台阶").unwrap(), HotwordAdded::Added);
        assert_eq!(read(&v, "hotwords/cli.txt"), "万象\n台阶\n");
        assert_eq!(
            read(&v, "hotwords/a.txt"),
            "拼说 pin shuo\n",
            "别的文件不动"
        );
        let words: Vec<String> = v
            .voice_hotwords()
            .unwrap()
            .into_iter()
            .map(|h| h.word)
            .collect();
        assert_eq!(words, ["拼说", "万象", "台阶"]);
    }

    #[test]
    fn add_appends_after_a_file_without_trailing_newline() {
        let (_d, v) = vocab();
        put(&v, "hotwords/cli.txt", "旧词");
        v.add_voice_hotword("新词").unwrap();
        assert_eq!(read(&v, "hotwords/cli.txt"), "旧词\n新词\n");
    }

    #[test]
    fn bad_voice_hotwords_are_refused() {
        let (_d, v) = vocab();
        for bad in ["", "两 个", "a#b", "tab\tx"] {
            assert!(v.add_voice_hotword(bad).is_err(), "{bad:?}");
        }
        assert!(!v.dir().exists(), "拒绝时不建目录");
    }

    #[test]
    fn remove_voice_hotword_keeps_every_other_line_byte_for_byte() {
        let (_d, v) = vocab();
        put(
            &v,
            "hotwords/a.txt",
            "# 头\r\n拼说 pin\r\n台阶\r\n拼说台 x\n",
        );
        put(&v, "hotwords/b.txt", "别的\n");
        assert_eq!(v.remove_voice_hotword("拼说").unwrap(), ["a.txt"]);
        assert_eq!(read(&v, "hotwords/a.txt"), "# 头\r\n台阶\r\n拼说台 x\n");
        assert_eq!(read(&v, "hotwords/b.txt"), "别的\n");
        assert!(v.remove_voice_hotword("没有").unwrap().is_empty());
    }

    #[test]
    fn terms_add_list_and_remove() {
        let (_d, v) = vocab();
        put(
            &v,
            "voice-terms/a.txt",
            "# 注\nHagiCode | 哈基扣 | 哈吉code\n坏行\n",
        );
        let out = v
            .add_term("拼说", &["频说".to_string(), "贫说".to_string()])
            .unwrap();
        assert_eq!(out.added, ["频说", "贫说"]);
        assert_eq!(read(&v, "voice-terms/cli.txt"), "拼说 | 频说 | 贫说\n");
        let terms = v.terms().unwrap();
        assert_eq!(terms.len(), 2, "格式不对的行不算");
        assert_eq!(terms[0].wrong, ["哈基扣", "哈吉code"]);

        // 同样的映射不重复写,大小写不分。
        let again = v.add_term("HagiCode", &["哈吉CODE".to_string()]).unwrap();
        assert!(again.added.is_empty());
        assert_eq!(again.existing, ["哈吉CODE"]);
        assert_eq!(read(&v, "voice-terms/cli.txt"), "拼说 | 频说 | 贫说\n");

        // 只去掉一个误识别写法。
        assert_eq!(v.remove_term("拼说", Some("频说")).unwrap(), ["cli.txt"]);
        assert_eq!(read(&v, "voice-terms/cli.txt"), "拼说 | 贫说\n");
        // 去掉最后一个,整行删。
        v.remove_term("拼说", Some("贫说")).unwrap();
        assert_eq!(read(&v, "voice-terms/cli.txt"), "");
        // 别的文件的行也能删,别的行原样。
        assert_eq!(v.remove_term("HagiCode", None).unwrap(), ["a.txt"]);
        assert_eq!(read(&v, "voice-terms/a.txt"), "# 注\n坏行\n");
        assert!(v.remove_term("没有", None).unwrap().is_empty());
        assert!(v.remove_term("拼说", Some("没有")).unwrap().is_empty());
    }

    #[test]
    fn ambiguous_wrong_spelling_is_reported_but_written() {
        let (_d, v) = vocab();
        put(&v, "voice-terms/a.txt", "甲 | 同音\n");
        let out = v.add_term("乙", &["同音".to_string()]).unwrap();
        assert_eq!(out.added, ["同音"]);
        assert_eq!(out.ambiguous, [("同音".to_string(), "甲".to_string())]);
    }

    #[test]
    fn bad_terms_are_refused() {
        let (_d, v) = vocab();
        assert!(v.add_term("", &["x".into()]).is_err());
        assert!(v.add_term("a|b", &["x".into()]).is_err());
        assert!(v.add_term("#a", &["x".into()]).is_err());
        assert!(v.add_term("a", &[]).is_err());
        assert!(v.add_term("a", &["".into()]).is_err());
        assert!(v.add_term("a", &["x|y".into()]).is_err());
        assert!(v.add_term("a", &["a".into()]).is_err());
        assert!(!v.dir().exists());
    }
}
