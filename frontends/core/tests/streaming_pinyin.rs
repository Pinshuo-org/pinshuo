//! 流式分段输入接进拼音控制器(决策 0021):`PinyinController::set_streaming(true)` 之后按键不再走 `PinyinKey`,
//! 全部在本地回显,解析请求在后台发给假 Gateway(`PinyinResolve`),结果由测试经事件流推回。

mod common;

use std::time::Duration;

use common::fake_gateway::Scripted;
use common::host::*;
use pinshuo_proto::client as pb;

const WAIT: Duration = Duration::from_secs(3);

fn resolved(segment_id: u64, revision: u64, snapshot: u64, texts: &[&str]) -> pb::PinyinEvent {
    pb::PinyinEvent {
        seq: 0,
        event: Some(pb::pinyin_event::Event::SegmentResolved(
            pb::PinyinSegmentResolved {
                segment_id,
                revision,
                snapshot,
                texts: texts.iter().map(|t| t.to_string()).collect(),
                lanes: Vec::new(),
                consumed: Vec::new(),
                done: true,
            },
        )),
    }
}

fn type_text(c: &Ctx, text: &str) {
    for ch in text.chars() {
        let name = if ch == ' ' { "space".to_string() } else { ch.to_string() };
        assert!(c.press(&name), "按键 {name} 应被消费");
    }
}

/// 等到某段的某个修订的请求到了假 Gateway,返回 (段号, 修订号)。
fn resolve_of(c: &Ctx, letters: &str) -> (u64, u64) {
    assert!(
        c.host
            .pump_until(WAIT, || c.gw.calls_of("PinyinResolve").iter().any(|r| r.letters == letters)),
        "{letters} 的请求应到达"
    );
    let call = c
        .gw
        .calls_of("PinyinResolve")
        .into_iter()
        .rev()
        .find(|r| r.letters == letters)
        .expect("有请求");
    (call.segment_id, call.revision)
}

fn streaming_ctx() -> Ctx {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    assert!(c.ctl.set_streaming(true));
    assert!(c.ctl.streaming());
    c
}

#[test]
fn keys_echo_locally_and_requests_go_out_in_the_background() {
    let c = streaming_ctx();
    type_text(&c, "ni hao");
    assert_eq!(c.preedit(), "ni hao", "没有任何应答也立刻显示字母");
    assert!(c.ctl.composing());
    assert!(c.session.pinyin_composing());
    assert_eq!(c.gw.count("PinyinKey"), 0, "不走同步按键");
    assert_eq!(c.gw.count("OpenSession"), 1, "第一个字母才打开会话");

    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinResolve") == 5));
    let letters: Vec<String> = c
        .gw
        .calls_of("PinyinResolve")
        .into_iter()
        .map(|r| r.letters)
        .collect();
    assert_eq!(letters, ["n", "ni", "h", "ha", "hao"], "按放入的顺序发出");
    assert!(c.gw.calls_of("PinyinResolve").iter().all(|r| r.session_id == "s-1"));
    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinEvents") == 1));
    assert!(c.ctl.events_subscribed());
}

#[test]
fn resolved_events_fill_in_the_text_and_the_candidate_page() {
    let c = streaming_ctx();
    type_text(&c, "ni hao");
    let ni = resolve_of(&c, "ni");
    let hao = resolve_of(&c, "hao");
    c.gw.push_pinyin_event(resolved(ni.0, ni.1, 1, &["你", "尼", "泥"]));
    c.gw.push_pinyin_event(resolved(hao.0, hao.1, 2, &["好", "号", "浩"]));
    // 光标在末段,预编辑显示的是拼音,"你 hao"在"hao"的结果到达之前就成立;
    // 末段的候选页才说明两个事件都已处理(事件按顺序处理)。
    assert!(c.host.pump_until(WAIT, || c.ctl.view().page.texts == ["好", "号", "浩"]));
    assert_eq!(c.preedit(), "你 hao");

    // 选第二个候选并回车:整个组合一次上屏。
    assert!(c.press("2"));
    assert_eq!(c.preedit(), "你 hao", "光标所在的段显示拼音");
    assert!(c.press("Return"));
    assert_eq!(*c.host.commits.borrow(), vec!["你号".to_string()]);
    assert!(!c.ctl.composing());
    assert!(!c.session.pinyin_composing());
    assert_eq!(c.gw.count("PinyinSelect"), 0);
}

#[test]
fn a_stale_revision_is_ignored_and_ctrl_arrows_jump_between_segments() {
    let c = streaming_ctx();
    type_text(&c, "ni hao");
    let n = resolve_of(&c, "n");
    let ni = resolve_of(&c, "ni");
    let hao = resolve_of(&c, "hao");
    // 旧修订("n")的结果迟到:丢弃。
    c.gw.push_pinyin_event(resolved(n.0, n.1, 1, &["那"]));
    c.gw.push_pinyin_event(resolved(ni.0, ni.1, 2, &["你", "尼", "泥"]));
    c.gw.push_pinyin_event(resolved(hao.0, hao.1, 3, &["好"]));
    // 同上:等末段("hao")的候选页出现,才说明 "ni" 和 "hao" 的结果都已处理,再移动光标。
    assert!(c.host.pump_until(WAIT, || c.ctl.view().page.texts == ["好"]));
    assert_eq!(c.preedit(), "你 hao");

    assert!(c.ctl.key_with_ctrl(keysym("Left")));
    assert_eq!(c.preedit(), "ni 好");
    assert_eq!(c.ctl.view().page.texts, ["你", "尼", "泥"]);
    c.ctl.pick_row(1);
    assert_eq!(c.preedit(), "尼 hao", "选中即确认,光标回到末尾");
    c.ctl.pick_segment(0);
    assert_eq!(c.ctl.view().page.texts, ["你", "尼", "泥"]);
    assert!(!c.ctl.key_with_ctrl(keysym("a")), "其他 Ctrl 键交还应用");
}

#[test]
fn escape_cancels_the_requests_that_have_not_come_back() {
    let c = streaming_ctx();
    type_text(&c, "ni hao");
    assert!(c.press("Escape"));
    assert!(!c.ctl.composing());
    assert!(c.host.commits.borrow().is_empty());
    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinResolveCancel") == 2));
}

#[test]
fn streaming_cannot_be_switched_in_the_middle_of_a_composition() {
    let c = streaming_ctx();
    type_text(&c, "ni");
    assert!(!c.ctl.set_streaming(false), "组合中不切换");
    assert!(c.ctl.streaming());
    assert!(c.press("Escape"));
    assert!(c.ctl.set_streaming(false));
    assert!(!c.ctl.streaming());
    // 关掉之后回到同步路径:字母走 PinyinKey(没有脚本应答,键交还应用)。
    assert!(!c.press("n"));
    assert_eq!(c.gw.count("PinyinKey"), 1);
}

#[test]
fn without_streaming_the_synchronous_path_is_untouched() {
    let c = Ctx::new();
    assert!(!c.ctl.streaming());
    assert!(!c.ctl.key_with_ctrl(keysym("Left")));
    assert_eq!(c.gw.count("PinyinResolve"), 0);
}

#[test]
fn a_request_refused_because_the_event_stream_is_not_registered_yet_is_retried() {
    let c = streaming_ctx();
    c.gw.pinyin_resolve.push(Scripted::ok(pb::PinyinResolveResponse {
        outcome: Some(pb::pinyin_resolve_response::Outcome::Error(pb::ClientError {
            code: pb::ClientErrorCode::InvalidRequest as i32,
            message: "not ready".into(),
        })),
    }));
    assert!(c.press("n"));
    assert!(
        c.host.pump_until(WAIT, || c.gw.count("PinyinResolve") == 2),
        "同一个请求被再发一次"
    );
    let calls = c.gw.calls_of("PinyinResolve");
    assert_eq!((calls[0].segment_id, calls[0].revision), (calls[1].segment_id, calls[1].revision));
}
