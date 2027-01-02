//! Converts a decision event into one line of JSON. The prost-generated types have no serde, so this is written by hand; field names match `ingest.proto` (snake_case),
//! enums are written as names (prefix removed, lowercase), so downstream consumers do not need to memorize numbers.

use pinshuo_proto::ingest::{
    decision_event::Payload, CorrectionKind, DecisionEvent, EngineMissReason, SpeechMissKind, SpeechSelection,
};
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

fn miss_kind_name(value: i32) -> &'static str {
    match SpeechMissKind::try_from(value) {
        Ok(SpeechMissKind::NoSpeech) => "no_speech",
        Ok(SpeechMissKind::AllFailed) => "all_failed",
        Ok(SpeechMissKind::Cancelled) => "cancelled",
        Ok(SpeechMissKind::Partial) => "partial",
        _ => "unspecified",
    }
}

fn miss_reason_name(value: i32) -> &'static str {
    match EngineMissReason::try_from(value) {
        Ok(EngineMissReason::NoSpeech) => "no_speech",
        Ok(EngineMissReason::Failed) => "failed",
        Ok(EngineMissReason::Empty) => "empty",
        Ok(EngineMissReason::Pending) => "pending",
        Ok(EngineMissReason::Timeout) => "timeout",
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
            // Decision 0054: reported by the frontend (panel input); sources, lexicon flag and backends_total then mean "unknown". Written only when true, so older readers see the same lines as before.
            if p.from_segments {
                object.insert("from_segments".into(), true.into());
            }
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
            object.insert("hold_ms".into(), s.hold_ms.into());
            object.insert("wait_ms".into(), s.wait_ms.into());
            if !s.utterance_id.is_empty() {
                object.insert("utterance_id".into(), s.utterance_id.clone().into());
            }
            if s.voiceprint_ms > 0 || s.voiceprint_timeout {
                object.insert("voiceprint_ms".into(), s.voiceprint_ms.into());
                object.insert("voiceprint_timeout".into(), s.voiceprint_timeout.into());
            }
            if !s.voiceprint_forks.is_empty() {
                let reading = |r: &pinshuo_proto::ingest::VoiceReading| {
                    let mut value = json!({"engine_id": r.engine_id, "start": r.start, "len": r.len, "remembered": r.remembered});
                    if r.remembered > 0 {
                        value["similarity"] = json!(f64::from(r.similarity_e6) / 1e6);
                    }
                    value
                };
                let forks: Vec<Value> = s.voiceprint_forks.iter().map(|f| f.readings.iter().map(reading).collect()).collect();
                object.insert("voiceprint_forks".into(), forks.into());
            }
            if !s.forks.is_empty() {
                let forks: Vec<Value> = s.forks.iter().map(|f| json!({"start": f.start, "len": f.len, "by_hand": f.by_hand, "flags": f.flags})).collect();
                object.insert("forks".into(), forks.into());
            }
            object.insert(
                "lanes".into(),
                s.lanes
                    .iter()
                    .map(|l| json!({"engine_id": l.engine_id, "text": l.text, "answered_ms": l.answered_ms}))
                    .collect::<Vec<_>>()
                    .into(),
            );
        }
        Some(Payload::SpeechMiss(m)) => {
            object.insert("type".into(), "speech_miss".into());
            object.insert("kind".into(), miss_kind_name(m.kind).into());
            object.insert("hold_ms".into(), m.hold_ms.into());
            object.insert("wait_ms".into(), m.wait_ms.into());
            if !m.utterance_id.is_empty() {
                object.insert("utterance_id".into(), m.utterance_id.clone().into());
            }
            object.insert(
                "engines".into(),
                m.engines
                    .iter()
                    .map(|e| json!({"engine_id": e.engine_id, "reason": miss_reason_name(e.reason)}))
                    .collect::<Vec<_>>()
                    .into(),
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
                from_segments: false,
            })),
        };
        let line = event_to_json("boot-1", &event);
        assert_eq!(line["type"], "pinyin");
        assert_eq!((line["boot_id"].as_str(), line["seq"].as_u64()), (Some("boot-1"), Some(7)));
        assert_eq!(line["shown"][0]["text"], "你好");
        assert_eq!(line["rank"], 1);
    }

    #[test]
    fn speech_miss_event_names_its_kind_and_the_reason_per_engine() {
        use pinshuo_proto::ingest::{EngineMiss, SpeechMiss};
        let event = DecisionEvent {
            seq: 11,
            time_unix_ms: 2,
            payload: Some(Payload::SpeechMiss(SpeechMiss {
                kind: SpeechMissKind::Partial as i32,
                engines: vec![
                    EngineMiss { engine_id: "a".into(), reason: EngineMissReason::Failed as i32 },
                    EngineMiss { engine_id: "b".into(), reason: EngineMissReason::NoSpeech as i32 },
                    EngineMiss { engine_id: "c".into(), reason: EngineMissReason::Timeout as i32 },
                ],
                hold_ms: 1800,
                wait_ms: 2500,
                utterance_id: String::new(),
            })),
        };
        let line = event_to_json("b", &event);
        assert_eq!((line["type"].as_str(), line["kind"].as_str()), (Some("speech_miss"), Some("partial")));
        assert_eq!((line["engines"][0]["engine_id"].as_str(), line["engines"][0]["reason"].as_str()), (Some("a"), Some("failed")));
        assert_eq!(line["engines"][1]["reason"], "no_speech");
        assert_eq!(line["engines"][2]["reason"], "timeout");
        assert_eq!((line["hold_ms"].as_u64(), line["wait_ms"].as_u64()), (Some(1800), Some(2500)));
    }

    #[test]
    fn speech_event_carries_the_timing_of_the_key_and_of_each_engine() {
        use pinshuo_proto::ingest::{ForkMark, SpeechDecision, SpeechLane, VoiceFork, VoiceReading};
        let event = DecisionEvent {
            seq: 12,
            time_unix_ms: 3,
            payload: Some(Payload::Speech(SpeechDecision {
                lanes: vec![SpeechLane { engine_id: "a".into(), text: "你好".into(), answered_ms: 640 }],
                text: "你好".into(),
                chosen_engines: vec!["a".into()],
                selection: SpeechSelection::SingleEngine as i32,
                deliberation_ms: 0,
                hold_ms: 2100,
                wait_ms: 640,
                utterance_id: "20261219T114900Z-0a1b2c3d".into(),
                forks: vec![ForkMark { start: 1, len: 2, by_hand: true, flags: 9 }],
                voiceprint_ms: 120,
                voiceprint_timeout: false,
                voiceprint_forks: vec![VoiceFork {
                    readings: vec![VoiceReading { engine_id: "a".into(), start: 1, len: 2, remembered: 3, similarity_e6: 500_000 }],
                }],
            })),
        };
        let line = event_to_json("b", &event);
        assert_eq!((line["hold_ms"].as_u64(), line["wait_ms"].as_u64()), (Some(2100), Some(640)));
        assert_eq!(line["utterance_id"].as_str(), Some("20261219T114900Z-0a1b2c3d"));
        assert_eq!(line["forks"], json!([{"start": 1, "len": 2, "by_hand": true, "flags": 9}]));
        assert_eq!(line["voiceprint_ms"], json!(120));
        assert_eq!(line["voiceprint_forks"], json!([[{"engine_id": "a", "start": 1, "len": 2, "remembered": 3, "similarity": 0.5}]]));
        // Without retained audio the key is absent, not an empty string.
        let Some(Payload::Speech(speech)) = &event.payload else { panic!() };
        let bare = DecisionEvent {
            payload: Some(Payload::Speech(SpeechDecision { utterance_id: String::new(), ..speech.clone() })),
            ..event.clone()
        };
        assert!(event_to_json("b", &bare).get("utterance_id").is_none());
        assert_eq!(line["lanes"][0]["answered_ms"], 640);
    }

    #[test]
    fn a_segment_selection_is_marked_and_a_classic_one_is_not() {
        let mut p = PinyinDecision { letters: "ni".into(), text: "你".into(), consumed: 2, from_segments: true, ..Default::default() };
        let event = DecisionEvent { seq: 1, time_unix_ms: 1, payload: Some(Payload::Pinyin(p.clone())) };
        assert_eq!(event_to_json("b", &event)["from_segments"], true);
        p.from_segments = false;
        let event = DecisionEvent { seq: 2, time_unix_ms: 1, payload: Some(Payload::Pinyin(p)) };
        assert!(event_to_json("b", &event).get("from_segments").is_none());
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
