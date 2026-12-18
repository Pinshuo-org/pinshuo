//! Vocabularies: listing, adding and deleting the two user vocabularies (decisions 0008, 0038). The format and reading rules follow the Gateway (`gateway/src/vocabulary.rs`):
//!
//! | Vocabulary | Directory | Each line |
//! | --- | --- | --- |
//! | Voice hotwords | `hotwords/*.txt` | `word [pinyin]`; `#` starts a comment. Words the recognizer is biased toward; the Gateway does not read the pinyin; Taijie IME shares this directory |
//! | Voice terms | `voice-terms/*.txt` | `correct form \| misrecognized form [\| another misrecognized form]`; lines starting with `#` are comments. Replaces misrecognized forms with the correct form |
//!
//! Conventions:
//! - Adding only writes `cli.txt` (one in each of the two subdirectories) and touches no other file; a word already present in any file is not added again.
//! - Deletion may change any `*.txt`, but only removes matching lines (or the matching misrecognized form within a term line); other lines are kept as they are, including comments and line endings.
//! - Files are always written via a temporary file and rename. The Gateway rereads them by modification time, so the change takes effect on the next voice input without a restart.
//! - The vocabulary directory may be shared with Taijie IME (see [`crate::paths::vocabulary_dir_from`]); changing it also affects Taijie.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ConfigError;

/// Directory name of voice hotwords (the one the Gateway and Taijie IME read).
pub const HOTWORDS_DIR: &str = "hotwords";
pub const VOICE_TERMS_DIR: &str = "voice-terms";
/// File name that words added from the command line are written to.
pub const CLI_FILE: &str = "cli.txt";

/// One voice hotword. Lines written by Taijie may carry pinyin; they are listed as-is, and the Gateway does not read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotword {
    pub word: String,
    pub pinyin: Option<String>,
    /// Which file it came from (without the directory).
    pub file: String,
}

/// One voice term: the correct form and its misrecognized forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub correct: String,
    pub wrong: Vec<String>,
    pub file: String,
}

/// Result of adding a voice hotword.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotwordAdded {
    Added,
    /// Already present (in `file`); nothing changed.
    AlreadyPresent {
        file: String,
    },
}

/// Result of adding a term.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TermAdded {
    /// Newly written misrecognized forms.
    pub added: Vec<String>,
    /// The same mapping already exists; not written again.
    pub existing: Vec<String>,
    /// Written, but this misrecognized form also maps to another correct form: the Gateway drops ambiguous forms entirely rather than replacing them. (misrecognized form, another correct form)
    pub ambiguous: Vec<(String, String)>,
}

/// Vocabulary directory.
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

/// All `*.txt` files in the subdirectory, sorted by file name (same as the Gateway). A missing directory is empty.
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
    // Skip files that cannot be read (same as the Gateway).
    fs::read(path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// One hotword line: `word [pinyin]`. Comments and blank lines are `None`.
fn parse_hotword_line(raw: &str) -> Option<(String, Option<String>)> {
    let line = raw.split('#').next().unwrap_or("").trim();
    let mut parts = line.splitn(2, char::is_whitespace);
    let word = parts.next().filter(|w| !w.is_empty())?;
    let pinyin = parts.next().map(str::trim).filter(|p| !p.is_empty());
    Some((word.to_string(), pinyin.map(str::to_string)))
}

/// One term line: `correct | misrecognized [| misrecognized…]`. A malformed line (same as the Gateway) is `None`.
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
        what: "hotword",
        reason: reason.to_string(),
    };
    if word.is_empty() {
        return Err(bad("must not be empty"));
    }
    if word.chars().any(|c| c.is_whitespace()) {
        return Err(bad("must not contain whitespace (pinyin follows the whitespace)"));
    }
    if word.contains('#') {
        return Err(bad("must not contain # (a comment follows it)"));
    }
    Ok(())
}

fn check_term_field(what: &'static str, text: &str, first: bool) -> Result<(), ConfigError> {
    let bad = |reason: &str| ConfigError::InvalidEntry {
        what,
        reason: reason.to_string(),
    };
    if text.trim().is_empty() {
        return Err(bad("must not be empty"));
    }
    if text.contains(['|', '\n', '\r']) {
        return Err(bad("must not contain | or a newline"));
    }
    if first && text.trim_start().starts_with('#') {
        return Err(bad("must not start with # (the line would be treated as a comment)"));
    }
    Ok(())
}

impl Vocabulary {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Uses the vocabulary directory from the process environment (see [`crate::paths::vocabulary_dir`]).
    pub fn from_env() -> Result<Self, ConfigError> {
        crate::paths::vocabulary_dir()
            .map(Self::new)
            .ok_or(ConfigError::NoDirectory {
                what: "vocabulary directory",
                hint:
                    "set PINSHUO_VOCABULARY_DIR, XDG_DATA_HOME or HOME, or specify with --vocabulary-dir",
            })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn files(&self, sub: &str) -> Result<Vec<PathBuf>, ConfigError> {
        txt_files(&self.dir.join(sub))
    }

    /// All voice hotwords, in file name and line order; a word is listed only at its first occurrence (the Gateway de-duplicates the same way). Taijie's lines may carry pinyin; they are listed as-is.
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

    /// Adds a voice hotword. If it already exists (in any file), it is not added again.
    pub fn add_voice_hotword(&self, word: &str) -> Result<HotwordAdded, ConfigError> {
        check_hotword_word(word)?;
        if let Some(found) = self.voice_hotwords()?.into_iter().find(|h| h.word == word) {
            return Ok(HotwordAdded::AlreadyPresent { file: found.file });
        }
        self.append_lines(HOTWORDS_DIR, &[word.to_string()])?;
        Ok(HotwordAdded::Added)
    }

    /// Deletes a voice hotword (exact match, whether or not it has pinyin); other lines are kept as they are. Returns the files changed; returns empty if the word is not present.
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

    /// All term lines (the same correct form is listed once per line it appears on).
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

    /// Appends lines to the end of `sub/cli.txt`.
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

    /// Adds terms: several misrecognized forms for `correct`. A mapping that already exists (misrecognized forms compared case-insensitively for ASCII) is not written again.
    pub fn add_term(&self, correct: &str, wrong: &[String]) -> Result<TermAdded, ConfigError> {
        check_term_field("correct form", correct, true)?;
        if wrong.is_empty() {
            return Err(ConfigError::InvalidEntry {
                what: "misrecognized form",
                reason: "give at least one".to_string(),
            });
        }
        for w in wrong {
            check_term_field("misrecognized form", w, false)?;
        }
        let correct = correct.trim();
        let existing = self.terms()?;
        let mut outcome = TermAdded::default();
        let mut fresh: Vec<String> = Vec::new();
        for w in wrong.iter().map(|w| w.trim()) {
            let key = fold(w);
            if key == fold(correct) && w == correct {
                // A line identical to the correct form is meaningless, and the Gateway drops it too.
                return Err(ConfigError::InvalidEntry {
                    what: "misrecognized form",
                    reason: format!("{w} is the same as the correct form"),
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

    /// Deletes a term. If `wrong` is `None`, deletes all lines of `correct`; if given, only removes this misrecognized form (ASCII case-insensitive),
    /// and a line with no other misrecognized forms left is deleted entirely. Returns the files changed; returns empty if nothing matched.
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
            "grouped by file and line order; duplicates are listed once,"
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
            "other files are untouched"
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
        assert!(!v.dir().exists(), "no directory is created on rejection");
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
        assert_eq!(terms.len(), 2, "malformed lines do not count");
        assert_eq!(terms[0].wrong, ["哈基扣", "哈吉code"]);

        // The same mapping is not written again; case-insensitive.
        let again = v.add_term("HagiCode", &["哈吉CODE".to_string()]).unwrap();
        assert!(again.added.is_empty());
        assert_eq!(again.existing, ["哈吉CODE"]);
        assert_eq!(read(&v, "voice-terms/cli.txt"), "拼说 | 频说 | 贫说\n");

        // Remove only one misrecognized form.
        assert_eq!(v.remove_term("拼说", Some("频说")).unwrap(), ["cli.txt"]);
        assert_eq!(read(&v, "voice-terms/cli.txt"), "拼说 | 贫说\n");
        // Remove the last one: the whole line is deleted.
        v.remove_term("拼说", Some("贫说")).unwrap();
        assert_eq!(read(&v, "voice-terms/cli.txt"), "");
        // Lines in other files can also be deleted; other lines are kept as they are.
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
