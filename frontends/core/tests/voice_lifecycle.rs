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

/// A rig in an ordinary text field: the commit ledger records there, so a committed text stays `Committed` while its undo window is open.
fn rig() -> Rig {
    isolate_config();
    let r = Rig::new();
    r.host.field_kind.set(pb::InputFieldKind::Normal);
    r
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
    assert_eq!(r.voice.last_state(), Some(State::At(Stage::Committed)), "the undo window is still open after the segment ended");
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

// ---------------------------------------------------------------------------
// After the text went in: Settled and Undone (decision 0064 step 7)
// ---------------------------------------------------------------------------

use pinshuo_frontend_core::commit_watch::SETTLE_WINDOW;
use pinshuo_frontend_core::pinyin::PinyinController;

const KEY_BACKSPACE: u32 = 0xff08;
const KEY_LEFT: u32 = 0xff51;

/// One whole voice input, press to the end of the segment, ending with its text inserted.
fn commit_by_voice(r: &Rig, id: &str, text: &str) {
    commit_by_voice_in(r, id, text, pb::InputFieldKind::Normal);
}

/// As above, with the field the adapter reports at the moment the text is inserted (the press needed an ordinary one: voice is refused in a sensitive field).
fn commit_by_voice_in(r: &Rig, id: &str, text: &str, at_commit: pb::InputFieldKind) {
    commit_by_voice_with(r, id, ev_final(text), at_commit);
}

/// As above, with the final result given as an event (to choose the decision number it carries).
fn commit_by_voice_with(r: &Rig, id: &str, fin: pb::SessionEvent, at_commit: pb::InputFieldKind) {
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press(r, id);
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(r.voice.released());
    let before = r.host.commits().len();
    r.host.field_kind.set(at_commit);
    r.gw.push_event(fin);
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| r.host.commits().len() > before && !r.voice.active()));
}

/// The voice core plus a pinyin controller on the same session: the keys arrive at the second.
fn with_keys(r: &Rig) -> PinyinController {
    PinyinController::new(r.session.clone(), r.host.clone())
}

const COMMITTED: State = State::At(Stage::Committed);

/// The outcomes the Gateway has been told about, as `SpeechOutcomeKind` values, in arrival order. The report is sent from a runtime thread and never waited for, so this waits (briefly) until `expected` have come.
fn reported(r: &Rig, expected: usize) -> Vec<i32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let calls = r.gw.calls_of("SpeechOutcome");
        if calls.len() >= expected || std::time::Instant::now() > deadline {
            return calls.iter().map(|call| call.action).collect();
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Nothing more arrives: gives a report that should not exist a moment to show up.
fn reported_nothing_more(r: &Rig, expected: usize) -> Vec<i32> {
    std::thread::sleep(std::time::Duration::from_millis(100));
    let kinds = reported(r, expected);
    assert_eq!(kinds.len(), expected, "{kinds:?}");
    kinds
}

/// The decision numbers the reports carried, in arrival order.
fn reported_seqs(r: &Rig, expected: usize) -> Vec<u64> {
    let _ = reported(r, expected);
    r.gw.calls_of("SpeechOutcome").iter().map(|call| call.decision_seq).collect()
}

const SETTLED: i32 = pb::SpeechOutcomeKind::Settled as i32;
const UNDONE: i32 = pb::SpeechOutcomeKind::Undone as i32;

#[test]
fn the_window_running_out_settles_a_committed_text() {
    let r = rig();
    commit_by_voice(&r, "settle-timer", "你好世界");
    assert_eq!(r.voice.last_state(), Some(COMMITTED));

    r.host.fire_timers(SETTLE_WINDOW - std::time::Duration::from_millis(1));
    assert_eq!(r.voice.last_state(), Some(COMMITTED), "not yet");
    r.host.fire_timers(SETTLE_WINDOW);
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Settled)));
    assert!(r.host.log_contains("Committed -> Settled"));
    assert_eq!(reported(&r, 1), [SETTLED], "the Gateway is told, once");
}

#[test]
fn backspace_as_the_first_key_after_the_commit_is_undone() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice(&r, "undone", "你好世界");
    assert_eq!(r.voice.last_state(), Some(COMMITTED));

    assert!(!keys.key(KEY_BACKSPACE), "the key itself is passed on to the application");
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Undone)));
    assert!(r.host.log_contains("Committed -> Undone"));

    // The window running out afterwards changes nothing: an utterance has one outcome.
    r.host.fire_timers(SETTLE_WINDOW);
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Undone)));
    assert_eq!(reported_nothing_more(&r, 1), [UNDONE], "told once, and as Undone: the timer afterwards reports nothing");
}

#[test]
fn backspace_before_the_segment_has_ended_is_undone_too() {
    let r = rig();
    let keys = with_keys(&r);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press(&r, "undone-early");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(r.voice.released());
    r.gw.push_event(ev_final("你好世界"));
    assert!(r.pump_until(|| !r.host.commits().is_empty()));
    assert!(r.voice.active(), "the Gateway has not said Ended yet");

    keys.key(KEY_BACKSPACE);
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Undone)));
}

#[test]
fn any_other_first_key_settles_the_text() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice(&r, "other-key", "你好世界");

    assert!(!keys.key(KEY_LEFT));
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Settled)));

    // Backspace now is a later key: it does not turn the outcome into Undone.
    keys.key(KEY_BACKSPACE);
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Settled)));
}

#[test]
fn backspace_as_the_second_key_is_not_undone() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice(&r, "second-key", "你好世界");
    keys.key(KEY_LEFT);
    keys.key(KEY_BACKSPACE);
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Settled)));
}

#[test]
fn a_caret_move_or_focus_out_settles_the_text() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice(&r, "caret", "你好世界");
    keys.caret_moved();
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Settled)));
    assert_eq!(reported(&r, 1), [SETTLED]);
    keys.key(KEY_BACKSPACE);
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Settled)), "the ledger was cleared first: nothing to undo");

    commit_by_voice(&r, "focus-out", "再见");
    assert_eq!(r.voice.last_state(), Some(COMMITTED));
    r.voice.shutdown();
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Settled)));
}

#[test]
fn a_newer_voice_commit_settles_the_older_one() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice(&r, "first", "你好");
    commit_by_voice(&r, "second", "世界");
    assert_eq!(reported(&r, 1), [SETTLED], "the first one ended when the second was recorded");
    // Backspace now belongs to the second commit; the first has ended Settled and a timer left over from it does nothing.
    r.host.fire_timers(VOICE_SHOW_DELAY);
    keys.key(KEY_BACKSPACE);
    assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Undone)), "the second one");
    assert_eq!(r.host.commits(), ["你好", "世界"]);
    assert_eq!(reported_nothing_more(&r, 2), [SETTLED, UNDONE]);
}

#[test]
fn a_commit_the_ledger_does_not_hold_has_no_undo_window() {
    for kind in [pb::InputFieldKind::Unspecified, pb::InputFieldKind::Sensitive] {
        let r = rig();
        commit_by_voice_in(&r, "unrecorded", "你好世界", kind);
        assert!(r.session.ledger().is_empty());
        assert_eq!(r.voice.last_state(), Some(State::Done(Outcome::Settled)), "{kind:?}: nothing could have been undone");
        assert_eq!(reported_nothing_more(&r, 1), [SETTLED], "{kind:?}: counted, once");
    }
}

#[test]
fn the_outcome_lines_in_the_log_never_hold_the_text() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice(&r, "log", "机密内容");
    keys.key(KEY_BACKSPACE);
    r.host.fire_timers(SETTLE_WINDOW);
    assert!(!r.host.log_contains("机密内容"));
}

// Decision 0064 step 9: the number the Gateway recorded the decision under comes with the final result, is kept with the commit, and goes back with the outcome, so an undo can be exported against it.
#[test]
fn the_decision_number_of_the_final_goes_back_with_an_undo() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice_with(&r, "seq-undone", ev_final_seq("你好世界", 41), pb::InputFieldKind::Normal);
    keys.key(KEY_BACKSPACE);
    assert_eq!(reported_nothing_more(&r, 1), [UNDONE]);
    assert_eq!(reported_seqs(&r, 1), [41]);
}

#[test]
fn the_decision_number_goes_back_with_a_settled_text_too_whichever_way_it_settled() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice_with(&r, "seq-timer", ev_final_seq("第一句", 7), pb::InputFieldKind::Normal);
    r.host.fire_timers(SETTLE_WINDOW);
    commit_by_voice_with(&r, "seq-key", ev_final_seq("第二句", 8), pb::InputFieldKind::Normal);
    keys.key(KEY_LEFT);
    // Not in the ledger at the time of the commit: settled at once, still with its number.
    commit_by_voice_with(&r, "seq-unrecorded", ev_final_seq("第三句", 9), pb::InputFieldKind::Unspecified);
    assert_eq!(reported_nothing_more(&r, 3), [SETTLED, SETTLED, SETTLED]);
    assert_eq!(reported_seqs(&r, 3), [7, 8, 9]);
}

#[test]
fn a_final_without_a_number_reports_zero() {
    let r = rig();
    let keys = with_keys(&r);
    commit_by_voice(&r, "no-seq", "你好世界");
    keys.key(KEY_BACKSPACE);
    assert_eq!(reported_nothing_more(&r, 1), [UNDONE]);
    assert_eq!(reported_seqs(&r, 1), [0], "export off, or nothing recorded: the Gateway counts it and exports nothing");
}
