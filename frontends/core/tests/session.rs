//! `GatewaySession`, `SessionLease`, `SessionTable`: opening and closing sessions, user counts, and the flags shared by the two controllers.

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::fake_gateway::FakeGateway;
use common::host::*;
use pinshuo_frontend_core::session::{GatewaySession, SessionLease, SessionTable, WarnFn};

struct Rig {
    gw: FakeGateway,
    client: Rc<pinshuo_frontend_core::client::Client>,
    warns: Rc<RefCell<Vec<String>>>,
    warn: WarnFn,
    _dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let gw = FakeGateway::start_unix(&dir.path().join("g.sock")).unwrap();
    let client = client_for(gw.target(), Duration::from_millis(700));
    let warns = Rc::new(RefCell::new(Vec::new()));
    let sink = warns.clone();
    let warn: WarnFn = Rc::new(move |m: &str| sink.borrow_mut().push(m.to_string()));
    Rig {
        gw,
        client,
        warns,
        warn,
        _dir: dir,
    }
}

fn session(r: &Rig) -> Rc<GatewaySession> {
    Rc::new(GatewaySession::new(r.client.clone(), r.warn.clone()))
}

#[test]
fn ensure_open_opens_once() {
    let r = rig();
    let s = session(&r);
    assert!(!s.is_open());
    assert_eq!(s.id(), "");
    r.gw.open_session.push(open_ok("s-1"));
    assert!(s.ensure_open());
    assert!(s.ensure_open(), "already open: no second request");
    assert_eq!((s.id().as_str(), s.is_open()), ("s-1", true));
    assert_eq!(r.gw.count("OpenSession"), 1);
}

#[test]
fn a_failed_open_is_reported_through_warn_without_gateway_text() {
    let r = rig();
    let s = session(&r);
    r.gw.open_session.push(open_down(tonic::Code::Unavailable));
    assert!(!s.ensure_open());
    assert!(!s.is_open());
    assert_eq!(
        *r.warns.borrow(),
        ["pinshuo: OpenSession failed with gRPC status 14"]
    );
}

#[test]
fn forget_only_drops_the_id() {
    let r = rig();
    let s = session(&r);
    r.gw.open_session.push(open_ok("s-1"));
    s.ensure_open();
    s.forget();
    assert!(!s.is_open());
    assert_eq!(r.gw.count("CloseSession"), 0, "forget sends nothing");
    r.gw.open_session.push(open_ok("s-2"));
    assert!(s.ensure_open());
    assert_eq!(s.id(), "s-2");
}

#[test]
fn close_can_reset_the_pinyin_first_and_does_nothing_without_a_session() {
    let r = rig();
    let s = session(&r);
    s.close(true);
    assert!(r.gw.calls().is_empty(), "no session: no request");

    r.gw.open_session.push(open_ok("s-1"));
    s.ensure_open();
    r.gw.pinyin_reset.push(reset_ok());
    r.gw.close_session.push(close_ok());
    s.close(true);
    let calls = r.gw.calls();
    let names: Vec<&str> = calls.iter().map(|c| c.method.as_str()).collect();
    assert_eq!(names, ["OpenSession", "PinyinReset", "CloseSession"]);
    assert_eq!(calls[1].session_id, "s-1");
    assert!(!s.is_open());

    r.gw.open_session.push(open_ok("s-2"));
    s.ensure_open();
    r.gw.close_session.push(close_ok());
    s.close(false);
    assert_eq!(r.gw.count("PinyinReset"), 1, "close(false) does not reset");
}

#[test]
fn close_warns_about_failures_and_still_forgets_the_id() {
    let r = rig();
    let s = session(&r);
    r.gw.open_session.push(open_ok("s-1"));
    s.ensure_open();
    // No replies given for PinyinReset and CloseSession: both are UNIMPLEMENTED(12).
    s.close(true);
    assert!(!s.is_open());
    assert_eq!(
        *r.warns.borrow(),
        [
            "pinshuo: PinyinReset failed with gRPC status 12",
            "pinshuo: CloseSession failed with gRPC status 12"
        ]
    );
}

#[test]
fn the_last_lease_to_let_go_closes_the_session_without_a_pinyin_reset() {
    let r = rig();
    let s = session(&r);
    let (a, b) = (SessionLease::new(s.clone()), SessionLease::new(s.clone()));
    r.gw.open_session.push(open_ok("s-1"));
    a.acquire();
    a.acquire(); // idempotent
    b.acquire();
    assert_eq!(s.users(), 2);
    s.ensure_open();

    a.reset();
    a.reset(); // idempotent
    assert_eq!(s.users(), 1);
    assert!(s.is_open(), "one user is left: the session stays");
    assert_eq!(r.gw.count("CloseSession"), 0);

    r.gw.close_session.push(close_ok());
    drop(b); // releasing the last one counts as destruction too
    assert_eq!(s.users(), 0);
    assert!(!s.is_open());
    assert_eq!(r.gw.count("CloseSession"), 1);
    assert_eq!(r.gw.count("PinyinReset"), 0);
}

#[test]
fn release_below_zero_is_harmless() {
    let r = rig();
    let s = session(&r);
    s.release();
    assert_eq!(s.users(), 0);
    let lease = SessionLease::new(s.clone());
    assert!(!lease.held());
    lease.reset();
    assert_eq!(s.users(), 0);
    lease.acquire();
    assert!(lease.held());
}

#[test]
fn the_table_gives_the_same_session_to_the_same_key() {
    let r = rig();
    let a = SessionTable::acquire(0x1000, &r.client, &r.warn);
    let b = SessionTable::acquire(0x1000, &r.client, &r.warn);
    let c = SessionTable::acquire(0x2000, &r.client, &r.warn);
    assert!(Rc::ptr_eq(&a, &b));
    assert!(!Rc::ptr_eq(&a, &c));
    // Two users share one session: a flag written on one side is read on the other.
    a.set_pinyin_composing(true);
    assert!(b.pinyin_composing());
    b.set_voice_active(true);
    assert!(a.voice_active());
    assert!(!c.pinyin_composing() && !c.voice_active());
}

#[test]
fn the_table_ignores_the_client_and_warn_of_an_existing_session() {
    let r = rig();
    let first = SessionTable::acquire(0x3000, &r.client, &r.warn);
    let other_client = client_for(r.gw.target(), Duration::from_millis(100));
    let again = SessionTable::acquire(0x3000, &other_client, &r.warn);
    assert!(Rc::ptr_eq(&first, &again));
    assert!(
        Rc::ptr_eq(again.client(), &r.client),
        "the first client stays"
    );
}

#[test]
fn an_expired_entry_is_swept_and_a_reused_key_gets_a_fresh_session() {
    let r = rig();
    let before = SessionTable::live_sessions();
    let first = SessionTable::acquire(0x4000, &r.client, &r.warn);
    first.set_pinyin_composing(true);
    first.bump_panel_epoch();
    assert_eq!(SessionTable::live_sessions(), before + 1);
    drop(first);
    assert_eq!(
        SessionTable::live_sessions(),
        before,
        "nobody holds it any more"
    );

    let fresh = SessionTable::acquire(0x4000, &r.client, &r.warn);
    assert!(
        !fresh.pinyin_composing(),
        "the reused key does not see the old session's flags"
    );
    assert_eq!(fresh.panel_epoch(), 0);
}

#[test]
fn the_panel_epoch_only_goes_up() {
    let r = rig();
    let s = session(&r);
    assert_eq!(s.panel_epoch(), 0);
    s.bump_panel_epoch();
    s.bump_panel_epoch();
    assert_eq!(s.panel_epoch(), 2);
}
