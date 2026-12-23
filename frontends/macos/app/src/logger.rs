//! A small append-only log file, `~/Library/Logs/Pinshuo/pinshuo-macos.log` (Console.app shows it under Log Reports).
//!
//! An input method has no terminal, so this file is where the server's warnings go. Messages carry method names and status codes only, never what the
//! user typed (the core's logging rule). The file is moved to `.1` once it passes [`MAX_BYTES`], so at most two files are kept.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_BYTES: u64 = 1 << 20;
const FILE_NAME: &str = "pinshuo-macos.log";

pub struct FileLog {
    path: Option<PathBuf>,
    file: Mutex<Option<File>>,
}

impl FileLog {
    /// `$HOME/Library/Logs/Pinshuo/pinshuo-macos.log`, or `None` without `HOME`.
    pub fn default_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
        Some(
            Path::new(&home)
                .join("Library/Logs/Pinshuo")
                .join(FILE_NAME),
        )
    }

    /// A log that writes to `path` (created with its directory on first write); `None` only writes to standard error.
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            file: Mutex::new(None),
        }
    }

    pub fn write(&self, level: &str, message: &str) {
        let line = format!("{} {level} {message}\n", timestamp());
        eprint!("pinshuo-macos: {line}");
        let Some(path) = &self.path else { return };
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .is_some_and(|m| m.len() >= MAX_BYTES)
        {
            *file = None;
            let _ = fs::rename(path, path.with_extension("log.1"));
        }
        if file.is_none() {
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            *file = OpenOptions::new().create(true).append(true).open(path).ok();
        }
        if let Some(f) = file.as_mut() {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

/// Seconds and milliseconds since the Unix epoch, UTC; enough to line the file up with the Gateway's container log.
fn timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:03}", now.as_secs(), now.subsec_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_lines_and_rotates_past_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Logs/Pinshuo").join(FILE_NAME);
        let log = FileLog::new(Some(path.clone()));
        log.write("info", "started");
        log.write("warn", "OpenSession: Unavailable");
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert!(text
            .lines()
            .nth(1)
            .unwrap()
            .ends_with(" warn OpenSession: Unavailable"));

        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .set_len(MAX_BYTES)
            .unwrap();
        log.write("info", "after rotation");
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
        assert!(path.with_extension("log.1").exists());
    }

    #[test]
    fn no_path_only_writes_to_stderr() {
        FileLog::new(None).write("info", "nothing on disk");
    }
}
