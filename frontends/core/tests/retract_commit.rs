//! Backspace right after a commit (decision 0037): the frontend sends one `PinyinReset` with an undo flag to the Gateway only when the next key after a commit is exactly backspace and there is no composition;
//! the backspace itself is still passed back to the application. A context for a sensitive field, carrying only its field type, is sent with the first key.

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
    // Backspace right after a commit: send one undo; the backspace is passed back to the application.
    let c = Ctx::new();
    commit_ni(&c);
    c.gw.pinyin_reset.push(reset_ok());
    assert!(!c.press("BackSpace"), "backspace is still handed to the application");
    assert_eq!(retracts(&c), vec![true]);
    assert_eq!(c.gw.calls_of("PinyinReset")[0].session_id, "s-1");

    // Backspace again: the window has passed, so nothing is sent.
    assert!(!c.press("BackSpace"));
    assert_eq!(c.gw.count("PinyinReset"), 1);
}

#[test]
fn another_key_between_the_commit_and_backspace_closes_the_window() {
    let c = Ctx::new();
    commit_ni(&c);
    // A key that is passed back to the application (arrow key) is pressed in between.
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
    assert!(!c.press("BackSpace"), "a failed undo also does not swallow the backspace");
    assert_eq!(retracts(&c), vec![true]);
    assert!(
        c.host.warns.borrow().iter().any(|l| l.contains("PinyinReset")),
        "a failure logs one warning"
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
    let first = keys[0].context.as_ref().expect("the sensitive field type is sent with the first key");
    assert_eq!(first.field_kind, pb::InputFieldKind::Sensitive as i32);
    assert!(first.app_id.is_empty() && first.before_cursor.is_empty());
    assert!(keys[1].context.is_none());
}
