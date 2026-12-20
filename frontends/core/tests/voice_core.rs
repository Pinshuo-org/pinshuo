//! Tests for the voice core (`VoiceController` + `GatewaySession`): no input method framework, and no UI helper process (preedit only).
//! Corresponds to C++ `voice-core-harness.cpp`: hold-release, tap, composing-blocks, press-fails, cancel-esc, destroyed-before-event,
//! shared-session、lease-shared、voice-active-mirror、stale-stream、hint-invalidated-by-pinyin、level-no-helper,
//! and the framework-independent parts of `frontends/fcitx5/tests/voice-harness.cpp`: no-speech, speech-error, speech-error-tap,
//! speech-error-event, and focus-out (shutdown) stopping the stream.
//!
//! The adapter layer is a fake `VoiceHost` (preedit kept in memory, timers triggered by hand, the "main thread" is the test's own queue); the Gateway is a real gRPC fake server,
//! so the path goes through the same `SessionEvents` stream and synchronous calls as the plugin.

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::sync::OnceLock;

use pinshuo_frontend_core::session::SessionLease;
use pinshuo_frontend_core::voice::{VoiceController, HINT_DURATION, VOICE_SHOW_DELAY};
use pinshuo_proto::client as pb;
use pinshuo_proto::client::ClientErrorCode;
use voice_rig::*;

/// The whole test process uses one empty config directory: the engine preference (`speech-engines`) is re-read on every press,
/// so a `~/.config/pinshuo/speech-engines` on a developer machine must not affect the `SpeechPress` assertions.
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

/// Press and let the overlay appear (after the delay); the preedit reads "正在聆听...".
fn press_and_show(r: &Rig, id: &str) {
    push_open_session(&r.gw, id);
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed(), "press starts voice");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "正在聆听...", "the listening indicator is drawn once the delay is over");
}

// Hold, release, draft, final result: the same path as fcitx5 hold-release, but without fcitx5.
#[test]
fn hold_release() {
    let r = rig();
    push_open_session(&r.gw, "core-1");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(r.voice.pressed(), "press starts voice and consumes the key");
    assert!(r.host.preedit().is_empty(), "nothing is drawn at the instant of the press");
    assert!(r.voice.pressed(), "auto-repeat is consumed while held");
    assert_eq!(r.gw.count("SpeechPress"), 1, "SpeechPress is called once");
    assert_eq!(r.host.pending_timers(), 1, "one show-delay timer is pending");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "正在聆听...", "the listening indicator is drawn once the delay is over");

    assert!(r.voice.released(), "release is consumed");
    assert_eq!(r.gw.count("SpeechRelease"), 1, "SpeechRelease is called once");
    assert_eq!(r.host.preedit(), "正在识别...", "the recognizing indicator is drawn after release");

    r.gw.push_event(ev_phase(pb::SpeechPhase::Recognizing));
    r.gw.push_event(ev_draft("你好草稿"));
    assert!(r.pump_until(|| r.host.preedit() == "你好草稿"), "the draft arrives through SessionEvents");
    r.gw.push_event(ev_final("你好世界"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(
        r.pump_until(|| !r.host.commits().is_empty() && r.host.preedit().is_empty() && !r.voice.active()),
        "the final result is committed and the preedit is cleared"
    );
    assert_eq!(r.host.commits(), vec!["你好世界".to_string()], "the committed text is the final result");
    assert!(!r.host.log_contains("你好"), "no recognized text appears in the log");
}

// Tap: the recording request is still sent, but no text may flash, and the timer is cancelled.
#[test]
fn tap_never_flashes() {
    let r = rig();
    push_open_session(&r.gw, "core-tap");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(r.voice.pressed(), "press starts voice");
    assert!(r.voice.released(), "a quick release is consumed");
    assert_eq!(r.host.pending_timers(), 0, "the show-delay timer is cancelled by the release");
    r.gw.push_event(ev_phase(pb::SpeechPhase::Listening));
    r.gw.push_event(ev_no_speech());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()), "the segment ends");
    r.host.drain();
    r.host.fire_all_timers();
    assert!(r.host.shown().is_empty(), "a tap never shows any text, not even a hint");
    assert!(r.host.commits().is_empty(), "a tap commits nothing");
}

// Another ending for a tap: the Gateway's LISTENING and late recognition-phase events must also not make the overlay flash (the overlay is decided only by the delay timer or a draft).
#[test]
fn tap_phase_events_do_not_draw() {
    let r = rig();
    push_open_session(&r.gw, "core-tap2");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(r.voice.pressed());
    assert!(r.voice.released());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Listening));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Recognizing));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    assert!(r.host.shown().is_empty() && r.host.preedit().is_empty(), "phase events alone never draw anything");
}

// While pinyin has a composition, the voice key is not handled and no SpeechPress is sent.
#[test]
fn composing_blocks() {
    let r = rig();
    r.host.composing.set(true);
    assert!(!r.voice.pressed(), "the key goes back to the application while pinyin is composing");
    assert!(r.gw.count("SpeechPress") == 0 && r.gw.count("OpenSession") == 0, "no request is sent while composing");
    assert!(!r.voice.released(), "and the release is not consumed either");
}

// After the press and before the delay fires, pinyin starts a composition: the overlay is not drawn (the preedit belongs to pinyin).
#[test]
fn pinyin_starting_before_the_delay_suppresses_the_indicator() {
    let r = rig();
    push_open_session(&r.gw, "core-late");
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed());
    r.host.composing.set(true);
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(r.host.shown().is_empty(), "the show-delay timer draws nothing once pinyin is composing");
}

// SpeechPress fails: the key is passed back to the application; a hint is shown only if held past the delay; a tap shows no hint; the hint clears itself afterwards.
#[test]
fn press_fails() {
    let r = rig();
    push_open_session(&r.gw, "core-fail");
    push_speech_press_err(&r.gw, ClientErrorCode::CapabilityUnavailable);
    push_close_session(&r.gw);

    assert!(!r.voice.pressed(), "a failed press is not consumed");
    assert!(!r.voice.pressed(), "auto-repeat of the failed key is not consumed either");
    assert_eq!(r.gw.count("SpeechPress"), 1, "auto-repeat does not retry SpeechPress");
    assert!(r.host.preedit().is_empty(), "nothing is drawn at the instant of the failure");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "语音不可用", "holding past the delay shows the hint");
    assert!(!r.voice.released(), "the release of the failed key is not consumed");
    r.host.fire_timers(HINT_DURATION);
    assert!(r.host.preedit().is_empty(), "the hint clears itself");
}

// Tapping while voice is unavailable (e.g. typing capitals) must show no hint. Pressing again after release is a new press, and it retries.
#[test]
fn press_fails_tap_shows_no_hint_and_next_press_retries() {
    let r = rig();
    push_open_session(&r.gw, "core-fail-tap");
    push_speech_press_err(&r.gw, ClientErrorCode::CapabilityUnavailable);
    push_speech_press_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(!r.voice.pressed(), "SpeechPress failed, the key goes back");
    assert!(!r.voice.released(), "quick release is not swallowed either");
    r.host.fire_all_timers();
    assert!(r.host.shown().is_empty() && r.host.preedit().is_empty(), "a tap while voice is unavailable shows no hint");
    assert!(r.voice.pressed(), "a fresh press after the release tries again");
    assert_eq!(r.gw.count("SpeechPress"), 2);
}

// Gateway refuses: pinyin has a composition (PINYIN_COMPOSING, when the local flag is out of sync with the Gateway) or voice is already in progress (SPEECH_IN_PROGRESS):
// the key is passed back to the application, does not enter voice state, and the log contains only method names and error codes.
#[test]
fn gateway_refusals_hand_the_key_back() {
    for code in [ClientErrorCode::PinyinComposing, ClientErrorCode::SpeechInProgress] {
        let r = rig();
        push_open_session(&r.gw, "core-refuse");
        push_speech_press_err(&r.gw, code);
        push_close_session(&r.gw);

        assert!(!r.voice.pressed(), "a refused press is not consumed ({code:?})");
        assert!(!r.voice.active() && !r.session.voice_active(), "voice is not active after a refusal ({code:?})");
        assert_eq!(r.gw.count("SpeechPress"), 1);
        assert!(r.host.warning_contains("SpeechPress refused with ClientError code"), "the refusal is logged by method and code only");
        assert!(!r.host.warning_contains("unavailable"), "the Gateway's message text is not logged");
        r.host.fire_timers(VOICE_SHOW_DELAY);
        assert_eq!(r.host.preedit(), "语音不可用", "holding the refused key shows the hint");
    }
}

// Decision 0037 addendum: a password or other sensitive field refuses voice on the frontend, before the Gateway is asked: the key goes back to the application,
// nothing is opened or captured, and holding it shows that this field does not support voice. A tap shows nothing. Leaving the field makes voice work again.
#[test]
fn sensitive_field_refuses_voice_without_calling_the_gateway() {
    let r = rig();
    r.host.field_kind.set(pb::InputFieldKind::Sensitive);

    assert!(!r.voice.pressed(), "a press in a sensitive field is not consumed");
    assert!(!r.voice.pressed(), "auto-repeat of the refused key is not consumed either");
    assert!(!r.voice.active() && !r.session.voice_active(), "voice does not start");
    assert_eq!(r.gw.count("SpeechPress"), 0, "the Gateway is not asked");
    assert_eq!(r.gw.count("OpenSession"), 0, "no session is opened for it");
    assert!(r.host.preedit().is_empty(), "nothing is drawn at the instant of the press");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "此输入框不支持语音", "holding the key says why");
    assert!(!r.voice.released(), "the release of the refused key is not consumed");
    r.host.fire_timers(HINT_DURATION);
    assert!(r.host.preedit().is_empty(), "the hint clears itself");

    // A tap (typing a capital) is not disturbed.
    assert!(!r.voice.pressed());
    assert!(!r.voice.released());
    r.host.fire_all_timers();
    assert!(r.host.preedit().is_empty(), "a tap shows no hint");

    // Back in an ordinary field voice starts as usual, and the press carries the field kind.
    r.host.field_kind.set(pb::InputFieldKind::Normal);
    push_open_session(&r.gw, "core-sensitive");
    push_speech_press_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed(), "voice works in an ordinary field");
    assert_eq!(r.gw.count("SpeechPress"), 1);
    assert_eq!(r.gw.calls_of("SpeechPress")[0].field_kind, pb::InputFieldKind::Normal as i32);
}

// The Gateway's own refusal (SPEECH_NOT_ALLOWED, for a frontend that could not tell) hands the key back and gives the same hint.
#[test]
fn gateway_speech_not_allowed_shows_the_field_hint() {
    let r = rig();
    push_open_session(&r.gw, "core-not-allowed");
    push_speech_press_err(&r.gw, ClientErrorCode::SpeechNotAllowed);
    push_close_session(&r.gw);

    assert!(!r.voice.pressed(), "a refused press is not consumed");
    assert!(!r.voice.active(), "voice does not start");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "此输入框不支持语音");
    assert!(!r.voice.released());
    r.host.fire_timers(HINT_DURATION);
    assert!(!r.host.log_contains("此输入框"), "the hint text is not logged");

    // The next press in an ordinary field shows the usual hint again, not this one.
    push_speech_press_err(&r.gw, ClientErrorCode::CapabilityUnavailable);
    assert!(!r.voice.pressed());
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "语音不可用");
}

// Esc cancels: sends SpeechCancel, clears the UI, and draws nothing afterwards.
#[test]
fn cancel_esc() {
    let r = rig();
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    press_and_show(&r, "core-cancel");
    assert!(r.voice.cancel(), "cancel is accepted while voice is active");
    assert_eq!(r.gw.count("SpeechCancel"), 1, "SpeechCancel is called once");
    assert!(r.host.preedit().is_empty() && !r.voice.active(), "the indicator is cleared and voice is idle");
    assert_eq!(r.host.pending_timers(), 0, "no timer is left behind");
    assert!(!r.voice.released(), "the later key release is not consumed");
}

// Cancel with no session: returns false, and the key is passed back to the application.
#[test]
fn cancel_without_session_is_not_consumed() {
    let r = rig();
    assert!(!r.voice.cancel(), "no session, nothing to cancel");
    assert_eq!(r.gw.count("SpeechCancel"), 0);
}

// The controller is destroyed before its events: the closure handed back by the event stream background task finds no controller and must be dropped, not draw UI or commit.
#[test]
fn destroyed_before_event() {
    let Rig { voice, session, host, gw } = rig();
    push_open_session(&gw, "core-gone");
    push_speech_press_ok(&gw);
    push_close_session(&gw);
    assert!(voice.pressed(), "press starts voice");
    // The final result does not check active: if the guard fails, a late text would be committed.
    gw.push_event(ev_final("不该出现的结果"));
    // Wait for the background task to hand the closure to the queue (without running it), then destroy the controller, then run it.
    std::thread::sleep(ms(500));
    drop(voice);
    let ran = host.drain();
    assert!(ran >= 2, "the status event and the final result were handed to the main thread before the controller was destroyed (ran {ran})");
    assert!(host.shown().is_empty() && host.commits().is_empty(), "the late event is dropped: nothing is drawn or committed");
    drop(session);
}

// Session sharing: the session voice opened is the same id that the pinyin side's GatewaySession user sees.
#[test]
fn shared_session() {
    let r = rig();
    push_open_session(&r.gw, "core-shared");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(!r.session.is_open(), "no session before the first use");
    assert!(r.voice.pressed(), "press starts voice");
    assert!(r.session.is_open() && r.session.id() == "core-shared", "voice opened the session that pinyin would share");
    assert!(r.session.ensure_open() && r.gw.count("OpenSession") == 1, "ensure_open reuses the open session");
    r.voice.released();
    r.voice.shutdown();
    r.session.close(false);
    assert!(!r.session.is_open(), "close forgets the session");
    assert!(r.gw.count("CloseSession") == 1 && r.gw.count("PinyinReset") == 0, "closing without a composition sends no PinyinReset");
}

// Session use rights: pinyin and voice each hold one; only the last to let go closes the session, and whichever lets go first must not close a session the other still uses.
#[test]
fn lease_shared() {
    {
        let r = rig();
        push_open_session(&r.gw, "core-lease-1");
        push_speech_press_ok(&r.gw);
        push_close_session(&r.gw);
        let pinyin = SessionLease::new(r.session.clone());
        pinyin.acquire();
        pinyin.acquire(); // idempotent
        assert_eq!(r.session.users(), 1, "acquiring twice counts once");
        assert!(r.voice.pressed(), "press starts voice");
        assert_eq!(r.session.users(), 2, "pinyin and voice both hold the session");
        r.voice.shutdown();
        assert!(r.session.is_open() && r.gw.count("CloseSession") == 0, "voice letting go keeps the session while pinyin still holds it");
        pinyin.reset();
        assert!(!r.session.is_open() && r.gw.count("CloseSession") == 1, "the last user to let go closes the session");
    }
    {
        let r = rig();
        push_open_session(&r.gw, "core-lease-2");
        push_speech_press_ok(&r.gw);
        push_close_session(&r.gw);
        let pinyin = SessionLease::new(r.session.clone());
        pinyin.acquire();
        assert!(r.voice.pressed(), "press starts voice (second order)");
        pinyin.reset();
        assert!(r.session.is_open() && r.gw.count("CloseSession") == 0, "pinyin letting go keeps the session while voice still holds it");
        r.voice.shutdown();
        assert!(!r.session.is_open() && r.gw.count("CloseSession") == 1, "voice, the last user, closes the session");
    }
}

// The voice in-progress flag is mirrored on the session; the pinyin side reads it.
#[test]
fn voice_active_mirror() {
    let r = rig();
    push_open_session(&r.gw, "core-mirror");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_speech_press_ok(&r.gw);
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(!r.session.voice_active(), "idle before the first press");
    assert!(r.voice.pressed(), "press starts voice");
    assert!(r.session.voice_active(), "the session shows voice as active");
    r.voice.released();
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()), "the segment ends");
    assert!(!r.session.voice_active(), "the session shows voice as idle after the segment ends");
    assert!(r.voice.pressed(), "a second press starts voice again");
    assert!(r.session.voice_active(), "active again");
    assert!(r.voice.cancel() && !r.session.voice_active(), "cancel clears the flag");
}

// The session is forgotten elsewhere and reopened (e.g. the pinyin side hit UNKNOWN_SESSION): voice's old event stream subscribed to a session that no longer exists, so it must be invalidated and reopened.
#[test]
fn stale_stream() {
    let r = rig();
    push_open_session(&r.gw, "core-A");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_open_session(&r.gw, "core-B");
    push_speech_press_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(r.voice.pressed(), "first press on session A");
    r.voice.released();
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()), "the first segment ends");
    assert_eq!(r.gw.count("SessionEvents"), 1, "one event stream so far");

    r.session.forget(); // forgotten elsewhere
    assert!(r.voice.pressed(), "press after the session was forgotten opens session B");
    assert_eq!(r.session.id(), "core-B", "the session is now B");
    assert_eq!(r.gw.count("SessionEvents"), 2, "the stale stream was replaced by a new one");
    let last_stream = r.gw.calls_of("SessionEvents").last().map(|c| c.session_id.clone()).unwrap_or_default();
    assert_eq!(last_stream, "core-B", "the new stream subscribes to session B");
    // All event streams of the fake Gateway share one queue: wait until the old stream's server handler sees the cancel and exits before pushing events,
    // otherwise the old stream may grab them (a property of the fake Gateway; the real Gateway separates events by session).
    std::thread::sleep(ms(300));
    r.gw.push_event(ev_final("乙会话的结果"));
    assert!(r.pump_until(|| !r.host.commits().is_empty()), "an event for session B reaches the controller");
}

// Events belonging to an old session (the session id has already changed) are dropped: a late event must not commit in the new session.
#[test]
fn event_for_another_session_is_dropped() {
    let r = rig();
    push_open_session(&r.gw, "core-X");
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed());
    r.gw.push_event(ev_final("迟到的"));
    std::thread::sleep(ms(300)); // let the background task hand the event to the queue (without running it)
    r.session.forget(); // the session id has now changed (to empty)
    r.host.drain();
    assert!(r.host.commits().is_empty(), "an event for a session that is gone is not committed");
}

// After pinyin redraws the panel, the short hint voice drew earlier is no longer valid: when its time comes it must not clear what pinyin just drew.
#[test]
fn hint_invalidated_by_pinyin() {
    let r = rig();
    push_open_session(&r.gw, "core-hint");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(r.voice.pressed(), "press starts voice");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    r.voice.released();
    r.gw.push_event(ev_no_speech());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(
        r.pump_until(|| r.host.preedit() == "没听清" && !r.voice.active()),
        "the hint is shown after a held press with no speech"
    );

    r.session.bump_panel_epoch(); // pinyin redrew the panel
    r.host.set_preedit("ni"); // composition drawn by pinyin
    r.host.fire_timers(HINT_DURATION);
    assert_eq!(r.host.preedit(), "ni", "the stale hint timer does not clear what pinyin drew");
}

// No helper process (pure preedit): level events are ignored, and the preedit does not change.
#[test]
fn level_without_helper() {
    let r = rig();
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    press_and_show(&r, "lvl-1");
    let drawn = r.host.shown().len();
    r.gw.push_event(ev_level(0.7));
    r.host.pump_for(ms(200));
    assert!(r.host.shown().len() == drawn && r.host.preedit() == "正在聆听...", "a level event does not redraw the preedit");
}

// Holding to speak with no speech: the "no speech" hint appears and clears itself when due; nothing is committed.
#[test]
fn no_speech_after_hold_shows_hint_then_clears() {
    let r = rig();
    push_open_session(&r.gw, "voice-s2");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(r.voice.pressed());
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "正在聆听...", "listening indicator appears while held");
    assert!(r.voice.released());
    r.gw.push_event(ev_no_speech());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(
        r.pump_until(|| r.host.preedit() == "没听清" && !r.voice.active()),
        "no-speech after a real hold shows the hint (not silence)"
    );
    r.host.fire_timers(HINT_DURATION);
    assert!(r.host.preedit().is_empty(), "the hint clears itself");
    assert!(r.host.commits().is_empty(), "no-speech commits nothing");
}

// The engine reports an error while holding to speak: the hint appears, not silence; ENDED does not wipe the hint.
#[test]
fn speech_error_event_shows_hint() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press_and_show(&r, "voice-s9");
    assert!(r.voice.released());
    r.gw.push_event(ev_error(ClientErrorCode::Internal));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(
        r.pump_until(|| r.host.preedit() == "语音识别失败" && !r.voice.active()),
        "a speech error shows the recognition-failed hint and ENDED does not wipe it"
    );
    assert!(r.host.commits().is_empty(), "speech error commits nothing");
    assert!(r.host.warning_contains("speech error code"), "the error code is logged");
}

// The engine reports capability unavailable: shows the "语音不可用" hint.
#[test]
fn speech_error_event_capability_unavailable() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press_and_show(&r, "voice-s9b");
    r.gw.push_event(ev_error(ClientErrorCode::CapabilityUnavailable));
    assert!(r.pump_until(|| r.host.preedit() == "语音不可用"), "capability unavailable shows the unavailable hint");
}

// Voice error is UNKNOWN_SESSION: forget the session; the next press reopens it and reopens the event stream.
#[test]
fn speech_error_unknown_session_forgets_the_session() {
    let r = rig();
    push_close_session(&r.gw);
    press_and_show(&r, "voice-gone");
    r.gw.push_event(ev_error(ClientErrorCode::UnknownSession));
    assert!(r.pump_until(|| !r.session.is_open()), "an UNKNOWN_SESSION error makes the controller forget the session");
}

// On press the Gateway says it does not know this session: close the stream, forget it, reopen, and retry once.
#[test]
fn press_unknown_session_reopens_and_retries_once() {
    let r = rig();
    push_open_session(&r.gw, "core-old");
    push_speech_press_err(&r.gw, ClientErrorCode::UnknownSession);
    push_open_session(&r.gw, "core-new");
    push_speech_press_ok(&r.gw);
    push_close_session(&r.gw);

    assert!(r.voice.pressed(), "the retry on a fresh session succeeds");
    assert_eq!(r.session.id(), "core-new");
    assert_eq!(r.gw.count("OpenSession"), 2);
    assert_eq!(r.gw.count("SpeechPress"), 2);
    assert_eq!(r.gw.count("SessionEvents"), 2, "the stream of the old session was replaced");
    assert_eq!(r.gw.calls_of("SessionEvents").last().unwrap().session_id, "core-new");
    assert_eq!(r.gw.count("CloseSession"), 0, "forget sends no CloseSession");
}

// Still failing after the retry: no more retries; the key is passed back to the application.
#[test]
fn press_unknown_session_twice_gives_up() {
    let r = rig();
    push_open_session(&r.gw, "core-old");
    push_speech_press_err(&r.gw, ClientErrorCode::UnknownSession);
    push_open_session(&r.gw, "core-new");
    push_speech_press_err(&r.gw, ClientErrorCode::UnknownSession);
    push_close_session(&r.gw);
    assert!(!r.voice.pressed());
    assert_eq!(r.gw.count("SpeechPress"), 2, "retried once only");
}

// On release the Gateway says it does not know the session: swallow the release, collapse the panel, forget the session; if the overlay was already drawn, give the "语音不可用" hint.
#[test]
fn release_unknown_session_shows_hint_if_shown() {
    let r = rig();
    push_speech_release_err(&r.gw, ClientErrorCode::UnknownSession);
    press_and_show(&r, "core-rel");
    assert!(r.voice.released(), "the release is consumed even when the Gateway refuses");
    assert!(!r.session.is_open(), "the session is forgotten");
    assert!(!r.voice.active());
    assert_eq!(r.host.preedit(), "语音不可用", "a panel that was drawn ends with the hint");
}

#[test]
fn release_unknown_session_tap_draws_nothing() {
    let r = rig();
    push_open_session(&r.gw, "core-rel2");
    push_speech_press_ok(&r.gw);
    push_speech_release_err(&r.gw, ClientErrorCode::UnknownSession);
    assert!(r.voice.pressed());
    assert!(r.voice.released());
    assert!(!r.voice.active());
    assert!(r.host.shown().is_empty(), "a tap that fails on release shows nothing");
}

// The event stream ends (Gateway disconnected): ends in place during a voice pass; if the overlay was drawn, give the "语音不可用" hint.
#[test]
fn stream_end_while_active_ends_the_segment() {
    let r = rig();
    push_close_session(&r.gw);
    press_and_show(&r, "core-end");
    r.gw.close_events();
    assert!(r.pump_until(|| !r.voice.active()), "the segment ends when the stream does");
    assert_eq!(r.host.preedit(), "语音不可用", "a drawn panel ends with the hint");
}

// An event with the same sequence number is handled only once; a smaller sequence number is ignored.
#[test]
fn duplicate_and_old_event_seq_are_ignored() {
    let r = rig();
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    press_and_show(&r, "core-seq");
    let mut a = ev_final("甲");
    a.seq = 100;
    let mut b = ev_final("乙");
    b.seq = 100;
    let mut c = ev_final("丙");
    c.seq = 99;
    let mut d = ev_final("丁");
    d.seq = 101;
    r.gw.push_event(a);
    r.gw.push_event(b);
    r.gw.push_event(c);
    r.gw.push_event(d);
    assert!(r.pump_until(|| r.host.commits().len() >= 2));
    r.host.pump_for(ms(200));
    assert_eq!(r.host.commits(), vec!["甲".to_string(), "丁".to_string()], "equal and older seqs are dropped");
}

// Empty final result: nothing is committed, and the panel is cleared.
#[test]
fn empty_final_result_commits_nothing() {
    let r = rig();
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    press_and_show(&r, "core-empty");
    r.gw.push_event(ev_final(""));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active() && r.host.preedit().is_empty()));
    assert!(r.host.commits().is_empty());
}

// Focus out (shutdown): stops the event stream and the timers, clears voice state, and lets go of the session; draws no UI and does not touch the preedit; events after the stream stopped no longer arrive.
#[test]
fn focus_out_stops_the_stream() {
    let r = rig();
    push_close_session(&r.gw);
    press_and_show(&r, "core-focus");
    let shown = r.host.shown().len();
    r.voice.shutdown();
    assert!(!r.voice.active() && !r.session.voice_active(), "voice is idle after shutdown");
    assert_eq!(r.host.pending_timers(), 0, "no timer is left behind");
    assert_eq!(r.gw.count("CloseSession"), 1, "the last user closes the session");
    assert!(!r.session.is_open());
    assert_eq!(r.host.preedit(), "正在聆听...", "shutdown does not touch the preedit (the application handles that)");
    assert_eq!(r.host.shown().len(), shown, "shutdown draws nothing");
    r.gw.push_event(ev_final("失焦之后的结果"));
    r.host.pump_for(ms(300));
    assert!(r.host.commits().is_empty(), "an event that arrives after focus-out is not committed");
    // Press again: reopen the session and the stream.
    push_open_session(&r.gw, "core-focus-2");
    push_speech_press_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed(), "the next press opens a fresh session");
    assert_eq!(r.gw.count("SessionEvents"), 2, "and a fresh event stream");
}

// The application reset the input box: cancel voice in progress (SpeechCancel) and leave the UI alone; do nothing when voice is not in progress.
#[test]
fn reset_by_application_cancels_voice() {
    let r = rig();
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    r.voice.reset_by_application();
    assert_eq!(r.gw.count("SpeechCancel"), 0, "nothing to cancel while idle");
    press_and_show(&r, "core-reset");
    r.voice.reset_by_application();
    assert_eq!(r.gw.count("SpeechCancel"), 1, "SpeechCancel is sent");
    assert!(!r.voice.active());
    r.voice.reset_by_application();
    assert_eq!(r.gw.count("SpeechCancel"), 1, "a second reset does nothing");
}

// The capability-state event when the stream opens: only logged (capability name and state name), draws nothing.
#[test]
fn status_event_is_logged_by_name_only() {
    let r = rig();
    push_open_session(&r.gw, "core-status");
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed());
    assert!(r.pump_until(|| r.host.infos.borrow().iter().any(|m| m.contains("capability CAPABILITY_PINYIN=SERVICE_STATE_AVAILABLE"))), "the initial status event is logged");
    assert!(r.host.shown().is_empty());
}

// A failed press holds nothing beyond the event stream: the session use right is still held by the controller after the failure, and only shutdown lets go.
#[test]
fn failed_press_keeps_the_lease_until_shutdown() {
    let r = rig();
    push_open_session(&r.gw, "core-lease-fail");
    push_speech_press_err(&r.gw, ClientErrorCode::CapabilityUnavailable);
    push_close_session(&r.gw);
    assert!(!r.voice.pressed());
    assert_eq!(r.session.users(), 1, "the lease was taken before the failing press");
    r.voice.shutdown();
    assert_eq!(r.session.users(), 0);
    assert_eq!(r.gw.count("CloseSession"), 1);
}

// Lets go of the session after a controller is destroyed (destruction = shutdown).
#[test]
fn drop_releases_the_session() {
    let Rig { voice, session, host: _host, gw } = rig();
    push_open_session(&gw, "core-drop");
    push_speech_press_ok(&gw);
    push_close_session(&gw);
    assert!(voice.pressed());
    drop(voice);
    assert!(!session.voice_active());
    assert_eq!(gw.count("CloseSession"), 1);
    let _ = VoiceController::new; // the type is still usable
}

// The event stream is ready before SpeechPress is sent: the Gateway registers SessionEvents first, then receives SpeechPress, so events pushed right after the press are not lost.
// Try several rounds: without the wait the order depends on thread speed, and a single round may be right by chance.
#[test]
fn event_stream_is_registered_before_speech_press() {
    for round in 0..8 {
        let r = rig();
        push_open_session(&r.gw, "core-order");
        push_speech_press_ok(&r.gw);
        push_close_session(&r.gw);
        assert!(r.voice.pressed(), "press starts voice (round {round})");
        let streams = r.calls_named("SessionEvents");
        let presses = r.calls_named("SpeechPress");
        assert!(streams.len() == 1 && presses.len() == 1, "one stream and one press (round {round})");
        assert!(streams[0].seq < presses[0].seq, "the event stream is registered before SpeechPress is sent (round {round})");
    }
}

// Time constants match C++: tap threshold 150 ms, hint 1500 ms, wait 500 ms for the event stream to be ready.
#[test]
fn timing_constants_match_the_cpp_values() {
    use pinshuo_frontend_core::voice::STREAM_READY_TIMEOUT;
    assert_eq!(VOICE_SHOW_DELAY, ms(150), "a hold shorter than 150 ms is a tap");
    assert_eq!(HINT_DURATION, ms(1500), "the short hint stays 1.5 s");
    assert_eq!(STREAM_READY_TIMEOUT, ms(500), "the event stream gets 500 ms to become ready");
    let r = rig();
    push_open_session(&r.gw, "core-delay");
    push_speech_press_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed());
    assert_eq!(r.host.fire_timers(ms(149)), 0, "nothing fires before 150 ms");
    assert!(r.host.preedit().is_empty(), "so nothing is drawn before 150 ms");
    assert_eq!(r.host.fire_timers(ms(150)), 1, "the delay timer fires at 150 ms");
}
