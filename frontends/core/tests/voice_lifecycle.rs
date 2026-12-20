//! The utterance lifecycle on the frontend side (decision 0064): `VoiceController` keeps one `Lifecycle`, and "a segment is in progress" and "the key is down" are read from it.
//! These tests follow one voice input through the stages the frontend can see and check how each one ends.
//! The frontend learns the Gateway's stages only through messages (a choice card, a final result), so it reaches them in order; what it cannot see (`Merging`) is passed through.

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::sync::OnceLock;

use pinshuo_chain::lifecycle::{Outcome, Stage, State};
use pinshuo_frontend_core::voice::VOICE_SHOW_DELAY;
use pinshuo_proto::client as pb;
use pinshuo_proto::client::ClientErrorCode;
use voice_rig::*;

fn isolate_config() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        std::env::remove_var("PINSHUO_SPEECH_ENGINES");
        dir
    });
}

fn rig() -> Rig {
    isolate_config();
    Rig::new()
}

fn press(r: &Rig, id: &str) {
    push_open_session(&r.gw, id);
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed(), "press starts voice");
}

#[test]
fn nothing_in_progress_before_a_press() {
    let r = rig();
    assert_eq!(r.voice.stage(), None);
    assert_eq!(r.voice.last_state(), None);
    assert!(!r.voice.active());
}

#[test]
fn a_committed_text_goes_captured_recognizing_committed() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "life-1");
    assert_eq!(r.voice.stage(), Some(Stage::Captured), "key down");
    assert!(r.voice.pressed(), "auto-repeat is swallowed while the stage is Captured");
    r.host.fire_timers(VOICE_SHOW_DELAY);

    assert!(r.voice.released());
    assert_eq!(r.voice.stage(), Some(Stage::Recognizing), "key up");
    assert!(!r.voice.released(), "a second release is not the first one again");

    r.gw.push_event(ev_final("你好世界"));
    assert!(r.pump_until(|| !r.host.commits().is_empty()));
    assert_eq!(r.voice.stage(), Some(Stage::Committed), "inserted; the segment stays until the Gateway says it ended");
    assert!(r.voice.active());

    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert_eq!(r.voice.stage(), None);
    assert_eq!(r.voice.last_state(), Some(State::At(Stage::Committed)), "no ledger reader yet: Committed is as far as it goes");
}

#[test]
fn the_choice_card_while_the_key_is_down_moves_to_selecting_and_the_key_is_no_longer_down() {
    let r = rig();
    push_choose_ok(&r.gw);
    push_close_session(&r.gw);
    r.begin_segment();
    assert_eq!(r.voice.stage(), Some(Stage::Captured));
    r.start_choice(7, &two_items(), 0, 0);
    assert_eq!(r.voice.stage(), Some(Stage::Selecting), "Recognizing and Merging happened in the Gateway");
    assert!(!r.voice.released(), "the release of the held key is not a SpeechRelease");
    assert_eq!(r.voice.stage(), Some(Stage::Selecting));

    assert!(r.voice.handle_choice_key(key_of(pinshuo_frontend_core::voice::ChoiceKeyKind::Digit, 1)));
    r.gw.push_event(ev_final("你好世界"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()));
    assert_eq!(r.voice.last_state(), Some(State::At(Stage::Committed)));
}

#[test]
fn escape_while_recognizing_is_cancelled() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "life-cancel");
    assert!(r.voice.released());
    assert!(r.voice.cancel());
    assert_eq!(r.voice.stage(), None);
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Cancelled)));
}

#[test]
fn no_speech_is_missed() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "life-missed");
    assert!(r.voice.released());
    r.gw.push_event(ev_no_speech());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Missed)));
}

#[test]
fn an_empty_final_result_is_missed_and_inserts_nothing() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "life-empty");
    assert!(r.voice.released());
    r.gw.push_event(ev_final(""));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert!(r.host.commits().is_empty());
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Missed)));
}

#[test]
fn a_speech_error_is_failed() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "life-failed");
    assert!(r.voice.released());
    r.gw.push_event(ev_error(ClientErrorCode::Internal));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Failed)));
}

#[test]
fn the_stream_ending_in_flight_is_lost() {
    let r = rig();
    push_close_session(&r.gw);
    press(&r, "life-lost");
    r.gw.close_events();
    assert!(r.pump_until(|| !r.voice.active()));
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Lost)));
}

#[test]
fn leaving_the_field_in_flight_is_lost() {
    let r = rig();
    push_close_session(&r.gw);
    press(&r, "life-focus");
    r.voice.shutdown();
    assert!(!r.voice.active());
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Lost)));
}

#[test]
fn the_next_press_starts_a_new_lifecycle() {
    let r = rig();
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "life-again");
    assert!(r.voice.cancel());
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Cancelled)));
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed());
    assert_eq!(r.voice.stage(), Some(Stage::Captured), "a new utterance, not the old outcome");
}

#[test]
fn a_late_phase_event_does_not_bring_back_a_segment_that_ended() {
    let r = rig();
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "life-late");
    assert!(r.voice.cancel());
    assert!(!r.voice.active());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Listening));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Recognizing));
    r.host.pump_for(ms(200));
    assert!(!r.voice.active(), "no local segment, so nothing to revive");
    assert_eq!(r.voice.stage(), None);
}

#[test]
fn the_log_holds_stage_names_at_most_and_never_the_text() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "life-log");
    assert!(r.voice.released());
    r.gw.push_event(ev_final("机密内容"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert!(!r.host.log_contains("机密"));
    assert!(!r.host.log_contains("lifecycle"), "a normal path logs no rejected move");
}

/// A first utterance that went through the choice card, so there is a previous card to reopen.
fn finish_first_choice(r: &Rig) {
    r.begin_segment();
    r.start_choice(5, &two_items(), 0, 1);
    push_choose_ok(&r.gw);
    assert!(r.voice.handle_choice_key(key_of(pinshuo_frontend_core::voice::ChoiceKeyKind::Digit, 1)));
    r.gw.push_event(ev_final("你好世界"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()));
}

#[test]
fn a_reopened_choice_card_is_a_new_lifecycle_that_starts_at_selecting() {
    let r = rig();
    push_close_session(&r.gw);
    finish_first_choice(&r);
    assert_eq!(r.voice.last_state(), Some(State::At(Stage::Committed)));

    // Double tap: the first tap is a segment of its own, the second press reopens the card.
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    assert!(r.voice.pressed() && r.voice.released());
    push_reopen_ok(&r.gw);
    assert!(r.voice.pressed());
    assert_eq!(r.voice.stage(), Some(Stage::Selecting), "waiting for the card the Gateway reopens; no key is down");
    assert!(r.voice.active());

    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    r.gw.push_event(ev_no_speech());
    r.gw.push_event(ev_choice(6, &two_items(), 0, 0, 1, &[]));
    assert!(r.pump_until(|| r.voice.choice_active()));
    assert_eq!(r.voice.stage(), Some(Stage::Selecting));

    push_speech_cancel_ok(&r.gw);
    assert!(r.voice.handle_choice_key(kind(pinshuo_frontend_core::voice::ChoiceKeyKind::Cancel)));
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Cancelled)), "Esc on the reopened card");
    assert_eq!(r.host.commits().len(), 1, "nothing new inserted");
}
