//! List, add, adjust and delete entries in the personal pinyin lexicon `lexicon.jsonl` (decisions 0037, 0038). The format and rules follow the Gateway
//! (`gateway/src/lexicon.rs`):
//!
//! - First line `{"v":1}`, then one entry per line `{"l":letters,"t":text,"c":count,"u":last-used Unix seconds}`;
//!   `l` is non-empty lowercase `a-z`, `t` is non-empty, `c > 0`; lines are sorted by (letters, text); the file is at most 64 MiB.
//! - The lexicon is a record of "which words this machine's user has picked", so it is private: this library writes no logs, and only hands out the contents when the caller explicitly asks to list them.
//! - Ranking only uses entries with `c >= 2`; the score is `c × 0.5^(days since now / half-life)`. So "adjust" means changing the count and last-used time.
//!
//! Writing the file takes the advisory lock `<file>.lock`, the same one the Gateway uses. The Gateway holds it while running (it periodically writes its in-memory lexicon
//! back to the file, so changes to the file would be overwritten), so if the lock cannot be taken, refuse ([`ConfigError::InUse`]) rather than force the write. Reading (listing) does not lock:
//! the file is always replaced whole by rename, so a reader sees either the old or the new version.
//!
//! If the file exists but its format is wrong, never touch it ([`ConfigError::Unreadable`]); the Gateway renames it to `.bak` at startup, and the command line does not make that decision for it.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::error::ConfigError;

/// File format version, matching the Gateway's `VERSION`.
const VERSION: u64 = 1;
/// File size limit, matching the Gateway: anything larger counts as a format error.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Default file name (under the data directory `pinshuo/`).
pub const FILE_NAME: &str = "lexicon.jsonl";
/// Default count when adding an entry from the command line: above the Gateway's ranking threshold of 2, and exactly the default for the "preferred" score threshold of 5.0;
/// it decays over time afterwards, so it is not a permanent top entry.
pub const DEFAULT_COUNT: u32 = 5;
/// Default count for batch import. It is below the top-position threshold (score 5.0), so imported words can take part in sorting and word completion, but a single import does not make them preferred directly;
/// when the user actually picks the word later, the count keeps rising.
pub const IMPORT_COUNT: u32 = 3;
/// Maximum count allowed for batch import: any higher would cross the top-position threshold (decision 0037), so use single-entry add for that.
pub const IMPORT_MAX_COUNT: u32 = 4;

/// One lexicon entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Pinyin letters consumed (lowercase, no apostrophes).
    pub letters: String,
    pub text: String,
    pub count: u32,
    /// Last-used time, Unix seconds.
    pub last_used: u64,
}

/// Result of an add (or adjust).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Added {
    Created,
    /// An entry with the same key already existed; its count and time were replaced with the new ones. This is the state before the change.
    Updated {
        count: u32,
        last_used: u64,
    },
}

type Key = (String, String);
type Entries = HashMap<Key, (u32, u64)>;

/// Default lexicon path, matching the Gateway's `path_from_setting(None)`: `$XDG_DATA_HOME/pinshuo/lexicon.jsonl`,
/// or `$HOME/.local/share/pinshuo/lexicon.jsonl` if that is unset.
pub fn default_path_from(xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    let base = match xdg_data_home.filter(|v| !v.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(home.filter(|v| !v.is_empty())?).join(".local/share"),
    };
    Some(base.join("pinshuo").join(FILE_NAME))
}

/// Computes the default path from the process environment.
pub fn default_path() -> Option<PathBuf> {
    let var = |name: &str| std::env::var(name).ok();
    default_path_from(var("XDG_DATA_HOME").as_deref(), var("HOME").as_deref())
}

/// Turns the pinyin letters typed by the user into the lexicon's form: strips whitespace and apostrophes, uppercase becomes lowercase, and `ü` is restored to the key `v`
/// (matching how the Gateway compares pre-edit letters, otherwise the same word would become two entries). Other characters are rejected.
pub fn normalize_letters(input: &str) -> Result<String, ConfigError> {
    let mut out = String::new();
    for c in input.chars() {
        match c {
            c if c.is_ascii_alphabetic() => out.push(c.to_ascii_lowercase()),
            'ü' | 'Ü' => out.push('v'),
            '\'' | '’' => {}
            c if c.is_whitespace() => {}
            other => {
                return Err(invalid(
                    "pinyin letters",
                    format!("must be a-z (apostrophes and spaces allowed), not {other:?}"),
                ))
            }
        }
    }
    if out.is_empty() {
        return Err(invalid("pinyin letters", "must not be empty".into()));
    }
    Ok(out)
}

/// Checks whether a text can go into the lexicon. The rules come from the parts of the Gateway's learning threshold that do not depend on specific configuration:
/// at least two characters (single-character entries are handled by the engine itself), not pure ASCII (that is typing English), and no whitespace or control characters.
/// The character limit `lexicon_max_chars` is a Gateway setting, and the command line does not enforce it; entries longer than that still rank, they just cannot learn such long new words.
pub fn check_text(text: &str) -> Result<(), ConfigError> {
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("lexicon text", "must not contain whitespace or control characters".into()));
    }
    if text.chars().count() < 2 {
        return Err(invalid("lexicon text", "must be at least two characters".into()));
    }
    if text.is_ascii() {
        return Err(invalid("lexicon text", "must not be all ASCII characters".into()));
    }
    Ok(())
}

/// One entry from a batch import file: normalized pinyin letters and the word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportItem {
    pub letters: String,
    pub text: String,
}

/// Reason a line is invalid. `line` counts from 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportProblem {
    pub line: usize,
    pub reason: String,
}

/// Parses an import file (same format as the hotword file of decision 0008): each line is `word pinyin`, separated by whitespace; pinyin may contain spaces and apostrophes;
/// blank lines and lines starting with `#` are skipped. Only the first occurrence of the same (pinyin, word) is kept. If any line is invalid, nothing is accepted: all problems are returned and nothing is written.
pub fn parse_import(input: &str) -> Result<Vec<ImportItem>, Vec<ImportProblem>> {
    let mut items: Vec<ImportItem> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut problems = Vec::new();
    for (i, raw) in input.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let text = parts.next().unwrap_or_default();
        let pinyin = parts.next().unwrap_or_default().trim();
        let parsed = (|| {
            if pinyin.is_empty() {
                return Err("missing pinyin: each line must be written as `word pinyin`".to_string());
            }
            check_text(text).map_err(|e| e.to_string())?;
            let letters = normalize_letters(pinyin).map_err(|e| e.to_string())?;
            Ok(ImportItem {
                letters,
                text: text.to_string(),
            })
        })();
        match parsed {
            Ok(item) => {
                if seen.insert((item.letters.clone(), item.text.clone())) {
                    items.push(item);
                }
            }
            Err(reason) => problems.push(ImportProblem {
                line: i + 1,
                reason,
            }),
        }
    }
    if problems.is_empty() {
        Ok(items)
    } else {
        Err(problems)
    }
}

fn invalid(what: &'static str, reason: String) -> ConfigError {
    ConfigError::InvalidEntry { what, reason }
}

/// The held advisory lock. Dropping it unlocks explicitly: closing alone keeps the lock while a child process being
/// spawned elsewhere in this program still has a copy of the descriptor (until its `exec`).
struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// One lexicon file.
#[derive(Debug, Clone)]
pub struct Lexicon {
    path: PathBuf,
}

impl Lexicon {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Default path; errors if neither `XDG_DATA_HOME` nor `HOME` is set in the environment; it must be specified explicitly.
    pub fn from_env() -> Result<Self, ConfigError> {
        default_path()
            .map(Self::new)
            .ok_or(ConfigError::NoDirectory {
                what: "location of the personal pinyin lexicon",
                hint: "set XDG_DATA_HOME or HOME, or specify with --lexicon-file",
            })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// All entries, sorted by (letters, text). A missing file is empty. No lock.
    pub fn list(&self) -> Result<Vec<Row>, ConfigError> {
        Ok(into_rows(self.read()?))
    }

    /// Adds or adjusts one entry: creates it if absent, otherwise sets the count to `count`; in both cases the last-used time is recorded as `now` (Unix seconds).
    pub fn add(
        &self,
        letters: &str,
        text: &str,
        count: u32,
        now: u64,
    ) -> Result<Added, ConfigError> {
        let letters = normalize_letters(letters)?;
        check_text(text)?;
        if count == 0 {
            return Err(invalid("count", "must be greater than 0 (use remove to delete)".into()));
        }
        self.modify(true, |entries| {
            let old = entries.insert((letters, text.to_string()), (count, now));
            let outcome = match old {
                None => Added::Created,
                Some((count, last_used)) => Added::Updated { count, last_used },
            };
            (outcome, true)
        })
    }

    /// Deletes the entries whose text equals `text`; if `letters` is given, only the one whose letters also match is deleted. Returns how many were deleted (0 writes no file).
    pub fn remove(&self, text: &str, letters: Option<&str>) -> Result<usize, ConfigError> {
        let letters = letters.map(normalize_letters).transpose()?;
        if !self.path.exists() {
            return Ok(0);
        }
        self.modify(false, |entries| {
            let before = entries.len();
            entries
                .retain(|(l, t), _| !(t == text && letters.as_ref().is_none_or(|want| want == l)));
            let removed = before - entries.len();
            (removed, removed > 0)
        })
    }

    /// Clears everything, returning how many were removed (if the file had no entries, nothing is written).
    pub fn clear(&self) -> Result<usize, ConfigError> {
        if !self.path.exists() {
            return Ok(0);
        }
        self.modify(false, |entries| {
            let removed = entries.len();
            entries.clear();
            (removed, removed > 0)
        })
    }

    // -----------------------------------------------------------------------

    fn io(&self, source: io::Error) -> ConfigError {
        ConfigError::Io {
            path: self.path.clone(),
            source,
        }
    }

    fn unreadable(&self) -> ConfigError {
        ConfigError::Unreadable {
            path: self.path.clone(),
        }
    }

    /// Reads the file; missing is empty, a format error is `Unreadable`. The rules match the Gateway's `read_file`.
    fn read(&self) -> Result<Entries, ConfigError> {
        let meta = match fs::metadata(&self.path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Entries::new()),
            Err(e) => return Err(self.io(e)),
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return Err(self.unreadable());
        }
        let text = fs::read_to_string(&self.path).map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData => self.unreadable(),
            _ => self.io(e),
        })?;
        parse(&text).ok_or_else(|| self.unreadable())
    }

    /// Takes the lock, reads, changes, and writes back. `f` returns (result, whether it changed); no change means no file write. If `create` is true, the directory and lock file are created when missing.
    fn modify<T>(
        &self,
        create: bool,
        f: impl FnOnce(&mut Entries) -> (T, bool),
    ) -> Result<T, ConfigError> {
        if let Some(dir) = self.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            if !dir.exists() && create {
                crate::create_dir_private(dir).map_err(|e| self.io(e))?;
            }
        }
        let _lock = self.lock()?;
        let mut entries = self.read()?;
        let (result, changed) = f(&mut entries);
        if changed {
            self.write(&entries).map_err(|e| self.io(e))?;
        }
        Ok(result)
    }

    /// Advisory lock `<file>.lock`. If someone else (the Gateway) holds it, this is `InUse`. Released when the guard is dropped.
    fn lock(&self) -> Result<Locked, ConfigError> {
        let mut name = self.path.as_os_str().to_owned();
        name.push(".lock");
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(PathBuf::from(name)).map_err(|e| self.io(e))?;
        file.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => ConfigError::InUse(self.path.clone()),
            fs::TryLockError::Error(e) => self.io(e),
        })?;
        Ok(Locked(file))
    }

    /// First writes a temporary `<file>.tmp` in the same directory (0600), then renames it over the target. Same as the Gateway's `write_file`, so the bytes are equivalent.
    fn write(&self, entries: &Entries) -> io::Result<()> {
        let mut tmp_name = self.path.as_os_str().to_owned();
        tmp_name.push(".tmp");
        let tmp = PathBuf::from(tmp_name);
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| {
            let mut out = BufWriter::new(options.open(&tmp)?);
            writeln!(out, "{}", json!({ "v": VERSION }))?;
            for row in into_rows(entries.clone()) {
                writeln!(
                    out,
                    "{}",
                    json!({ "l": row.letters, "t": row.text, "c": row.count, "u": row.last_used })
                )?;
            }
            out.flush()?;
            out.get_ref().sync_all()?;
            fs::rename(&tmp, &self.path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

fn into_rows(entries: Entries) -> Vec<Row> {
    let mut rows: Vec<Row> = entries
        .into_iter()
        .map(|((letters, text), (count, last_used))| Row {
            letters,
            text,
            count,
            last_used,
        })
        .collect();
    rows.sort_by(|a, b| (&a.letters, &a.text).cmp(&(&b.letters, &b.text)));
    rows
}

/// Parses the whole file; any non-conforming line makes it `None` (matching the Gateway, which does not skip bad lines).
fn parse(text: &str) -> Option<Entries> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header: Value = serde_json::from_str(lines.next()?).ok()?;
    if header.get("v").and_then(Value::as_u64) != Some(VERSION) {
        return None;
    }
    let mut entries = Entries::new();
    for line in lines {
        let row: Value = serde_json::from_str(line).ok()?;
        let letters = row.get("l")?.as_str()?;
        let text = row.get("t")?.as_str()?;
        let count = row.get("c")?.as_u64()?;
        let last_used = row.get("u")?.as_u64()?;
        if letters.is_empty()
            || !letters.bytes().all(|b| b.is_ascii_lowercase())
            || text.is_empty()
            || count == 0
        {
            return None;
        }
        entries.insert(
            (letters.to_string(), text.to_string()),
            (u32::try_from(count).unwrap_or(u32::MAX), last_used),
        );
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn lex() -> (tempfile::TempDir, Lexicon) {
        let dir = tempfile::tempdir().unwrap();
        let lexicon = Lexicon::new(dir.path().join("sub/lexicon.jsonl"));
        (dir, lexicon)
    }

    #[test]
    fn default_path_follows_the_gateway() {
        assert_eq!(
            default_path_from(Some("/d"), Some("/h")),
            Some(PathBuf::from("/d/pinshuo/lexicon.jsonl"))
        );
        assert_eq!(
            default_path_from(Some(""), Some("/h")),
            Some(PathBuf::from("/h/.local/share/pinshuo/lexicon.jsonl"))
        );
        assert_eq!(default_path_from(None, None), None);
    }

    #[test]
    fn letters_are_normalized_like_the_gateway_does() {
        assert_eq!(normalize_letters("Pin'Shuo").unwrap(), "pinshuo");
        assert_eq!(normalize_letters(" pin shuo ").unwrap(), "pinshuo");
        assert_eq!(normalize_letters("nü").unwrap(), "nv");
        assert!(normalize_letters("").is_err());
        assert!(normalize_letters("''").is_err());
        assert!(normalize_letters("pin1shuo").is_err());
        assert!(normalize_letters("拼说").is_err());
    }

    #[test]
    fn text_must_look_like_a_learnable_word() {
        assert!(check_text("拼说").is_ok());
        assert!(check_text("拼").is_err());
        assert!(check_text("pinshuo").is_err());
        assert!(check_text("拼 说").is_err());
        assert!(check_text("拼\n说").is_err());
        assert!(check_text("").is_err());
        // Mixed Chinese and English is not pure ASCII.
        assert!(check_text("拼说IME").is_ok());
    }

    #[test]
    fn a_missing_file_is_an_empty_lexicon_and_stays_missing() {
        let (_dir, lexicon) = lex();
        assert!(lexicon.list().unwrap().is_empty());
        assert_eq!(lexicon.remove("拼说", None).unwrap(), 0);
        assert_eq!(lexicon.clear().unwrap(), 0);
        assert!(!lexicon.path().exists());
    }

    #[test]
    fn add_creates_then_adjusts_and_the_file_has_the_gateway_format() {
        let (_dir, lexicon) = lex();
        assert_eq!(
            lexicon.add("pin'shuo", "拼说", 5, NOW).unwrap(),
            Added::Created
        );
        assert_eq!(
            lexicon.add("pinshuo", "拼说", 9, NOW + 10).unwrap(),
            Added::Updated {
                count: 5,
                last_used: NOW
            }
        );
        lexicon.add("ceshi", "测试", 2, NOW).unwrap();
        let rows = lexicon.list().unwrap();
        assert_eq!(
            rows,
            vec![
                Row {
                    letters: "ceshi".into(),
                    text: "测试".into(),
                    count: 2,
                    last_used: NOW
                },
                Row {
                    letters: "pinshuo".into(),
                    text: "拼说".into(),
                    count: 9,
                    last_used: NOW + 10
                },
            ]
        );
        let text = fs::read_to_string(lexicon.path()).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines,
            vec![
                json!({"v": 1}),
                json!({"l": "ceshi", "t": "测试", "c": 2, "u": NOW}),
                json!({"l": "pinshuo", "t": "拼说", "c": 9, "u": NOW + 10}),
            ]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(lexicon.path()), 0o600);
            assert_eq!(mode(lexicon.path().parent().unwrap()), 0o700);
        }
        // No temporary file left behind.
        assert!(!lexicon.path().with_extension("jsonl.tmp").exists());
    }

    #[test]
    fn bad_entries_are_refused_and_nothing_is_written() {
        let (_dir, lexicon) = lex();
        assert!(lexicon.add("pinshuo", "拼说", 0, NOW).is_err());
        assert!(lexicon.add("pinshuo", "a", 3, NOW).is_err());
        assert!(lexicon.add("pin1", "拼说", 3, NOW).is_err());
        assert!(!lexicon.path().exists());
    }

    #[test]
    fn remove_by_text_and_optionally_by_letters() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        lexicon.add("pinsuo", "拼说", 5, NOW).unwrap();
        lexicon.add("ceshi", "测试", 5, NOW).unwrap();
        assert_eq!(lexicon.remove("拼说", Some("pin'suo")).unwrap(), 1);
        assert_eq!(lexicon.list().unwrap().len(), 2);
        assert_eq!(lexicon.remove("拼说", None).unwrap(), 1);
        assert_eq!(lexicon.remove("拼说", None).unwrap(), 0);
        assert_eq!(lexicon.clear().unwrap(), 1);
        assert!(lexicon.list().unwrap().is_empty());
    }

    #[test]
    fn dropping_the_guard_unlocks_even_with_a_copy_of_the_descriptor_open() {
        let dir = tempfile::tempdir().unwrap();
        let lexicon = Lexicon::new(dir.path().join("lexicon.jsonl"));
        let guard = lexicon.lock().unwrap();
        // What a child process holds between fork and exec.
        let inherited = guard.0.try_clone().unwrap();
        drop(guard);
        assert!(lexicon.lock().is_ok());
        drop(inherited);
    }

    #[test]
    fn writing_is_refused_while_someone_holds_the_lock_but_reading_is_not() {
        let (_dir, lexicon) = lex();
        lexicon.add("pinshuo", "拼说", 5, NOW).unwrap();
        let before = fs::read_to_string(lexicon.path()).unwrap();
        let _gateway = lexicon.lock().unwrap();
        for result in [
            lexicon.add("ceshi", "测试", 5, NOW).map(|_| ()),
            lexicon.remove("拼说", None).map(|_| ()),
            lexicon.clear().map(|_| ()),
        ] {
            assert!(matches!(result, Err(ConfigError::InUse(_))), "{result:?}");
        }
        assert_eq!(lexicon.list().unwrap().len(), 1);
        assert_eq!(fs::read_to_string(lexicon.path()).unwrap(), before);
    }

    #[test]
    fn an_unparsable_file_is_never_touched() {
        let (_dir, lexicon) = lex();
        fs::create_dir_all(lexicon.path().parent().unwrap()).unwrap();
        for bad in [
            "not json\n",
            "{\"v\":2}\n",
            "{\"v\":1}\n{\"l\":\"Pin\",\"t\":\"拼说\",\"c\":1,\"u\":1}\n",
            "{\"v\":1}\n{\"l\":\"pin\",\"t\":\"拼说\",\"c\":0,\"u\":1}\n",
            "{\"v\":1}\n{\"l\":\"pin\",\"t\":\"拼说\",\"c\":1}\n",
            "",
        ] {
            fs::write(lexicon.path(), bad).unwrap();
            assert!(matches!(
                lexicon.list(),
                Err(ConfigError::Unreadable { .. })
            ));
            assert!(matches!(
                lexicon.add("pinshuo", "拼说", 5, NOW),
                Err(ConfigError::Unreadable { .. })
            ));
            assert!(matches!(
                lexicon.clear(),
                Err(ConfigError::Unreadable { .. })
            ));
            assert_eq!(fs::read_to_string(lexicon.path()).unwrap(), bad);
        }
    }
    #[test]
    fn import_parses_word_and_pinyin_lines() {
        let input = "# 注释\n\n拼说 pin shuo\n  测试\tCe'Shi  \n拼说 pinshuo\n";
        let items = parse_import(input).unwrap();
        assert_eq!(
            items,
            vec![
                ImportItem {
                    letters: "pinshuo".into(),
                    text: "拼说".into()
                },
                ImportItem {
                    letters: "ceshi".into(),
                    text: "测试".into()
                },
            ],
            "same entry kept only once; pinyin is normalized to the lexicon's form"
        );
    }

    #[test]
    fn import_rejects_the_whole_file_and_lists_every_bad_line() {
        let input = "拼说 pinshuo\n只有词\nabc abc\n单 dan\n好词 hao3ci\n";
        let problems = parse_import(input).unwrap_err();
        let lines: Vec<usize> = problems.iter().map(|p| p.line).collect();
        assert_eq!(lines, vec![2, 3, 4, 5]);
        assert!(problems[0].reason.contains("missing pinyin"));
    }
}
