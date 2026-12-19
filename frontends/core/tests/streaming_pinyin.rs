//! Streaming segmented input wired into the pinyin controller (decision 0021): after `PinyinController::set_streaming(true)`, key presses no longer go through `PinyinKey`,
//! everything is echoed locally, resolve requests go to the fake Gateway in the background (`PinyinResolve`), and the test pushes the results back through the event stream.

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
        assert!(c.press(&name), "key {name} should be consumed");
    }
}

/// Waits until a request for some revision of some segment has reached the fake Gateway, and returns (segment number, revision number).
fn resolve_of(c: &Ctx, letters: &str) -> (u64, u64) {
    assert!(
        c.host
            .pump_until(WAIT, || c.gw.calls_of("PinyinResolve").iter().any(|r| r.letters == letters)),
        "{letters} request should arrive"
    );
    let call = c
        .gw
        .calls_of("PinyinResolve")
        .into_iter()
        .rev()
        .find(|r| r.letters == letters)
        .expect("a request exists");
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
    assert_eq!(c.preedit(), "ni hao", "letters are shown immediately even with no reply");
    assert!(c.ctl.composing());
    assert!(c.session.pinyin_composing());
    assert_eq!(c.gw.count("PinyinKey"), 0, "not through the synchronous key path");
    assert_eq!(c.gw.count("OpenSession"), 1, "only the first letter opens the session");

    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinResolve") == 5));
    let letters: Vec<String> = c
        .gw
        .calls_of("PinyinResolve")
        .into_iter()
        .map(|r| r.letters)
        .collect();
    assert_eq!(letters, ["n", "ni", "h", "ha", "hao"], "sent in the order they were entered");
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
    // The cursor is on the last segment and the preedit shows pinyin: "你 hao" already holds before the result for "hao" arrives;
    // only the candidate page of the last segment shows that both events have been handled (events are handled in order).
    assert!(c.host.pump_until(WAIT, || c.ctl.view().page.texts == ["好", "号", "浩"]));
    assert_eq!(c.preedit(), "你 hao");

    // Select the second candidate and press Enter: the whole composition commits at once.
    assert!(c.press("2"));
    assert_eq!(c.preedit(), "你 hao", "the segment under the cursor shows pinyin");
    assert!(c.press("Return"));
    assert_eq!(*c.host.commits.borrow(), vec!["你号".to_string()]);
    assert!(!c.ctl.composing());
    assert!(!c.session.pinyin_composing());
    assert_eq!(c.gw.count("PinyinSelect"), 0);
}

#[test]
fn the_picked_segments_are_reported_to_the_gateway_when_the_composition_is_committed() {
    let c = streaming_ctx();
    type_text(&c, "ni hao");
    let ni = resolve_of(&c, "ni");
    let hao = resolve_of(&c, "hao");
    c.gw.push_pinyin_event(resolved(ni.0, ni.1, 1, &["你", "尼", "泥"]));
    c.gw.push_pinyin_event(resolved(hao.0, hao.1, 2, &["好", "号", "浩"]));
    assert!(c.host.pump_until(WAIT, || c.ctl.view().page.texts == ["好", "号", "浩"]));
    assert!(c.press("2")); // 号, the second candidate of "hao"
    assert!(c.gw.calls_of("PinyinReportSelections").is_empty(), "nothing is reported before the commit");
    assert!(c.press("Return"));
    assert_eq!(*c.host.commits.borrow(), vec!["你号".to_string()]);

    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinReportSelections") == 1), "reported once, in the background");
    let call = &c.gw.calls_of("PinyinReportSelections")[0];
    assert_eq!(call.session_id, "s-1");
    // Only "hao" was picked. "ni" was closed with a space, which only ends the segment: its top candidate went in by default, so it is not a decision.
    let got: Vec<(&str, &str, u32)> = call.reported.iter().map(|r| (r.letters.as_str(), r.text.as_str(), r.rank)).collect();
    assert_eq!(got, [("hao", "号", 1)]);
    assert_eq!(call.reported[0].shown.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["好", "号", "浩"]);
}

#[test]
fn escape_reports_nothing() {
    let c = streaming_ctx();
    type_text(&c, "ni hao");
    let ni = resolve_of(&c, "ni");
    c.gw.push_pinyin_event(resolved(ni.0, ni.1, 1, &["你", "尼", "泥"]));
    assert!(c.press("Escape"));
    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinResolveCancel") == 2));
    assert_eq!(c.gw.count("PinyinReportSelections"), 0);
}

#[test]
fn a_stale_revision_is_ignored_and_ctrl_arrows_jump_between_segments() {
    let c = streaming_ctx();
    type_text(&c, "ni hao");
    let n = resolve_of(&c, "n");
    let ni = resolve_of(&c, "ni");
    let hao = resolve_of(&c, "hao");
    // A late result for the old revision ("n") arrives: dropped.
    c.gw.push_pinyin_event(resolved(n.0, n.1, 1, &["那"]));
    c.gw.push_pinyin_event(resolved(ni.0, ni.1, 2, &["你", "尼", "泥"]));
    c.gw.push_pinyin_event(resolved(hao.0, hao.1, 3, &["好"]));
    // Same as above: wait for the candidate page of the last segment ("hao") to appear, which shows that the results for "ni" and "hao" have both been handled, then move the cursor.
    assert!(c.host.pump_until(WAIT, || c.ctl.view().page.texts == ["好"]));
    assert_eq!(c.preedit(), "你 hao");

    assert!(c.ctl.key_with_ctrl(keysym("Left")));
    assert_eq!(c.preedit(), "ni 好");
    assert_eq!(c.ctl.view().page.texts, ["你", "尼", "泥"]);
    c.ctl.pick_row(1);
    assert_eq!(c.preedit(), "尼 hao", "selecting confirms at once; the cursor returns to the end");
    c.ctl.pick_segment(0);
    assert_eq!(c.ctl.view().page.texts, ["你", "尼", "泥"]);
    assert!(!c.ctl.key_with_ctrl(keysym("a")), "other Ctrl keys are passed back to the application");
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
    assert!(!c.ctl.set_streaming(false), "no switching during composition");
    assert!(c.ctl.streaming());
    assert!(c.press("Escape"));
    assert!(c.ctl.set_streaming(false));
    assert!(!c.ctl.streaming());
    // After turning it off, back to the synchronous path: letters go through PinyinKey (no scripted reply, so the key is passed back).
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
        "the same request is sent again"
    );
    let calls = c.gw.calls_of("PinyinResolve");
    assert_eq!((calls[0].segment_id, calls[0].revision), (calls[1].segment_id, calls[1].revision));
}
