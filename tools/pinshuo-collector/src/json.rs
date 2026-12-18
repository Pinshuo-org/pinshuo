//! Converts a decision event into one line of JSON. The prost-generated types have no serde, so this is written by hand; field names match `ingest.proto` (snake_case),
//! enums are written as names (prefix removed, lowercase), so downstream consumers do not need to memorize numbers.

use pinshuo_proto::ingest::{decision_event::Payload, CorrectionKind, DecisionEvent, SpeechSelection};
use serde_json::{json, Value};

fn selection_name(value: i32) -> &'static str {
    match SpeechSelection::try_from(value) {
        Ok(SpeechSelection::HumanConfirm) => "human_confirm",
        Ok(SpeechSelection::AutoAgreed) => "auto_agreed",
        Ok(SpeechSelection::AutoCountdown) => "auto_countdown",
        Ok(SpeechSelection::PickLane) => "pick_lane",
        Ok(SpeechSelection::SingleEngine) => "single_engine",
        _ => "unspecified",
    }
}

fn correction_name(value: i32) -> &'static str {
    match CorrectionKind::try_from(value) {
        Ok(CorrectionKind::UndoneByBackspace) => "undone_by_backspace",
        Ok(CorrectionKind::Rechosen) => "rechosen",
        _ => "unspecified",
    }
}

/// `boot_id` is the startup identifier of the Gateway this batch of events belongs to; together with `seq` it is the unique key of an event.
pub fn event_to_json(boot_id: &str, event: &DecisionEvent) -> Value {
    let mut line = json!({
        "boot_id": boot_id,
        "seq": event.seq,
        "time_unix_ms": event.time_unix_ms,
    });
    let object = line.as_object_mut().expect("json! must produce an object");
    match &event.payload {
        Some(Payload::Pinyin(p)) => {
            object.insert("type".into(), "pinyin".into());
            object.insert("letters".into(), p.letters.clone().into());
            object.insert("text".into(), p.text.clone().into());
            object.insert("consumed".into(), p.consumed.into());
            object.insert("rank".into(), p.rank.into());
            object.insert("sources".into(), json!(p.sources));
            object.insert("from_personal_lexicon".into(), p.from_personal_lexicon.into());
            object.insert("backends_total".into(), p.backends_total.into());
            object.insert(
                "shown".into(),
                p.shown
                    .iter()
                    .map(|c| json!({"text": c.text, "consumed": c.consumed, "sources": c.sources}))
                    .collect::<Vec<_>>()
                    .into(),
            );
        }
        Some(Payload::Speech(s)) => {
            object.insert("type".into(), "speech".into());
            object.insert("text".into(), s.text.clone().into());
            object.insert("chosen_engines".into(), json!(s.chosen_engines));
            object.insert("selection".into(), selection_name(s.selection).into());
            object.insert("deliberation_ms".into(), s.deliberation_ms.into());
            object.insert(
                "lanes".into(),
                s.lanes.iter().map(|l| json!({"engine_id": l.engine_id, "text": l.text})).collect::<Vec<_>>().into(),
            );
        }
        Some(Payload::Correction(c)) => {
            object.insert("type".into(), "correction".into());
            object.insert("target_seq".into(), c.target_seq.into());
            object.insert("kind".into(), correction_name(c.kind).into());
            object.insert("text".into(), c.text.clone().into());
            object.insert("chosen_engines".into(), json!(c.chosen_engines));
        }
        None => {
            object.insert("type".into(), "unknown".into());
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_proto::ingest::{Correction, PinyinCandidate, PinyinDecision};

    #[test]
    fn pinyin_event_keeps_the_candidate_list() {
        let event = DecisionEvent {
            seq: 7,
            time_unix_ms: 1_700_000_000_000,
            payload: Some(Payload::Pinyin(PinyinDecision {
                letters: "nihao".into(),
                text: "你好".into(),
                consumed: 5,
                rank: 1,
                sources: vec!["a".into()],
                from_personal_lexicon: false,
                shown: vec![PinyinCandidate { text: "你好".into(), consumed: 5, sources: vec!["a".into()] }],
                backends_total: 2,
            })),
        };
        let line = event_to_json("boot-1", &event);
        assert_eq!(line["type"], "pinyin");
        assert_eq!((line["boot_id"].as_str(), line["seq"].as_u64()), (Some("boot-1"), Some(7)));
        assert_eq!(line["shown"][0]["text"], "你好");
        assert_eq!(line["rank"], 1);
    }

    #[test]
    fn correction_event_names_its_kind() {
        let event = DecisionEvent {
            seq: 9,
            time_unix_ms: 1,
            payload: Some(Payload::Correction(Correction {
                target_seq: 3,
                kind: CorrectionKind::Rechosen as i32,
                text: "天空".into(),
                chosen_engines: vec!["b".into()],
            })),
        };
        let line = event_to_json("b", &event);
        assert_eq!((line["kind"].as_str(), line["target_seq"].as_u64()), (Some("rechosen"), Some(3)));
        assert_eq!(line["chosen_engines"][0], "b");
    }
}
