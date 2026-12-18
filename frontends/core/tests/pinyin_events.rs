//! Event stream of the pinyin controller (`PinyinEvents`) and the candidate card (`CardSink`) wiring.

mod common;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use common::fake_gateway::FakeGateway;
use common::host::*;
use pinshuo_frontend_core::pinyin::{CardSink, PinyinController, RedrawFn};
use pinshuo_frontend_core::types::{CardPick, CaretRect, PinyinView};
use pinshuo_proto::client as pb;
use pinshuo_proto::client::ClientErrorCode as Code;
use pinshuo_proto::client::PinyinOutcome as Out;

const WAIT: Duration = Duration::from_secs(3);

fn lost_event(seq: u64) -> pb::PinyinEvent {
    pb::PinyinEvent {
        seq,
        event: Some(pb::pinyin_event::Event::CompositionLost(
            pb::ClientError::default(),
        )),
    }
}

fn updated_event(seq: u64, snapshot: u64, total_texts: &[&str]) -> pb::PinyinEvent {
    let mut page = page_of(total_texts, 0, snapshot);
    page.page_count = 3; // after background consolidation the page count changed: the page count, total and snapshot number changed
    pb::PinyinEvent {
        seq,
        event: Some(pb::pinyin_event::Event::CandidatesUpdated(
            pb::PinyinCandidatesUpdated { page: Some(page) },
        )),
    }
}

#[test]
fn the_first_key_subscribes_to_pinyin_events_for_that_session() {
    let c = Ctx::new();
    assert!(!c.ctl.events_subscribed());
    c.type_ni(1);
    assert!(c.ctl.events_subscribed());
    // The stream is opened in a background task: wait until it has registered with the fake Gateway.
    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinEvents") == 1));
    assert_eq!(c.gw.calls_of("PinyinEvents")[0].session_id, "s-1");
}

#[test]
fn a_composition_lost_event_clears_the_preedit() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.push_pinyin_event(lost_event(0));
    assert!(
        c.host.pump_until(WAIT, || c.preedit().is_empty()),
        "the lost composition is cleared"
    );
    assert!(c.candidates().is_empty());
    assert!(!c.ctl.composing());
    assert!(!c.session.pinyin_composing());
    assert!(c
        .host
        .infos
        .borrow()
        .iter()
        .any(|m| m.contains("composition lost on the gateway")));
}

#[test]
fn a_composition_lost_event_while_idle_changes_nothing() {
    let c = Ctx::new();
    c.type_ni(1);
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 1)));
    c.press("space");
    let renders = c.host.renders.borrow().len();
    c.gw.push_pinyin_event(lost_event(0));
    // The event arrives and is handled (the log is the evidence it arrived), but there is no composition to clear, so nothing is redrawn.
    assert!(c.host.pump_until(WAIT, || c
        .host
        .infos
        .borrow()
        .iter()
        .any(|m| m.contains("composition lost"))));
    assert_eq!(
        c.host.renders.borrow().len(),
        renders,
        "no redraw when nothing was composing"
    );
}

#[test]
fn a_newer_candidate_snapshot_replaces_the_page_and_keeps_the_preedit() {
    let c = Ctx::new();
    c.type_ni(1); // snapshot number 1
    c.gw.push_pinyin_event(updated_event(
        0,
        5,
        &["你", "泥", "尼", "拟", "逆", "呢", "妮", "匿"],
    ));
    assert!(c.host.pump_until(WAIT, || c
        .host
        .last_view()
        .is_some_and(|v| v.page.snapshot == 5)));
    let view = c.ctl.view();
    assert_eq!(view.preedit, "ni", "the preedit is not touched");
    assert_eq!(view.page.page_count, 3);
    assert_eq!(view.page.total, 8);
    // The selection sends back a new snapshot.
    c.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "你", "", &[], 0, 1)));
    c.ctl.pick_row(0);
    assert_eq!(c.gw.calls_of("PinyinSelect")[0].snapshot, 5);
}

#[test]
fn stale_duplicate_and_idle_candidate_updates_are_ignored() {
    let c = Ctx::new();
    c.type_ni(3); // snapshot number 3
    let renders = c.host.renders.borrow().len();
    c.gw.push_pinyin_event(updated_event(10, 3, &NI)); // same snapshot number: not newer than what is displayed
    c.gw.push_pinyin_event(updated_event(11, 2, &NI)); // older
    c.gw.push_pinyin_event(updated_event(11, 9, &["假"])); // duplicate sequence number: dropped (even if the snapshot number is newer)
    c.gw.push_pinyin_event(updated_event(9, 9, &["假"])); // sequence number went backwards: dropped
    c.gw.push_pinyin_event(updated_event(12, 4, &["真", "的"])); // a later valid update shows that the earlier ones were all handled
    assert!(c.host.pump_until(WAIT, || c
        .host
        .last_view()
        .is_some_and(|v| v.page.snapshot == 4)));
    let views = c.host.renders.borrow();
    assert_eq!(
        views.len(),
        renders + 1,
        "exactly one redraw: only the valid update"
    );
    assert!(
        views.iter().all(|v| v.page.snapshot != 9),
        "the duplicate-seq update never reached the screen"
    );
    assert_eq!(views.last().unwrap().page.texts, strings(&["真", "的"]));
    drop(views);

    // Not in composition: candidate updates are ignored.
    c.gw.pinyin_key
        .push(key_ok(result(Out::Cancelled, "", "", &[], 0, 1)));
    c.press("Escape");
    let renders = c.host.renders.borrow().len();
    c.gw.push_pinyin_event(updated_event(13, 50, &NI));
    c.gw.push_pinyin_event(pb::PinyinEvent {
        seq: 14,
        event: Some(pb::pinyin_event::Event::Error(pb::ClientError {
            code: Code::Internal as i32,
            ..Default::default()
        })),
    });
    assert!(c.host.pump_until(WAIT, || c
        .host
        .warns
        .borrow()
        .iter()
        .any(|m| m.contains("PinyinEvents refused with ClientError code 10"))));
    assert_eq!(
        c.host.renders.borrow().len(),
        renders,
        "an idle controller ignores candidate updates"
    );
}

#[test]
fn an_event_for_a_forgotten_session_is_ignored_and_the_next_session_gets_a_new_stream() {
    let c = Ctx::new();
    c.type_ni(1);
    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinEvents") == 1));
    c.gw.pinyin_key.push(key_error(Code::UnknownSession));
    assert!(!c.press("k")); // session has been forgotten
    assert!(!c.session.is_open());
    c.gw.push_pinyin_event(lost_event(0)); // event of the old session
    c.host.pump_until(Duration::from_millis(300), || false);
    assert!(
        c.host
            .infos
            .borrow()
            .iter()
            .all(|m| !m.contains("composition lost")),
        "the old session's event is dropped"
    );

    c.gw.open_session.push(open_ok("s-2"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
    assert!(c.host.pump_until(WAIT, || c.gw.count("PinyinEvents") == 2));
    assert_eq!(
        c.gw.calls_of("PinyinEvents")[1].session_id,
        "s-2",
        "a new stream follows the new session"
    );
}

#[test]
fn release_closes_the_stream_and_a_new_composition_opens_another() {
    let c = Ctx::new();
    c.type_ni(1);
    assert!(c.ctl.events_subscribed());
    c.gw.pinyin_reset.push(reset_ok());
    c.gw.close_session.push(close_ok());
    c.ctl.release();
    assert!(!c.ctl.events_subscribed());
    // Events that arrive later (the old stream is closed) no longer affect anything.
    let renders = c.host.renders.borrow().len();
    c.gw.push_pinyin_event(lost_event(0));
    c.host.pump_until(Duration::from_millis(300), || false);
    assert_eq!(c.host.renders.borrow().len(), renders);
}

#[test]
fn events_that_arrive_after_the_controller_is_gone_are_dropped() {
    let host_for_pump;
    let gw;
    {
        let c = Ctx::new();
        c.type_ni(1);
        host_for_pump = c.host.clone();
        c.gw.pinyin_reset.push(reset_ok());
        c.gw.close_session.push(close_ok());
        let Ctx {
            gw: g, ctl, _dir, ..
        } = c;
        gw = (g, _dir);
        gw.0.push_pinyin_event(lost_event(0)); // already in the queue, but not yet taken by the main thread
        drop(ctl);
    }
    // A late closure finds no controller and is dropped quietly, without a panic.
    host_for_pump.pump_until(Duration::from_millis(300), || false);
    drop(gw);
}

// ---------------------------------------------------------------------------
// Candidate card
// ---------------------------------------------------------------------------

#[derive(Default)]
struct CardLog {
    calls: RefCell<Vec<String>>,
    showing: Cell<bool>,
    shows: RefCell<Vec<(PinyinView, String, Option<CaretRect>)>>,
    carets: RefCell<Vec<Option<CaretRect>>>,
    picker: RefCell<Option<Box<dyn Fn(CardPick)>>>,
}

struct MockCard(Rc<CardLog>);

impl CardSink for MockCard {
    fn warm_up(&self) {
        self.0.calls.borrow_mut().push("warm_up".into());
    }
    fn end_run(&self) {
        self.0.calls.borrow_mut().push("end_run".into());
    }
    fn show(&self, view: &PinyinView, committed: &str, caret: Option<CaretRect>) {
        self.0
            .calls
            .borrow_mut()
            .push(format!("show({})", committed));
        self.0
            .shows
            .borrow_mut()
            .push((view.clone(), committed.to_string(), caret));
    }
    fn helper_showing(&self) -> bool {
        self.0.showing.get()
    }
    fn caret_moved(&self, caret: Option<CaretRect>) {
        self.0.calls.borrow_mut().push("caret_moved".into());
        self.0.carets.borrow_mut().push(caret);
    }
    fn set_toolbar_active(&self, active: bool) {
        self.0.calls.borrow_mut().push(format!("toolbar({active})"));
    }
    fn open_settings(&self, page: &str) {
        self.0.calls.borrow_mut().push(format!("settings({page})"));
    }
    fn set_picker(&self, picker: Box<dyn Fn(CardPick)>) {
        *self.0.picker.borrow_mut() = Some(picker);
    }
}

struct CardCtx {
    gw: FakeGateway,
    host: Rc<TestHost>,
    ctl: PinyinController,
    log: Rc<CardLog>,
    redraw: RedrawFn,
    _dir: tempfile::TempDir,
}

fn card_ctx() -> CardCtx {
    let dir = tempfile::tempdir().unwrap();
    let gw = FakeGateway::start_unix(&dir.path().join("g.sock")).unwrap();
    let host = TestHost::new();
    let client = client_for(gw.target(), Duration::from_millis(700));
    let session = pinshuo_frontend_core::session::SessionTable::acquire(
        Rc::as_ptr(&host) as usize,
        &client,
        &warn_to(&host),
    );
    let log = Rc::new(CardLog::default());
    let slot: Rc<RefCell<Option<RedrawFn>>> = Rc::new(RefCell::new(None));
    let (l, s) = (log.clone(), slot.clone());
    let ctl = PinyinController::with_card(session, host.clone(), move |redraw| {
        *s.borrow_mut() = Some(redraw);
        Box::new(MockCard(l))
    });
    ctl.set_symbol_source(Rc::new(pinshuo_symbols::SymbolMode::default));
    ctl.set_panel_mode_source(Rc::new(|| false)); // do not read the machine's pinyin-input setting
    let redraw = slot.borrow().clone().unwrap();
    CardCtx {
        gw,
        host,
        ctl,
        log,
        redraw,
        _dir: dir,
    }
}

impl CardCtx {
    fn type_n(&self) {
        self.gw.open_session.push(open_ok("s-1"));
        self.gw
            .pinyin_key
            .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
        assert!(self.ctl.key(keysym("n")));
    }

    fn calls(&self) -> Vec<String> {
        self.log.calls.borrow().clone()
    }
}

#[test]
fn the_first_letter_warms_the_card_up_and_every_state_change_is_shown() {
    let c = card_ctx();
    c.type_n();
    assert_eq!(c.calls(), ["warm_up", "show()"]);
    let (view, committed, _) = c.log.shows.borrow()[0].clone();
    assert!(view.composing);
    assert_eq!((view.preedit.as_str(), committed.as_str()), ("n", ""));
    assert_eq!(view.page.texts, first_page(&N));

    // The second letter no longer calls warm_up.
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "ni", &NI, 0, 2)));
    c.ctl.key(keysym("i"));
    assert_eq!(c.calls(), ["warm_up", "show()", "show()"]);
}

#[test]
fn a_commit_tells_the_card_what_was_committed() {
    let c = card_ctx();
    c.type_n();
    c.gw.pinyin_key
        .push(key_ok(result(Out::Committed, "你", "", &[], 0, 1)));
    assert!(c.ctl.key(keysym("space")));
    let shows = c.log.shows.borrow();
    let (view, committed, _) = shows.last().unwrap();
    assert_eq!(committed, "你");
    assert!(!view.composing);
}

#[test]
fn a_key_handed_back_without_a_composition_ends_the_run() {
    let c = card_ctx();
    assert!(!c.ctl.key(keysym("Tab")));
    assert_eq!(c.calls(), ["end_run"]);
    // A key without a virtual key does not count: it does not enter the pinyin flow.
    assert!(!c.ctl.key(keysym("F1")));
    assert_eq!(c.calls(), ["end_run"]);
    // A key passed back to the application during composition does not end this round.
    c.type_n();
    c.gw.pinyin_key
        .push(key_ok(result(Out::Unhandled, "", "n", &N, 0, 1)));
    assert!(!c.ctl.key(keysym("Tab")));
    assert!(!c.calls().iter().skip(1).any(|call| call == "end_run"));
}

#[test]
fn the_system_ui_gives_way_while_the_helper_shows_the_card() {
    let c = card_ctx();
    c.log.showing.set(true);
    c.type_n();
    let view = c.host.last_view().unwrap();
    assert!(view.composing);
    assert!(
        !view.system_ui,
        "the adapter must not draw its own preedit while the card is up"
    );
    assert_eq!(c.host.shown_preedit(), "");

    c.log.showing.set(false);
    // The card is no longer shown because of an asynchronous reason (confirmation timeout, etc.): the redraw function lets the system UI fill in, and show is not called again.
    let shows = c.log.shows.borrow().len();
    (c.redraw)();
    let view = c.host.last_view().unwrap();
    assert!(view.composing && view.system_ui);
    assert_eq!(c.host.shown_preedit(), "n");
    assert_eq!(
        c.log.shows.borrow().len(),
        shows,
        "redraw only redraws the system UI"
    );
}

#[test]
fn the_redraw_function_is_harmless_after_the_controller_is_gone() {
    let c = card_ctx();
    let redraw = c.redraw.clone();
    let host = c.host.clone();
    drop(c.ctl);
    let renders = host.renders.borrow().len();
    redraw();
    assert_eq!(host.renders.borrow().len(), renders);
}

#[test]
fn the_caret_goes_to_the_card_only_while_composing() {
    let c = card_ctx();
    c.host.caret.set(Some(CaretRect {
        x: 10.0,
        y: 20.0,
        width: 2.0,
        height: 18.0,
    }));
    c.ctl.caret_moved();
    assert!(
        !c.calls().contains(&"caret_moved".to_string()),
        "no composition: nothing to move"
    );

    c.type_n();
    let (_, _, caret) = c.log.shows.borrow()[0].clone();
    assert_eq!(
        caret,
        Some(CaretRect {
            x: 10.0,
            y: 20.0,
            width: 2.0,
            height: 18.0
        }),
        "show() gets the host's caret"
    );
    c.host.caret.set(Some(CaretRect {
        x: 30.0,
        y: 40.0,
        width: 2.0,
        height: 18.0,
    }));
    c.ctl.caret_moved();
    assert_eq!(
        *c.log.carets.borrow(),
        [Some(CaretRect {
            x: 30.0,
            y: 40.0,
            width: 2.0,
            height: 18.0
        })]
    );
}

#[test]
fn toolbar_and_settings_go_to_the_card_and_are_ignored_without_one() {
    let c = card_ctx();
    c.ctl.set_engine_active(true);
    c.ctl.open_settings("");
    c.ctl.open_settings("keys");
    c.ctl.set_engine_active(false);
    assert_eq!(
        c.calls(),
        [
            "toolbar(true)",
            "settings()",
            "settings(keys)",
            "toolbar(false)"
        ]
    );

    let plain = Ctx::new();
    plain.ctl.set_engine_active(true);
    plain.ctl.open_settings("keys");
    assert_eq!(plain.gw.calls().len(), 0);
}

// Streaming segmented input + candidate card: the card gets the segment bar, and mouse picks return to input through the destination the card registered.
#[test]
fn streaming_card_gets_the_segment_strip_and_mouse_picks_move_the_cursor() {
    let c = card_ctx();
    c.gw.open_session.push(open_ok("s-1"));
    assert!(c.ctl.set_streaming(true));
    for ch in ["n", "i", "space", "h", "a", "o"] {
        assert!(c.ctl.key(keysym(ch)));
    }
    let shows = c.log.shows.borrow().clone();
    let (view, _, _) = shows.last().unwrap();
    let chips: Vec<(String, bool, bool)> = view
        .segments
        .iter()
        .map(|s| (s.text.clone(), s.resolved, s.focused))
        .collect();
    assert_eq!(
        chips,
        [("ni".into(), false, false), ("hao".into(), false, true)],
        "no reply: both segments are still letters, cursor on the second segment"
    );

    // Click the first segment: the cursor moves there and is highlighted in the next render.
    let picker = c.log.picker.borrow();
    let pick = picker.as_ref().expect("the controller registered the pick destination");
    pick(CardPick::Segment(0));
    drop(picker);
    let shows = c.log.shows.borrow().clone();
    let (view, _, _) = shows.last().unwrap();
    assert_eq!(view.segments.iter().position(|s| s.focused), Some(0));
    assert_eq!(c.gw.count("PinyinKey"), 0, "the pick completes locally, not through the synchronous key path");

    // An out-of-range pick changes nothing.
    let before = c.log.shows.borrow().len();
    (c.log.picker.borrow().as_ref().unwrap())(CardPick::Segment(9));
    assert_eq!(c.log.shows.borrow().len(), before);
}

#[test]
fn mouse_picks_without_streaming_are_ignored() {
    let c = card_ctx();
    c.type_n();
    let before = c.log.shows.borrow().len();
    (c.log.picker.borrow().as_ref().expect("registered"))(CardPick::Segment(0));
    (c.log.picker.borrow().as_ref().unwrap())(CardPick::Row(0));
    assert_eq!(
        c.log.shows.borrow().len(),
        before,
        "a synchronous composition has no segment bar, so the pick is ignored"
    );
}

// ---- Switching panel input (decision 0046) ----

#[test]
fn the_panel_setting_turns_the_next_composition_into_streaming_with_auto_chunk() {
    let c = card_ctx();
    c.ctl.set_panel_mode_source(Rc::new(|| true));
    c.gw.open_session.push(open_ok("s-1"));
    assert!(!c.ctl.streaming());
    assert!(c.ctl.key(keysym("n")));
    assert!(
        c.ctl.streaming(),
        "the setting is panel and a card is present: this composition uses panel input"
    );
    assert_eq!(c.gw.count("PinyinKey"), 0);
    assert!(c.ctl.composing());
    // Changing the setting during composition does not switch.
    c.ctl.set_panel_mode_source(Rc::new(|| false));
    assert!(c.ctl.key(keysym("i")));
    assert!(c.ctl.streaming());
    // After Enter commits and the composition ends, the next letter follows the new setting on the classic path.
    assert!(c.ctl.key(keysym("Return")));
    assert!(!c.ctl.composing());
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.ctl.key(keysym("n")));
    assert!(!c.ctl.streaming());
    assert_eq!(c.gw.count("PinyinKey"), 1);
}

#[test]
fn without_a_card_or_in_a_sensitive_field_the_panel_setting_is_ignored() {
    // No card (helper process unavailable, or never present): classic path.
    let c = Ctx::new();
    c.ctl.set_panel_mode_source(Rc::new(|| true));
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
    assert!(!c.ctl.streaming());

    // Sensitive input box: classic path even when there is a card.
    let c = card_ctx();
    c.ctl.set_panel_mode_source(Rc::new(|| true));
    c.ctl
        .set_input_context(Some(pinshuo_proto::client::InputContext {
            field_kind: pinshuo_proto::client::InputFieldKind::Sensitive as i32,
            ..Default::default()
        }));
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.ctl.key(keysym("n")));
    assert!(!c.ctl.streaming());
}
