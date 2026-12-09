//! 设置项"候选窗样式"(`candidate-ui` 文件)对候选卡片的影响。对应 C++ `voice-core-harness.cpp` 的 card-system-setting。
//!
//! 单独一个测试文件:要改进程环境(`XDG_CONFIG_HOME`),不能和别的测试并行。文件里只有一个 `#[test]`,按顺序走完各种设置值。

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

    // 设置为 system:不发卡片,也不发位置。
    std::fs::write(&setting, "system\n").unwrap();
    card.show(&composing(), "", Some(CARET));
    host.pump_for(ms(300));
    assert!(rig.helper().scene_count() == 0 && rig.helper().placements().is_empty(), "with candidate-ui=system no card and no placement is sent");
    assert!(!card.helper_showing(), "the system candidates are drawn");

    // 改回 custom:不用重启,下一次按键就发。
    std::fs::write(&setting, "custom\n").unwrap();
    card.show(&composing(), "", Some(CARET));
    assert!(host.pump_until(|| rig.helper().scene_count() >= 1 && card.helper_showing(), WAIT), "changing the setting back takes effect on the next key");

    // 认不出的值、空文件、没有文件:都当 custom;只有第一个词恰好是 system 才算系统。
    for (text, custom) in [("", true), ("garbage\n", true), ("System\n", true), ("\n system\n", true), ("system extra\n", false)] {
        std::fs::write(&setting, text).unwrap();
        let before = rig.helper().scene_count();
        card.end_run(true);
        host.pump_for(ms(100));
        let after_end = rig.helper().scene_count();
        card.show(&composing(), "", Some(CARET));
        host.pump_for(ms(300));
        let sent = rig.helper().scene_count() > after_end;
        // "\n system\n":第一行是空的,C++ 也只看第一行,所以按 custom 处理。
        assert_eq!(sent, custom, "candidate-ui={text:?}: card sent = {custom} (scenes before {before})");
    }
    std::fs::remove_file(&setting).unwrap();
    card.end_run(true);
    host.pump_for(ms(100));
    let before = rig.helper().scene_count();
    card.show(&composing(), "", Some(CARET));
    assert!(host.pump_until(|| rig.helper().scene_count() > before, WAIT), "no setting file means custom");
}
