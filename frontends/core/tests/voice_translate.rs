//! Voice translation in the frontend core (decision 0066, plan step 5): the direction is sent with every press and re-read each time, a translation that did not happen is told once, and nothing about it
//! ever puts text in the log. The setting is `voice-translate` in the config directory (`pinshuo-config` reads it); the toolbar button writes the same file.
//!
//! The config directory is process-wide state, so the scenarios run in order inside one `#[test]`, as in `voice_engines.rs`.

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::fs;
use std::path::Path;

use pinshuo_frontend_core::voice::{HINT_DURATION, VOICE_SHOW_DELAY};
use pinshuo_proto::client as pb;
use voice_rig::*;

fn write(dir: &Path, name: &str, text: &str) {
    fs::write(dir.join(name), text).unwrap();
}

/// A failed press still sends a SpeechPress, so what each press carries can be read from three failed presses in a row.
fn press_and_release(r: &Rig) {
    r.voice.pressed();
    r.voice.released();
}

fn direction_of_press(r: &Rig, index: usize) -> String {
    r.calls_named("SpeechPress").get(index).map(|c| c.translate.clone()).unwrap_or_else(|| "<missing press>".into())
}

// C31: the press carries the direction from the setting; a change is read on the next press, and only then; off, a direction that left the list and junk all send nothing.
fn the_direction_is_sent_on_every_press_and_re_read_each_time(dir: &Path) {
    let r = Rig::new();
    push_open_session(&r.gw, "tr-direction");
    for _ in 0..6 {
        push_speech_press_err(&r.gw, pb::ClientErrorCode::CapabilityUnavailable);
    }
    push_close_session(&r.gw);

    press_and_release(&r);
    assert_eq!(direction_of_press(&r, 0), "", "no setting: translation is off");
    write(dir, "voice-translate", "zh-en\n");
    press_and_release(&r);
    assert_eq!(direction_of_press(&r, 1), "zh-en", "the next press carries the direction the toolbar wrote");
    assert_eq!(direction_of_press(&r, 0), "", "the press already sent keeps what it carried");
    write(dir, "voice-translate", "en-zh\n");
    press_and_release(&r);
    assert_eq!(direction_of_press(&r, 2), "en-zh", "a change between presses affects only the next press");
    write(dir, "voice-translate-directions", "zh-en\n");
    press_and_release(&r);
    assert_eq!(direction_of_press(&r, 3), "", "a direction that is no longer in the list counts as off");
    write(dir, "voice-translate-directions", "zh-en,en-zh\n");
    write(dir, "voice-translate", "klingon\n");
    press_and_release(&r);
    assert_eq!(direction_of_press(&r, 4), "", "junk in the file is off, and the press still goes through");
    write(dir, "voice-translate", "off\n");
    press_and_release(&r);
    assert_eq!(direction_of_press(&r, 5), "", "off sends nothing");
}

/// One held-and-released utterance whose final result arrives with `status`; returns the rig after the text was committed.
fn utterance_ending_as(session: &str, text: &str, status: pb::TranslationStatus) -> Rig {
    let r = Rig::new();
    push_open_session(&r.gw, session);
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed());
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(r.voice.released());
    r.gw.push_event(ev_final_translated(text, status));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()), "the text is committed");
    r
}

// C32: a translation that was asked for and did not happen is told once, as a word; the text that was committed is the one the Gateway sent.
fn a_translation_that_did_not_happen_is_told_once(dir: &Path) {
    write(dir, "voice-translate", "zh-en\n");
    for (status, hint) in [
        (pb::TranslationStatus::TimedOut, "未翻译:超时"),
        (pb::TranslationStatus::Failed, "未翻译:出错"),
        (pb::TranslationStatus::Skipped, "未翻译"),
    ] {
        let r = utterance_ending_as("tr-hint", "你好世界", status);
        assert_eq!(r.host.commits(), vec!["你好世界".to_string()], "the source text was committed ({status:?})");
        assert_eq!(r.host.preedit(), hint, "the person is told why it was not translated ({status:?})");
        r.host.fire_timers(HINT_DURATION);
        assert!(r.host.preedit().is_empty(), "the hint clears itself ({status:?})");
        assert_eq!(r.host.commits().len(), 1, "the hint is not a second commit ({status:?})");
        assert!(!r.host.log_contains("你好"), "no text in the log ({status:?})");
    }
}

// C33: a translation that worked, or was never asked for, or a status this frontend does not know says nothing.
fn nothing_is_said_when_nothing_went_wrong() {
    for status in [pb::TranslationStatus::Applied, pb::TranslationStatus::Unspecified] {
        let r = utterance_ending_as("tr-quiet", "hello world", status);
        assert_eq!(r.host.commits(), vec!["hello world".to_string()]);
        assert!(r.host.preedit().is_empty(), "no hint for {status:?}");
    }
    let r = Rig::new();
    push_open_session(&r.gw, "tr-unknown");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed());
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(r.voice.released());
    r.gw.push_event(pb::SessionEvent {
        seq: 0,
        event: Some(pb::session_event::Event::FinalResult(pb::SpeechFinal { text: "hello".into(), decision_seq: 0, translation: 99 })),
    });
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()));
    assert!(r.host.preedit().is_empty(), "an unknown status from a newer Gateway is ignored");
}

#[test]
fn voice_translation_in_the_frontend_core() {
    let config = tempfile::tempdir().unwrap();
    let dir = config.path().join("pinshuo");
    fs::create_dir_all(&dir).unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    std::env::remove_var("PINSHUO_SPEECH_ENGINES");

    the_direction_is_sent_on_every_press_and_re_read_each_time(&dir);
    fs::remove_file(dir.join("voice-translate")).ok();
    a_translation_that_did_not_happen_is_told_once(&dir);
    nothing_is_said_when_nothing_went_wrong();
}
