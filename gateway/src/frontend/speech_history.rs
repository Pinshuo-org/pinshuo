//! Manual choice records of the multi-engine choice card (the "selection rate, last 90 days" bar in the UI).
//!
//! Rules are taken from the Taijie input method's `speech_history.py`: a speech counts once only when it **stays on the choice card, is confirmed by a person with SpeechChoose, and is committed**.
//! Auto-picking after the countdown does not count. Each engine on that card that has a final text gets one chance (`picks`); an engine whose text equals the committed text counts as chosen (`won`).
//!
//! The file is jsonl, one answered choice card per line, with a version number `v`, the same shape as Taijie's `speech.jsonl`:
//! `{"v":1,"t":<unix seconds>,"card":true,"how":"pick","end":"commit","engines":[{"who":"doubao","card":true,"out":"final","agree":true}]}`.
//! **Only counts and categories; no recognized text at all.**
//!
//! Fault tolerance: a missing file, a corrupt line, or a line of another version is skipped on read; a write failure logs only one line (without content) and does not affect the speech flow.
//! 90-day window: reads count only the lines inside the window; on append, if the file exceeds [`COMPACT_BYTES`], lines outside the window are compacted away.
//!
//! The path comes from the config `gateway.speech_history`; if unset it is `$XDG_DATA_HOME/pinshuo/speech-history.jsonl` (without that, `$HOME/.local/share/pinshuo/...`);
//! writing `"off"` disables recording (then nothing is read or written, and the UI does not draw this bar).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pinshuo_proto::client as pb;
use serde_json::{json, Value};

/// Statistics window (days).
pub(crate) const DAYS: u64 = 90;
const DAY_SECS: u64 = 86_400;
/// On append, the file is compacted once it exceeds this size.
const COMPACT_BYTES: u64 = 256 * 1024;
const VERSION: u64 = 1;

/// Choice record. `path` None means disabled.
#[derive(Debug, Clone)]
pub(crate) struct SpeechHistory {
    path: Option<PathBuf>,
}

impl SpeechHistory {
    /// `setting` is the config's `speech_history`: None uses the default location, `"off"` disables, anything else is a file path.
    pub fn from_setting(setting: Option<&str>) -> Self {
        let path = match setting {
            Some("off") => None,
            Some(path) => Some(PathBuf::from(path)),
            None => default_path(),
        };
        Self { path }
    }

    /// Per-engine records for the last 90 days, one item per engine in `engines` order. Returns empty when disabled, when there is no file, or when there are no entries in the window;
    /// the UI uses this to skip drawing the bar. Reads the file, so callers must not call it directly in async context (use `spawn_blocking`).
    pub fn record(&self, engines: &[String]) -> Vec<pb::EngineRecord> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        record_from(path, engines, unix_now())
    }

    /// Appends one answered choice card: `engines` are the engines on the card with a final text; `agree` true means its text is the committed text.
    /// A failure logs only one line without content. It writes a file, so it too must go inside `spawn_blocking`.
    pub fn append_pick(&self, engines: &[(String, bool)]) {
        let Some(path) = &self.path else {
            return;
        };
        if let Err(error) = append_to(path, engines, unix_now()) {
            eprintln!("multi-engine speech: failed to write choice record ({})", error.kind());
        }
    }
}

fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    Some(base.join("pinshuo").join("speech-history.jsonl"))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Content of one line: has a value only for a choice card that was picked, otherwise None.
fn picked_engines(line: &str, since: u64) -> Option<Vec<(String, bool)>> {
    if !line.contains("pick") {
        return None; // Most lines are not picked cards; skip them to avoid parsing
    }
    let row: Value = serde_json::from_str(line).ok()?;
    let row = row.as_object()?;
    if row.get("v")?.as_u64()? != VERSION || row.get("t")?.as_u64()? < since {
        return None;
    }
    if row.get("card")?.as_bool()? != true
        || row.get("how")?.as_str()? != "pick"
        || row.get("end")?.as_str()? != "commit"
    {
        return None;
    }
    let mut out = Vec::new();
    for e in row.get("engines")?.as_array()? {
        let Some(e) = e.as_object() else { continue };
        let Some(who) = e.get("who").and_then(Value::as_str) else {
            continue;
        };
        if e.get("card").and_then(Value::as_bool) != Some(true)
            || e.get("out").and_then(Value::as_str) != Some("final")
        {
            continue;
        }
        let agree = e.get("agree").and_then(Value::as_bool).unwrap_or(false);
        out.push((who.to_string(), agree));
    }
    Some(out)
}

fn record_from(path: &Path, engines: &[String], now: u64) -> Vec<pb::EngineRecord> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let since = now.saturating_sub(DAYS * DAY_SECS);
    let mut counts: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for line in text.lines() {
        let Some(row) = picked_engines(line, since) else {
            continue;
        };
        for (who, agree) in row {
            let entry = counts.entry(who).or_default();
            entry.0 += 1;
            if agree {
                entry.1 += 1;
            }
        }
    }
    if !engines.iter().any(|id| counts.contains_key(id)) {
        return Vec::new();
    }
    engines
        .iter()
        .map(|id| {
            let (picks, won) = counts.get(id).copied().unwrap_or((0, 0));
            pb::EngineRecord {
                engine_id: id.clone(),
                picks,
                won,
            }
        })
        .collect()
}

fn append_to(path: &Path, engines: &[(String, bool)], now: u64) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let row = json!({
        "v": VERSION,
        "t": now,
        "card": true,
        "how": "pick",
        "end": "commit",
        "engines": engines
            .iter()
            .map(|(who, agree)| json!({"who": who, "card": true, "out": "final", "agree": agree}))
            .collect::<Vec<_>>(),
    });
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    // One write per line, so appends are atomic; two Gateways writing concurrently will not interleave.
    file.write_all(format!("{row}\n").as_bytes())?;
    if file.metadata()?.len() > COMPACT_BYTES {
        compact(path, now)?;
    }
    Ok(())
}

/// Compacts away lines outside the window and lines that cannot be read: writes a temp file, then renames it over the original.
fn compact(path: &Path, now: u64) -> std::io::Result<()> {
    let since = now.saturating_sub(DAYS * DAY_SECS);
    let text = fs::read_to_string(path)?;
    let mut kept = String::new();
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row.get("v").and_then(Value::as_u64) == Some(VERSION)
            && row.get("t").and_then(Value::as_u64).is_some_and(|t| t >= since)
        {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    let tmp = path.with_extension("jsonl.tmp");
    fs::write(&tmp, kept)?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn line(t: u64, how: &str, end: &str, engines: &[(&str, bool, &str, bool)]) -> String {
        let engines: Vec<Value> = engines
            .iter()
            .map(|(who, card, out, agree)| json!({"who": who, "card": card, "out": out, "agree": agree}))
            .collect();
        json!({"v": 1, "t": t, "card": true, "how": how, "end": end, "engines": engines}).to_string()
    }

    #[test]
    fn counts_picks_and_wins_over_the_window_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let old = now - 91 * DAY_SECS;
        let recent = now - 10 * DAY_SECS;
        let text = [
            line(recent, "pick", "commit", &[("a", true, "final", true), ("b", true, "final", false)]),
            line(recent, "pick", "commit", &[("a", true, "final", false), ("b", true, "final", true)]),
            line(recent, "pick", "commit", &[("a", true, "final", true), ("b", true, "final", false)]),
            // Outside the window
            line(old, "pick", "commit", &[("a", true, "final", true)]),
            // Auto-picked, not committed, engine not on the card, or no final text: none of these count
            line(recent, "auto", "commit", &[("a", true, "final", true)]),
            line(recent, "pick", "cancel", &[("a", true, "final", true)]),
            line(recent, "pick", "commit", &[("b", false, "final", true), ("a", true, "none", true)]),
        ]
        .join("\n");
        fs::write(&path, text + "\n").unwrap();
        let record = record_from(&path, &ids(&["a", "b", "c"]), now);
        let got: Vec<_> = record.iter().map(|r| (r.engine_id.as_str(), r.picks, r.won)).collect();
        assert_eq!(got, vec![("a", 3, 2), ("b", 3, 1), ("c", 0, 0)]);
    }

    #[test]
    fn damaged_other_version_and_missing_lines_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let good = line(now - 5, "pick", "commit", &[("a", true, "final", true)]);
        let text = format!(
            "not json pick\n{{\"v\":2,\"t\":{t},\"card\":true,\"how\":\"pick\",\"end\":\"commit\",\"engines\":[{{\"who\":\"a\",\"card\":true,\"out\":\"final\",\"agree\":true}}]}}\n{{\"v\":1,\"how\":\"pick\"}}\n\n{good}\n{{\"v\":1,\"t\":{t}",
            t = now - 5
        );
        fs::write(&path, text).unwrap();
        let record = record_from(&path, &ids(&["a"]), now);
        assert_eq!((record[0].picks, record[0].won), (1, 1));
        assert!(record_from(&dir.path().join("none.jsonl"), &ids(&["a"]), now).is_empty());
    }

    #[test]
    fn no_history_for_the_configured_engines_gives_an_empty_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        fs::write(&path, line(100, "auto", "commit", &[("a", true, "final", true)]) + "\n").unwrap();
        assert!(record_from(&path, &ids(&["a", "b"]), 200).is_empty());
        // Records with only other engines: likewise none.
        fs::write(&path, line(100, "pick", "commit", &[("z", true, "final", true)]) + "\n").unwrap();
        assert!(record_from(&path, &ids(&["a", "b"]), 200).is_empty());
    }

    #[test]
    fn a_pick_is_written_without_any_text_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/h.jsonl");
        let now = unix_now();
        append_to(&path, &[("a".into(), true), ("b".into(), false)], now).unwrap();
        append_to(&path, &[("a".into(), false), ("b".into(), true)], now).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(written.lines().count(), 2);
        assert!(!written.contains("text"), "record must not contain a text field: {written}");
        let record = record_from(&path, &ids(&["a", "b"]), now);
        assert_eq!((record[0].picks, record[0].won, record[1].won), (2, 1, 1));
    }

    #[test]
    fn compact_drops_old_and_unreadable_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let text = [
            line(now - 100 * DAY_SECS, "pick", "commit", &[("a", true, "final", true)]),
            "garbage".to_string(),
            line(now - DAY_SECS, "pick", "commit", &[("a", true, "final", true)]),
        ]
        .join("\n");
        fs::write(&path, text + "\n").unwrap();
        compact(&path, now).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 1);
    }

    #[test]
    fn off_disables_both_reading_and_writing() {
        let history = SpeechHistory::from_setting(Some("off"));
        assert!(history.record(&ids(&["a"])).is_empty());
        history.append_pick(&[("a".into(), true)]); // does not panic, and there is nowhere to write
    }
}
