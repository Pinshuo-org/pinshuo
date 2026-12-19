//! Retained utterances (decision 0058): joins the speech events that carry an `utterance_id` (decision 0056) with the audio files of the audio store,
//! for the "utterances" page's list and player.
//!
//! This is the place in the records center that returns text and sound; the rest of the API gives counts only (decision 0050).
//! So it is kept apart: it does not touch `Dataset`, and it is off unless `--audio-dir` is given.
//! The audio directory is opened read-only; nothing here writes or deletes.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::Path;

use pinshuo_config::audio_store::{AudioStore, Entry, Filter};
use serde::Serialize;
use serde_json::Value;

use crate::dataset::event_files;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LaneOut {
    pub engine: String,
    pub text: String,
    pub answered_ms: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MissOut {
    pub engine: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AudioInfo {
    pub bytes: u64,
    /// From the Ogg headers; `None` when they cannot be read.
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Utterance {
    pub id: String,
    pub time_ms: u64,
    /// `speech` (a decision was made) or `miss` (no text came out, or only some engines gave any).
    pub kind: &'static str,
    pub selection: Option<String>,
    /// The final text, after a later re-choice.
    pub text: String,
    pub chosen_engines: Vec<String>,
    pub lanes: Vec<LaneOut>,
    pub hold_ms: u64,
    pub wait_ms: u64,
    pub undone: bool,
    pub rechosen: bool,
    pub miss_kind: Option<String>,
    pub miss_engines: Vec<MissOut>,
    /// `None` when the file is gone (pruned, cleared) or was never written (encoder busy or failed).
    pub audio: Option<AudioInfo>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Page {
    pub enabled: bool,
    pub total: usize,
    pub with_audio: usize,
    pub audio_bytes: u64,
    pub items: Vec<Utterance>,
}

/// `yyyymmddThhmmssZ-xxxxxxxx` with lowercase hex: the only shape the Gateway writes. Anything else is never turned into a path.
pub fn valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    b.len() == 25
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[8] == b'T'
        && b[9..15].iter().all(u8::is_ascii_digit)
        && b[15] == b'Z'
        && b[16] == b'-'
        && b[17..].iter().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

/// The UTC day (`yyyy-mm-dd`) that the id says, which is the audio store's directory name.
pub fn day_of(id: &str) -> String {
    format!("{}-{}-{}", &id[0..4], &id[4..6], &id[6..8])
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn strings(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Every speech and speech-miss event that names an utterance, newest first, with corrections merged in. Duplicates (at-least-once delivery) are dropped by `(boot_id, seq)`.
fn read_events(events_dir: &Path) -> io::Result<Vec<Utterance>> {
    let mut seen: HashSet<(String, u64)> = HashSet::new();
    let mut items: Vec<Utterance> = Vec::new();
    let mut at: HashMap<(String, u64), usize> = HashMap::new();
    let mut corrections: Vec<Value> = Vec::new();
    for (name, _) in event_files(events_dir)? {
        let reader = BufReader::new(File::open(events_dir.join(name))?);
        for line in reader.lines() {
            let Ok(line) = line else { continue };
            let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
            let (Some(kind), Some(seq)) = (value.get("type").and_then(Value::as_str), value.get("seq").and_then(Value::as_u64)) else { continue };
            let boot = text(&value, "boot_id");
            if !seen.insert((boot.clone(), seq)) {
                continue;
            }
            match kind {
                "correction" => corrections.push(value),
                "speech" | "speech_miss" => {
                    let id = text(&value, "utterance_id");
                    if !valid_id(&id) {
                        continue;
                    }
                    let miss = kind == "speech_miss";
                    let lanes = value
                        .get("lanes")
                        .and_then(Value::as_array)
                        .map(|lanes| {
                            lanes
                                .iter()
                                .filter_map(|l| {
                                    Some(LaneOut { engine: l.get("engine_id")?.as_str()?.to_string(), text: text(l, "text"), answered_ms: number(l, "answered_ms") })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let miss_engines = value
                        .get("engines")
                        .and_then(Value::as_array)
                        .filter(|_| miss)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|e| Some(MissOut { engine: e.get("engine_id")?.as_str()?.to_string(), reason: text(e, "reason") }))
                                .collect()
                        })
                        .unwrap_or_default();
                    at.insert((boot, seq), items.len());
                    items.push(Utterance {
                        id,
                        time_ms: number(&value, "time_unix_ms"),
                        kind: if miss { "miss" } else { "speech" },
                        selection: (!miss).then(|| text(&value, "selection")),
                        text: text(&value, "text"),
                        chosen_engines: strings(&value, "chosen_engines"),
                        lanes,
                        hold_ms: number(&value, "hold_ms"),
                        wait_ms: number(&value, "wait_ms"),
                        undone: false,
                        rechosen: false,
                        miss_kind: miss.then(|| text(&value, "kind")),
                        miss_engines,
                        audio: None,
                    });
                }
                _ => {}
            }
        }
    }
    for c in corrections {
        let key = (text(&c, "boot_id"), number(&c, "target_seq"));
        let Some(&i) = at.get(&key) else { continue };
        match c.get("kind").and_then(Value::as_str) {
            Some("undone_by_backspace") => items[i].undone = true,
            Some("rechosen") if items[i].kind == "speech" => {
                items[i].text = text(&c, "text");
                items[i].rechosen = true;
                let engines = strings(&c, "chosen_engines");
                if !engines.is_empty() {
                    items[i].chosen_engines = engines;
                }
            }
            _ => {}
        }
    }
    items.sort_by(|a, b| (b.time_ms, &b.id).cmp(&(a.time_ms, &a.id)));
    Ok(items)
}

/// One page of utterances, newest first. `total` counts every utterance the events name (with or without audio); `with_audio` and `audio_bytes` count the files in the store.
pub fn page(events_dir: &Path, audio_dir: &Path, limit: usize, offset: usize) -> io::Result<Page> {
    let mut items = read_events(events_dir)?;
    let files: HashMap<String, Entry> = AudioStore::new(audio_dir)
        .list(&Filter::default())
        .map_err(|e| io::Error::other(e.to_string()))?
        .into_iter()
        .map(|e| (e.id.clone(), e))
        .collect();
    let with_audio = items.iter().filter(|u| files.contains_key(&u.id)).count();
    let audio_bytes = files.values().map(|e| e.bytes).sum();
    let total = items.len();
    let mut items: Vec<Utterance> = items.drain(..).skip(offset).take(limit).collect();
    for u in &mut items {
        u.audio = files.get(&u.id).map(|e| AudioInfo { bytes: e.bytes, duration_ms: e.duration_ms });
    }
    Ok(Page { enabled: true, total, with_audio, audio_bytes, items })
}

/// The audio file of one utterance, read whole (the files are about 1 KB per second), or `None` when the id is malformed or the file is not there.
pub fn read_audio(audio_dir: &Path, id: &str) -> Option<Vec<u8>> {
    if !valid_id(id) {
        return None;
    }
    let path = audio_dir.join(day_of(id)).join(format!("{id}.opus"));
    let meta = fs::symlink_metadata(&path).ok()?;
    // A symbolic link in the store is not ours; never follow it out of the directory.
    if !meta.is_file() {
        return None;
    }
    fs::read(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID1: &str = "20261219T203136Z-a48fc178";
    const ID2: &str = "20261219T203144Z-5c415da8";

    #[test]
    fn ids_are_checked_strictly() {
        assert!(valid_id(ID1));
        for bad in ["", "../x", "20261219T203136Z-A48FC178", "20261219T203136Z-a48fc17", "20261219T203136Z-a48fc1789", "20261219 203136Z-a48fc178", "2026121\u{e9}T203136Z-a48fc178"] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert_eq!(day_of(ID1), "2026-12-19");
    }

    fn events(dir: &Path, lines: &[String]) {
        fs::write(dir.join("events-2026-12-19.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    fn speech(seq: u64, id: &str, text: &str) -> String {
        format!(
            r#"{{"type":"speech","boot_id":"b","seq":{seq},"time_unix_ms":{t},"utterance_id":"{id}","text":"{text}","selection":"human_confirm","chosen_engines":["a"],"hold_ms":900,"wait_ms":300,"lanes":[{{"engine_id":"a","text":"{text}","answered_ms":200}},{{"engine_id":"b","text":"other","answered_ms":400}}]}}"#,
            t = 1000 + seq
        )
    }

    #[test]
    fn joins_events_with_files_and_merges_corrections() {
        let data = tempfile::tempdir().unwrap();
        let audio = tempfile::tempdir().unwrap();
        fs::create_dir(audio.path().join("2026-12-19")).unwrap();
        fs::write(audio.path().join("2026-12-19").join(format!("{ID1}.opus")), b"not really opus").unwrap();
        let s1 = speech(1, ID1, "你好");
        events(
            data.path(),
            &[
                s1.clone(),
                s1,
                speech(2, ID2, "世界"),
                r#"{"type":"speech","boot_id":"b","seq":3,"time_unix_ms":1003,"text":"no id"}"#.into(),
                r#"{"type":"speech_miss","boot_id":"b","seq":4,"time_unix_ms":1004,"kind":"no_speech","utterance_id":"20261219T203200Z-00000000","engines":[{"engine_id":"a","reason":"no_speech"}]}"#.into(),
                r#"{"type":"correction","boot_id":"b","seq":5,"target_seq":1,"kind":"rechosen","text":"你好吗","chosen_engines":["b"]}"#.into(),
                r#"{"type":"correction","boot_id":"b","seq":6,"target_seq":2,"kind":"undone_by_backspace"}"#.into(),
                "not json".into(),
            ],
        );
        let p = page(data.path(), audio.path(), 10, 0).unwrap();
        assert_eq!((p.total, p.with_audio, p.audio_bytes), (3, 1, 15));
        assert_eq!(p.items.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(), ["20261219T203200Z-00000000", ID2, ID1]);
        let first = &p.items[2];
        assert_eq!((first.text.as_str(), first.rechosen, first.chosen_engines.clone()), ("你好吗", true, vec!["b".to_string()]));
        assert_eq!(first.audio.as_ref().unwrap().bytes, 15);
        assert!(p.items[1].undone && p.items[1].audio.is_none());
        assert_eq!(p.items[0].kind, "miss");
        assert_eq!(p.items[0].miss_engines[0].reason, "no_speech");
        let paged = page(data.path(), audio.path(), 1, 1).unwrap();
        assert_eq!((paged.total, paged.items.len(), paged.items[0].id.as_str()), (3, 1, ID2));
    }

    #[test]
    fn an_empty_or_missing_directory_is_no_data() {
        let none = Path::new("/nonexistent-pinshuo-test");
        let p = page(none, none, 10, 0).unwrap();
        assert_eq!((p.total, p.with_audio, p.items.len()), (0, 0, 0));
    }

    #[test]
    fn audio_is_read_only_for_well_formed_ids_and_never_through_links() {
        let audio = tempfile::tempdir().unwrap();
        let day = audio.path().join("2026-12-19");
        fs::create_dir(&day).unwrap();
        fs::write(day.join(format!("{ID1}.opus")), b"abc").unwrap();
        std::os::unix::fs::symlink("/etc/hostname", day.join(format!("{ID2}.opus"))).unwrap();
        assert_eq!(read_audio(audio.path(), ID1).unwrap(), b"abc");
        assert!(read_audio(audio.path(), ID2).is_none());
        assert!(read_audio(audio.path(), "20261219T203136Z-ffffffff").is_none());
        assert!(read_audio(audio.path(), "../../etc/passwd").is_none());
    }
}
