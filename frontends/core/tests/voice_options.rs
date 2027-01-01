//! The switches after the commit button of the choice card (decision 0090). Its own file: it writes the voice-suffix settings.

mod common;
#[path = "common/fake_helper.rs"]
mod fake_helper;
#[path = "common/ui_rig.rs"]
mod ui_rig;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use pinshuo_proto::client as pb;
use pinshuo_proto::ui::{helper_message::Message, ChoicePicked};
use ui_rig::UiRig;
use voice_rig::*;

#[test]
fn what_was_switched_on_the_card_applies_to_that_sentence_only() {
    let config = tempfile::tempdir().unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    std::env::set_var("XDG_RUNTIME_DIR", config.path());
    std::env::remove_var("PINSHUO_SPEECH_ENGINES");
    let dir = config.path().join("pinshuo");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("voice-suffix-enabled"), "on\n").unwrap();
    std::fs::write(dir.join("voice-suffix-text"), "尾\n").unwrap();

    let ui = UiRig::new();
    let r = Rig::with_ui(Some(ui.client().clone()));
    r.begin_segment();
    push_choose_ok(&r.gw);
    r.start_choice(7, &two_items(), 0, 0);
    let mut choice_seq = 0;
    assert!(r.pump_until(|| {
        for s in ui.helper().scenes() {
            if s.has_choice {
                choice_seq = s.seq;
            }
        }
        choice_seq != 0
    }));
    let picked = ChoicePicked { scene_seq: choice_seq, index: 0, text: "你好".to_string(), suffix: Some(false), translate: Some(true), forks: Vec::new() };
    assert!(ui.helper().push_message(Message::ChoicePicked(picked)));
    assert!(r.pump_until(|| r.calls_named("SpeechChoose").len() == 1));
    // Translation was off for the utterance: switching it on asks for the first listed direction.
    assert_eq!(r.calls_named("SpeechChoose")[0].translate_override.as_deref(), Some("zh-en"));
    assert_eq!(r.calls_named("SpeechChoose")[0].action, pb::ChooseAction::Confirm as i32);
    r.gw.push_event(ev_final("你好"));
    assert!(r.pump_until(|| r.host.commits() == vec!["你好".to_string()]), "no suffix for this sentence");
}
