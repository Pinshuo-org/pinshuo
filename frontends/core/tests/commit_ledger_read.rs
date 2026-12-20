//! Commit ledger, phase 2 (ADR 0062; requirements C9 to C15 in `docs/testing/pinyin-input-requirements.md`): the host reports the field kind without an input context, and the local read path
//! compares the text before the cursor with the most recent entry. Still nothing deletes.

mod common;

use std::time::Duration;

use pinshuo_frontend_core::commit_ledger::{CommitKind, CommitLedger, TailCheck};
use pinshuo_frontend_core::input_context::kind_only;
use pinshuo_proto::client::{InputFieldKind, PinyinOutcome as Out};

use common::host::{key_ok, result, Ctx};

/// Commits "你" through the classic pinyin path.
fn commit_ni(c: &Ctx) {
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
    assert_eq!(
        c.host.commits.borrow().last().map(String::as_str),
        Some("你")
    );
}

// ---- C9 to C11: field kind from the host, no input context -----------------------------------

#[test]
fn c9_a_host_reported_kind_records_without_an_input_context() {
    let c = Ctx::new();
    c.host.field_kind.set(InputFieldKind::Normal as i32); // PINSHUO_CONTEXT off: the adapter sends no context, but the host knows the kind
    commit_ni(&c);
    let ledger = c.session.ledger();
    let last = ledger.last().expect("recorded");
    assert_eq!(
        (last.text(), last.kind(), last.field()),
        ("你", CommitKind::Pinyin, InputFieldKind::Normal)
    );
}

#[test]
fn c10_a_host_that_cannot_tell_still_records_nothing() {
    let c = Ctx::new(); // the host's kind stays unknown
    commit_ni(&c);
    assert!(c.session.ledger().is_empty());
}

#[test]
fn c11_sensitive_from_either_source_wins() {
    // The host says sensitive, the context says normal.
    let c = Ctx::new();
    c.host.field_kind.set(InputFieldKind::Sensitive as i32);
    c.ctl
        .set_input_context(Some(pinshuo_proto::client::InputContext {
            app_id: String::new(),
            field_kind: InputFieldKind::Normal as i32,
            before_cursor: String::new(),
        }));
    commit_ni(&c);
    assert!(c.session.ledger().is_empty(), "host sensitive");

    // The context says sensitive, the host says normal.
    let c = Ctx::new();
    c.host.field_kind.set(InputFieldKind::Normal as i32);
    c.ctl
        .set_input_context(kind_only(InputFieldKind::Sensitive));
    commit_ni(&c);
    assert!(c.session.ledger().is_empty(), "context sensitive");
}

// ---- C12: the comparison itself --------------------------------------------------------------

#[test]
fn c12_check_tail_compares_the_most_recent_entry_only() {
    let mut ledger = CommitLedger::new();
    assert_eq!(
        ledger.check_tail("anything"),
        TailCheck::Unknown,
        "empty ledger"
    );
    let now = std::time::Instant::now();
    ledger.record(CommitKind::Pinyin, InputFieldKind::Normal, "你好", now);
    ledger.record(CommitKind::Voice, InputFieldKind::Normal, "世界", now);
    assert_eq!(
        ledger.check_tail("前文你好世界"),
        TailCheck::Match,
        "the tail ends with the last entry"
    );
    assert_eq!(
        ledger.check_tail("世界"),
        TailCheck::Match,
        "exactly the entry"
    );
    assert_eq!(
        ledger.check_tail("你好"),
        TailCheck::Mismatch,
        "an older entry is not the most recent"
    );
    assert_eq!(
        ledger.check_tail("前文你好世"),
        TailCheck::Mismatch,
        "the application changed the tail"
    );
    assert_eq!(
        ledger.check_tail(""),
        TailCheck::Mismatch,
        "nothing before the cursor"
    );
}

// ---- C13 to C14: the read path through the controller ------------------------------------------

#[test]
fn c13_the_read_path_answers_match_mismatch_and_unknown() {
    let c = Ctx::new();
    c.host.field_kind.set(InputFieldKind::Normal as i32);
    assert_eq!(
        c.ctl.last_commit_check(),
        TailCheck::Unknown,
        "nothing committed yet"
    );
    commit_ni(&c);

    *c.host.before_cursor.borrow_mut() = None;
    assert_eq!(
        c.ctl.last_commit_check(),
        TailCheck::Unknown,
        "the application gives no surrounding text"
    );
    *c.host.before_cursor.borrow_mut() = Some("今天，你".to_string());
    assert_eq!(c.ctl.last_commit_check(), TailCheck::Match);
    *c.host.before_cursor.borrow_mut() = Some("今天，你们".to_string());
    assert_eq!(
        c.ctl.last_commit_check(),
        TailCheck::Mismatch,
        "the application changed it after our commit"
    );
    *c.host.before_cursor.borrow_mut() = Some(String::new());
    assert_eq!(
        c.ctl.last_commit_check(),
        TailCheck::Mismatch,
        "the application has not caught up with the commit"
    );
}

#[test]
fn c14_the_read_path_never_reads_in_a_sensitive_field() {
    let c = Ctx::new();
    c.host.field_kind.set(InputFieldKind::Normal as i32);
    commit_ni(&c);
    *c.host.before_cursor.borrow_mut() = Some("你".to_string());
    assert_eq!(c.ctl.last_commit_check(), TailCheck::Match);
    // The focus moves to a password field without a reset: the ledger entry is still there, but the read path refuses.
    c.host.field_kind.set(InputFieldKind::Sensitive as i32);
    assert_eq!(c.ctl.last_commit_check(), TailCheck::Unknown);
}

// ---- C15: decision B, the caret event after our own commit ------------------------------------

#[test]
fn c15_a_caret_event_clears_by_default_and_ignores_our_own_commit_when_asked() {
    // Default window zero: phase 1 behaviour.
    let c = Ctx::new();
    c.host.field_kind.set(InputFieldKind::Normal as i32);
    commit_ni(&c);
    c.ctl.caret_moved();
    assert!(
        c.session.ledger().is_empty(),
        "default: every caret event clears"
    );
    assert!(
        c.host
            .infos
            .borrow()
            .iter()
            .any(|m| m.starts_with("caret event ") && m.ends_with(" ms after the last commit")),
        "the delay is logged as a number"
    );

    // With a window: an event right after the commit leaves the entry, a later one clears it.
    let c = Ctx::new();
    c.host.field_kind.set(InputFieldKind::Normal as i32);
    c.ctl
        .set_own_commit_caret_window(Duration::from_millis(200));
    commit_ni(&c);
    c.ctl.caret_moved();
    assert_eq!(
        c.session.ledger().len(),
        1,
        "inside the window: our own commit moved the caret"
    );
    std::thread::sleep(Duration::from_millis(250));
    c.ctl.caret_moved();
    assert!(
        c.session.ledger().is_empty(),
        "outside the window: the user moved the caret"
    );
    // Neither log line carries the text.
    assert!(c.host.infos.borrow().iter().all(|m| !m.contains('你')));
}
