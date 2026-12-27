//! Release-key continuous voice input (decision 0078): one controller for the process, committing into whichever input context has focus.

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::rc::Rc;
use std::sync::OnceLock;

use pinshuo_frontend_core::dictation::DictationController;
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::voice::VoiceHost;
use pinshuo_proto::client as pb;
use pinshuo_proto::client::session_event::Event;

use common::fake_gateway::FakeGateway;
use common::host::client_for;
use voice_rig::*;

fn isolate_config() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("pinshuo");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("voice-suffix-enabled"), "on").unwrap();
        std::fs::write(config.join("voice-suffix-text"), "voice").unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        std::env::set_var("XDG_RUNTIME_DIR", dir.path());
        std::env::remove_var("PINSHUO_SPEECH_ENGINES");
        std::env::remove_var("PINSHUO_SPEECH_ENGINES_CONTINUOUS");
        dir
    });
}

struct Rig {
    dictation: DictationController,
    /// Timers, the main-thread queue and logs of the process-wide side.
    base: Rc<VoiceTestHost>,
    /// Two input contexts.
    first: Rc<VoiceTestHost>,
    second: Rc<VoiceTestHost>,
    gw: FakeGateway,
}

impl Rig {
    fn new() -> Rig {
        isolate_config();
        let gw = FakeGateway::start_loopback().expect("fake gateway");
        let base = VoiceTestHost::new();
        let dictation = DictationController::new(client_for(gw.target(), ms(700)), base.clone() as Rc<dyn UiHost>, None);
        let rig = Rig { dictation, base, first: VoiceTestHost::new(), second: VoiceTestHost::new(), gw };
        rig.focus(&rig.first, 1);
        rig
    }

    fn focus(&self, field: &Rc<VoiceTestHost>, key: usize) {
        let host: Rc<dyn VoiceHost> = field.clone();
        self.dictation.focus(key, &host);
    }

    fn start(&self) {
        push_open_session(&self.gw, "dictation-1");
        push_speech_press_ok(&self.gw);
        self.dictation.toggle();
        assert!(self.dictation.wanted());
    }

    fn event(&self, event: Event) {
        self.gw.push_event(pb::SessionEvent { seq: 0, event: Some(event) });
    }

    /// Runs queued events and due timers until `pred` holds.
    fn until(&self, mut pred: impl FnMut() -> bool) -> bool {
        let base = self.base.clone();
        self.base.pump_until(
            || {
                if pred() {
                    return true;
                }
                base.fire_timers(ms(100)); // the tick
                pred()
            },
            WAIT,
        )
    }

    fn stop(&self) {
        push_speech_release_ok(&self.gw);
        push_close_session(&self.gw);
        self.dictation.toggle();
        assert!(!self.dictation.wanted());
    }
}

#[test]
fn sentences_are_committed_as_they_arrive_and_the_suffix_once_at_the_end() {
    let r = Rig::new();
    r.start();
    let presses = r.gw.calls_of("SpeechPress");
    assert_eq!(presses.len(), 1);
    assert!(presses[0].continuous);

    r.event(Event::FinalResult(pb::SpeechFinal { text: "one".into(), decision_seq: 0, translation: 0 }));
    assert!(r.until(|| r.first.commits() == ["one"]));
    r.event(Event::FinalResult(pb::SpeechFinal { text: "two".into(), decision_seq: 0, translation: 0 }));
    assert!(r.until(|| r.first.commits() == ["one", "two"]));
    assert!(r.gw.calls_of("SpeechRelease").is_empty(), "a sentence does not end the recording");

    r.stop();
    assert_eq!(r.gw.calls_of("SpeechRelease").len(), 1);
    r.event(Event::FinalResult(pb::SpeechFinal { text: "three".into(), decision_seq: 0, translation: 0 }));
    r.event(Event::SpeechPhase(pb::SpeechPhase::Ended as i32));
    assert!(r.until(|| r.first.commits() == ["one", "two", "three", "（voice）"]), "{:?}", r.first.commits());
    assert!(r.until(|| r.gw.calls_of("CloseSession").len() == 1));
    assert!(!r.dictation.busy());
    assert!(r.first.preedit().is_empty());
}

#[test]
fn text_follows_the_focus() {
    let r = Rig::new();
    r.start();
    r.dictation.blur(1);
    r.event(Event::FinalResult(pb::SpeechFinal { text: "waiting".into(), decision_seq: 0, translation: 0 }));
    r.base.pump_for(ms(200));
    assert!(r.first.commits().is_empty(), "nothing has focus");
    r.focus(&r.second, 2);
    assert_eq!(r.second.commits(), ["waiting"]);
    assert!(r.first.commits().is_empty());
}

#[test]
fn a_sensitive_field_pauses_the_recording_and_gets_nothing() {
    let r = Rig::new();
    r.start();
    r.second.field_kind.set(pb::InputFieldKind::Sensitive);
    push_speech_release_ok(&r.gw);
    r.focus(&r.second, 2);
    assert_eq!(r.gw.calls_of("SpeechRelease").len(), 1, "recording stops at once");
    r.event(Event::FinalResult(pb::SpeechFinal { text: "before".into(), decision_seq: 0, translation: 0 }));
    r.event(Event::SpeechPhase(pb::SpeechPhase::Ended as i32));
    r.base.pump_for(ms(200));
    r.base.fire_timers(ms(100));
    assert!(r.second.commits().is_empty());
    assert!(r.second.shown().is_empty(), "nothing is drawn into a password field");
    assert!(r.dictation.wanted());

    push_speech_press_ok(&r.gw);
    r.focus(&r.first, 1);
    assert_eq!(r.first.commits(), ["before"]);
    assert_eq!(r.gw.calls_of("SpeechPress").len(), 2, "recording starts again");
}

#[test]
fn sentences_wait_for_pinyin() {
    let r = Rig::new();
    r.start();
    r.first.composing.set(true);
    r.event(Event::FinalResult(pb::SpeechFinal { text: "later".into(), decision_seq: 0, translation: 0 }));
    r.base.pump_for(ms(200));
    r.base.fire_timers(ms(100));
    assert!(r.first.commits().is_empty());
    r.first.composing.set(false);
    assert!(r.until(|| r.first.commits() == ["later"]));
}

#[test]
fn a_recording_the_gateway_ends_is_switched_off() {
    let r = Rig::new();
    r.start();
    r.event(Event::SpeechPhase(pb::SpeechPhase::Ended as i32));
    assert!(r.until(|| !r.dictation.wanted()));
    assert_eq!(r.gw.calls_of("SpeechPress").len(), 1, "not restarted");
}

#[test]
fn stop_keys_apply_only_while_it_records_into_an_ordinary_field_with_no_pinyin() {
    let r = Rig::new();
    assert!(!r.dictation.takes_stop_keys(), "off");
    r.dictation.stop();
    assert!(!r.dictation.wanted(), "stopping never starts it");
    r.start();
    assert!(r.dictation.takes_stop_keys());
    r.first.composing.set(true);
    assert!(!r.dictation.takes_stop_keys(), "the key belongs to the composition");
    r.first.composing.set(false);
    r.first.field_kind.set(pb::InputFieldKind::Sensitive);
    assert!(!r.dictation.takes_stop_keys(), "Return submits the password");
    r.first.field_kind.set(pb::InputFieldKind::Unspecified);
    push_speech_release_ok(&r.gw);
    r.dictation.stop();
    assert!(!r.dictation.wanted());
    assert!(!r.dictation.takes_stop_keys());
    assert_eq!(r.gw.calls_of("SpeechRelease").len(), 1);
}

#[test]
fn it_is_refused_in_a_sensitive_field() {
    let r = Rig::new();
    r.first.field_kind.set(pb::InputFieldKind::Sensitive);
    r.dictation.toggle();
    assert!(!r.dictation.wanted());
    assert!(r.gw.calls_of("SpeechPress").is_empty());
}

#[test]
fn silence_ends_it_after_the_timeout_and_speaking_starts_the_countdown_over() {
    // The config directory is shared by the tests of this file; the others end long before 10 s.
    let r = Rig::new();
    let config = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("pinshuo");
    std::fs::write(config.join("voice-idle-timeout"), "10").unwrap();
    r.start();
    std::fs::remove_file(config.join("voice-idle-timeout")).unwrap();

    r.event(Event::Dictation(pb::SpeechDictation { hearing: true, ..Default::default() }));
    r.base.pump_for(ms(200));
    std::thread::sleep(ms(10_500));
    r.base.fire_timers(ms(100));
    assert!(r.dictation.wanted(), "somebody is speaking");

    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    r.event(Event::Dictation(pb::SpeechDictation::default()));
    r.base.pump_for(ms(200));
    std::thread::sleep(ms(8_000));
    r.base.fire_timers(ms(100));
    assert!(r.dictation.wanted(), "not yet");
    std::thread::sleep(ms(2_500));
    assert!(r.until(|| !r.dictation.wanted()));
    assert_eq!(r.gw.calls_of("SpeechRelease").len(), 1);
}

#[test]
fn continuous_recording_asks_for_its_own_engines() {
    let r = Rig::new();
    let config = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("pinshuo");
    std::fs::write(config.join("speech-engines-continuous"), "sensevoice,azure\n").unwrap();
    r.start();
    assert!(r.until(|| !r.gw.calls_of("SpeechPress").is_empty()));
    std::fs::remove_file(config.join("speech-engines-continuous")).unwrap();
    assert_eq!(r.gw.calls_of("SpeechPress")[0].speech_engines, ["sensevoice", "azure"]);
}
