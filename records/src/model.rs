//! Parses one line of JSON written by the collector into a compact in-memory record. For field names see `tools/pinshuo-collector/README.md`.
//! The candidate list `shown` and the per-lane raw texts `lanes` are not read; the committed text `text` is used for the all-time vocabulary counts.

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
    },
    Speech {
        selection: Selection,
        /// Which engines the chosen item came from.
        engines: Vec<String>,
        deliberation_ms: u32,
    },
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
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

fn text_and_chars(value: &Value, key: &str) -> (String, u32) {
    let text = text_of(value, key).unwrap_or_default();
    let chars = text.chars().count().min(u32::MAX as usize) as u32;
    (text, chars)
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
                }
            } else {
                Kind::Speech {
                    selection: Selection::parse(
                        value.get("selection").and_then(Value::as_str).unwrap_or(""),
                    ),
                    engines: strings_of(value, "chosen_engines"),
                    deliberation_ms: count_of(value, "deliberation_ms"),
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
            "sources": ["a", "b"], "from_personal_lexicon": true, "shown": [{"text": "x"}]
        }))
        .unwrap();
        let Row::Decision(d) = row else {
            panic!("expected a decision")
        };
        assert_eq!((d.seq, d.chars, d.text.as_str(), d.time_ms), (3, 2, "你好", 10));
        assert_eq!(
            d.kind,
            Kind::Pinyin {
                letters: 5,
                rank: 1,
                from_personal_lexicon: true,
                sources: vec!["a".into(), "b".into()]
            }
        );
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
