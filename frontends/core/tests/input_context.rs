//! Frontend-side behavior of the input context (decision 0022): sent only with the first key press of a composition, not with later keys; nothing is sent when it is unset;
//! the log contains only counts. Uses the real fake Gateway and the real controller, with the same test doubles as `pinyin_scenarios.rs`.

mod common;

use common::host::*;
use pinshuo_frontend_core::input_context;
use pinshuo_proto::client as pb;
use pinshuo_proto::client::PinyinOutcome as Out;

fn context(app: &str, before: &str) -> pb::InputContext {
    input_context::build(app, pb::InputFieldKind::Normal, Some(before), before.chars().count())
        .expect("a context must come with the info")
}

#[test]
fn context_rides_on_the_first_key_of_a_composition_only() {
    let c = Ctx::new();
    c.ctl.set_input_context(Some(context("org.kde.kate", "我们在测试拼说")));
    c.type_ni(1);
    let keys = c.gw.calls_of("PinyinKey");
    assert_eq!(keys.len(), 2);
    let first = keys[0].context.as_ref().expect("the first key carries the context");
    assert_eq!(first.app_id, "org.kde.kate");
    assert_eq!(first.before_cursor, "我们在测试拼说");
    assert!(keys[1].context.is_none(), "keys during composition carry no context");
}

#[test]
fn without_a_context_nothing_is_sent() {
    let c = Ctx::new();
    c.type_ni(1);
    assert!(c.gw.calls_of("PinyinKey").iter().all(|call| call.context.is_none()));
    assert!(c.host.infos.borrow().iter().all(|line| !line.contains("input context")));
}

#[test]
fn a_cleared_context_is_not_sent_for_the_next_composition() {
    let c = Ctx::new();
    c.ctl.set_input_context(Some(context("a", "某些文字")));
    c.type_ni(1);
    // Commit: the composition ends.
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
    c.ctl.set_input_context(None);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 3)));
    assert!(c.press("n"));
    let last = c.gw.calls_of("PinyinKey").pop().unwrap();
    assert!(last.context.is_none());
}

#[test]
fn logs_carry_counts_never_the_text_or_the_app() {
    let c = Ctx::new();
    c.ctl.set_input_context(Some(context("org.kde.konsole", "机密的命令")));
    c.type_ni(1);
    let infos = c.host.infos.borrow();
    let line = infos
        .iter()
        .find(|line| line.contains("input context"))
        .expect("should log one line with the count");
    assert!(line.contains("before_chars=5") && line.contains("app=true"), "{line}");
    assert!(infos.iter().all(|l| !l.contains("机密") && !l.contains("konsole")));
}
