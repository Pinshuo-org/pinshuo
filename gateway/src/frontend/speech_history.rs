//! Manual choice records of the multi-engine choice card (the "selection rate, last 90 days" bar in the UI).
//!
//! A speech counts only when it **stays on the choice card, is confirmed by a person with SpeechChoose, and is committed**; auto-picking after the countdown does not count.
//! Scoring is per place, not per card (decision 0088): the committed sentence is compared with every item on the card, each place where they differ is one chance for every engine
//! on the card (`places`), and an engine gets the point (`won`) where its text reads like the committed one. So a sentence put together from several engines credits each of them
//! where it was right, and a whole item picked by number also credits the others where they agreed with it. See [`score`].
//!
//! The file is jsonl, one answered choice card per line, with a version number `v`:
//! `{"v":2,"t":<unix seconds>,"engines":[{"who":"doubao","places":3,"won":2}]}`.
//! **Only counts; no recognized text at all.**
//!
//! Fault tolerance: a missing file, a corrupt line, or a line of another version is skipped on read; a write failure logs only one line (without content) and does not affect the speech flow.
//! 90-day window: reads count only the lines inside the window; on append, if the file exceeds [`COMPACT_BYTES`], lines outside the window are compacted away.
//!
//! The path comes from the config `gateway.speech_history`; if unset it is `$XDG_DATA_HOME/pinshuo/speech-history.jsonl` (without that, `$HOME/.local/share/pinshuo/...`);
//! writing `"off"` disables recording (then nothing is read or written, and the UI does not draw this bar).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pinshuo_proto::client as pb;
use serde_json::{json, Value};

use super::speech_merge::{normalize_char, Item};

/// Statistics window (days).
pub(crate) const DAYS: u64 = 90;
const DAY_SECS: u64 = 86_400;
/// On append, the file is compacted once it exceeds this size.
const COMPACT_BYTES: u64 = 256 * 1024;
const VERSION: u64 = 2;
/// Sentences with more words than this are not compared word by word (O(n·m)).
const MAX_TOKENS: usize = 2000;

/// What one answered card gives one engine: the number of places on the card, and at how many of them its text reads like the committed one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EngineScore {
    pub engine_id: String,
    pub places: u32,
    pub won: u32,
}

/// The words compared: a run of ASCII letters and digits is one word, every other character is its own; normalized as for merging (`normalize_char`).
fn words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut joins = false;
    for c in text.chars() {
        let ascii = c.is_ascii_alphanumeric();
        if let Some(n) = normalize_char(c) {
            match out.last_mut() {
                Some(word) if ascii && joins => word.push(n),
                _ => out.push(n.to_string()),
            }
        }
        joins = ascii;
    }
    out
}

/// A run where `other` differs from `base`: `base[start..end]` reads as `other[from..to]`. Either side may be empty, not both.
struct Change {
    start: usize,
    end: usize,
    from: usize,
    to: usize,
}

/// The changes of `other` against `base` along their longest common subsequence, or None when they share too little to be compared place by place
/// (less than half of the shorter one).
fn changes(base: &[String], other: &[String]) -> Option<Vec<Change>> {
    if other.len() > MAX_TOKENS {
        return None;
    }
    let width = other.len() + 1;
    // rest[i * width + j]: the length of the common subsequence of base[i..] and other[j..].
    let mut rest = vec![0u16; (base.len() + 1) * width];
    for i in (0..base.len()).rev() {
        for j in (0..other.len()).rev() {
            rest[i * width + j] = if base[i] == other[j] {
                rest[(i + 1) * width + j + 1] + 1
            } else {
                rest[(i + 1) * width + j].max(rest[i * width + j + 1])
            };
        }
    }
    if usize::from(rest[0]) * 2 < base.len().min(other.len()) {
        return None;
    }
    let mut out = Vec::new();
    let (mut i, mut j, mut start, mut from) = (0, 0, 0, 0);
    loop {
        let matched = i < base.len() && j < other.len() && base[i] == other[j];
        let done = i == base.len() && j == other.len();
        if matched || done {
            if i > start || j > from {
                out.push(Change { start, end: i, from, to: j });
            }
            if done {
                return Some(out);
            }
            i += 1;
            j += 1;
            (start, from) = (i, j);
        } else if j == other.len() || (i < base.len() && rest[(i + 1) * width + j] >= rest[i * width + j + 1]) {
            i += 1;
        } else {
            j += 1;
        }
    }
}

/// Scores an answered card: `committed` against every item. Places are the runs where any item differs from the committed sentence (overlapping runs are one place);
/// places that read the same everywhere (a word repeated in the sentence) count once, as they are picked once on the card. An item that shares too little with the
/// committed sentence marks out no places and gets none of them; when only such items differ, the whole sentence is one place. Empty when nothing differs.
pub(crate) fn score(committed: &str, items: &[Item]) -> Vec<EngineScore> {
    let base = words(committed);
    if base.is_empty() || base.len() > MAX_TOKENS {
        return Vec::new();
    }
    let others: Vec<Vec<String>> = items.iter().map(|item| words(&item.text)).collect();
    let changed: Vec<Option<Vec<Change>>> = others.iter().map(|other| changes(&base, other)).collect();

    let mut spans: Vec<(usize, usize)> = changed.iter().flatten().flatten().map(|c| (c.start, c.end)).collect();
    spans.sort_unstable();
    let mut places: Vec<(usize, usize)> = Vec::new();
    for (start, end) in spans {
        match places.last_mut() {
            Some(last) if start < last.1 || start == last.0 => last.1 = last.1.max(end),
            _ => places.push((start, end)),
        }
    }

    // For each distinct place: whether each item reads like the committed sentence there.
    let mut seen = BTreeSet::new();
    let mut agreed: Vec<Vec<bool>> = Vec::new();
    for (start, end) in places {
        let mut readings = Vec::new();
        let mut same = Vec::new();
        for (other, changes) in others.iter().zip(&changed) {
            let Some(changes) = changes else {
                readings.push(None);
                same.push(false);
                continue;
            };
            let inside: Vec<&Change> = changes.iter().filter(|c| c.start >= start && c.end <= end && (c.start < end || start == end)).collect();
            let mut reading: Vec<&str> = Vec::new();
            let mut at = start;
            for c in &inside {
                reading.extend(base[at..c.start].iter().map(String::as_str));
                reading.extend(other[c.from..c.to].iter().map(String::as_str));
                at = c.end;
            }
            reading.extend(base[at..end].iter().map(String::as_str));
            readings.push(Some(reading));
            same.push(inside.is_empty());
        }
        if seen.insert((&base[start..end], readings)) {
            agreed.push(same);
        }
    }
    if agreed.is_empty() {
        if changed.iter().all(Option::is_some) {
            return Vec::new();
        }
        agreed.push(changed.iter().map(Option::is_some).collect());
    }

    let total = agreed.len() as u32;
    items
        .iter()
        .enumerate()
        .flat_map(|(i, item)| {
            let won = agreed.iter().filter(|same| same[i]).count() as u32;
            item.engine_ids.iter().map(move |id| EngineScore { engine_id: id.clone(), places: total, won })
        })
        .collect()
}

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

    /// Appends one answered choice card: what [`score`] gave each engine on it. Writes nothing when there was nothing to score.
    /// A failure logs only one line without content. It writes a file, so it too must go inside `spawn_blocking`.
    pub fn append_pick(&self, engines: &[EngineScore]) {
        let Some(path) = self.path.as_ref().filter(|_| !engines.is_empty()) else {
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

/// Content of one line: has a value only for a readable line of this version inside the window.
fn scored_engines(line: &str, since: u64) -> Option<Vec<EngineScore>> {
    let row: Value = serde_json::from_str(line).ok()?;
    if row.get("v")?.as_u64()? != VERSION || row.get("t")?.as_u64()? < since {
        return None;
    }
    let count = |e: &Value, key: &str| e.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
    let engines = row.get("engines")?.as_array()?;
    Some(
        engines
            .iter()
            .filter_map(|e| {
                Some(EngineScore {
                    engine_id: e.get("who")?.as_str()?.to_string(),
                    places: count(e, "places")?,
                    won: count(e, "won")?,
                })
            })
            .collect(),
    )
}

fn record_from(path: &Path, engines: &[String], now: u64) -> Vec<pb::EngineRecord> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let since = now.saturating_sub(DAYS * DAY_SECS);
    let mut counts: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for line in text.lines() {
        for score in scored_engines(line, since).unwrap_or_default() {
            let entry = counts.entry(score.engine_id).or_default();
            entry.0 = entry.0.saturating_add(score.places);
            entry.1 = entry.1.saturating_add(score.won);
        }
    }
    if !engines.iter().any(|id| counts.contains_key(id)) {
        return Vec::new();
    }
    engines
        .iter()
        .map(|id| {
            let (places, won) = counts.get(id).copied().unwrap_or((0, 0));
            pb::EngineRecord {
                engine_id: id.clone(),
                places,
                won,
            }
        })
        .collect()
}

fn append_to(path: &Path, engines: &[EngineScore], now: u64) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let row = json!({
        "v": VERSION,
        "t": now,
        "engines": engines
            .iter()
            .map(|e| json!({"who": e.engine_id, "places": e.places, "won": e.won}))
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

    fn scores(list: &[(&str, u32, u32)]) -> Vec<EngineScore> {
        list.iter().map(|&(who, places, won)| EngineScore { engine_id: who.into(), places, won }).collect()
    }

    fn line(t: u64, engines: &[(&str, u32, u32)]) -> String {
        let engines: Vec<Value> = engines.iter().map(|(who, places, won)| json!({"who": who, "places": places, "won": won})).collect();
        json!({"v": 2, "t": t, "engines": engines}).to_string()
    }

    fn totals(record: &[pb::EngineRecord]) -> Vec<(&str, u32, u32)> {
        record.iter().map(|r| (r.engine_id.as_str(), r.places, r.won)).collect()
    }

    /// One item per engine, engines named a, b, c.
    fn scored(committed: &str, texts: &[&str]) -> Vec<(u32, u32)> {
        let items: Vec<Item> = texts
            .iter()
            .zip(["a", "b", "c"])
            .map(|(text, id)| Item { engine_ids: vec![id.into()], text: text.to_string(), score: 0 })
            .collect();
        score(committed, &items).iter().map(|s| (s.places, s.won)).collect()
    }

    #[test]
    fn every_differing_place_is_scored_for_every_engine() {
        // Put together from a (first place) and b (second place): each is right at one of the two.
        assert_eq!(scored("哈基说周四发布", &["哈基说周三发布", "哈吉说周四发布"]), [(2, 1), (2, 1)]);
        // A whole item picked: the others still get the places where they agreed with it.
        assert_eq!(scored("哈基说周三发布", &["哈基说周三发布", "哈吉说周三发布", "哈吉说周四发步"]), [(3, 3), (3, 2), (3, 0)]);
        // Punctuation, case and numerals are no difference; nothing differs, nothing to score.
        assert!(scored("三点 OK。", &["3点ok", "三点,OK"]).is_empty());
    }

    #[test]
    fn places_follow_words_and_repeats_count_once() {
        // An English word is one place, however many letters differ.
        assert_eq!(scored("打开 hello 页面", &["打开 hello 页面", "打开 halo 页面"]), [(1, 1), (1, 0)]);
        assert_eq!(scored("哈基说完了哈基走了", &["哈基说完了哈基走了", "哈吉说完了哈吉走了"]), [(1, 1), (1, 0)]);
        // Missing and extra words are places too.
        assert_eq!(scored("今天天气很好", &["今天天气很好", "今天天气好", "今天的天气很好"]), [(2, 2), (2, 1), (2, 1)]);
        // An extra word right after a replaced one is its own place.
        assert_eq!(scored("今天很好", &["今天很好", "金天很好", "今啊天很好"]), [(2, 2), (2, 1), (2, 1)]);
        assert_eq!(scored("开会吧", &["开会吧", "开回吧", "开会了吧"]), [(2, 2), (2, 1), (2, 1)]);
    }

    #[test]
    fn a_stray_result_marks_no_places_and_gets_none() {
        assert_eq!(scored("今天天气很好", &["今天天气很好", "今天天汽很好", "完全无关的一段话呀"]), [(1, 1), (1, 0), (1, 0)]);
        // Only the stray one differs: the sentence is one place.
        assert_eq!(scored("今天天气很好", &["今天天气很好", "嗯"]), [(1, 1), (1, 0)]);
    }

    #[test]
    fn sums_places_and_points_over_the_window_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let text = [
            line(now - 10 * DAY_SECS, &[("a", 3, 2), ("b", 3, 1)]),
            line(now - DAY_SECS, &[("a", 1, 0), ("b", 1, 1)]),
            line(now - 91 * DAY_SECS, &[("a", 5, 5)]),
        ]
        .join("\n");
        fs::write(&path, text + "\n").unwrap();
        assert_eq!(totals(&record_from(&path, &ids(&["a", "b", "c"]), now)), [("a", 4, 2), ("b", 4, 2), ("c", 0, 0)]);
    }

    #[test]
    fn damaged_other_version_and_missing_lines_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let good = line(now - 5, &[("a", 2, 1)]);
        let text = format!(
            "not json\n{{\"v\":1,\"t\":{t},\"engines\":[{{\"who\":\"a\",\"places\":9,\"won\":9}}]}}\n{{\"v\":2}}\n\n{good}\n{{\"v\":2,\"t\":{t}",
            t = now - 5
        );
        fs::write(&path, text).unwrap();
        assert_eq!(totals(&record_from(&path, &ids(&["a"]), now)), [("a", 2, 1)]);
        assert!(record_from(&dir.path().join("none.jsonl"), &ids(&["a"]), now).is_empty());
    }

    #[test]
    fn no_history_for_the_configured_engines_gives_an_empty_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        fs::write(&path, line(100, &[("z", 1, 1)]) + "\n").unwrap();
        assert!(record_from(&path, &ids(&["a", "b"]), 200).is_empty());
    }

    #[test]
    fn a_pick_is_written_without_any_text_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/h.jsonl");
        let now = unix_now();
        append_to(&path, &scores(&[("a", 2, 2), ("b", 2, 1)]), now).unwrap();
        append_to(&path, &scores(&[("a", 1, 0), ("b", 1, 1)]), now).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(written.lines().count(), 2);
        assert!(!written.contains("text"), "record must not contain a text field: {written}");
        assert_eq!(totals(&record_from(&path, &ids(&["a", "b"]), now)), [("a", 3, 2), ("b", 3, 2)]);
    }

    #[test]
    fn compact_drops_old_and_unreadable_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("h.jsonl");
        let now = 1_000_000_000;
        let text = [
            line(now - 100 * DAY_SECS, &[("a", 1, 1)]),
            "garbage".to_string(),
            line(now - DAY_SECS, &[("a", 1, 1)]),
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
        history.append_pick(&scores(&[("a", 1, 1)])); // does not panic, and there is nowhere to write
    }
}
