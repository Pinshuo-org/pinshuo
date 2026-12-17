//! 流式分段输入的长度边界:Gateway 一段最多接受 64 个字母(`PinyinResolve` 超过就返回 `INVALID_REQUEST`)。
//! 前端一段里连续打超过 64 个字母时必须:
//!
//! 1. 键照常被消费、本地照常回显,不丢字母;
//! 2. 不拿一个注定被拒绝的请求反复重试:前端遇到 `INVALID_REQUEST` 会当作"流还没登记好"重试约 1 秒(20 次),
//!    这 1 秒里同一个后台队列上排在后面的请求(别的段、取消)全都被堵住;
//! 3. 超长的那一段不影响其他段:其余段照常解析;
//! 4. 回车上屏的文字里,超长段上屏原始字母,一个不少。
//!
//! 上面第 2 条原先不成立,见 `GatewayResolver::resolve` 里的上限检查。

mod common;

use std::time::{Duration, Instant};

use common::fake_gateway::RESOLVE_MAX_LETTERS;
use common::host::*;
use pinshuo_proto::client as pb;

const WAIT: Duration = Duration::from_secs(5);

fn streaming_ctx() -> Ctx {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    assert!(c.ctl.set_streaming(true));
    c
}

fn type_letters(c: &Ctx, text: &str) {
    for ch in text.chars() {
        let name = if ch == ' ' { "space".to_string() } else { ch.to_string() };
        assert!(c.press(&name), "按键 {name} 应被消费");
    }
}

fn resolved(segment_id: u64, revision: u64, snapshot: u64, texts: &[&str]) -> pb::PinyinEvent {
    pb::PinyinEvent {
        seq: 0,
        event: Some(pb::pinyin_event::Event::SegmentResolved(pb::PinyinSegmentResolved {
            segment_id,
            revision,
            snapshot,
            texts: texts.iter().map(|t| t.to_string()).collect(),
            lanes: Vec::new(),
            consumed: Vec::new(),
            done: true,
        })),
    }
}

/// 请求里最长的字母串有多长。
fn longest_request(c: &Ctx) -> usize {
    c.gw.calls_of("PinyinResolve").iter().map(|r| r.letters.len()).max().unwrap_or(0)
}

#[test]
fn a_segment_longer_than_the_gateway_limit_keeps_echoing_and_commits_every_letter() {
    let c = streaming_ctx();
    let long = "a".repeat(RESOLVE_MAX_LETTERS + 36);
    type_letters(&c, &long);
    assert_eq!(c.preedit(), long, "超长也本地回显,一个字母不丢");
    assert!(c.ctl.composing());

    assert!(c.press("Return"));
    assert_eq!(*c.host.commits.borrow(), vec![long], "没有解析结果的超长段上屏原始字母");
    assert!(!c.ctl.composing());
}

#[test]
fn a_request_the_gateway_is_bound_to_refuse_is_not_sent_and_does_not_block_the_queue() {
    let c = streaming_ctx();
    type_letters(&c, &"n".repeat(RESOLVE_MAX_LETTERS + 1));
    // 第 65 个字母之后,这一段已经超限:空格另起一段,再打一个正常的段。
    assert!(c.press("space"));
    type_letters(&c, "ni");

    let started = Instant::now();
    assert!(
        c.host.pump_until(WAIT, || c.gw.calls_of("PinyinResolve").iter().any(|r| r.letters == "ni")),
        "超长段之后的正常段必须很快到达 Gateway,而不是被超长段的重试堵住"
    );
    let waited = started.elapsed();
    assert!(waited < Duration::from_millis(500), "等了 {waited:?}:超长段把队列堵住了");
    assert!(
        longest_request(&c) <= RESOLVE_MAX_LETTERS,
        "超过 {RESOLVE_MAX_LETTERS} 个字母的请求不应发出(Gateway 一定拒绝),实际最长 {}",
        longest_request(&c)
    );

    let ni = c.gw.calls_of("PinyinResolve").into_iter().rev().find(|r| r.letters == "ni").unwrap();
    c.gw.push_pinyin_event(resolved(ni.segment_id, ni.revision, 1, &["你", "尼"]));
    assert!(c.host.pump_until(WAIT, || c.ctl.view().segments.last().is_some_and(|s| s.text == "你")), "其余段照常解析");
}

#[test]
fn deleting_back_under_the_limit_resolves_the_segment_again() {
    let c = streaming_ctx();
    let before = c.gw.count("PinyinResolve");
    type_letters(&c, &"a".repeat(RESOLVE_MAX_LETTERS + 2));
    assert!(c.press("BackSpace"));
    assert!(c.press("BackSpace"));
    let exactly = "a".repeat(RESOLVE_MAX_LETTERS);
    assert!(
        c.host.pump_until(WAIT, || c.gw.calls_of("PinyinResolve").iter().any(|r| r.letters == exactly)),
        "退回到 {RESOLVE_MAX_LETTERS} 个字母时重新发出解析请求"
    );
    assert!(c.gw.count("PinyinResolve") > before);
}

#[test]
fn exactly_the_limit_is_still_sent() {
    let c = streaming_ctx();
    let exactly = "b".repeat(RESOLVE_MAX_LETTERS);
    type_letters(&c, &exactly);
    assert!(c.host.pump_until(WAIT, || c.gw.calls_of("PinyinResolve").iter().any(|r| r.letters == exactly)));
}
