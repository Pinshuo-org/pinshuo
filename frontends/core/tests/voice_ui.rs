//! 语音视图(`VoiceView`)与界面辅助进程:面板画在辅助进程里还是预编辑里(决策 0005、0006)。
//! 对应 C++ `voice-core-harness.cpp` 的 ui-shown、ui-level、ui-failed、ui-timeout、ui-link-lost、ui-no-overlay、ui-preview、
//! ui-version-mismatch、ui-absent、ui-cancel、ui-hint、ui-owner-hide,以及 `voice-harness.cpp` 的 ui-panel、toolbar 的语音一侧。
//!
//! 辅助进程是 `tests/common/fake_helper.rs` 的真 tonic 服务端;Gateway 是真的 gRPC 假服务端;适配层是假的 `VoiceHost`。

mod common;
#[path = "common/fake_helper.rs"]
mod fake_helper;
#[path = "common/ui_rig.rs"]
mod ui_rig;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::sync::atomic::Ordering::SeqCst;
use std::sync::OnceLock;

use fake_helper::HelperReply;
use pinshuo_frontend_core::ui_client::SCENE_RESULT_TIMEOUT;
use pinshuo_frontend_core::voice::{HINT_DURATION, VOICE_SHOW_DELAY};
use pinshuo_proto::client as pb;
use pinshuo_proto::ui::{DisplayFailure, DisplayState, ExitStyle, VoiceOutcome};
use ui_rig::{RigOptions, UiRig};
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

fn rig_with(ui: &UiRig) -> Rig {
    isolate_config();
    Rig::with_ui(Some(ui.client().clone()))
}

fn wait_scenes(r: &Rig, ui: &UiRig, n: usize) -> bool {
    r.pump_until(|| ui.helper().scene_count() >= n)
}

/// 按下并等辅助进程连上、画出"正在聆听"、收到 SHOWN。返回时预编辑已收起。
fn start_shown(r: &Rig, ui: &UiRig) -> bool {
    push_open_session(&r.gw, "ui-1");
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_speech_cancel_ok(&r.gw);
    push_close_session(&r.gw);
    if !r.voice.pressed() {
        return false;
    }
    if !r.pump_until(|| ui.client().usable()) {
        return false;
    }
    r.host.fire_timers(VOICE_SHOW_DELAY);
    r.pump_until(|| r.host.preedit().is_empty() && ui.helper().scene_count() >= 1)
}

/// 辅助进程不会连上的几种情况共用的一段:按下、浮层延迟到点之后预编辑里是"正在聆听..."。
fn press_with(r: &Rig, id: &str) {
    push_open_session(&r.gw, id);
    push_speech_press_ok(&r.gw);
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed(), "press starts voice");
}

// 辅助进程确认显示后,语音面板只在辅助进程里:草稿、最终结果都不再占预编辑。
#[test]
fn ui_shown() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the helper connects, gets the listening scene and the preedit is withdrawn after SHOWN");
    assert_eq!(ui.helper().last_frontend_id(), "test", "the frontend id reaches the helper in FrontendHello");
    assert!(r.host.shown().is_empty(), "the preedit never showed the indicator: nothing is drawn while the first scene result is pending");
    let scenes = ui.helper().scenes();
    assert!(
        scenes[0].has_voice && scenes[0].phase == pb::SpeechPhase::Listening as i32 && scenes[0].seq == 1,
        "scene 1 is the listening voice panel"
    );

    assert!(r.voice.released(), "release is consumed");
    assert!(r.host.preedit().is_empty(), "the recognizing indicator does not touch the preedit while the helper shows the panel");
    assert!(
        wait_scenes(&r, &ui, 2) && ui.helper().scenes()[1].phase == pb::SpeechPhase::Recognizing as i32,
        "scene 2 is the recognizing panel"
    );

    r.gw.push_event(ev_phase(pb::SpeechPhase::Recognizing));
    r.gw.push_event(ev_draft("你好草稿"));
    assert!(r.pump_until(|| ui.helper().any_content_in("你好草稿")), "the draft goes to the helper");
    assert!(r.host.preedit().is_empty(), "the draft is not drawn into the preedit");
    r.host.set_preedit("别的输入法的预编辑"); // 辅助进程在显示时,预编辑归应用和别的输入法
    r.gw.push_event(ev_final("你好世界"));
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.host.commits().is_empty() && !r.voice.active()), "the final text is committed");
    assert!(
        r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| !s.has_voice && !s.has_card)),
        "a scene without any panel (hide) follows the final result"
    );
    // 结束前,辅助进程先拿到"草稿 + 最终文字"(它用两者做校验动画),再收到收起。
    let all = ui.helper().scenes();
    assert!(all.len() >= 2);
    let before_hide = &all[all.len() - 2];
    assert!(
        before_hide.has_voice
            && before_hide.phase == pb::SpeechPhase::Ended as i32
            && before_hide.outcome == VoiceOutcome::Final as i32
            && before_hide.draft == "你好草稿"
            && before_hide.final_text == "你好世界",
        "the helper gets an ENDED/FINAL panel with the last draft and the final text before the hide"
    );
    assert_eq!(all.last().unwrap().exit, ExitStyle::Linger as i32, "the hide after a final result lingers");
    assert!(
        r.host.preedit() == "别的输入法的预编辑" && r.host.shown().is_empty(),
        "voice never touched the preedit: another input method's preedit survives the whole segment"
    );
    assert!(!r.host.log_contains("你好"), "no recognized text in the log");
}

// 输入电平:Gateway 推来的电平只更新辅助进程面板的音量条;预编辑里没有音量条,所以不碰它。
// 电平只在按住时有效:松开(识别中)的面板不带电平,下一段从 0 开始。
#[test]
fn ui_level() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the panel is shown by the helper");
    assert_eq!(ui.helper().scenes()[0].level, 0.0, "the first scene starts at level 0 (no level event yet)");

    r.gw.push_event(ev_level(0.4));
    assert!(
        r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.level > 0.39)),
        "a level event reaches the helper panel as VoicePanel.level"
    );
    r.gw.push_event(ev_level(0.8));
    assert!(r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.level > 0.79)), "the next level updates the bar again");
    assert!(r.host.preedit().is_empty() && r.host.shown().is_empty(), "level updates never touch the preedit while the helper shows the panel");
    // 草稿到来时重画面板,音量条的值保留。
    r.gw.push_event(ev_draft("带音量的草稿"));
    assert!(r.pump_until(|| ui.helper().any_content_in("带音量的草稿")), "the draft reaches the helper");
    assert!(ui.helper().scenes().last().unwrap().level > 0.79, "the redraw keeps the current level");

    assert!(r.voice.released(), "release is consumed");
    assert!(
        r.pump_until(|| ui.helper().scenes().last().is_some_and(|s| s.phase == pb::SpeechPhase::Recognizing as i32)),
        "recognizing scene sent"
    );
    assert_eq!(ui.helper().scenes().last().unwrap().level, 0.0, "the recognizing panel carries no level");
    let before = ui.helper().scenes().len();
    r.gw.push_event(ev_level(0.6)); // 松开后迟到的电平:忽略
    r.host.pump_for(ms(200));
    assert_eq!(ui.helper().scenes().len(), before, "a late level event after release sends no scene");
}

// 辅助进程回 FAILED:系统界面(预编辑)继续显示,草稿也画在预编辑里。
#[test]
fn ui_failed() {
    let ui = UiRig::new();
    ui.helper().set_reply(HelperReply::Failed);
    let r = rig_with(&ui);
    press_with(&r, "ui-f");
    assert!(r.pump_until(|| ui.client().usable()), "the helper connects");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(wait_scenes(&r, &ui, 1), "the scene reaches the helper");
    r.host.pump_for(ms(300)); // 让 FAILED 回来
    assert_eq!(r.host.preedit(), "正在聆听...", "after FAILED the indicator stays in the preedit");
    assert!(r.host.warning_contains("not shown by helper"), "the fall-back is logged");
    r.gw.push_event(ev_draft("失败时的草稿"));
    assert!(r.pump_until(|| r.host.preedit() == "失败时的草稿"), "after FAILED the draft is drawn in the preedit");
}

// 已经显示后,新 Scene 在 200 毫秒内没有结果:预编辑立刻接手,画当前内容。
#[test]
fn ui_timeout() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the panel is shown by the helper");
    ui.helper().set_reply(HelperReply::Silent);
    r.gw.push_event(ev_draft("没人回话的草稿"));
    assert!(r.pump_until(|| ui.helper().any_content_in("没人回话的草稿")), "the draft scene reaches the silent helper");
    assert!(r.host.preedit().is_empty(), "inside the 200 ms the helper's panel is trusted: the preedit stays empty");
    assert!(r.host.pending_timers() >= 1, "a result timer is pending");
    r.host.fire_timers(SCENE_RESULT_TIMEOUT);
    assert_eq!(r.host.preedit(), "没人回话的草稿", "after the timeout the preedit takes over with the current draft");
    assert!(r.host.warning_contains("no scene result in time"), "the timeout is logged");
}

// 第一个 Scene 的回话迟到:200 毫秒内预编辑保持空(不闪);超时后预编辑接手,之后草稿接着画;SHOWN 迟到则收起。
#[test]
fn ui_first_scene_slow_reply_does_not_flash() {
    let ui = UiRig::new();
    ui.helper().set_reply(HelperReply::Silent);
    let r = rig_with(&ui);
    press_with(&r, "ui-s");
    assert!(r.pump_until(|| ui.client().usable()), "the helper connects");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(wait_scenes(&r, &ui, 1), "the scene reaches the silent helper");
    assert!(r.host.preedit().is_empty() && r.host.shown().is_empty(), "while the result is pending nothing is drawn into the preedit");
    r.host.fire_timers(SCENE_RESULT_TIMEOUT);
    assert_eq!(r.host.preedit(), "正在聆听...", "after the timeout the preedit takes over");
    r.gw.push_event(ev_draft("超时后的草稿"));
    assert!(r.pump_until(|| r.host.preedit() == "超时后的草稿"), "once fallen back, later updates keep drawing into the preedit");
    assert!(wait_scenes(&r, &ui, 2), "the draft scene reaches the helper");
    let latest = ui.helper().scenes().last().unwrap().seq;
    assert!(ui.helper().push_scene_result(latest, DisplayState::Shown, DisplayFailure::Unspecified));
    assert!(r.pump_until(|| r.host.preedit().is_empty()), "a late SHOWN withdraws the preedit");
}

// 旧 Scene 的结果不算数:只认最新那个 Scene 的 SceneResult。
#[test]
fn ui_old_scene_result_is_ignored() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the panel is shown by the helper");
    ui.helper().set_reply(HelperReply::Silent);
    r.gw.push_event(ev_draft("新草稿"));
    assert!(r.pump_until(|| ui.helper().scene_count() >= 2));
    let latest = ui.helper().scenes().last().unwrap().seq;
    assert!(latest >= 2);
    assert!(ui.helper().push_scene_result(latest - 1, DisplayState::Hidden, DisplayFailure::Unspecified));
    r.host.pump_for(ms(200));
    assert!(r.host.preedit().is_empty(), "a result for an older scene does not bring the preedit back");
    assert!(ui.helper().push_scene_result(latest, DisplayState::Failed, DisplayFailure::Unspecified));
    assert!(r.pump_until(|| r.host.preedit() == "新草稿"), "the latest scene's FAILED does");
}

// 辅助进程崩溃(流断开):预编辑立刻接手。
#[test]
fn ui_link_lost() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the panel is shown by the helper");
    r.gw.push_event(ev_draft("崩溃前的草稿"));
    assert!(r.pump_until(|| ui.helper().any_content_in("崩溃前的草稿")), "the draft reaches the helper");
    ui.helper().drop_stream();
    assert!(r.pump_until(|| r.host.preedit() == "崩溃前的草稿"), "when the stream drops the preedit takes over at once");
    assert!(!ui.client().usable(), "the client is no longer usable");
    assert!(r.host.log_contains("voice view helper unavailable"), "the loss is logged");
}

// 辅助进程没有覆盖层能力:不依赖它。预编辑照常画,一个 Scene 也不发。
#[test]
fn ui_no_overlay() {
    let ui = UiRig::new();
    ui.helper().overlay.store(false, SeqCst);
    let r = rig_with(&ui);
    press_with(&r, "ui-n");
    assert!(r.pump_until(|| ui.helper().hello_count() >= 1), "the client connects and says hello");
    r.host.pump_for(ms(300));
    assert!(!ui.client().usable(), "a helper that cannot overlay is not used");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "正在聆听...", "the preedit shows the panel as before");
    assert_eq!(ui.helper().scene_count(), 0, "no scene is sent to a helper that cannot overlay");
}

// 预览模式:辅助进程不能覆盖也发 Scene(开发用),但系统界面照旧,SHOWN 也不收预编辑。
#[test]
fn ui_preview() {
    let ui = UiRig::with(RigOptions { preview: true, ..Default::default() });
    ui.helper().overlay.store(false, SeqCst);
    let r = rig_with(&ui);
    press_with(&r, "ui-p");
    assert!(r.pump_until(|| ui.client().usable()), "preview mode uses a helper that cannot overlay");
    assert!(!ui.client().can_replace_system_ui(), "but it may not replace the system UI");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(wait_scenes(&r, &ui, 1), "the scene is sent");
    r.host.pump_for(ms(300));
    assert_eq!(r.host.preedit(), "正在聆听...", "SHOWN from a helper that cannot overlay does not withdraw the preedit");
}

// 版本不同:关流,退回预编辑。
#[test]
fn ui_version_mismatch() {
    let ui = UiRig::new();
    ui.helper().version.store(2, SeqCst);
    let r = rig_with(&ui);
    press_with(&r, "ui-v");
    assert!(r.pump_until(|| ui.helper().hello_count() >= 1), "the client says hello");
    r.host.pump_for(ms(300));
    assert!(!ui.client().usable(), "a helper with another protocol version is not used");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(r.host.preedit() == "正在聆听..." && ui.helper().scene_count() == 0, "the preedit shows the panel and no scene is sent");
}

// 辅助进程不在:就是没有这一层。
#[test]
fn ui_absent() {
    let ui = UiRig::absent();
    let r = rig_with(&ui);
    press_with(&r, "ui-a");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "正在聆听...", "the preedit shows the panel");
    assert!(r.voice.released(), "release is consumed");
    assert_eq!(r.host.preedit(), "正在识别...", "the recognizing indicator is in the preedit");
    assert!(!ui.client().usable(), "the client is not usable");
}

// 面板上的取消(鼠标)等同按 Esc:发 SpeechCancel,语音结束。
#[test]
fn ui_cancel() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the panel is shown by the helper");
    assert!(ui.helper().push_cancel(), "the helper sends CancelRequested");
    assert!(r.pump_until(|| r.gw.count("SpeechCancel") == 1), "SpeechCancel reaches the gateway");
    assert!(!r.voice.active(), "voice is no longer active");
    assert!(
        wait_scenes(&r, &ui, 2) && !ui.helper().scenes().last().unwrap().has_voice,
        "the panel is hidden"
    );
}

// 面板上的取消只在语音进行中有意义:空闲时辅助进程说取消,什么也不发。
#[test]
fn ui_cancel_when_idle_does_nothing() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui));
    assert!(r.voice.released());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active()));
    r.host.pump_for(ms(100));
    assert!(ui.helper().push_cancel());
    r.host.pump_for(ms(300));
    assert_eq!(r.gw.count("SpeechCancel"), 0, "no SpeechCancel while voice is idle");
}

// 短提示("没听清")是 ENDED 面板,outcome=NO_SPEECH;到时收起。
#[test]
fn ui_hint() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the panel is shown by the helper");
    r.voice.released();
    r.gw.push_event(ev_no_speech());
    r.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(r.pump_until(|| !r.voice.active() && ui.helper().scene_count() >= 3), "the hint scene is sent");
    let last = ui.helper().scenes().last().unwrap().clone();
    assert!(
        last.has_voice && last.phase == pb::SpeechPhase::Ended as i32 && last.outcome == VoiceOutcome::NoSpeech as i32,
        "the hint is an ENDED panel with outcome NO_SPEECH"
    );
    assert!(r.host.preedit().is_empty(), "the hint is not drawn in the preedit while the helper shows it");
    r.host.fire_timers(HINT_DURATION);
    assert!(
        wait_scenes(&r, &ui, 4) && !ui.helper().scenes().last().unwrap().has_voice,
        "the hint panel is hidden when the hint time is over"
    );
}

// 两个输入上下文共用一个辅助进程:先失焦那个的收起不能收掉后到那个的面板。
#[test]
fn ui_owner_hide() {
    let ui = UiRig::new();
    let a = rig_with(&ui);
    let b = rig_with(&ui);
    assert!(start_shown(&a, &ui), "context A shows its panel");
    push_open_session(&b.gw, "ui-b");
    push_speech_press_ok(&b.gw);
    push_close_session(&b.gw);
    assert!(b.voice.pressed(), "context B starts voice");
    b.host.fire_timers(VOICE_SHOW_DELAY);
    assert!(b.pump_until(|| ui.helper().scene_count() >= 2), "context B's panel reaches the helper");
    let before = ui.helper().scene_count();
    a.voice.shutdown(); // A 失焦
    a.host.pump_for(ms(300));
    assert_eq!(ui.helper().scene_count(), before, "A losing focus sends no hide while B owns the panel");
    assert!(ui.helper().scenes().last().unwrap().has_voice, "B's panel is still the last scene");
}

// 失焦(shutdown):辅助进程里的面板立刻收起(IMMEDIATE),预编辑不碰。
#[test]
fn ui_focus_out_hides_the_panel_immediately() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the panel is shown by the helper");
    r.voice.shutdown();
    assert!(wait_scenes(&r, &ui, 2), "a hide follows");
    let last = ui.helper().scenes().last().unwrap().clone();
    assert!(!last.has_voice && last.exit == ExitStyle::Immediate as i32, "the hide is immediate");
}

// 取消(Esc):辅助进程的面板立刻收起(IMMEDIATE)。
#[test]
fn ui_esc_hides_immediately() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    assert!(start_shown(&r, &ui), "the panel is shown by the helper");
    assert!(r.voice.cancel());
    assert!(wait_scenes(&r, &ui, 2));
    let last = ui.helper().scenes().last().unwrap().clone();
    assert!(!last.has_voice && last.exit == ExitStyle::Immediate as i32, "Esc hides the panel at once");
}

// 悬浮工具栏和设置入口(只有语音的引擎):激活时辅助进程收到 Toolbar active=true,停用时 false;设置入口发 OpenSettings。
#[test]
fn ui_toolbar_and_settings() {
    let ui = UiRig::new();
    let r = rig_with(&ui);
    r.voice.set_engine_active(true);
    assert!(
        r.pump_until(|| ui.helper().toolbars().last().is_some_and(|t| t.active)),
        "activating the engine makes the helper get Toolbar active=true (and starts the connection)"
    );
    r.voice.open_settings("voice");
    assert!(r.pump_until(|| !ui.helper().opened_settings().is_empty()), "the settings item sends OpenSettings");
    assert_eq!(ui.helper().opened_settings(), vec!["voice".to_string()], "with the voice page");
    r.voice.set_engine_active(false);
    assert!(r.pump_until(|| ui.helper().toolbars().last().is_some_and(|t| !t.active)), "deactivating sends Toolbar active=false");
    assert_eq!(ui.helper().scene_count(), 0, "none of this is a Scene");
}

// 没有辅助进程:工具栏和设置入口什么也不做(不崩溃,不连接)。
#[test]
fn toolbar_and_settings_without_helper_do_nothing() {
    isolate_config();
    let r = Rig::new();
    r.voice.set_engine_active(true);
    r.voice.open_settings("voice");
    r.voice.set_engine_active(false);
    r.host.pump_for(ms(50));
}
