//! Reads the `events-*.jsonl` files in the data directory, de-duplicates and merges corrections, and produces a read-only set of decisions.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::time::SystemTime;

use crate::model::{parse_row, Decision, Kind, Miss, Row};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Dataset {
    /// Decisions sorted by time (then by boot_id and seq), with corrections already merged in.
    pub decisions: Vec<Decision>,
    /// Speech utterances that gave no text, or in which some engines gave none (decision 0053), sorted by time and de-duplicated like decisions.
    pub misses: Vec<Miss>,
    pub files: usize,
    /// Lines read from the files (before de-duplication; includes corrections and gap markers).
    pub rows: u64,
    /// Lines that could not be read: bad JSON, unknown types. The last half-written line that the collector is still writing also counts here; the next reload picks it up.
    pub skipped_lines: u64,
    pub boot_changes: u64,
    pub gaps: u64,
    pub missed_events: u64,
    pub first_ms: Option<u64>,
    pub last_ms: Option<u64>,
}

impl Dataset {
    /// Builds the set from already-parsed rows. Collects all decisions first, then merges corrections (a correction may appear in a file after the one holding its target).
    pub fn from_rows(rows: impl IntoIterator<Item = Row>) -> Self {
        let mut set = Dataset::default();
        let mut index: HashMap<(String, u64), usize> = HashMap::new();
        let mut seen_misses: std::collections::HashSet<(String, u64)> =
            std::collections::HashSet::new();
        let mut corrections = Vec::new();
        for row in rows {
            set.rows += 1;
            match row {
                Row::Decision(decision) => {
                    // At-least-once: after a crash the last batch is replayed, so only the first copy of each (boot_id, seq) is kept.
                    if let Entry::Vacant(slot) =
                        index.entry((decision.boot_id.clone(), decision.seq))
                    {
                        slot.insert(set.decisions.len());
                        set.decisions.push(decision);
                    }
                }
                Row::Miss(miss) => {
                    if seen_misses.insert((miss.boot_id.clone(), miss.seq)) {
                        set.misses.push(miss);
                    }
                }
                Row::BootChanged { .. } => set.boot_changes += 1,
                Row::Gap { missed, .. } => {
                    set.gaps += 1;
                    set.missed_events += missed;
                }
                correction => corrections.push(correction),
            }
        }
        for correction in corrections {
            match correction {
                Row::Undone {
                    boot_id,
                    target_seq,
                } => {
                    if let Some(&at) = index.get(&(boot_id, target_seq)) {
                        set.decisions[at].undone = true;
                    }
                }
                Row::Rechosen {
                    boot_id,
                    target_seq,
                    chars,
                    text,
                    engines,
                } => {
                    if let Some(&at) = index.get(&(boot_id, target_seq)) {
                        let decision = &mut set.decisions[at];
                        // Re-choosing only happens for speech; other kinds of decision ignore it, so bad data cannot change the pinyin counts.
                        if let Kind::Speech {
                            engines: current, ..
                        } = &mut decision.kind
                        {
                            decision.chars = chars;
                            decision.text = text;
                            decision.rechosen = true;
                            if !engines.is_empty() {
                                *current = engines;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        set.decisions
            .sort_by(|a, b| (a.time_ms, &a.boot_id, a.seq).cmp(&(b.time_ms, &b.boot_id, b.seq)));
        set.misses
            .sort_by(|a, b| (a.time_ms, &a.boot_id, a.seq).cmp(&(b.time_ms, &b.boot_id, b.seq)));
        set.first_ms = set.decisions.first().map(|d| d.time_ms);
        set.last_ms = set.decisions.last().map(|d| d.time_ms);
        set
    }

    /// Reads the directory. A missing directory counts as no data yet (the collector has not written anything), not an error.
    pub fn load(dir: &Path) -> io::Result<Self> {
        let mut skipped = 0u64;
        let mut rows = Vec::new();
        let names = event_files(dir)?;
        for (name, _) in &names {
            let reader = BufReader::new(File::open(dir.join(name))?);
            for line in reader.lines() {
                // A file changed while being read counts what was read so far; non-UTF-8 lines are skipped, like bad JSON.
                let Ok(line) = line else {
                    skipped += 1;
                    continue;
                };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<serde_json::Value>(&line)
                    .ok()
                    .as_ref()
                    .and_then(parse_row)
                {
                    Some(row) => rows.push(row),
                    None => skipped += 1,
                }
            }
        }
        let mut set = Self::from_rows(rows);
        set.files = names.len();
        set.skipped_lines = skipped;
        Ok(set)
    }
}

/// Event file names, sizes and modification times, sorted by file name. To tell whether the data changed, compare two results.
pub type Fingerprint = Vec<(String, u64, Option<SystemTime>)>;

pub fn event_files(dir: &Path) -> io::Result<Vec<(String, fs::Metadata)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("events-") && name.ends_with(".jsonl") {
            let meta = entry.metadata()?;
            if meta.is_file() {
                files.push((name, meta));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

pub fn fingerprint(dir: &Path) -> io::Result<Fingerprint> {
    Ok(event_files(dir)?
        .into_iter()
        .map(|(name, meta)| (name, meta.len(), meta.modified().ok()))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pinyin(boot: &str, seq: u64, time: u64, text_len: u32) -> Row {
        Row::Decision(Decision {
            boot_id: boot.into(),
            seq,
            time_ms: time,
            chars: text_len,
            text: String::new(),
            kind: Kind::Pinyin {
                letters: 4,
                rank: 0,
                from_personal_lexicon: false,
                sources: vec![],
                backends_total: 0,
                from_segments: false,
            },
            undone: false,
            rechosen: false,
        })
    }

    fn speech(boot: &str, seq: u64, time: u64) -> Row {
        Row::Decision(Decision {
            boot_id: boot.into(),
            seq,
            time_ms: time,
            chars: 3,
            text: String::new(),
            kind: Kind::Speech {
                selection: crate::model::Selection::AutoAgreed,
                engines: vec!["a".into()],
                offers: Vec::new(),
                deliberation_ms: 0,
                lanes: vec![],
                timing: Default::default(),
            },
            undone: false,
            rechosen: false,
        })
    }

    #[test]
    fn duplicates_from_a_crash_replay_count_once() {
        let set = Dataset::from_rows([
            pinyin("b", 1, 10, 2),
            pinyin("b", 1, 10, 2),
            pinyin("c", 1, 20, 2),
        ]);
        assert_eq!(set.decisions.len(), 2);
    }

    #[test]
    fn a_correction_in_a_later_file_still_reaches_its_target() {
        let set = Dataset::from_rows([
            pinyin("b", 1, 10, 2),
            Row::Undone {
                boot_id: "b".into(),
                target_seq: 1,
            },
            Row::Undone {
                boot_id: "b".into(),
                target_seq: 99,
            },
        ]);
        assert!(set.decisions[0].undone);
    }

    #[test]
    fn rechosen_replaces_the_text_length_and_engines_of_speech_only() {
        let set = Dataset::from_rows([
            speech("b", 1, 10),
            pinyin("b", 2, 20, 2),
            Row::Rechosen {
                boot_id: "b".into(),
                target_seq: 1,
                chars: 5,
                text: "abcde".into(),
                engines: vec!["z".into()],
            },
            Row::Rechosen {
                boot_id: "b".into(),
                target_seq: 2,
                chars: 9,
                text: "123456789".into(),
                engines: vec!["z".into()],
            },
        ]);
        assert_eq!(
            (set.decisions[0].chars, set.decisions[0].rechosen),
            (5, true)
        );
        assert!(
            matches!(&set.decisions[0].kind, Kind::Speech { engines, .. } if engines == &["z".to_string()])
        );
        assert_eq!(
            (set.decisions[1].chars, set.decisions[1].rechosen),
            (2, false)
        );
    }

    #[test]
    fn misses_are_deduplicated_like_decisions_and_sorted_by_time() {
        use crate::model::{Miss, MissKind};
        let miss = |seq: u64, time: u64| {
            Row::Miss(Miss {
                boot_id: "b".into(),
                seq,
                time_ms: time,
                kind: MissKind::NoSpeech,
                engines: vec![],
                timing: Default::default(),
            })
        };
        let set = Dataset::from_rows([miss(2, 30), miss(1, 10), miss(2, 30)]);
        assert_eq!(set.misses.iter().map(|m| m.seq).collect::<Vec<_>>(), [1, 2]);
        // Misses are not decisions: they do not count towards the decision total or the first and last times.
        assert_eq!((set.decisions.len(), set.first_ms), (0, None));
    }

    #[test]
    fn markers_are_counted_and_decisions_sorted_by_time() {
        let set = Dataset::from_rows([
            pinyin("b", 2, 30, 1),
            Row::BootChanged { time_ms: 25 },
            Row::Gap {
                time_ms: 26,
                missed: 7,
            },
            pinyin("b", 1, 10, 1),
        ]);
        assert_eq!((set.boot_changes, set.gaps, set.missed_events), (1, 1, 7));
        assert_eq!((set.first_ms, set.last_ms), (Some(10), Some(30)));
        assert_eq!(set.decisions[0].seq, 1);
    }

    #[test]
    fn load_reads_files_in_order_skips_bad_lines_and_tolerates_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Dataset::load(&dir.path().join("none")).unwrap().files, 0);
        fs::write(
            dir.path().join("events-2024-01-01.jsonl"),
            "{\"type\":\"pinyin\",\"boot_id\":\"b\",\"seq\":1,\"time_unix_ms\":5,\"text\":\"你\",\"consumed\":2}\nnot json\n{\"type\":\"pin",
        )
        .unwrap();
        fs::write(dir.path().join("cursor.json"), "{}").unwrap();
        let set = Dataset::load(dir.path()).unwrap();
        assert_eq!(
            (set.files, set.decisions.len(), set.skipped_lines),
            (1, 1, 2)
        );
    }
}
