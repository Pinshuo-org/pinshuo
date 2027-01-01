//! The retained speech audio store (decision 0056) as the command line sees it: where it is, what is in it, copying files out of it, and clearing it.
//!
//! The Gateway writes it (`gateway/src/retain.rs`): `<dir>/<yyyy-mm-dd>/<utterance_id>.opus`, directories 0700, files 0600. This module only reads that layout and deletes from it,
//! and it looks only at `<dir>/<yyyy-mm-dd>/*.opus`, so a wrong directory argument cannot make it touch other files. A missing directory is an empty store, not an error.
//! If the layout changes, change `gateway/src/retain.rs` too (the Gateway's test `store_layout_agrees_with_the_cli_library` checks the two agree).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::error::ConfigError;

/// Environment variable naming the store directory (like `PINSHUO_VOCABULARY_DIR`).
pub const ENV_DIR: &str = "PINSHUO_AUDIO_DIR";

/// Default directory, matching where `deploy/` mounts the history directory: `$XDG_DATA_HOME/pinshuo/history/audio`, or `~/.local/share/pinshuo/history/audio`.
/// A non-empty `override_dir` (the command-line argument or [`ENV_DIR`]) wins. `None` when no directory can be worked out (no variables).
pub fn default_dir_from(override_dir: Option<&str>, xdg_data_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(dir) = override_dir.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let base = match xdg_data_home.filter(|v| !v.is_empty()) {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(home.filter(|v| !v.is_empty())?).join(".local/share"),
    };
    Some(base.join("pinshuo/history/audio"))
}

/// The default directory, reading the process environment.
pub fn default_dir() -> Option<PathBuf> {
    let var = |name: &str| std::env::var(name).ok();
    default_dir_from(var(ENV_DIR).as_deref(), var("XDG_DATA_HOME").as_deref(), var("HOME").as_deref())
}

/// Whether `text` is a store day, `yyyy-mm-dd` (digits and two dashes; not checked against the calendar).
pub fn valid_day(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// One retained utterance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The utterance id, the same as `utterance_id` in the decision events.
    pub id: String,
    /// `yyyy-mm-dd` (UTC), the sub-directory.
    pub day: String,
    pub path: PathBuf,
    pub bytes: u64,
    /// When the file was written, seconds since the Unix epoch.
    pub modified_unix: u64,
    /// Length of the audio in milliseconds, read from the Ogg Opus headers; `None` if the file is not a readable Ogg Opus file.
    pub duration_ms: Option<u64>,
}

/// Which utterances a command works on. Days are `yyyy-mm-dd` strings compared as text (which is date order for this form).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Only this day.
    pub day: Option<String>,
    /// This day and later.
    pub since: Option<String>,
    /// Earlier than this day.
    pub before: Option<String>,
    /// Only this utterance id.
    pub id: Option<String>,
}

impl Filter {
    fn matches(&self, day: &str, id: &str) -> bool {
        self.day.as_deref().map_or(true, |d| d == day)
            && self.since.as_deref().map_or(true, |s| day >= s)
            && self.before.as_deref().map_or(true, |b| day < b)
            && self.id.as_deref().map_or(true, |i| i == id)
    }
}

/// What [`AudioStore::clear`] removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removed {
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub struct AudioStore {
    dir: PathBuf,
}

fn io(path: &Path, source: std::io::Error) -> ConfigError {
    ConfigError::Io { path: path.to_path_buf(), source }
}

impl AudioStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The default directory from the environment; an error telling the user to pass `--audio-dir` when there is none.
    pub fn from_env() -> Result<Self, ConfigError> {
        default_dir().map(Self::new).ok_or(ConfigError::NoDirectory {
            what: "audio directory",
            hint: "pass --audio-dir, or set PINSHUO_AUDIO_DIR",
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The utterances that match `filter`, oldest first (by day, then id; the id starts with the time, so this is time order).
    pub fn list(&self, filter: &Filter) -> Result<Vec<Entry>, ConfigError> {
        let days = match fs::read_dir(&self.dir) {
            Ok(days) => days,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io(&self.dir, e)),
        };
        let mut entries = Vec::new();
        for day in days.flatten() {
            let day_name = day.file_name().to_string_lossy().into_owned();
            if !valid_day(&day_name) || !day.path().is_dir() {
                continue;
            }
            let files = fs::read_dir(day.path()).map_err(|e| io(&day.path(), e))?;
            for file in files.flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                let Some(id) = name.strip_suffix(".opus") else { continue };
                let Ok(meta) = file.metadata() else { continue };
                if !meta.is_file() || !filter.matches(&day_name, id) {
                    continue;
                }
                entries.push(Entry {
                    id: id.to_string(),
                    day: day_name.clone(),
                    path: file.path(),
                    bytes: meta.len(),
                    modified_unix: meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()),
                    duration_ms: opus_duration_ms(&file.path()),
                });
            }
        }
        entries.sort_by(|a, b| (&a.day, &a.id).cmp(&(&b.day, &b.id)));
        Ok(entries)
    }

    /// Deletes the utterances that match `filter` (all of them for the default filter), then any day directory that is left empty.
    pub fn clear(&self, filter: &Filter) -> Result<Removed, ConfigError> {
        let mut removed = Removed::default();
        for entry in self.list(filter)? {
            fs::remove_file(&entry.path).map_err(|e| io(&entry.path, e))?;
            // The Gateway's "a person confirmed this" marker (decision 0091); there may be none.
            let _ = fs::remove_file(entry.path.with_extension("confirmed"));
            removed.files += 1;
            removed.bytes += entry.bytes;
        }
        if let Ok(days) = fs::read_dir(&self.dir) {
            for day in days.flatten() {
                if valid_day(&day.file_name().to_string_lossy()) {
                    // Fails, and does nothing, while the directory still has files in it.
                    let _ = fs::remove_dir(day.path());
                }
            }
        }
        Ok(removed)
    }

    /// Copies the given utterances to `dest/<yyyy-mm-dd>/<id>.opus` (created as needed) and returns how many were copied. Files already at the destination are overwritten.
    pub fn copy_to(&self, entries: &[Entry], dest: &Path) -> Result<usize, ConfigError> {
        for entry in entries {
            let to = dest.join(&entry.day).join(format!("{}.opus", entry.id));
            fs::create_dir_all(to.parent().unwrap_or(dest)).map_err(|e| io(dest, e))?;
            fs::copy(&entry.path, &to).map_err(|e| io(&to, e))?;
        }
        Ok(entries.len())
    }
}

/// The length of an Ogg Opus file in milliseconds, from its headers alone (no decoding): the granule position of the last page, in 48 kHz samples,
/// minus the pre-skip in the first page's `OpusHead`. `None` for anything that does not look like Ogg Opus, or for a file over 64 MiB.
pub fn opus_duration_ms(path: &Path) -> Option<u64> {
    const LIMIT: u64 = 64 * 1024 * 1024;
    if fs::metadata(path).ok()?.len() > LIMIT {
        return None;
    }
    opus_duration_of(&fs::read(path).ok()?)
}

fn opus_duration_of(bytes: &[u8]) -> Option<u64> {
    // First page: 27-byte header, a segment table, then the OpusHead packet: "OpusHead", version, channels, pre-skip (u16 LE), ...
    if bytes.get(..4)? != b"OggS" {
        return None;
    }
    let segments = usize::from(*bytes.get(26)?);
    let head = 27 + segments;
    if bytes.get(head..head + 8)? != b"OpusHead" {
        return None;
    }
    let pre_skip = u64::from(u16::from_le_bytes([*bytes.get(head + 10)?, *bytes.get(head + 11)?]));
    // Last page: the last "OggS" in the file; its granule position is the 8 bytes at offset 6.
    let last = bytes.windows(4).rposition(|w| w == b"OggS")?;
    let granule = u64::from_le_bytes(bytes.get(last + 6..last + 14)?.try_into().ok()?);
    if granule == u64::MAX {
        return None;
    }
    Some(granule.saturating_sub(pre_skip) * 1000 / 48_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(dir: &Path, day: &str, id: &str, content: &[u8]) {
        fs::create_dir_all(dir.join(day)).unwrap();
        fs::write(dir.join(day).join(format!("{id}.opus")), content).unwrap();
    }

    /// A minimal two-page Ogg Opus file: a header page with pre-skip 312, and a last page whose granule position is `granule`.
    fn ogg_opus(granule: u64) -> Vec<u8> {
        let mut head = b"OpusHead".to_vec();
        head.extend([1, 1]);
        head.extend(312u16.to_le_bytes());
        head.extend(16_000u32.to_le_bytes());
        head.extend([0, 0, 0]);
        let page = |granule: u64, body: &[u8]| {
            let mut p = b"OggS".to_vec();
            p.extend([0, 0]);
            p.extend(granule.to_le_bytes());
            p.extend([0; 12]);
            p.push(1);
            p.push(body.len() as u8);
            p.extend(body);
            p
        };
        let mut file = page(0, &head);
        file.extend(page(granule, &[0xAB; 20]));
        file
    }

    #[test]
    fn the_default_directory_follows_the_history_directory() {
        assert_eq!(default_dir_from(Some("/a"), Some("/d"), Some("/h")), Some(PathBuf::from("/a")));
        assert_eq!(default_dir_from(Some(""), Some("/d"), Some("/h")), Some(PathBuf::from("/d/pinshuo/history/audio")));
        assert_eq!(default_dir_from(None, None, Some("/h")), Some(PathBuf::from("/h/.local/share/pinshuo/history/audio")));
        assert_eq!(default_dir_from(None, None, None), None);
    }

    #[test]
    fn days_are_recognised() {
        assert!(valid_day("2026-12-19"));
        for bad in ["2026-12-1", "2026/12/19", "26-12-2019", "notes", ""] {
            assert!(!valid_day(bad), "{bad}");
        }
    }

    #[test]
    fn duration_comes_from_the_headers() {
        // 96312 samples at 48 kHz less the 312 pre-skip is exactly two seconds.
        assert_eq!(opus_duration_of(&ogg_opus(96_312)), Some(2000));
        assert_eq!(opus_duration_of(&ogg_opus(312)), Some(0));
        assert_eq!(opus_duration_of(b"RIFF....WAVE"), None);
        assert_eq!(opus_duration_of(&ogg_opus(96_312)[..30]), None);
        assert_eq!(opus_duration_of(&ogg_opus(u64::MAX)), None);
    }

    #[test]
    fn listing_is_in_time_order_and_filtered() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "2026-12-19", "20261219T090000Z-bbbbbbbb", &ogg_opus(48_312));
        put(dir.path(), "2026-12-18", "20261218T230000Z-cccccccc", b"not opus");
        put(dir.path(), "2026-12-19", "20261219T080000Z-aaaaaaaa", &ogg_opus(96_312));
        // Not part of the store: wrong directory name, wrong extension, a leftover part file.
        put(dir.path(), "notes", "x", b"x");
        fs::write(dir.path().join("2026-12-19/stray.txt"), b"x").unwrap();
        fs::write(dir.path().join("2026-12-19/y.opus.part"), b"x").unwrap();
        let store = AudioStore::new(dir.path());

        let all = store.list(&Filter::default()).unwrap();
        let ids: Vec<_> = all.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["20261218T230000Z-cccccccc", "20261219T080000Z-aaaaaaaa", "20261219T090000Z-bbbbbbbb"]);
        assert_eq!(all[0].duration_ms, None);
        assert_eq!((all[1].duration_ms, all[2].duration_ms), (Some(2000), Some(1000)));
        assert_eq!(all[1].bytes, ogg_opus(96_312).len() as u64);

        let only = |f: Filter| store.list(&f).unwrap().len();
        assert_eq!(only(Filter { day: Some("2026-12-19".into()), ..Filter::default() }), 2);
        assert_eq!(only(Filter { since: Some("2026-12-19".into()), ..Filter::default() }), 2);
        assert_eq!(only(Filter { before: Some("2026-12-19".into()), ..Filter::default() }), 1);
        assert_eq!(only(Filter { id: Some("20261219T090000Z-bbbbbbbb".into()), ..Filter::default() }), 1);
        assert_eq!(only(Filter { id: Some("nope".into()), ..Filter::default() }), 0);
    }

    #[test]
    fn a_missing_directory_is_an_empty_store() {
        let store = AudioStore::new("/nonexistent/pinshuo-audio");
        assert!(store.list(&Filter::default()).unwrap().is_empty());
        assert_eq!(store.clear(&Filter::default()).unwrap(), Removed::default());
    }

    #[test]
    fn clearing_removes_the_matches_and_the_emptied_days_only() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "2026-12-18", "20261218T230000Z-cccccccc", b"12345");
        put(dir.path(), "2026-12-19", "20261219T080000Z-aaaaaaaa", b"123");
        put(dir.path(), "notes", "keep", b"x");
        fs::write(dir.path().join("2026-12-19/stray.txt"), b"x").unwrap();
        let store = AudioStore::new(dir.path());

        let removed = store.clear(&Filter { before: Some("2026-12-19".into()), ..Filter::default() }).unwrap();
        assert_eq!(removed, Removed { files: 1, bytes: 5 });
        assert!(!dir.path().join("2026-12-18").exists(), "an emptied day directory goes too");
        assert!(dir.path().join("2026-12-19/20261219T080000Z-aaaaaaaa.opus").exists());

        let removed = store.clear(&Filter::default()).unwrap();
        assert_eq!(removed, Removed { files: 1, bytes: 3 });
        assert!(dir.path().join("2026-12-19/stray.txt").exists(), "files that are not audio stay, and so does their directory");
        assert!(dir.path().join("notes/keep.opus").exists(), "not a day directory");
    }

    #[test]
    fn copying_keeps_the_layout() {
        let dir = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        put(dir.path(), "2026-12-19", "20261219T080000Z-aaaaaaaa", b"abc");
        let store = AudioStore::new(dir.path());
        let entries = store.list(&Filter::default()).unwrap();
        assert_eq!(store.copy_to(&entries, &out.path().join("export")).unwrap(), 1);
        assert_eq!(fs::read(out.path().join("export/2026-12-19/20261219T080000Z-aaaaaaaa.opus")).unwrap(), b"abc");
        assert!(dir.path().join("2026-12-19/20261219T080000Z-aaaaaaaa.opus").exists(), "the store keeps its files");
    }
}
