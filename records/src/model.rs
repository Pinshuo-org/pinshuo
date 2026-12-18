//! 把收集服务写的一行 JSON 解析成内存里的紧凑记录。字段名见 `tools/pinshuo-collector/README.md`。
//! 候选列表 `shown` 和各路原文 `lanes` 不读;上屏文字 `text` 用于全量词汇统计。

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
        /// 这次选词消耗的字母数:拼音的"输入量"。
        letters: u32,
        /// 选中项在融合后候选里的名次,从 0 起。
        rank: u32,
        from_personal_lexicon: bool,
        /// 给出这个候选的拼音后端。
        sources: Vec<String>,
    },
    Speech {
        selection: Selection,
        /// 被选中的那一项来自哪些引擎。
        engines: Vec<String>,
        deliberation_ms: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub boot_id: String,
    pub seq: u64,
    pub time_ms: u64,
    /// 上屏文字的字符数(Unicode 标量值,汉字、字母、标点各算一个)。
    pub chars: u32,
    /// 最终上屏文字(用于全量词汇统计)。
    pub text: String,
    pub kind: Kind,
    /// 上屏后紧接着被退格撤销:不计入输出。
    pub undone: bool,
    /// 语音在选择卡上被重新选过:`chars` 和引擎已换成改选后的。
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
    /// Gateway 重启过:重启前没取走的事件丢了。
    BootChanged {
        time_ms: u64,
    },
    /// 缓冲写满覆盖了没取走的事件。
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

/// 解析一行。看不懂的行(未知类型、缺字段)返回 `None`:记录中心不因为一行坏数据停下。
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
            panic!("应当是决策")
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
