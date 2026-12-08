//! 语音和拼音共用一个会话、互相排斥(决策 0007):真的 `PinyinController` 和真的 `VoiceController` 接在同一个 `GatewaySession` 上。
//! 对应 C++ `voice-harness.cpp` 里与框架无关的"拼音与语音互斥、共用会话、组合丢失"部分;
//! 单独一侧的行为分别在 `voice_core.rs` 和 `pinyin_scenarios.rs`。

mod common;
#[path = "common/voice_rig.rs"]
mod voice_rig;

use std::sync::OnceLock;

use pinshuo_frontend_core::pinyin::PinyinController;
use pinshuo_frontend_core::voice::HINT_DURATION;
use pinshuo_proto::client as pb;
use voice_rig::*;

const KEY_N: u32 = 0x6e;

fn isolate_config() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        std::env::remove_var("PINSHUO_SPEECH_ENGINES");
        dir
    });
}

/// 语音核心加上同一个会话上的拼音控制器。拼音控制器后声明,先销毁。
struct Both {
    pinyin: PinyinController,
    rig: Rig,
}

fn both() -> Both {
    isolate_config();
    let rig = Rig::new();
    let pinyin = PinyinController::new(rig.session.clone(), rig.host.clone());
    Both { pinyin, rig }
}

fn lost_event(seq: u64) -> pb::PinyinEvent {
    pb::PinyinEvent { seq, event: Some(pb::pinyin_event::Event::CompositionLost(pb::ClientError::default())) }
}

/// 语音走完一段(按下、松开、没有声音、结束),等控制器空闲。
fn finish_a_silent_segment(b: &Both) {
    assert!(b.rig.voice.pressed(), "press starts voice");
    assert!(b.rig.voice.released(), "release is consumed");
    b.rig.gw.push_event(ev_no_speech());
    b.rig.gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(b.rig.pump_until(|| !b.rig.voice.active()), "the segment ends");
}

// 语音用过会话之后拼音接着用同一个:只开一次会话,拼音按键带的是语音开的那个会话号。
#[test]
fn pinyin_after_voice_uses_the_same_session() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-1");
    push_speech_press_ok(gw);
    push_speech_release_ok(gw);
    push_key_composing(gw, "n", &["那", "哪", "呢", "拿", "内"]);
    push_close_session(gw);

    finish_a_silent_segment(&b);
    assert!(b.pinyin.key(KEY_N), "pinyin composes after voice (shared session)");
    assert_eq!(b.rig.host.preedit(), "n", "the pinyin preedit is drawn");
    assert_eq!(gw.count("OpenSession"), 1, "one session serves both sides");
    assert_eq!(gw.calls_of("PinyinKey")[0].session_id, "share-1", "the pinyin key carries the session the voice side opened");
    assert!(b.rig.session.pinyin_composing(), "the session knows pinyin is composing");
}

// 拼音在组合:语音键原样交还应用,不发 SpeechPress;拼音收尾之后语音又能用。
#[test]
fn pinyin_composing_hands_the_voice_key_back() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-2");
    push_key_composing(gw, "n", &["那", "哪", "呢"]);
    push_reset_ok(gw);
    push_speech_press_ok(gw);
    push_close_session(gw);

    assert!(b.pinyin.key(KEY_N), "pinyin starts composing");
    assert!(!b.rig.voice.pressed(), "the voice key goes back to the application while pinyin composes");
    assert_eq!(gw.count("SpeechPress"), 0, "no SpeechPress is sent");
    assert!(!b.rig.voice.active(), "voice did not start");
    assert_eq!(b.rig.host.preedit(), "n", "the pinyin preedit is untouched");

    b.pinyin.reset_by_application();
    assert!(!b.rig.session.pinyin_composing(), "the composition is gone");
    assert!(b.rig.voice.pressed(), "voice works again once pinyin has no composition");
    assert_eq!(gw.count("SpeechPress"), 1, "SpeechPress is sent now");
}

// 语音进行中:拼音键不处理,也不发 PinyinKey;语音取消后拼音又能用。
#[test]
fn voice_in_progress_blocks_the_pinyin_keys() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-3");
    push_speech_press_ok(gw);
    push_speech_cancel_ok(gw);
    push_key_composing(gw, "n", &["那", "哪"]);
    push_close_session(gw);

    assert!(b.rig.voice.pressed(), "press starts voice");
    assert!(b.rig.session.voice_active(), "the session mirrors that voice is active");
    assert!(!b.pinyin.key(KEY_N), "a letter goes back to the application while voice is active");
    assert_eq!(gw.count("PinyinKey"), 0, "no PinyinKey is sent during voice");
    assert!(b.rig.voice.cancel(), "Esc cancels voice");
    assert!(!b.rig.session.voice_active(), "voice is no longer active on the session");
    assert!(b.pinyin.key(KEY_N), "pinyin works after the voice segment is gone");
    assert_eq!(gw.count("PinyinKey"), 1, "one PinyinKey now");
}

// 语音的短提示还在的时候拼音开始了组合:提示的到点清除不能把拼音画的预编辑清掉。
#[test]
fn a_hint_timer_does_not_clear_what_pinyin_drew() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-4");
    push_speech_press_ok(gw);
    push_speech_release_ok(gw);
    push_key_composing(gw, "ni", &["你", "泥", "尼"]);
    push_close_session(gw);

    assert!(b.rig.voice.pressed(), "press starts voice");
    b.rig.host.fire_timers(pinshuo_frontend_core::voice::VOICE_SHOW_DELAY);
    assert!(b.rig.voice.released(), "release is consumed");
    gw.push_event(ev_no_speech());
    gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(b.rig.pump_until(|| b.rig.host.preedit() == "没听清" && !b.rig.voice.active()), "the hint is shown");
    assert!(b.pinyin.key(KEY_N), "pinyin starts composing while the hint is up");
    assert_eq!(b.rig.host.preedit(), "ni", "pinyin's preedit replaced the hint");
    b.rig.host.fire_timers(HINT_DURATION);
    assert_eq!(b.rig.host.preedit(), "ni", "the stale hint timer leaves pinyin's preedit alone");
}

// Gateway 在拼音事件流里告知组合丢弃(语音用过会话之后):拼音的预编辑被清掉,语音没有参与。
#[test]
fn composition_lost_after_voice_clears_the_pinyin_preedit() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-5");
    push_speech_press_ok(gw);
    push_speech_release_ok(gw);
    push_key_composing(gw, "n", &["那", "哪", "呢", "拿", "内"]);
    push_close_session(gw);

    finish_a_silent_segment(&b);
    assert!(b.pinyin.key(KEY_N), "pinyin composes after voice");
    assert_eq!(b.rig.host.preedit(), "n");
    assert!(b.rig.host.pump_until(|| gw.count("PinyinEvents") == 1, WAIT), "the pinyin plugin opened its own event stream");
    gw.push_pinyin_event(lost_event(0));
    assert!(b.rig.pump_until(|| b.rig.host.preedit().is_empty()), "the composition-lost event clears the pinyin preedit");
    assert!(!b.pinyin.composing() && !b.rig.session.pinyin_composing(), "the composition is gone on both sides");
}

// 日志里没有拼音、候选和识别结果(两侧一起用的一段话)。
#[test]
fn logs_hold_no_pinyin_no_candidates_and_no_recognized_text() {
    let b = both();
    let gw = &b.rig.gw;
    push_open_session(gw, "share-6");
    push_speech_press_ok(gw);
    push_speech_release_ok(gw);
    push_key_composing(gw, "nihao", &["你好", "泥好"]);
    push_close_session(gw);

    assert!(b.rig.voice.pressed());
    assert!(b.rig.voice.released());
    gw.push_event(ev_draft("私密草稿"));
    gw.push_event(ev_final("私密结果"));
    gw.push_event(ev_phase(pb::SpeechPhase::Ended));
    assert!(b.rig.pump_until(|| !b.rig.host.commits().is_empty() && !b.rig.voice.active()));
    assert!(b.pinyin.key(KEY_N));
    for secret in ["私密草稿", "私密结果", "nihao", "你好", "泥好"] {
        assert!(!b.rig.host.log_contains(secret), "{secret} must not reach the log");
    }
}
