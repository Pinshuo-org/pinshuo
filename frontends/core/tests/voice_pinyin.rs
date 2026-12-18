//! Voice and pinyin share one session and are mutually exclusive (decision 0007): the real `PinyinController` and the real `VoiceController` are attached to the same `GatewaySession`.
//! Corresponds to the framework-independent part of C++ `voice-harness.cpp`: "pinyin and voice are mutually exclusive, share the session, and the composition is lost";
//! the behavior of each side alone is in `voice_core.rs` and `pinyin_scenarios.rs`.

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::sync::OnceLock;

use pinshuo_frontend_core::pinyin::PinyinController;
use pinshuo_frontend_core::voice::HINT_DURATION;
use pinshuo_proto::client as pb;
use voice_rig::*;

const KEY_N: u32 = 0x6e;

fn isolate_config() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        std::env::remove_var("PINSHUO_SPEECH_ENGINES");
        dir
    });
}

/// The voice core plus a pinyin controller on the same session. The pinyin controller is declared later, so it is destroyed first.
struct Both {
    pinyin: PinyinController,
    rig: Rig,
}

fn both() -> Both {
    isolate_config();
    let rig = Rig::new();
    let pinyin = PinyinController::new(rig.session.clone(), rig.host.clone());
    Both { pinyin, rig }
}

fn lost_event(seq: u64) -> pb::PinyinEvent {
    pb::PinyinEvent { seq, event: Some(pb::pinyin_event::Event::CompositionLost(pb::ClientError::default())) }
}

/// Runs one voice pass (press, release, no sound, end), then waits for the controller to become idle.
fn finish_a_silent_segment(b: &Both) {
    assert!(b.rig.voice.pressed(), "press starts voice");
    assert!(b.rig.voice.released(), "release is consumed");
    b.rig.gw.push_event(ev_no_speech());
    b.rig.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(b.rig.pump_until(|| !b.rig.voice.active()), "the segment ends");
}

// After voice has used the session, pinyin keeps using the same one: the session is opened only once, and pinyin key presses carry the session number voice opened.
#[test]
fn pinyin_after_voice_uses_the_same_session() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-1");
    push_speech_press_ok(gw);
    push_speech_release_ok(gw);
    push_key_composing(gw, "n", &["那", "哪", "呢", "拿", "内"]);
    push_close_session(gw);

    finish_a_silent_segment(&b);
    assert!(b.pinyin.key(KEY_N), "pinyin composes after voice (shared session)");
    assert_eq!(b.rig.host.preedit(), "n", "the pinyin preedit is drawn");
    assert_eq!(gw.count("OpenSession"), 1, "one session serves both sides");
    assert_eq!(gw.calls_of("PinyinKey")[0].session_id, "share-1", "the pinyin key carries the session the voice side opened");
    assert!(b.rig.session.pinyin_composing(), "the session knows pinyin is composing");
}

// Pinyin is composing: the voice key is passed back to the application unchanged and no SpeechPress is sent; after pinyin finishes, voice works again.
#[test]
fn pinyin_composing_hands_the_voice_key_back() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-2");
    push_key_composing(gw, "n", &["那", "哪", "呢"]);
    push_reset_ok(gw);
    push_speech_press_ok(gw);
    push_close_session(gw);

    assert!(b.pinyin.key(KEY_N), "pinyin starts composing");
    assert!(!b.rig.voice.pressed(), "the voice key goes back to the application while pinyin composes");
    assert_eq!(gw.count("SpeechPress"), 0, "no SpeechPress is sent");
    assert!(!b.rig.voice.active(), "voice did not start");
    assert_eq!(b.rig.host.preedit(), "n", "the pinyin preedit is untouched");

    b.pinyin.reset_by_application();
    assert!(!b.rig.session.pinyin_composing(), "the composition is gone");
    assert!(b.rig.voice.pressed(), "voice works again once pinyin has no composition");
    assert_eq!(gw.count("SpeechPress"), 1, "SpeechPress is sent now");
}

// Voice in progress: pinyin keys are not handled and no PinyinKey is sent; after voice is cancelled, pinyin works again.
#[test]
fn voice_in_progress_blocks_the_pinyin_keys() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-3");
    push_speech_press_ok(gw);
    push_speech_cancel_ok(gw);
    push_key_composing(gw, "n", &["那", "哪"]);
    push_close_session(gw);

    assert!(b.rig.voice.pressed(), "press starts voice");
    assert!(b.rig.session.voice_active(), "the session mirrors that voice is active");
    assert!(!b.pinyin.key(KEY_N), "a letter goes back to the application while voice is active");
    assert_eq!(gw.count("PinyinKey"), 0, "no PinyinKey is sent during voice");
    assert!(b.rig.voice.cancel(), "Esc cancels voice");
    assert!(!b.rig.session.voice_active(), "voice is no longer active on the session");
    assert!(b.pinyin.key(KEY_N), "pinyin works after the voice segment is gone");
    assert_eq!(gw.count("PinyinKey"), 1, "one PinyinKey now");
}

// A short voice hint is still showing when pinyin starts a composition: the hint's timed clear must not clear the preedit that pinyin drew.
#[test]
fn a_hint_timer_does_not_clear_what_pinyin_drew() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-4");
    push_speech_press_ok(gw);
    push_speech_release_ok(gw);
    push_key_composing(gw, "ni", &["你", "泥", "尼"]);
    push_close_session(gw);

    assert!(b.rig.voice.pressed(), "press starts voice");
    b.rig.host.fire_timers(pinshuo_frontend_core::voice::VOICE_SHOW_DELAY);
    assert!(b.rig.voice.released(), "release is consumed");
    gw.push_event(ev_no_speech());
    gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(b.rig.pump_until(|| b.rig.host.preedit() == "没听清" && !b.rig.voice.active()), "the hint is shown");
    assert!(b.pinyin.key(KEY_N), "pinyin starts composing while the hint is up");
    assert_eq!(b.rig.host.preedit(), "ni", "pinyin's preedit replaced the hint");
    b.rig.host.fire_timers(HINT_DURATION);
    assert_eq!(b.rig.host.preedit(), "ni", "the stale hint timer leaves pinyin's preedit alone");
}

// The Gateway reports on the pinyin event stream that the composition was dropped (after voice has used the session): the pinyin preedit is cleared, and voice took no part.
#[test]
fn composition_lost_after_voice_clears_the_pinyin_preedit() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-5");
    push_speech_press_ok(gw);
    push_speech_release_ok(gw);
    push_key_composing(gw, "n", &["那", "哪", "呢", "拿", "内"]);
    push_close_session(gw);

    finish_a_silent_segment(&b);
    assert!(b.pinyin.key(KEY_N), "pinyin composes after voice");
    assert_eq!(b.rig.host.preedit(), "n");
    assert!(b.rig.host.pump_until(|| gw.count("PinyinEvents") == 1, WAIT), "the pinyin plugin opened its own event stream");
    gw.push_pinyin_event(lost_event(0));
    assert!(b.rig.pump_until(|| b.rig.host.preedit().is_empty()), "the composition-lost event clears the pinyin preedit");
    assert!(!b.pinyin.composing() && !b.rig.session.pinyin_composing(), "the composition is gone on both sides");
}

// No pinyin, candidates or recognition results in the log (a passage used by both sides).
#[test]
fn logs_hold_no_pinyin_no_candidates_and_no_recognized_text() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-6");
    push_speech_press_ok(gw);
    push_speech_release_ok(gw);
    push_key_composing(gw, "nihao", &["你好", "泥好"]);
    push_close_session(gw);

    assert!(b.rig.voice.pressed());
    assert!(b.rig.voice.released());
    gw.push_event(ev_draft("私密草稿"));
    gw.push_event(ev_final("私密结果"));
    gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(b.rig.pump_until(|| !b.rig.host.commits().is_empty() && !b.rig.voice.active()));
    assert!(b.pinyin.key(KEY_N));
    for secret in ["私密草稿", "私密结果", "nihao", "你好", "泥好"] {
        assert!(!b.rig.host.log_contains(secret), "{secret} must not reach the log");
    }
}
