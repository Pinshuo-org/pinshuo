//! Parses one line of JSON written by the collector into a compact in-memory record. For field names see `tools/pinshuo-collector/README.md`.
//! The candidate list `shown` is not read. The per-lane raw texts `lanes` are read only so the speech comparison can tell whether engines agreed; they stay in memory
//! and no API ever returns them. The committed text `text` is used for the all-time vocabulary counts.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Selection {
    HumanConfirm,
    AutoAgreed,
    AutoCountdown,
    PickLane,
    SingleEngine,
    Unspecified,
}

impl Selection {
    fn parse(name: &str) -> Self {
        match name {
            "human_confirm" => Self::HumanConfirm,
            "auto_agreed" => Self::AutoAgreed,
            "auto_countdown" => Self::AutoCountdown,
            "pick_lane" => Self::PickLane,
            "single_engine" => Self::SingleEngine,
            _ => Self::Unspecified,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Pinyin {
        /// Letters consumed by this selection: the pinyin "input amount".
        letters: u32,
        /// Rank of the chosen item among the merged candidates, starting from 0.
        rank: u32,
        from_personal_lexicon: bool,
        /// The pinyin backend that produced this candidate.
        sources: Vec<String>,
        /// How many pinyin backends took part in the fusion for this selection (0 when the event does not say).
        backends_total: u32,
        /// The frontend reported this selection (panel input, decision 0054): `sources`, `from_personal_lexicon` and `backends_total` are then unknown, not empty or false.
        from_segments: bool,
    },
    Speech {
        selection: Selection,
        /// Which engines the chosen item came from.
        engines: Vec<String>,
        deliberation_ms: u32,
        /// Each engine's own raw result for this utterance (engine id, text). Empty when the event has no `lanes`.
        lanes: Vec<Lane>,
        /// How long the key was held and how long the wait after release was (decision 0054); zero when the event does not say.
        timing: Timing,
        /// How each fork of the card was offered and left (decision 0095), as the `flags` of the event's `forks`; only the measured ones.
        offers: Vec<u32>,
    },
}

/// How long an utterance took (decision 0054). A zero means the event did not say (an older Gateway), never "instant".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Timing {
    /// The record key held, about the length of the audio.
    pub hold_ms: u32,
    /// From release until the Gateway could go on (every engine finished, or the single engine answered).
    pub wait_ms: u32,
}

/// One speech engine's own result for an utterance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lane {
    pub engine: String,
    pub text: String,
    /// From release until this engine's final text arrived (decision 0054); 0 when not known.
    pub answered_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub boot_id: String,
    pub seq: u64,
    pub time_ms: u64,
    /// Number of characters committed (Unicode scalar values; each Chinese character, letter and punctuation mark counts as one).
    pub chars: u32,
    /// Final committed text (used for the all-time vocabulary counts).
    pub text: String,
    pub kind: Kind,
    /// Immediately undone by Backspace after committing: not counted as output.
    pub undone: bool,
    /// Speech was re-chosen on the selection card: `chars` and the engines are now those of the new choice.
    pub rechosen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MissKind {
    NoSpeech,
    AllFailed,
    Cancelled,
    Partial,
}

impl MissKind {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "no_speech" => Some(Self::NoSpeech),
            "all_failed" => Some(Self::AllFailed),
            "cancelled" => Some(Self::Cancelled),
            "partial" => Some(Self::Partial),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MissReason {
    NoSpeech,
    Failed,
    Empty,
    Pending,
    /// Did not answer before the Gateway's time limit (decision 0054). Older events call this `failed`.
    Timeout,
    Unspecified,
}

impl MissReason {
    fn parse(name: &str) -> Self {
        match name {
            "no_speech" => Self::NoSpeech,
            "failed" => Self::Failed,
            "empty" => Self::Empty,
            "pending" => Self::Pending,
            "timeout" => Self::Timeout,
            _ => Self::Unspecified,
        }
    }
}

/// A speech utterance that gave no text, or in which some engines gave none (decision 0053). Carries engine ids and reasons only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Miss {
    pub boot_id: String,
    pub seq: u64,
    pub time_ms: u64,
    pub kind: MissKind,
    pub engines: Vec<(String, MissReason)>,
    /// How long the key was held and how long the wait was when this was recorded (decision 0054); zero when not known.
    pub timing: Timing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Miss(Miss),
    Decision(Decision),
    Undone {
        boot_id: String,
        target_seq: u64,
    },
    Rechosen {
        boot_id: String,
        target_seq: u64,
        chars: u32,
        text: String,
        engines: Vec<String>,
    },
    /// The Gateway restarted: events not collected before the restart were lost.
    BootChanged {
        time_ms: u64,
    },
    /// The buffer filled up and overwrote events that were not collected.
    Gap {
        time_ms: u64,
        missed: u64,
    },
}

fn text_of(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_string)
}

fn count_of(value: &Value, key: &str) -> u32 {
    value
        .get(key)
        .and_then(Value::as_u64)
        .map_or(0, |n| n.min(u64::from(u32::MAX)) as u32)
}

fn strings_of(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn timing_of(value: &Value) -> Timing {
    Timing {
        hold_ms: count_of(value, "hold_ms"),
        wait_ms: count_of(value, "wait_ms"),
    }
}

fn lanes_of(value: &Value) -> Vec<Lane> {
    value
        .get("lanes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|lane| {
                    Some(Lane {
                        engine: text_of(lane, "engine_id")?,
                        text: text_of(lane, "text").unwrap_or_default(),
                        answered_ms: count_of(lane, "answered_ms"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn text_and_chars(value: &Value, key: &str) -> (String, u32) {
    let text = text_of(value, key).unwrap_or_default();
    let chars = text.chars().count().min(u32::MAX as usize) as u32;
    (text, chars)
}

/// The `flags` of the measured forks (bit 1 set); empty for older events and for cards confirmed without the fork view.
fn offers_of(value: &Value) -> Vec<u32> {
    let forks = value.get("forks").and_then(Value::as_array);
    forks
        .into_iter()
        .flatten()
        .map(|fork| count_of(fork, "flags"))
        .filter(|flags| flags & 1 != 0)
        .collect()
}

/// Parses one line. A line that cannot be understood (unknown type, missing field) returns `None`: the records center does not stop because of one bad line.
pub fn parse_row(value: &Value) -> Option<Row> {
    let kind = value.get("type")?.as_str()?;
    let time_ms = value
        .get("time_unix_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    match kind {
        "pinyin" | "speech" => {
            let boot_id = text_of(value, "boot_id")?;
            let seq = value.get("seq")?.as_u64()?;
            let kind = if kind == "pinyin" {
                Kind::Pinyin {
                    letters: count_of(value, "consumed"),
                    rank: count_of(value, "rank"),
                    from_personal_lexicon: value
                        .get("from_personal_lexicon")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    sources: strings_of(value, "sources"),
                    backends_total: count_of(value, "backends_total"),
                    from_segments: value
                        .get("from_segments")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }
            } else {
                Kind::Speech {
                    selection: Selection::parse(
                        value.get("selection").and_then(Value::as_str).unwrap_or(""),
                    ),
                    engines: strings_of(value, "chosen_engines"),
                    deliberation_ms: count_of(value, "deliberation_ms"),
                    lanes: lanes_of(value),
                    timing: timing_of(value),
                    offers: offers_of(value),
                }
            };
            let (text, chars) = text_and_chars(value, "text");
            Some(Row::Decision(Decision {
                boot_id,
                seq,
                time_ms,
                chars,
                text,
                kind,
                undone: false,
                rechosen: false,
            }))
        }
        "correction" => {
            let boot_id = text_of(value, "boot_id")?;
            let target_seq = value.get("target_seq")?.as_u64()?;
            match value.get("kind")?.as_str()? {
                "undone_by_backspace" => Some(Row::Undone {
                    boot_id,
                    target_seq,
                }),
                "rechosen" => {
                    let (text, chars) = text_and_chars(value, "text");
                    Some(Row::Rechosen {
                        boot_id,
                        target_seq,
                        chars,
                        text,
                        engines: strings_of(value, "chosen_engines"),
                    })
                }
                _ => None,
            }
        }
        "speech_miss" => {
            let engines = value
                .get("engines")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|e| {
                            let reason = e.get("reason").and_then(Value::as_str).unwrap_or("");
                            Some((text_of(e, "engine_id")?, MissReason::parse(reason)))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(Row::Miss(Miss {
                boot_id: text_of(value, "boot_id")?,
                seq: value.get("seq")?.as_u64()?,
                time_ms,
                kind: MissKind::parse(value.get("kind")?.as_str()?)?,
                engines,
                timing: timing_of(value),
            }))
        }
        "boot_changed" => Some(Row::BootChanged { time_ms }),
        "gap" => Some(Row::Gap {
            time_ms,
            missed: value.get("missed").and_then(Value::as_u64).unwrap_or(0),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pinyin_row_keeps_counts_and_text() {
        let row = parse_row(&json!({
            "type": "pinyin", "boot_id": "b", "seq": 3, "time_unix_ms": 10,
            "letters": "nihaoshijie", "text": "你好", "consumed": 5, "rank": 1,
            "sources": ["a", "b"], "from_personal_lexicon": true, "backends_total": 2, "shown": [{"text": "x"}]
        }))
        .unwrap();
        let Row::Decision(d) = row else {
            panic!("expected a decision")
        };
        assert_eq!(
            (d.seq, d.chars, d.text.as_str(), d.time_ms),
            (3, 2, "你好", 10)
        );
        assert_eq!(
            d.kind,
            Kind::Pinyin {
                letters: 5,
                rank: 1,
                from_personal_lexicon: true,
                sources: vec!["a".into(), "b".into()],
                backends_total: 2,
                from_segments: false,
            }
        );
    }

    #[test]
    fn speech_lanes_keep_engine_and_text() {
        let row = parse_row(&json!({
            "type": "speech", "boot_id": "b", "seq": 1, "text": "天空", "selection": "human_confirm",
            "hold_ms": 1800, "wait_ms": 900,
            "lanes": [{"engine_id": "a", "text": "天空", "answered_ms": 640}, {"engine_id": "b"}, {"text": "no engine"}]
        }))
        .unwrap();
        let Row::Decision(Decision {
            kind: Kind::Speech { lanes, timing, .. },
            ..
        }) = row
        else {
            panic!("expected a speech decision")
        };
        assert_eq!(
            timing,
            Timing {
                hold_ms: 1800,
                wait_ms: 900
            }
        );
        // A lane without an engine id is dropped; a missing text counts as empty.
        assert_eq!(
            lanes,
            vec![
                Lane {
                    engine: "a".into(),
                    text: "天空".into(),
                    answered_ms: 640
                },
                Lane {
                    engine: "b".into(),
                    text: String::new(),
                    answered_ms: 0
                },
            ]
        );
    }

    #[test]
    fn a_pinyin_row_from_the_frontend_is_marked_and_an_older_row_is_not() {
        let kind = |extra: Value| {
            let mut line = json!({"type": "pinyin", "boot_id": "b", "seq": 1, "text": "你", "consumed": 2, "rank": 0});
            line.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let Some(Row::Decision(d)) = parse_row(&line) else {
                panic!()
            };
            d.kind
        };
        assert!(matches!(
            kind(json!({"from_segments": true})),
            Kind::Pinyin {
                from_segments: true,
                ..
            }
        ));
        assert!(matches!(
            kind(json!({})),
            Kind::Pinyin {
                from_segments: false,
                ..
            }
        ));
    }

    #[test]
    fn speech_selection_names_map_and_unknown_ones_do_not_fail() {
        let row = |name: &str| {
            parse_row(&json!({"type": "speech", "boot_id": "b", "seq": 1, "text": "天空", "selection": name})).unwrap()
        };
        let sel = |r: Row| match r {
            Row::Decision(Decision {
                kind: Kind::Speech { selection, .. },
                ..
            }) => selection,
            _ => panic!(),
        };
        assert_eq!(sel(row("human_confirm")), Selection::HumanConfirm);
        assert_eq!(sel(row("future_value")), Selection::Unspecified);
    }

    #[test]
    fn speech_miss_rows_keep_kind_and_the_reason_per_engine() {
        let row = parse_row(&json!({
            "type": "speech_miss", "boot_id": "b", "seq": 8, "time_unix_ms": 3, "kind": "partial", "hold_ms": 700, "wait_ms": 3000,
            "engines": [{"engine_id": "a", "reason": "failed"}, {"engine_id": "b", "reason": "from_the_future"}, {"reason": "failed"}, {"engine_id": "c", "reason": "timeout"}]
        }))
        .unwrap();
        let Row::Miss(miss) = row else {
            panic!("expected a miss")
        };
        assert_eq!(
            (miss.seq, miss.time_ms, miss.kind),
            (8, 3, MissKind::Partial)
        );
        assert_eq!(
            miss.engines,
            vec![
                ("a".to_string(), MissReason::Failed),
                ("b".to_string(), MissReason::Unspecified),
                ("c".to_string(), MissReason::Timeout)
            ]
        );
        assert_eq!(
            miss.timing,
            Timing {
                hold_ms: 700,
                wait_ms: 3000
            }
        );
        // An unknown kind is skipped like any line the records center does not understand.
        assert_eq!(
            parse_row(&json!({"type": "speech_miss", "boot_id": "b", "seq": 1, "kind": "later"})),
            None
        );
    }

    #[test]
    fn corrections_and_markers_parse_and_garbage_is_skipped() {
        assert_eq!(
            parse_row(
                &json!({"type": "correction", "boot_id": "b", "target_seq": 4, "kind": "undone_by_backspace"})
            ),
            Some(Row::Undone {
                boot_id: "b".into(),
                target_seq: 4
            })
        );
        assert_eq!(
            parse_row(
                &json!({"type": "correction", "boot_id": "b", "target_seq": 4, "kind": "rechosen", "text": "天空", "chosen_engines": ["e"]})
            ),
            Some(Row::Rechosen {
                boot_id: "b".into(),
                target_seq: 4,
                chars: 2,
                text: "天空".into(),
                engines: vec!["e".into()]
            })
        );
        assert_eq!(
            parse_row(&json!({"type": "gap", "time_unix_ms": 5, "missed": 9})),
            Some(Row::Gap {
                time_ms: 5,
                missed: 9
            })
        );
        assert_eq!(
            parse_row(&json!({"type": "boot_changed", "time_unix_ms": 6})),
            Some(Row::BootChanged { time_ms: 6 })
        );
        assert_eq!(parse_row(&json!({"type": "unknown"})), None);
        assert_eq!(parse_row(&json!({"type": "pinyin"})), None);
        assert_eq!(parse_row(&json!([])), None);
    }
}
