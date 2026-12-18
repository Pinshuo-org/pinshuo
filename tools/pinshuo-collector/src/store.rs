//! Persistence: JSON Lines files appended by UTC date, and the cursor file that records "how far it has read".

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde_json::Value;

const CURSOR_FILE: &str = "cursor.json";

/// How far processing has got: the Gateway's startup identifier for this run, and the largest seq written to disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cursor {
    pub boot_id: String,
    pub after_seq: u64,
}

pub struct Store {
    dir: PathBuf,
    /// The currently open date file: (date, handle).
    open: Option<(String, File)>,
}

impl Store {
    /// Creates the directory (0700). Reuses it if it already exists.
    pub fn open(dir: &Path) -> io::Result<Self> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        Ok(Self { dir: dir.to_path_buf(), open: None })
    }

    /// Reads the cursor. A missing file means the first run. A corrupt file is an error and is never guessed at (a wrong guess would lose data or duplicate it).
    pub fn cursor(&self) -> io::Result<Cursor> {
        let text = match fs::read_to_string(self.dir.join(CURSOR_FILE)) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Cursor::default()),
            Err(err) => return Err(err),
        };
        let value: Value = serde_json::from_str(&text)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, format!("{CURSOR_FILE} is not valid JSON: {err}")))?;
        let boot_id = value["boot_id"].as_str();
        let after_seq = value["after_seq"].as_u64();
        match (boot_id, after_seq) {
            (Some(boot_id), Some(after_seq)) => Ok(Cursor { boot_id: boot_id.to_string(), after_seq }),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, format!("{CURSOR_FILE} is missing boot_id or after_seq"))),
        }
    }

    /// Writes the cursor atomically: write a temporary file, flush it, then rename.
    pub fn save_cursor(&self, cursor: &Cursor) -> io::Result<()> {
        let temp = self.dir.join(format!("{CURSOR_FILE}.tmp"));
        let body = serde_json::json!({"boot_id": cursor.boot_id, "after_seq": cursor.after_seq}).to_string();
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temp)?;
        file.write_all(body.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&temp, self.dir.join(CURSOR_FILE))
    }

    /// Appends a batch of lines to the file for `date` and flushes it. One `sync_data` per batch, not per line.
    pub fn append(&mut self, date: &str, lines: &[Value]) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        if self.open.as_ref().map(|(d, _)| d.as_str()) != Some(date) {
            let path = self.dir.join(format!("events-{date}.jsonl"));
            let file = OpenOptions::new().append(true).create(true).mode(0o600).open(path)?;
            self.open = Some((date.to_string(), file));
        }
        let (_, file) = self.open.as_mut().expect("opened just above");
        let mut buffer = String::new();
        for line in lines {
            buffer.push_str(&line.to_string());
            buffer.push('\n');
        }
        file.write_all(buffer.as_bytes())?;
        file.sync_data()
    }
}

/// Unix milliseconds → UTC date `YYYY-MM-DD` (Howard Hinnant's civil_from_days), without a time library.
pub fn utc_date(unix_ms: u64) -> String {
    let days = (unix_ms / 86_400_000) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn dates_are_utc_civil_dates() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(951_782_400_000), "2000-02-29"); // leap day
        assert_eq!(utc_date(1_700_000_000_000), "2023-11-14");
        assert_eq!(utc_date(1_700_000_000_000 + 86_400_000 - 1), "2023-11-15"); // 1700000000000 is 22:13 UTC; adding almost a day makes it the 15th
        assert_eq!(utc_date(1_699_919_999_999), "2023-11-13");
    }

    #[test]
    fn cursor_round_trips_and_a_missing_file_is_a_first_run() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("data")).unwrap();
        assert_eq!(store.cursor().unwrap(), Cursor::default());
        let cursor = Cursor { boot_id: "abc".into(), after_seq: 42 };
        store.save_cursor(&cursor).unwrap();
        assert_eq!(store.cursor().unwrap(), cursor);
    }

    #[test]
    fn a_corrupt_cursor_is_an_error_not_a_reset() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        fs::write(dir.path().join(CURSOR_FILE), "{").unwrap();
        assert!(store.cursor().is_err());
    }

    #[test]
    fn files_and_directory_are_private_and_lines_are_appended() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let mut store = Store::open(&data).unwrap();
        store.append("2024-01-01", &[serde_json::json!({"seq": 1}), serde_json::json!({"seq": 2})]).unwrap();
        store.append("2024-01-01", &[serde_json::json!({"seq": 3})]).unwrap();
        store.append("2024-01-02", &[serde_json::json!({"seq": 4})]).unwrap();
        let first = fs::read_to_string(data.join("events-2024-01-01.jsonl")).unwrap();
        assert_eq!(first.lines().count(), 3);
        assert_eq!(fs::read_to_string(data.join("events-2024-01-02.jsonl")).unwrap().lines().count(), 1);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&data.join("events-2024-01-01.jsonl")), 0o600);
    }
}
