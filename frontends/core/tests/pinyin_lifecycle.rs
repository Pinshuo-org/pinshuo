//! The pinyin lifecycle on the frontend side (decision 0071): `PinyinController` keeps one `PinyinLifecycle` for the composition in progress and one for the most recent commit while it can still be undone.
//! These tests follow one pinyin input through its stages and check how each one ends, and what the Gateway is told. Requirements LC1 to LC12 in `docs/testing/pinyin-input-requirements.md`.
//! Nothing here reads the machine's settings or a real desktop: the fake Gateway and the test host stand in for both, and no text or pinyin is printed.

mod common;

use std::time::Duration;

use common::host::*;
use pinshuo_chain::lifecycle::Outcome;
use pinshuo_chain::pinyin::{PinyinStage, PinyinState};
use pinshuo_frontend_core::commit_watch::SETTLE_WINDOW;
use pinshuo_proto::client as pb;
use pinshuo_proto::client::PinyinOutcome as Out;

const COMPOSING: Option<PinyinState> = Some(PinyinState::At(PinyinStage::Composing));
const COMMITTED: Option<PinyinState> = Some(PinyinState::At(PinyinStage::Committed));

fn done(outcome: Outcome) -> Option<PinyinState> {
    Some(PinyinState::Done(outcome))
}

fn commit_ni(c: &Ctx) {
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
}

fn retracts(c: &Ctx) -> Vec<bool> {
    c.gw.calls_of("PinyinReset").iter().map(|r| r.retract).collect()
}

/// The `SpeechOutcomeKind` values the Gateway has been told about, in arrival order. The report is sent from a runtime thread and never waited for, so this waits (briefly) until `expected` have come.
fn reported(c: &Ctx, expected: usize) -> Vec<i32> {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let calls = c.gw.calls_of("SpeechOutcome");
        if calls.len() >= expected || std::time::Instant::now() > deadline {
            return calls.iter().map(|call| call.action).collect();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Gives a report that should not exist a moment to show up, then says what arrived.
fn reported_nothing_more(c: &Ctx, expected: usize) -> Vec<i32> {
    std::thread::sleep(Duration::from_millis(100));
    let kinds = reported(c, expected);
    assert_eq!(kinds.len(), expected, "{kinds:?}");
    kinds
}

const PINYIN_SETTLED: i32 = pb::SpeechOutcomeKind::PinyinSettled as i32;

#[test]
fn lc1_a_commit_goes_composing_committed() {
    let c = Ctx::new();
    assert_eq!((c.ctl.composition_state(), c.ctl.commit_state()), (None, None), "nothing before the first letter");
    c.type_ni(1);
    assert_eq!(c.ctl.composition_state(), COMPOSING, "the first letter starts the lifecycle");
    assert_eq!(c.ctl.commit_state(), None);
    c.gw.pinyin_key.push(key_ok(result(Out::Committed, "你", "", &[], 0, 2)));
    assert!(c.press("space"));
    assert_eq!(c.ctl.commit_state(), COMMITTED, "inserted; a Backspace would still undo it");
    assert_eq!(c.ctl.composition_state(), None, "the composition's lifecycle moved to the commit; no letters are left");
    assert!(c.ctl.view().preedit.is_empty());
}

#[test]
fn lc2_a_partial_commit_starts_the_next_lifecycle_for_the_letters_left() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(result(Out::Committed, "你", "n", &N, 0, 2)));
    assert!(c.press("space"));
    assert_eq!(c.ctl.commit_state(), COMMITTED);
    assert_eq!(c.ctl.composition_state(), COMPOSING, "the letters that are left are a new input");
    // The next key is a key like any other: it ends the window of the first commit, and the second input goes on.
    c.gw.pinyin_key.push(key_ok(result(Out::Composing, "", "ni", &NI, 0, 3)));
    assert!(c.press("i"));
    assert_eq!(c.ctl.commit_state(), done(Outcome::Settled));
    assert_eq!(c.ctl.composition_state(), COMPOSING);
    assert_eq!(reported(&c, 1), [PINYIN_SETTLED]);
}

#[test]
fn lc3_a_composition_that_is_gone_without_a_commit_is_cancelled() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(result(Out::Cancelled, "", "", &[], 0, 2)));
    assert!(c.press("Escape"));
    assert!(!c.ctl.composing());
    assert_eq!(c.ctl.composition_state(), done(Outcome::Cancelled));
    assert_eq!(c.ctl.commit_state(), None, "nothing was committed");
    assert_eq!(reported_nothing_more(&c, 0), Vec::<i32>::new(), "a cancel is the frontend's to know and nobody else's to count");
}

#[test]
fn lc4_backspace_as_the_first_key_after_a_commit_is_undone_and_is_not_reported_twice() {
    let c = Ctx::new();
    commit_ni(&c);
    c.gw.pinyin_reset.push(reset_ok());
    assert!(!c.press("BackSpace"), "the backspace itself still goes to the application");
    assert_eq!(c.ctl.commit_state(), done(Outcome::Undone));
    assert_eq!(retracts(&c), vec![true], "Undone reaches the Gateway as the retract flag, which also undoes the lexicon count");
    assert_eq!(reported_nothing_more(&c, 0), Vec::<i32>::new(), "so there is no second report for it");
}

#[test]
fn lc5_any_other_key_leaves_the_text_in_place_and_is_reported_once() {
    let c = Ctx::new();
    commit_ni(&c);
    assert!(!c.press("Left"));
    assert_eq!(c.ctl.commit_state(), done(Outcome::Settled));
    assert_eq!(reported(&c, 1), [PINYIN_SETTLED]);
    // A later Backspace is not "right after the commit" any more, and nothing is reported a second time.
    assert!(!c.press("BackSpace"));
    assert_eq!(c.gw.count("PinyinReset"), 0);
    assert_eq!(reported_nothing_more(&c, 1), [PINYIN_SETTLED]);
}

#[test]
fn lc6_the_window_running_out_settles_a_commit_and_a_later_backspace_is_not_a_retract() {
    let c = Ctx::new();
    commit_ni(&c);
    assert_eq!(c.host.pending_timers(), 1, "one timer for the window");
    assert_eq!(c.host.fire_timers(SETTLE_WINDOW), 1);
    assert_eq!(c.ctl.commit_state(), done(Outcome::Settled));
    assert_eq!(reported(&c, 1), [PINYIN_SETTLED]);
    assert!(!c.press("BackSpace"));
    assert_eq!(c.gw.count("PinyinReset"), 0, "the window is over, like the Gateway's own rollback window");
    assert_eq!(c.host.fire_timers(SETTLE_WINDOW), 0);
    assert_eq!(reported_nothing_more(&c, 1), [PINYIN_SETTLED], "a second ending changes nothing and reports nothing");
}

#[test]
fn lc7_a_reset_or_focus_leaving_ends_a_composition_lost_and_a_commit_settled() {
    // The application resets the field while composing.
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_reset.push(reset_ok());
    c.ctl.reset_by_application();
    assert_eq!(c.ctl.composition_state(), done(Outcome::Lost));
    assert_eq!(c.ctl.commit_state(), None);

    // Focus leaves right after a commit.
    let c = Ctx::new();
    commit_ni(&c);
    c.ctl.release();
    assert_eq!(c.ctl.commit_state(), done(Outcome::Settled));
    assert_eq!(reported(&c, 1), [PINYIN_SETTLED], "the report races the close of the session and is still counted");
}

#[test]
fn lc8_a_failed_call_ends_the_composition_failed() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_error(pb::ClientErrorCode::CapabilityUnavailable));
    assert!(!c.press("a"));
    assert_eq!(c.ctl.composition_state(), done(Outcome::Failed));
    assert!(!c.ctl.composing());
}

#[test]
fn lc9_a_commit_in_a_sensitive_field_is_never_reported() {
    let c = Ctx::new();
    c.host.field_kind.set(pb::InputFieldKind::Sensitive as i32);
    commit_ni(&c);
    assert_eq!(c.ctl.commit_state(), COMMITTED, "the lifecycle is still kept: it is state, not a record");
    assert!(!c.press("Left"));
    assert_eq!(c.ctl.commit_state(), done(Outcome::Settled));
    assert_eq!(reported_nothing_more(&c, 0), Vec::<i32>::new(), "nothing about a password field leaves the process, not even a count");
}

#[test]
fn lc10_a_caret_event_does_not_end_the_window_so_the_lexicon_rollback_still_arms() {
    let c = Ctx::new();
    commit_ni(&c);
    // Most applications report a caret move right after our own commit; ADR 0062 clears the ledger on it, which settles a voice commit. A pinyin commit keeps its window.
    c.ctl.caret_moved();
    assert_eq!(c.ctl.commit_state(), COMMITTED);
    c.gw.pinyin_reset.push(reset_ok());
    assert!(!c.press("BackSpace"));
    assert_eq!(retracts(&c), vec![true]);
    assert_eq!(c.ctl.commit_state(), done(Outcome::Undone));
}

#[test]
fn lc11_a_composition_the_gateway_lost_ends_lost() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key.push(key_ok(lost(result(Out::Cancelled, "", "", &[], 0, 3))));
    assert!(c.press("a"));
    assert_eq!(c.ctl.composition_state(), done(Outcome::Lost));
    assert!(!c.ctl.composing());
}

#[test]
fn lc12_the_lifecycle_log_lines_carry_names_only() {
    let c = Ctx::new();
    commit_ni(&c);
    assert!(!c.press("Left"));
    let lines: Vec<String> = c.host.all_logs().into_iter().filter(|line| line.contains("lifecycle")).collect();
    assert!(lines.iter().any(|line| line.ends_with("Committed -> Settled")), "{lines:?}");
    for line in &lines {
        assert!(!line.contains('你') && !line.contains("ni"), "no text and no letters in a log line: {line}");
    }
}
