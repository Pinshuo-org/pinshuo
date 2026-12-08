//! 语音核心(`VoiceController` + `GatewaySession`)的测试,不含任何输入法框架,也没有界面辅助进程(纯预编辑)。
//! 对应 C++ `voice-core-harness.cpp` 的 hold-release、tap、composing-blocks、press-fails、cancel-esc、destroyed-before-event、
//! shared-session、lease-shared、voice-active-mirror、stale-stream、hint-invalidated-by-pinyin、level-no-helper,
//! 以及 `frontends/fcitx5/tests/voice-harness.cpp` 里与框架无关的部分:no-speech、speech-error、speech-error-tap、
//! speech-error-event、focus-out(shutdown)停流等。
//!
//! 适配层是假的 `VoiceHost`(预编辑记在内存里,定时器由测试手动触发,"主线程"是测试自己的队列);Gateway 是真的 gRPC 假服务端,
//! 所以走的是和插件一样的 `SessionEvents` 流和同步调用。

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::sync::OnceLock;

use pinshuo_frontend_core::session::SessionLease;
use pinshuo_frontend_core::voice::{VoiceController, HINT_DURATION, VOICE_SHOW_DELAY};
use pinshuo_proto::client as pb;
use pinshuo_proto::client::ClientErrorCode;
use voice_rig::*;

/// 整个测试进程用一个空的配置目录:引擎偏好(`speech-engines`)每次按下都重读,
/// 不能让开发机上 `~/.config/pinshuo/speech-engines` 影响 `SpeechPress` 的断言。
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

/// 按下并让浮层出现(过了延迟),预编辑里是"正在聆听..."。
fn press_and_show(r: &Rig, id: &str) {
    push_open_session(&r.gw, id);
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed(), "press starts voice");
    r.host.fire_timers(VOICE_SHOW_DELAY);
    assert_eq!(r.host.preedit(), "正在聆听...", "the listening indicator is drawn once the delay is over");
}

// 按住、松开、草稿、最终结果:和 fcitx5 的 hold-release 同一条路径,但没有 fcitx5。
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

// 点按:录音请求照发,但一个字都不能闪出来,定时器被取消。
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

// 点按的另一种收尾:Gateway 的 LISTENING、识别阶段事件迟到,也不能让浮层闪出来(浮层只由延迟定时器或草稿决定)。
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

// 拼音有组合时,语音键不处理,也不发 SpeechPress。
#[test]
fn composing_blocks() {
    let r = rig();
    r.host.composing.set(true);
    assert!(!r.voice.pressed(), "the key goes back to the application while pinyin is composing");
    assert!(r.gw.count("SpeechPress") == 0 && r.gw.count("OpenSession") == 0, "no request is sent while composing");
    assert!(!r.voice.released(), "and the release is not consumed either");
}

// 按下之后、延迟到点之前拼音开始组合:浮层不画(预编辑归拼音)。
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

// SpeechPress 失败:键交还应用;按住超过延迟才提示;点按不提示;提示后自行清除。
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

// 语音不可用时点按(比如打大写):不能出任何提示。松开之后再按是新的一次按下,会重试。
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

// Gateway 拒绝:拼音有组合(PINYIN_COMPOSING,本地的标志与 Gateway 不同步时)或语音已在进行(SPEECH_IN_PROGRESS):
// 键交还应用,不进入语音状态,日志里只有方法名和错误码。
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

// Esc 取消:发 SpeechCancel,清掉界面,之后不再画任何东西。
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

// 没有会话时取消:返回假,键交还应用。
#[test]
fn cancel_without_session_is_not_consumed() {
    let r = rig();
    assert!(!r.voice.cancel(), "no session, nothing to cancel");
    assert_eq!(r.gw.count("SpeechCancel"), 0);
}

// 控制器先于它的事件销毁:事件流的后台任务交回的闭包找不到控制器,必须丢弃,不能再画界面或上屏。
#[test]
fn destroyed_before_event() {
    let Rig { voice, session, host, gw } = rig();
    push_open_session(&gw, "core-gone");
    push_speech_press_ok(&gw);
    push_close_session(&gw);
    assert!(voice.pressed(), "press starts voice");
    // 最终结果不看 active:保护失效时,迟到的文字会被上屏。
    gw.push_event(ev_final("不该出现的结果"));
    // 等后台任务把闭包交到队列里(不执行),然后销毁控制器,再执行。
    std::thread::sleep(ms(500));
    drop(voice);
    let ran = host.drain();
    assert!(ran >= 2, "the status event and the final result were handed to the main thread before the controller was destroyed (ran {ran})");
    assert!(host.shown().is_empty() && host.commits().is_empty(), "the late event is dropped: nothing is drawn or committed");
    drop(session);
}

// 会话共享:语音打开的会话,拼音一侧的 GatewaySession 用户看到的是同一个 id。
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

// 会话的使用权:拼音和语音各占一份,最后一个放手的才关闭会话,先放手的不能把另一个脚下的会话关掉。
#[test]
fn lease_shared() {
    {
        let r = rig();
        push_open_session(&r.gw, "core-lease-1");
        push_speech_press_ok(&r.gw);
        push_close_session(&r.gw);
        let pinyin = SessionLease::new(r.session.clone());
        pinyin.acquire();
        pinyin.acquire(); // 幂等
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

// 语音进行中的标志镜像在会话上,拼音一侧读它。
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

// 会话在别处被遗忘并重开(例如拼音一侧遇到 UNKNOWN_SESSION):语音的旧事件流订阅的是不存在的会话,必须作废重开。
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

    r.session.forget(); // 别处遗忘了会话
    assert!(r.voice.pressed(), "press after the session was forgotten opens session B");
    assert_eq!(r.session.id(), "core-B", "the session is now B");
    assert_eq!(r.gw.count("SessionEvents"), 2, "the stale stream was replaced by a new one");
    let last_stream = r.gw.calls_of("SessionEvents").last().map(|c| c.session_id.clone()).unwrap_or_default();
    assert_eq!(last_stream, "core-B", "the new stream subscribes to session B");
    // 假 Gateway 的所有事件流共用一个队列:等旧流的服务端处理函数发现取消并退出,再推事件,
    // 否则旧流可能抢走它(这是假 Gateway 的特性,真 Gateway 的事件按会话分开)。
    std::thread::sleep(ms(300));
    r.gw.push_event(ev_final("乙会话的结果"));
    assert!(r.pump_until(|| !r.host.commits().is_empty()), "an event for session B reaches the controller");
}

// 事件属于旧会话(会话 id 已经变了)时丢弃:迟到的事件不能在新会话里上屏。
#[test]
fn event_for_another_session_is_dropped() {
    let r = rig();
    push_open_session(&r.gw, "core-X");
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed());
    r.gw.push_event(ev_final("迟到的"));
    std::thread::sleep(ms(300)); // 让后台任务把事件交到队列里(不执行)
    r.session.forget(); // 之后会话 id 变了(空)
    r.host.drain();
    assert!(r.host.commits().is_empty(), "an event for a session that is gone is not committed");
}

// 拼音重画过面板后,语音之前画的短提示不再有效:到时不能把拼音刚画的东西清掉。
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

    r.session.bump_panel_epoch(); // 拼音重画了面板
    r.host.set_preedit("ni"); // 拼音画的组合
    r.host.fire_timers(HINT_DURATION);
    assert_eq!(r.host.preedit(), "ni", "the stale hint timer does not clear what pinyin drew");
}

// 没有辅助进程(纯预编辑):电平事件被忽略,预编辑不变。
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

// 按住说话之后没有语音:出"没听清"提示,到时自己清除;不上屏。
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
    assert!(r.pump_until(|| r.host.preedit() == "没听清"), "no-speech after a real hold shows the hint (not silence)");
    r.host.fire_timers(HINT_DURATION);
    assert!(r.host.preedit().is_empty(), "the hint clears itself");
    assert!(r.host.commits().is_empty(), "no-speech commits nothing");
}

// 按住说话期间引擎报错:提示出来,不是静默;ENDED 不抹掉提示。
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
        "a speech error shows the hint 语音识别失败 and ENDED does not wipe it"
    );
    assert!(r.host.commits().is_empty(), "speech error commits nothing");
    assert!(r.host.warning_contains("speech error code"), "the error code is logged");
}

// 引擎报告能力不可用:提示"语音不可用"。
#[test]
fn speech_error_event_capability_unavailable() {
    let r = rig();
    push_speech_release_ok(&r.gw);
    push_close_session(&r.gw);
    press_and_show(&r, "voice-s9b");
    r.gw.push_event(ev_error(ClientErrorCode::CapabilityUnavailable));
    assert!(r.pump_until(|| r.host.preedit() == "语音不可用"), "capability unavailable shows 语音不可用");
}

// 语音错误是 UNKNOWN_SESSION:忘掉会话,下一次按下重新打开并重开事件流。
#[test]
fn speech_error_unknown_session_forgets_the_session() {
    let r = rig();
    push_close_session(&r.gw);
    press_and_show(&r, "voice-gone");
    r.gw.push_event(ev_error(ClientErrorCode::UnknownSession));
    assert!(r.pump_until(|| !r.session.is_open()), "an UNKNOWN_SESSION error makes the controller forget the session");
}

// 按下时 Gateway 说不认识这个会话:关流、忘掉、重开、重试一次。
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

// 重试之后仍然失败:不再重试,键交还应用。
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

// 松开时 Gateway 说不认识会话:吞掉抬起,面板收起,忘掉会话;浮层已经画过就给"语音不可用"提示。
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

// 事件流结束(Gateway 断开):语音段中就地结束;画过浮层给"语音不可用"。
#[test]
fn stream_end_while_active_ends_the_segment() {
    let r = rig();
    push_close_session(&r.gw);
    press_and_show(&r, "core-end");
    r.gw.close_events();
    assert!(r.pump_until(|| !r.voice.active()), "the segment ends when the stream does");
    assert_eq!(r.host.preedit(), "语音不可用", "a drawn panel ends with the hint");
}

// 同一个序号的事件只处理一次;更小的序号忽略。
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

// 空的最终结果:不上屏,面板清掉。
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

// 失焦(shutdown):停掉事件流和定时器,清掉语音状态,放手会话;不画任何界面,预编辑也不碰;流停了之后的事件不再到达。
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
    // 再按一次:重新开会话、重新开流。
    push_open_session(&r.gw, "core-focus-2");
    push_speech_press_ok(&r.gw);
    push_close_session(&r.gw);
    assert!(r.voice.pressed(), "the next press opens a fresh session");
    assert_eq!(r.gw.count("SessionEvents"), 2, "and a fresh event stream");
}

// 应用重置了输入框:语音中就取消语音(SpeechCancel),界面不动;不在语音中什么也不做。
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

// 开流时的能力状态事件:只记日志(能力名和状态名),不画任何东西。
#[test]
fn status_event_is_logged_by_name_only() {
    let r = rig();
    push_open_session(&r.gw, "core-status");
    push_speech_press_ok(&r.gw);
    assert!(r.voice.pressed());
    assert!(r.pump_until(|| r.host.infos.borrow().iter().any(|m| m.contains("capability CAPABILITY_PINYIN=SERVICE_STATE_AVAILABLE"))), "the initial status event is logged");
    assert!(r.host.shown().is_empty());
}

// 失败的按下不占用事件流之外的东西:会话使用权在失败后仍由控制器持有,shutdown 才放手。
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

// 一个控制器销毁后放手会话(析构 = shutdown)。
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
    let _ = VoiceController::new; // 类型仍可用
}

// 事件流先就绪再发 SpeechPress:Gateway 先登记了 SessionEvents,之后才收到 SpeechPress,所以按下之后马上推的事件不会丢。
// 多试几轮:去掉等待之后顺序取决于线程的快慢,一轮可能碰巧是对的。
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

// 时间常量与 C++ 一致:点按阈值 150 毫秒、提示 1500 毫秒、等事件流就绪 500 毫秒。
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
