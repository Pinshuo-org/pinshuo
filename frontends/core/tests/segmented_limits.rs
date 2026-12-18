//! Length limits of streaming segmented input: the Gateway accepts at most 64 letters per segment (`PinyinResolve` returns `INVALID_REQUEST` beyond that).
//! When more than 64 letters are typed in a row within one segment, the frontend must:
//!
//! 1. still consume the keys and echo them locally as usual, and not drop any letters;
//! 2. not retry a request that is bound to be rejected over and over: on `INVALID_REQUEST` the frontend retries for about 1 second (20 times), treating it as "the stream is not registered yet",
//!    during which every request queued behind it on the same background queue (other segments, cancels) is blocked;
//! 3. the over-long segment must not affect other segments: the rest still resolve as usual;
//! 4. in the text committed on Enter, the over-long segment commits its raw letters, none missing.
//!
//! Item 2 above did not hold before; see the upper-bound check in `GatewayResolver::resolve`.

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
        assert!(c.press(&name), "key {name} should be consumed");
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

/// How long the longest run of letters in a request is.
fn longest_request(c: &Ctx) -> usize {
    c.gw.calls_of("PinyinResolve").iter().map(|r| r.letters.len()).max().unwrap_or(0)
}

#[test]
fn a_segment_longer_than_the_gateway_limit_keeps_echoing_and_commits_every_letter() {
    let c = streaming_ctx();
    let long = "a".repeat(RESOLVE_MAX_LETTERS + 36);
    type_letters(&c, &long);
    assert_eq!(c.preedit(), long, "over-long input is also echoed locally, no letter lost");
    assert!(c.ctl.composing());

    assert!(c.press("Return"));
    assert_eq!(*c.host.commits.borrow(), vec![long], "an over-long segment with no resolve result commits its raw letters");
    assert!(!c.ctl.composing());
}

#[test]
fn a_request_the_gateway_is_bound_to_refuse_is_not_sent_and_does_not_block_the_queue() {
    let c = streaming_ctx();
    type_letters(&c, &"n".repeat(RESOLVE_MAX_LETTERS + 1));
    // After the 65th letter this segment is over the limit: a space starts a new segment, and then one normal segment is typed.
    assert!(c.press("space"));
    type_letters(&c, "ni");

    let started = Instant::now();
    assert!(
        c.host.pump_until(WAIT, || c.gw.calls_of("PinyinResolve").iter().any(|r| r.letters == "ni")),
        "the normal segment after the over-long one must reach the Gateway quickly, not be blocked by the over-long segment retries"
    );
    let waited = started.elapsed();
    assert!(waited < Duration::from_millis(500), "waited {waited:?}: the over-long segment blocked the queue");
    assert!(
        longest_request(&c) <= RESOLVE_MAX_LETTERS,
        "requests over {RESOLVE_MAX_LETTERS} letters must not be sent (the Gateway always rejects them); the longest one sent was {}",
        longest_request(&c)
    );

    let ni = c.gw.calls_of("PinyinResolve").into_iter().rev().find(|r| r.letters == "ni").unwrap();
    c.gw.push_pinyin_event(resolved(ni.segment_id, ni.revision, 1, &["你", "尼"]));
    assert!(c.host.pump_until(WAIT, || c.ctl.view().segments.last().is_some_and(|s| s.text == "你")), "the other segments still resolve");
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
        "after backing down to {RESOLVE_MAX_LETTERS} letters, the resolve request is sent again"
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
