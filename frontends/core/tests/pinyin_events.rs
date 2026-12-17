//! 拼音控制器的事件流(`PinyinEvents`)和候选卡片(`CardSink`)接入。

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
    page.page_count = 3; // 后台整合后页数变了:变的是页数、总数和快照号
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
    // 流在后台任务里打开:等它登记到假 Gateway。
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
    // 事件到达并被处理(日志是它到达的证据),但没有组合可清,不再重画。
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
    c.type_ni(1); // 快照号 1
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
    // 选词回传新快照。
    c.gw.pinyin_select
        .push(select_ok(result(Out::Committed, "你", "", &[], 0, 1)));
    c.ctl.pick_row(0);
    assert_eq!(c.gw.calls_of("PinyinSelect")[0].snapshot, 5);
}

#[test]
fn stale_duplicate_and_idle_candidate_updates_are_ignored() {
    let c = Ctx::new();
    c.type_ni(3); // 快照号 3
    let renders = c.host.renders.borrow().len();
    c.gw.push_pinyin_event(updated_event(10, 3, &NI)); // 快照号相同:不比正显示的新
    c.gw.push_pinyin_event(updated_event(11, 2, &NI)); // 更旧
    c.gw.push_pinyin_event(updated_event(11, 9, &["假"])); // 序号重复:丢弃(哪怕快照号更新)
    c.gw.push_pinyin_event(updated_event(9, 9, &["假"])); // 序号倒退:丢弃
    c.gw.push_pinyin_event(updated_event(12, 4, &["真", "的"])); // 之后的有效更新证明前面的都处理过了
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

    // 不在组合中:候选更新被忽略。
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
    assert!(!c.press("k")); // 会话被忘掉
    assert!(!c.session.is_open());
    c.gw.push_pinyin_event(lost_event(0)); // 旧会话的事件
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
    // 之后到达的事件(旧流已关)不再影响任何东西。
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
        gw.0.push_pinyin_event(lost_event(0)); // 已经在队列里,但还没被主线程取走
        drop(ctl);
    }
    // 迟到的闭包找不到控制器,安静地丢弃,不 panic。
    host_for_pump.pump_until(Duration::from_millis(300), || false);
    drop(gw);
}

// ---------------------------------------------------------------------------
// 候选卡片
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
    ctl.set_panel_mode_source(Rc::new(|| false)); // 不读本机的 pinyin-input 设置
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

    // 第二个字母不再 warm_up。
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
    // 没有虚拟键的键不算:它不进入拼音流程。
    assert!(!c.ctl.key(keysym("F1")));
    assert_eq!(c.calls(), ["end_run"]);
    // 组合中交还应用的键不结束这一轮。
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
    // 卡片因为异步原因(确认超时等)不再显示:重画函数让系统界面补上,不再 show 一次。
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

// 流式分段输入 + 候选卡:卡片拿到分段条,鼠标点选经卡片注册的去处回到输入。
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
        "没有应答:两段都还是字母,光标在第二段"
    );

    // 点第一段:光标移过去,下一次渲染里它高亮。
    let picker = c.log.picker.borrow();
    let pick = picker.as_ref().expect("控制器注册了点选的去处");
    pick(CardPick::Segment(0));
    drop(picker);
    let shows = c.log.shows.borrow().clone();
    let (view, _, _) = shows.last().unwrap();
    assert_eq!(view.segments.iter().position(|s| s.focused), Some(0));
    assert_eq!(c.gw.count("PinyinKey"), 0, "点选在本地完成,不走同步按键");

    // 越界的点选什么也不改。
    let before = c.log.shows.borrow().len();
    (c.log.picker.borrow().as_ref().unwrap())(CardPick::Segment(9));
    assert_eq!(c.log.shows.borrow().len(), before);
}

#[test]
fn mouse_picks_without_streaming_are_ignored() {
    let c = card_ctx();
    c.type_n();
    let before = c.log.shows.borrow().len();
    (c.log.picker.borrow().as_ref().expect("注册了"))(CardPick::Segment(0));
    (c.log.picker.borrow().as_ref().unwrap())(CardPick::Row(0));
    assert_eq!(
        c.log.shows.borrow().len(),
        before,
        "同步组合没有分段条,点选无效"
    );
}

// ---- 面板输入的切换(决策 0046) ----

#[test]
fn the_panel_setting_turns_the_next_composition_into_streaming_with_auto_chunk() {
    let c = card_ctx();
    c.ctl.set_panel_mode_source(Rc::new(|| true));
    c.gw.open_session.push(open_ok("s-1"));
    assert!(!c.ctl.streaming());
    assert!(c.ctl.key(keysym("n")));
    assert!(
        c.ctl.streaming(),
        "设置是 panel、有卡片:这一段组合走面板输入"
    );
    assert_eq!(c.gw.count("PinyinKey"), 0);
    assert!(c.ctl.composing());
    // 组合中改设置不切换。
    c.ctl.set_panel_mode_source(Rc::new(|| false));
    assert!(c.ctl.key(keysym("i")));
    assert!(c.ctl.streaming());
    // 回车上屏、组合结束后,下一个字母按新设置走回经典路径。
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
    // 没有卡片(辅助进程不可用或从来没有):经典路径。
    let c = Ctx::new();
    c.ctl.set_panel_mode_source(Rc::new(|| true));
    c.gw.open_session.push(open_ok("s-1"));
    c.gw.pinyin_key
        .push(key_ok(result(Out::Composing, "", "n", &N, 0, 1)));
    assert!(c.press("n"));
    assert!(!c.ctl.streaming());

    // 敏感输入框:有卡片也走经典路径。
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
