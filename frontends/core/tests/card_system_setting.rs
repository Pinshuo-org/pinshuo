//! The effect of the "candidate window style" setting (`candidate-ui` file) on the candidate card. Corresponds to card-system-setting in C++ `voice-core-harness.cpp`.
//!
//! A separate test file: it changes the process environment (`XDG_CONFIG_HOME`), so it cannot run in parallel with other tests. The file has one `#[test]` that goes through the setting values in order.

#[path = "common/fake_helper.rs"]
mod fake_helper;
#[path = "common/ui_rig.rs"]
mod ui_rig;

use std::rc::Rc;

use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::types::{CandidatePageView, CaretRect, PinyinView};

use ui_rig::{ms, TestHost, UiRig, WAIT};

const CARET: CaretRect = CaretRect { x: 100.0, y: 200.0, width: 2.0, height: 20.0 };

fn composing() -> PinyinView {
    PinyinView {
        composing: true,
        preedit: "ni".into(),
        cursor: 2,
        page: CandidatePageView { snapshot: 1, page_count: 1, page_size: 5, total: 2, texts: vec!["你".into(), "尼".into()], ..Default::default() },
        system_ui: true,
        segments: vec![],
    }
}

#[test]
fn the_system_setting_turns_the_card_off_and_is_reread_on_every_send() {
    let config = tempfile::tempdir().unwrap();
    let pinshuo_dir = config.path().join("pinshuo");
    std::fs::create_dir_all(&pinshuo_dir).unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    let setting = pinshuo_dir.join("candidate-ui");

    let rig = UiRig::new();
    let host = TestHost::new();
    let card = CardView::new(host.clone() as Rc<dyn pinshuo_frontend_core::host::UiHost>, Some(rig.client().clone()), || {});
    rig.client().warm_up();
    assert!(host.pump_until(|| rig.client().usable(), WAIT), "the helper connects");

    // Set to system: no card is sent, and no position either.
    std::fs::write(&setting, "system\n").unwrap();
    card.show(&composing(), "", Some(CARET));
    host.pump_for(ms(300));
    assert!(rig.helper().scene_count() == 0 && rig.helper().placements().is_empty(), "with candidate-ui=system no card and no placement is sent");
    assert!(!card.helper_showing(), "the system candidates are drawn");

    // Changed back to custom: no restart needed, the next key press sends it.
    std::fs::write(&setting, "custom\n").unwrap();
    card.show(&composing(), "", Some(CARET));
    assert!(host.pump_until(|| rig.helper().scene_count() >= 1 && card.helper_showing(), WAIT), "changing the setting back takes effect on the next key");

    // Unrecognized values, empty files and no file all count as custom; only when the first word is exactly system does it count as system.
    for (text, custom) in [("", true), ("garbage\n", true), ("System\n", true), ("\n system\n", true), ("system extra\n", false)] {
        std::fs::write(&setting, text).unwrap();
        let before = rig.helper().scene_count();
        card.end_run(true);
        host.pump_for(ms(100));
        let after_end = rig.helper().scene_count();
        card.show(&composing(), "", Some(CARET));
        host.pump_for(ms(300));
        let sent = rig.helper().scene_count() > after_end;
        // "\n system\n": the first line is empty; C++ also looks only at the first line, so it is treated as custom.
        assert_eq!(sent, custom, "candidate-ui={text:?}: card sent = {custom} (scenes before {before})");
    }
    std::fs::remove_file(&setting).unwrap();
    card.end_run(true);
    host.pump_for(ms(100));
    let before = rig.helper().scene_count();
    card.show(&composing(), "", Some(CARET));
    assert!(host.pump_until(|| rig.helper().scene_count() > before, WAIT), "no setting file means custom");
}
