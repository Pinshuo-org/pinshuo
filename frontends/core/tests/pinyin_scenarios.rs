//! Scenario tests for the pinyin controller: corresponds to the framework-independent part of C++ `frontends/fcitx5/tests/pinyin-harness.cpp`.
//! A real fake Gateway (tonic server over a Unix socket), a real `Client` and a real `GatewaySession`; only the adapter layer is a test double.
//! The fcitx5-specific parts (plugin loading, log files, the input context lifecycle) are not here; they belong to the fcitx5 adapter layer's tests.

mod common;

use std::time::{Duration, Instant};

use common::host::*;
use pinshuo_proto::client::ClientErrorCode as Code;
use pinshuo_proto::client::PinyinOutcome as Out;

/// Alphabetic pinyin: preedit, 5 candidates per page, every key is handled, and requests carry the session.
#[test]
fn composing() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(
        c.press("n"),
        "the first letter is consumed (it starts a composition)"
    );
    assert_eq!(c.preedit(), "n");
    assert_eq!(
        c.candidates(),
        first_page(&N),
        "the first page of 5 of 9 candidates"
    );

    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 0, 2)));
    assert!(c.press("i"));
    assert_eq!(c.preedit(), "ni");
    assert_eq!(
        c.candidates(),
        first_page(&NI),
        "exactly the first page of 5 of 7 candidates"
    );
    assert_eq!(c.cursor(), 0, "the first candidate is highlighted");
    assert_eq!(
        c.keys_sent(),
        [0x4E, 0x49],
        "each letter is sent as its virtual key (N, I)"
    );
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-1");
    assert_eq!(
        c.gw.count("OpenSession"),
        1,
        "one session is opened for the composition"
    );
    assert_eq!(c.gw.calls_of("OpenSession")[0].frontend_id, "fcitx5");
    assert!(
        c.session.pinyin_composing(),
        "the session knows the pinyin side is composing"
    );
}

/// Up and Down move the highlight: the highlight follows `highlight_in_page` returned by the Gateway.
#[test]
fn highlight_follows_the_gateway() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 1, 2)));
    assert!(c.press("Down"));
    assert_eq!(c.cursor(), 1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 2, 2)));
    c.press("Down");
    assert_eq!(c.cursor(), 2);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 1, 2)));
    c.press("Up");
    assert_eq!(c.cursor(), 1);
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x28, 0x28, 0x26]);
}

/// PgDn and PgUp turn the page: they send PinyinKey(0x22) and PinyinKey(0x21), and the Gateway gives the new page.
/// '=' and '-' are not page-turn keys: they are sent to the Gateway as is; when the Gateway says unhandled, the key is passed back to the application and the composition is unchanged.
#[test]
fn paging_goes_through_pinyin_key() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 5, 2)));
    assert!(c.press("Page_Down"));
    assert_eq!(
        c.candidates(),
        strings(&["呢", "妮"]),
        "PgDn shows the second page (2 candidates)"
    );
    assert_eq!(c.cursor(), 0);

    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 0, 2)));
    c.press("Page_Up");
    assert_eq!(
        c.candidates(),
        first_page(&NI),
        "PgUp returns to the first page"
    );

    for key in ["equal", "minus"] {
        c.gw.pinyin_key
            .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
        assert!(
            !c.press(key),
            "{key} is not a page key: unhandled goes to the application"
        );
        assert_eq!(c.preedit(), "ni");
        assert_eq!(c.candidates(), first_page(&NI));
    }
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x22, 0x21, 0xBB, 0xBD]);
    assert_eq!(
        c.gw.count("PinyinPage"),
        0,
        "page keys never use PinyinPage"
    );
    assert_eq!(c.gw.count("PinyinSelect"), 0);
}

/// Space commits the highlighted item: sends PinyinKey(0x20), not PinyinSelect. The Gateway selects the highlighted item and returns the commit result.
#[test]
fn space_commits_what_the_gateway_answers() {
    let c = Ctx::new();
    c.type_ni(2);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 1, 2)));
    c.press("Down");
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 2, 2)));
    c.press("Down");
    assert_eq!(c.cursor(), 2);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "尼", "", &[], 0, 1)));
    assert!(c.press("space"));
    assert_eq!(*c.host.commits.borrow(), ["尼"]);
    assert_eq!(c.preedit(), "");
    assert!(
        c.candidates().is_empty(),
        "the candidate window is hidden after a full commit"
    );
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x28, 0x28, 0x20]);
    assert_eq!(
        c.gw.count("PinyinSelect"),
        0,
        "Space sends no PinyinSelect: the gateway picks the highlighted candidate"
    );
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-1");
    assert!(!c.session.pinyin_composing(), "the composition is over");
}

/// Space after a highlight across pages: turns to the second page, highlights the second candidate there (妮), and space still sends PinyinKey(0x20).
#[test]
fn space_after_a_cross_page_highlight() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 5, 2)));
    c.press("Page_Down");
    assert_eq!(c.candidates(), strings(&["呢", "妮"]));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 6, 2)));
    c.press("Down");
    assert_eq!(c.cursor(), 1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "妮", "", &[], 0, 1)));
    assert!(c.press("space"));
    assert_eq!(*c.host.commits.borrow(), ["妮"]);
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x22, 0x28, 0x20]);
    assert_eq!(c.gw.count("PinyinSelect"), 0);
}

/// Digit keys: only a candidate on the current page is committed; a digit with no candidate on this page is swallowed, sends no request, and the composition is unchanged.
#[test]
fn digits_select_only_what_the_page_has() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key.push(key_ok(result(
        Out::Composing,
        "",
        "n",
        &["那", "哪", "呢"],
        0,
        1,
    )));
    c.press("n");
    assert!(
        c.press("5"),
        "digit 5 is consumed although the page has no 5th candidate"
    );
    assert_eq!(c.preedit(), "n");
    assert_eq!(c.candidates(), strings(&["那", "哪", "呢"]));
    assert_eq!(c.gw.count("PinyinSelect"), 0);

    c.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "哪", "", &[], 0, 1)));
    assert!(c.press("2"));
    assert_eq!(*c.host.commits.borrow(), ["哪"]);
    let selects = c.gw.calls_of("PinyinSelect");
    assert_eq!(selects.len(), 1);
    assert_eq!(selects[0].index_in_page, 1, "digit 2 sends index 1");
    assert_eq!(selects[0].snapshot, 1, "the page's snapshot is sent back");
    assert_eq!(selects[0].session_id, "s-1");
    assert_eq!(
        c.keys_sent(),
        [0x4E],
        "digits 5 and 2 are never sent as PinyinKey"
    );
}

/// Space after a partial commit: the remaining pinyin stays in the preedit and the candidates are regenerated; both spaces send PinyinKey(0x20).
#[test]
fn partial_commit_keeps_the_rest_of_the_pinyin() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(result(
        Out::Committed,
        "你",
        "hao",
        &["好", "号", "毫"],
        0,
        2,
    )));
    c.press("space");
    assert_eq!(*c.host.commits.borrow(), ["你"]);
    assert_eq!(c.preedit(), "hao");
    assert_eq!(c.candidates(), strings(&["好", "号", "毫"]));

    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "好", "", &[], 0, 1)));
    c.press("space");
    assert_eq!(*c.host.commits.borrow(), ["你", "好"]);
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x20, 0x20]);
    assert_eq!(c.gw.count("PinyinSelect"), 0);
}

/// Backspace: handed to the Gateway (VK_BACK 0x08); once the composition is empty, backspace is passed back to the application.
#[test]
fn backspace_belongs_to_the_gateway_until_the_composition_is_empty() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 3)));
    assert!(c.press("BackSpace"));
    assert_eq!(c.preedit(), "n");
    assert_eq!(c.candidates(), first_page(&N));

    c.gw.pinyin_key
        .push(key_ok(result(Out::Cancelled, "", "", &[], 0, 1)));
    assert!(
        c.press("BackSpace"),
        "the BackSpace that empties the composition is consumed"
    );
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());

    let before = c.keys_sent().len();
    assert!(
        !c.press("BackSpace"),
        "BackSpace with no composition goes to the application"
    );
    assert_eq!(c.keys_sent().len(), before, "and sends no request");
}

/// Esc: sends PinyinKey(0x1B); the Gateway clears the composition and the key is swallowed; with no composition it is passed back to the application and no request is sent. The plugin does not clear locally and does not send PinyinReset.
#[test]
fn escape_is_sent_to_the_gateway() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Cancelled, "", "", &[], 0, 1)));
    assert!(c.press("Escape"));
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    assert_eq!(c.keys_sent(), [0x4E, 0x49, 0x1B]);
    assert_eq!(c.gw.count("PinyinReset"), 0, "Escape sends no PinyinReset");

    let before = c.keys_sent().len();
    assert!(!c.press("Escape"));
    assert_eq!(c.keys_sent().len(), before);
    assert_eq!(c.gw.count("PinyinReset"), 0);
}

/// Unhandled keys: an unrelated key with no composition sends no request; during composition, when the Gateway says unhandled, the key is passed back to the application and the composition is unchanged.
#[test]
fn unhandled_keys_go_back_to_the_application() {
    let c = Ctx::new();
    for key in ["Tab", "1", "equal"] {
        assert!(
            !c.press(key),
            "{key} with no composition goes to the application"
        );
    }
    assert_eq!(c.gw.count("OpenSession"), 0);
    assert_eq!(
        c.gw.count("PinyinKey"),
        0,
        "none of those keys reaches the gateway"
    );

    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
    assert!(!c.press("7"));
    assert_eq!(c.preedit(), "ni");
    assert_eq!(c.candidates(), first_page(&NI));

    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
    assert!(!c.press("0"));

    let before = c.keys_sent().len();
    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
    assert!(!c.press("Tab"));
    assert_eq!(c.keys_sent().len(), before + 1);
    assert_eq!(
        *c.keys_sent().last().unwrap(),
        0x09,
        "Tab is sent as virtual key 0x09"
    );
    assert_eq!(c.preedit(), "ni", "the preedit survives those keys");
}

/// Key routing table (consistent with `map_key_sym` and the Gateway key path).
#[rustfmt::skip]
const FORWARDED: [(&str, u32); 30] = [
    ("BackSpace", 0x08), ("Tab", 0x09), ("Return", 0x0D), ("KP_Enter", 0x0D), ("Escape", 0x1B),
    ("Page_Up", 0x21), ("Page_Down", 0x22), ("End", 0x23), ("Home", 0x24), ("Left", 0x25),
    ("Up", 0x26), ("Right", 0x27), ("Down", 0x28), ("Insert", 0x2D), ("Delete", 0x2E),
    ("0", 0x30), ("7", 0x37), ("9", 0x39), ("KP_0", 0x60), ("KP_1", 0x61),
    ("semicolon", 0xBA), ("equal", 0xBB), ("comma", 0xBC), ("minus", 0xBD), ("period", 0xBE),
    ("slash", 0xBF), ("grave", 0xC0), ("bracketleft", 0xDB), ("backslash", 0xDC), ("bracketright", 0xDD),
];

#[test]
fn every_key_in_the_routing_table_reaches_the_gateway_only_while_composing() {
    let c = Ctx::new();
    for (name, _) in FORWARDED {
        assert!(
            !c.press(name),
            "without a composition, {name} goes to the application"
        );
    }
    assert_eq!(c.gw.count("OpenSession"), 0);
    assert_eq!(c.gw.count("PinyinKey"), 0);

    c.type_ni(1);
    let before = c.keys_sent().len();
    let mut expected: Vec<u32> = Vec::new();
    for (name, vk) in FORWARDED {
        c.gw.pinyin_key
            .push(key_ok(result(Out::Unhandled, "", "ni", &NI, 0, 2)));
        assert!(
            !c.press(name),
            "the gateway's unhandled answer sends {name} to the application"
        );
        expected.push(vk);
    }
    assert_eq!(
        c.keys_sent()[before..],
        expected[..],
        "each key reaches the gateway with its virtual key, in table order"
    );
    assert_eq!(c.preedit(), "ni");
    assert_eq!(c.candidates(), first_page(&NI));

    // Keys outside the table (no virtual key): not sent to the Gateway, even during composition.
    let outside = c.keys_sent().len();
    for name in ["F1", "Caps_Lock", "KP_Add"] {
        assert!(
            !c.press(name),
            "{name} goes to the application while composing"
        );
    }
    assert_eq!(c.keys_sent().len(), outside);
    assert_eq!(c.preedit(), "ni");
}

/// The Gateway returns CAPABILITY_UNAVAILABLE: the key is passed back to the application and the composition is dropped; the next key retries; the session is not reopened.
#[test]
fn capability_unavailable_drops_the_composition_and_keeps_the_session() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key.push(key_error(Code::CapabilityUnavailable));
    assert!(!c.press("n"));
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());

    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"), "the next key retries and is consumed");
    assert_eq!(c.preedit(), "n");

    c.gw.pinyin_key.push(key_error(Code::CapabilityUnavailable));
    assert!(!c.press("i"));
    assert_eq!(
        c.preedit(),
        "",
        "the composition is dropped on the frontend too"
    );

    c.gw.pinyin_key.push(key_ok(result(
        Out::Composing,
        "",
        "i",
        &["一", "衣", "医"],
        0,
        3,
    )));
    assert!(c.press("i"));
    assert_eq!(
        c.gw.count("OpenSession"),
        1,
        "the session is kept, not reopened"
    );
    assert_eq!(c.gw.count("PinyinKey"), 4);
}

/// Transport failure (OpenSession fails): the key is passed back to the application; the next key reopens the session.
#[test]
fn transport_failure_is_retried_on_the_next_key() {
    let c = Ctx::new();
    c.gw.open_session.push(open_down(tonic::Code::Unavailable));
    assert!(!c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 1);
    assert_eq!(
        c.gw.count("PinyinKey"),
        0,
        "no key is sent when the session cannot open"
    );
    assert!(c
        .host
        .warns
        .borrow()
        .iter()
        .any(|w| w.contains("OpenSession failed with gRPC status")));

    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 2);
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-2");
}

/// No server (address valid): the key is passed back to the application, nothing crashes, and each key returns within a bounded time.
#[test]
fn gateway_down_returns_within_bounded_time() {
    let dir = tempfile::tempdir().unwrap();
    let host = TestHost::new();
    let target = format!("unix:{}", dir.path().join("nobody-listens.sock").display());
    let client = client_for(&target, Duration::from_millis(700));
    let session =
        pinshuo_frontend_core::session::SessionTable::acquire(1, &client, &warn_to(&host));
    let ctl = pinshuo_frontend_core::pinyin::PinyinController::new(session, host.clone());
    ctl.set_symbol_source(std::rc::Rc::new(pinshuo_symbols::SymbolMode::default));
    for i in 0..2 {
        let start = Instant::now();
        let consumed = ctl.key(keysym("n"));
        let elapsed = start.elapsed();
        assert!(!consumed, "key {i} with no server goes to the application");
        assert!(
            elapsed < Duration::from_millis(1500),
            "key {i} returns in bounded time ({elapsed:?})"
        );
    }
    assert_eq!(host.shown_preedit(), "");
}

/// The Gateway does not answer in time: synchronous calls have a deadline, the key is passed back to the application, and the main thread does not hang.
#[test]
fn a_late_answer_goes_to_the_application_at_the_deadline() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key.push(
        key_ok(result(Out::Composing, "", "n", &N, 0, 1)).delayed(Duration::from_millis(2000)),
    );
    let start = Instant::now();
    let consumed = c.press("n");
    let elapsed = start.elapsed();
    assert!(
        !consumed,
        "a key the gateway answers too late goes to the application"
    );
    assert!(
        elapsed < Duration::from_millis(1500),
        "the key returns at its deadline, not when the gateway answers ({elapsed:?})"
    );
    assert!(
        elapsed >= Duration::from_millis(600),
        "and it did wait for the deadline ({elapsed:?})"
    );
    assert_eq!(c.preedit(), "");
}

/// The composition is lost on the Gateway: an UNHANDLED result with composition_lost clears the preedit; afterwards the user can keep typing;
/// a page-turn key that gets the business error STALE_CANDIDATES clears the composition and hands the key back.
#[test]
fn a_lost_composition_is_cleared() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(lost(result(Out::Unhandled, "", "", &[], 0, 1))));
    assert!(!c.press("7"));
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());

    c.gw.pinyin_key.push(key_ok(result(
        Out::Composing,
        "",
        "i",
        &["一", "衣", "医"],
        0,
        3,
    )));
    assert!(c.press("i"), "the user can continue typing after the loss");
    assert_eq!(c.preedit(), "i");
    assert_eq!(c.candidates(), strings(&["一", "衣", "医"]));

    c.gw.pinyin_key.push(key_error(Code::StaleCandidates));
    assert!(!c.press("Page_Down"));
    assert_eq!(c.preedit(), "");
    assert!(
        c.candidates().is_empty(),
        "a refused page key clears the composition"
    );
}

/// composition_lost arrives together with a COMPOSING result: first clear the old preedit and candidates, then show the preedit and candidates of the new result.
#[test]
fn lost_together_with_a_new_composing_result_shows_the_new_result() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(lost(result(
        Out::Composing,
        "",
        "i",
        &["一", "衣", "医"],
        1,
        3,
    ))));
    assert!(c.press("i"));
    assert_eq!(
        c.preedit(),
        "i",
        "the final preedit is the new result's, not the old one and not empty"
    );
    assert_eq!(c.candidates(), strings(&["一", "衣", "医"]));
    assert_eq!(c.cursor(), 1);
}

/// Focus out and input method switch: resets the composition (PinyinReset) and closes the session (CloseSession), in that order; the next input opens a new session.
#[test]
fn release_resets_then_closes_and_the_next_key_opens_a_new_session() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_reset.push(reset_ok());
    c.gw.close_session.push(close_ok());
    c.ctl.release();
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    let resets = c.gw.calls_of("PinyinReset");
    let closes = c.gw.calls_of("CloseSession");
    assert_eq!((resets.len(), closes.len()), (1, 1));
    assert_eq!(
        (resets[0].session_id.as_str(), closes[0].session_id.as_str()),
        ("s-1", "s-1")
    );
    assert!(
        resets[0].seq < closes[0].seq,
        "PinyinReset goes before CloseSession: {:?}",
        c.gw.calls()
    );
    assert!(!c.session.is_open());
    assert_eq!(c.session.users(), 0);

    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 2);
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-2");
}

/// The application resets the input box: the composition is cleared (PinyinReset), the session is kept (no CloseSession).
#[test]
fn an_application_reset_keeps_the_session() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_reset.push(reset_ok());
    c.ctl.reset_by_application();
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    assert_eq!(c.gw.count("PinyinReset"), 1);
    assert_eq!(c.gw.count("CloseSession"), 0);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    c.press("n");
    assert_eq!(c.gw.count("OpenSession"), 1);
    assert_eq!(
        c.gw.calls_of("PinyinKey").last().unwrap().session_id,
        "s-1",
        "after the reset, typing uses the same session"
    );
}

/// Input context destroyed (controller destroyed): resets the composition and closes the session, PinyinReset first, then CloseSession.
#[test]
fn dropping_the_controller_resets_and_closes() {
    let Ctx {
        gw,
        host,
        session,
        ctl,
        _dir,
    } = Ctx::new();
    gw.open_session.push(open_ok("s-1"));
    gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    ctl.key(keysym("n"));
    gw.pinyin_reset.push(reset_ok());
    gw.close_session.push(close_ok());
    drop(ctl);
    let resets = gw.calls_of("PinyinReset");
    let closes = gw.calls_of("CloseSession");
    assert_eq!((resets.len(), closes.len()), (1, 1));
    assert_eq!(
        (resets[0].session_id.as_str(), closes[0].session_id.as_str()),
        ("s-1", "s-1")
    );
    assert!(resets[0].seq < closes[0].seq);
    assert!(!session.is_open());
    drop(host);
}

/// Clicking a row of the candidate window: the same as pressing the digit key, it commits that row.
#[test]
fn clicking_a_row_selects_it() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "泥", "", &[], 0, 1)));
    assert_eq!(
        c.candidates().len(),
        5,
        "the candidate window is shown before the click"
    );
    c.ctl.pick_row(1);
    assert_eq!(*c.host.commits.borrow(), ["泥"]);
    let selects = c.gw.calls_of("PinyinSelect");
    assert_eq!(selects.len(), 1);
    assert_eq!(selects[0].index_in_page, 1);

    // A click with no composition does nothing.
    c.ctl.pick_row(0);
    assert_eq!(c.gw.count("PinyinSelect"), 1);

    // During composition, a row out of range (negative, or not on the page) does nothing; a row on the page is selected as usual.
    c.gw.pinyin_key.push(key_ok(result(
        Out::Composing,
        "",
        "n",
        &["那", "哪", "呢"],
        0,
        2,
    )));
    c.press("n");
    for row in [-1, 3, 4, 9] {
        c.ctl.pick_row(row);
    }
    assert_eq!(
        c.gw.count("PinyinSelect"),
        1,
        "rows outside the 3-candidate page send nothing"
    );
    c.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "呢", "", &[], 0, 1)));
    c.ctl.pick_row(2);
    assert_eq!(c.gw.count("PinyinSelect"), 2);
    assert_eq!(c.gw.calls_of("PinyinSelect")[1].index_in_page, 2);
}

/// Enter: during composition sends PinyinKey(0x0D). If it carries commit text, it commits and the composition is cleared; if unhandled, it is passed back and the composition is unchanged. With no composition, no session is opened and no request is sent.
#[test]
fn enter() {
    let c = Ctx::new();
    assert!(!c.press("Return"));
    assert_eq!(c.gw.count("OpenSession"), 0);
    assert_eq!(c.gw.count("PinyinKey"), 0);

    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    c.press("n");
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 1)));
    assert!(c.press("Return"));
    assert_eq!(*c.host.commits.borrow(), ["你"]);
    assert_eq!(c.preedit(), "");
    assert_eq!(c.keys_sent(), [0x4E, 0x0D]);

    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 2)));
    c.press("n");
    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "n", &N, 0, 2)));
    assert!(
        !c.press("Return"),
        "a Return the gateway does not handle goes to the application"
    );
    assert_eq!(c.preedit(), "n");
    assert_eq!(c.candidates(), first_page(&N));
    assert_eq!(
        c.host.commits.borrow().len(),
        1,
        "an unhandled Return commits nothing"
    );
    assert_eq!(c.keys_sent(), [0x4E, 0x0D, 0x4E, 0x0D]);
}

/// UNKNOWN_SESSION: the Gateway no longer recognizes this session. The key is passed back to the application and the local composition is dropped; the next key reopens the session with OpenSession.
#[test]
fn unknown_session_reopens_on_the_next_key() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_error(Code::UnknownSession));
    assert!(!c.press("k"));
    assert_eq!(c.preedit(), "");
    assert!(c.candidates().is_empty());
    assert_eq!(
        c.gw.count("OpenSession"),
        1,
        "the failing key does not reopen the session by itself"
    );

    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 3)));
    assert!(c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 2);
    assert_eq!(c.gw.calls_of("PinyinKey").last().unwrap().session_id, "s-2");
    assert_eq!(c.preedit(), "n");
    assert_eq!(c.candidates(), first_page(&N));
}

fn contains_word(text: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let mut from = 0;
    while let Some(found) = text[from..].find(word) {
        let at = from + found;
        let end = at + word.len();
        let starts = at == 0 || !bytes[at - 1].is_ascii_alphabetic();
        let ends = end >= bytes.len() || !bytes[end].is_ascii_alphabetic();
        if starts && ends {
            return true;
        }
        from = at + 1;
    }
    false
}

/// The log must not contain pinyin letters or candidate text: compose with the zqxv sequence (which looks like no pinyin) shown in the preedit; no log line written by the core may contain it.
#[test]
fn logs_hold_no_pinyin_and_no_candidates() {
    let c = Ctx::new();
    c.gw.open_session.push(open_ok("s-1"));
    let mut pinyin = String::new();
    for letter in ["z", "q", "x", "v"] {
        pinyin.push_str(letter);
        c.gw.pinyin_key
            .push(key_ok(result(Out::Composing, "", &pinyin, &["咋"], 0, 1)));
        c.press(letter);
    }
    assert_eq!(
        c.preedit(),
        "zqxv",
        "the probe sequence is shown as the preedit"
    );

    // Make the log actually contain content: one transport failure, one loss, one business error.
    c.gw.pinyin_key.push(key_error(Code::UnknownSession));
    c.press("a");
    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(lost(result(Out::Unhandled, "", "", &[], 0, 1))));
    c.press("b");
    let logs = c.host.all_logs();
    assert!(
        !logs.is_empty(),
        "the scenario did write logs, so the check below is not vacuous"
    );
    for line in &logs {
        for shown in ["z", "zq", "zqx", "zqxv", "咋"] {
            assert!(
                !contains_word(line, shown),
                "log line leaks {shown:?}: {line}"
            );
        }
    }
    // Self-check: word-boundary matching finds the complete word, ignoring substrings hidden inside other words.
    assert!(contains_word("pinshuo: preedit ni", "ni") && contains_word("x:n", "n"));
    assert!(!contains_word("Loaded addon unicode", "ni") && !contains_word("ning", "n"));
}

/// Voice in progress: pinyin keys are not handled and no request is sent.
#[test]
fn voice_in_progress_blocks_pinyin_keys() {
    let c = Ctx::new();
    c.session.set_voice_active(true);
    assert!(!c.press("n"));
    assert_eq!(c.gw.count("OpenSession"), 0);
    c.session.set_voice_active(false);
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
}

/// Panel version: incremented on every redraw; voice uses it to tell whether its own short hint is still valid.
#[test]
fn every_render_bumps_the_panel_epoch() {
    let c = Ctx::new();
    let before = c.session.panel_epoch();
    c.type_ni(1);
    assert_eq!(c.session.panel_epoch(), before + 2, "two keys, two renders");
}
