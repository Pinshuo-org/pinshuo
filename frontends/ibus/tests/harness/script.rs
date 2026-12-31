//! Small helpers that queue scripts on the fake Gateway and build events (corresponding to the `push*` and `ev*` functions in the old C++ harness).

use pinshuo_proto::client as pb;
use pinshuo_proto::client::session_event::Event;

use crate::fake_gateway::{FakeGateway, Scripted};

pub fn open_session(gw: &FakeGateway, id: &str) {
    gw.open_session.push(Scripted::ok(pb::OpenSessionResponse {
        outcome: Some(pb::open_session_response::Outcome::Result(pb::OpenSessionResult { session_id: id.to_string(), protocol_version: 1 })),
    }));
}

pub fn close_session(gw: &FakeGateway) {
    gw.close_session.push(Scripted::ok(pb::CloseSessionResponse { outcome: Some(pb::close_session_response::Outcome::Result(())) }));
}

pub fn speech_press_ok(gw: &FakeGateway) {
    gw.speech_press.push(Scripted::ok(pb::SpeechPressResponse { outcome: Some(pb::speech_press_response::Outcome::Result(())) }));
}

pub fn speech_release_ok(gw: &FakeGateway) {
    gw.speech_release.push(Scripted::ok(pb::SpeechReleaseResponse { outcome: Some(pb::speech_release_response::Outcome::Result(())) }));
}

/// One press followed by one release.
pub fn speech_ok(gw: &FakeGateway) {
    speech_press_ok(gw);
    speech_release_ok(gw);
}

pub fn speech_cancel_ok(gw: &FakeGateway) {
    gw.speech_cancel.push(Scripted::ok(pb::SpeechCancelResponse { outcome: Some(pb::speech_cancel_response::Outcome::Result(())) }));
}

pub fn choose_ok(gw: &FakeGateway) {
    gw.speech_choose.push(Scripted::ok(pb::SpeechChooseResponse { outcome: Some(pb::speech_choose_response::Outcome::Result(())) }));
}

pub fn reset_ok(gw: &FakeGateway) {
    gw.pinyin_reset.push(Scripted::ok(pb::PinyinResetResponse { outcome: Some(pb::pinyin_reset_response::Outcome::Result(())) }));
}

/// While composing: preedit `preedit`, with candidates limited to this page (page size 5).
pub fn composing(gw: &FakeGateway, preedit: &str, texts: &[&str]) {
    gw.pinyin_key.push(Scripted::ok(pb::PinyinKeyResponse {
        outcome: Some(pb::pinyin_key_response::Outcome::Result(pb::PinyinResult {
            code: pb::PinyinOutcome::Composing as i32,
            commit_text: String::new(),
            preedit: preedit.to_string(),
            cursor: preedit.len() as u32,
            page: Some(pb::CandidatePage {
                snapshot: 1,
                page_index: 0,
                page_count: 1,
                page_size: 5,
                total: texts.len() as u32,
                highlight_in_page: 0,
                texts: texts.iter().map(|t| t.to_string()).collect(),
                ..Default::default()
            }),
            composition_lost: false,
            commit_image: String::new(),
        })),
    }));
}

pub fn select_committed(gw: &FakeGateway, text: &str) {
    gw.pinyin_select.push(Scripted::ok(pb::PinyinSelectResponse {
        outcome: Some(pb::pinyin_select_response::Outcome::Result(pb::PinyinResult {
            code: pb::PinyinOutcome::Committed as i32,
            commit_text: text.to_string(),
            ..Default::default()
        })),
    }));
}

fn event(e: Event) -> pb::SessionEvent {
    pb::SessionEvent { seq: 0, event: Some(e) }
}

pub fn ev_phase(phase: pb::SpeechPhase) -> pb::SessionEvent {
    event(Event::SpeechPhase(phase as i32))
}

pub fn ev_draft(text: &str) -> pb::SessionEvent {
    event(Event::Draft(pb::SpeechDraft { text: text.to_string() }))
}

pub fn ev_final(text: &str) -> pb::SessionEvent {
    event(Event::FinalResult(pb::SpeechFinal { text: text.to_string(), decision_seq: 0, translation: 0 }))
}

pub fn ev_no_speech() -> pb::SessionEvent {
    event(Event::NoSpeech(pb::SpeechNoSpeech {}))
}

pub fn ev_lanes(lanes: &[(&str, &str)]) -> pb::SessionEvent {
    event(Event::SpeechLanes(pb::SpeechLanes {
        lanes: lanes
            .iter()
            .map(|(engine, text)| pb::SpeechLane { engine_id: engine.to_string(), state: pb::LaneState::Recognizing as i32, text: text.to_string() })
            .collect(),
        record: Vec::new(),
    }))
}

pub fn ev_choice(id: u64, items: &[(&str, &str)], highlight: u32) -> pb::SessionEvent {
    event(Event::SpeechChoice(pb::SpeechChoice {
        choice_id: id,
        items: items
            .iter()
            .map(|(engine, text)| pb::SpeechChoiceItem { engine_ids: vec![engine.to_string()], text: text.to_string() })
            .collect(),
        highlight,
        auto_index: 0,
        countdown_ms: 3000,
        countdown_total_ms: 3000,
        differences: 0,
        translate: String::new(),
        can_translate: false,
        composed: String::new(),
        record: Vec::new(),
    }))
}

pub fn two_items() -> [(&'static str, &'static str); 2] {
    [("doubao", "你好"), ("xunfei", "你号")]
}

/// The `SpeechChoose` calls of the choice card (in order), taking (action, index).
pub fn choose_calls(gw: &FakeGateway) -> Vec<(i32, u32)> {
    gw.calls().into_iter().filter(|c| c.method == "SpeechChoose").map(|c| (c.action, c.index)).collect()
}
