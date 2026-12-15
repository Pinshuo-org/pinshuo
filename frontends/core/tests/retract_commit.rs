//! 刚上屏就按退格(决策 0037):前端只在"上屏之后的下一个键恰好是退格、且没有组合"时,
//! 向 Gateway 发一次带撤销标志的 `PinyinReset`;退格本身仍交还应用。敏感字段的只带字段类型的上下文随第一个键发出。

mod common;

use common::fake_gateway::Scripted;
use common::host::*;
use pinshuo_proto::client as pb;
use pinshuo_proto::client::PinyinOutcome as Out;

fn commit_ni(c: &Ctx) {
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
}

fn retracts(c: &Ctx) -> Vec<bool> {
    c.gw.calls_of("PinyinReset").iter().map(|r| r.retract).collect()
}

#[test]
fn retract_flag_is_sent_only_for_the_immediate_backspace() {
    // 上屏后马上退格:发一次撤销,退格交还应用。
    let c = Ctx::new();
    commit_ni(&c);
    c.gw.pinyin_reset.push(reset_ok());
    assert!(!c.press("BackSpace"), "退格仍交给应用");
    assert_eq!(retracts(&c), vec![true]);
    assert_eq!(c.gw.calls_of("PinyinReset")[0].session_id, "s-1");

    // 再退一次:窗口已经过去,不再发。
    assert!(!c.press("BackSpace"));
    assert_eq!(c.gw.count("PinyinReset"), 1);
}

#[test]
fn another_key_between_the_commit_and_backspace_closes_the_window() {
    let c = Ctx::new();
    commit_ni(&c);
    // 中间按了一个交还应用的键(方向键)。
    assert!(!c.press("Left"));
    assert!(!c.press("BackSpace"));
    assert_eq!(c.gw.count("PinyinReset"), 0);
}

#[test]
fn backspace_while_composing_is_not_a_retract() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 2)));
    assert!(c.press("BackSpace"));
    assert_eq!(c.gw.count("PinyinReset"), 0);
}

#[test]
fn a_failing_retract_does_not_block_the_backspace() {
    let c = Ctx::new();
    commit_ni(&c);
    c.gw.pinyin_reset.push(Scripted::down(tonic::Code::Unavailable, pb::PinyinResetResponse { outcome: None }));
    assert!(!c.press("BackSpace"), "撤销失败也不吞退格");
    assert_eq!(retracts(&c), vec![true]);
    assert!(
        c.host.warns.borrow().iter().any(|l| l.contains("PinyinReset")),
        "失败记一条警告"
    );
}

#[test]
fn a_sensitive_kind_only_context_rides_on_the_first_key() {
    let c = Ctx::new();
    c.ctl
        .set_input_context(pinshuo_frontend_core::input_context::kind_only(
            pb::InputFieldKind::Sensitive,
        ));
    c.type_ni(1);
    let keys = c.gw.calls_of("PinyinKey");
    let first = keys[0].context.as_ref().expect("敏感字段的类型随第一个键发出");
    assert_eq!(first.field_kind, pb::InputFieldKind::Sensitive as i32);
    assert!(first.app_id.is_empty() && first.before_cursor.is_empty());
    assert!(keys[1].context.is_none());
}
