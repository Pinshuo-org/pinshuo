//! Voice test rig: a fake adapter layer (`VoiceTestHost`: timers triggered by hand, the test's own "main thread" queue, preedit kept in memory),
//! a voice core under test (`Rig`: fake Gateway + session + controller), and constructors for Gateway scripts and events.
//! Corresponds to `FakeHost`, `Rig`, and the small `push*` and `ev*` functions in C++ `voice-core-harness.cpp`.
//!
//! Usage: at the top of the test file
//! ```ignore
//! mod common;
//! #[path = "common/voice_rig.rs"]
//! mod voice_rig;
//! ```
//! (This file refers to the fake Gateway through `crate::common::...`. Tests that also need the fake helper process import `fake_helper.rs` and `ui_rig.rs`.)
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::pinyin::PinyinHost;
use pinshuo_frontend_core::session::{GatewaySession, SessionTable, WarnFn};
use pinshuo_frontend_core::types::{CaretRect, PinyinView};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice::{ChoiceKey, ChoiceKeyKind, VoiceController, VoiceHost};
use pinshuo_proto::client as pb;
use pinshuo_proto::client::session_event::Event;

use crate::common::fake_gateway::{Call, FakeGateway, Scripted};
use crate::common::host::client_for;

pub fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

pub const WAIT: Duration = Duration::from_secs(5);

type Task = Box<dyn FnOnce() + Send>;

struct TimerState {
    delay: Duration,
    callback: RefCell<Option<Box<dyn FnOnce()>>>,
    cancelled: Cell<bool>,
    fired: Cell<bool>,
}

/// Fake framework adapter layer. It is also the pinyin adapter layer (`PinyinHost`): pinyin preedit and voice preedit are drawn in the same place, as in the real adapter layer.
pub struct VoiceTestHost {
    escape: RefCell<Option<Box<dyn Fn()>>>,
    /// "Pinyin has a composition", set directly by the test. The real adapter layer reads a flag on the pinyin controller or on the session; here the two are OR-ed.
    pub composing: Cell<bool>,
    /// When a session is bound, `pinyin_composing()` also checks the pinyin flag written on the session,
    session: RefCell<Option<Rc<GatewaySession>>>,
    /// Current preedit; empty means none.
    pub preedit: RefCell<String>,
    /// All non-empty text that has been shown so far.
    pub shown: RefCell<Vec<String>>,
    pub commits: RefCell<Vec<String>>,
    pub warnings: RefCell<Vec<String>>,
    pub infos: RefCell<Vec<String>>,
    /// "Current program identifier" set by the test (used by the voice suffix blocklist); not available by default.
    pub program: RefCell<Option<String>>,
    /// "Kind of the focused input field" set by the test (decision 0037 addendum); unknown by default.
    pub field_kind: Cell<pb::InputFieldKind>,
    /// Content of the last pinyin `render`.
    pub renders: RefCell<Vec<PinyinView>>,
    timers: RefCell<Vec<Rc<TimerState>>>,
    queue: Arc<(Mutex<VecDeque<Task>>, Condvar)>,
}

impl VoiceTestHost {
    pub fn new() -> Rc<VoiceTestHost> {
        Rc::new(VoiceTestHost {
            escape: RefCell::new(None),
            composing: Cell::new(false),
            session: RefCell::new(None),
            preedit: RefCell::new(String::new()),
            shown: RefCell::new(Vec::new()),
            commits: RefCell::new(Vec::new()),
            warnings: RefCell::new(Vec::new()),
            infos: RefCell::new(Vec::new()),
            program: RefCell::new(None),
            field_kind: Cell::new(pb::InputFieldKind::Unspecified),
            renders: RefCell::new(Vec::new()),
            timers: RefCell::new(Vec::new()),
            queue: Arc::new((Mutex::new(VecDeque::new()), Condvar::new())),
        })
    }

    pub fn attach(&self, session: Rc<GatewaySession>) {
        *self.session.borrow_mut() = Some(session);
    }

    pub fn preedit(&self) -> String {
        self.preedit.borrow().clone()
    }

    pub fn set_preedit(&self, text: &str) {
        *self.preedit.borrow_mut() = text.to_string();
    }

    pub fn shown(&self) -> Vec<String> {
        self.shown.borrow().clone()
    }

    pub fn commits(&self) -> Vec<String> {
        self.commits.borrow().clone()
    }

    /// Triggers every timer that is not yet cancelled and whose delay is at most `up_to` (in creation order), each only once. Returns how many were triggered.
    pub fn fire_timers(&self, up_to: Duration) -> usize {
        let current: Vec<Rc<TimerState>> = self.timers.borrow().clone(); // a callback may create new timers
        let mut fired = 0;
        for timer in current {
            if timer.cancelled.get() || timer.fired.get() || timer.delay > up_to {
                continue;
            }
            timer.fired.set(true);
            fired += 1;
            let callback = timer.callback.borrow_mut().take();
            if let Some(callback) = callback {
                callback();
            }
        }
        fired
    }

    /// Triggers every timer that is not yet cancelled (regardless of delay).
    pub fn fire_all_timers(&self) -> usize {
        self.fire_timers(Duration::from_secs(10_000))
    }

    /// Number of timers still waiting to fire.
    pub fn pending_timers(&self) -> usize {
        self.timers.borrow().iter().filter(|t| !t.cancelled.get() && !t.fired.get()).count()
    }

    /// Runs the tasks already in the "main thread" queue. Returns how many were run.
    pub fn drain(&self) -> usize {
        let work: Vec<Task> = {
            let mut queue = self.queue.0.lock().unwrap();
            queue.drain(..).collect()
        };
        let count = work.len();
        for task in work {
            task();
        }
        count
    }

    /// Keeps `drain`ing until `pred` is true or the timeout expires. Returns whether `pred` holds.
    pub fn pump_until(&self, mut pred: impl FnMut() -> bool, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        loop {
            self.drain();
            if pred() {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            let queue = self.queue.0.lock().unwrap();
            let _ = self.queue.1.wait_timeout(queue, Duration::from_millis(10)).unwrap();
        }
    }

    /// Just pumps for a while (handles arriving messages), without waiting for a condition.
    pub fn pump_for(&self, duration: Duration) {
        self.pump_until(|| false, duration);
    }

    pub fn holds_escape(&self) -> bool {
        self.escape.borrow().is_some()
    }

    /// The hot key fires: what the macOS frontend does on Esc while the card is open.
    pub fn press_held_escape(&self) {
        let on_press = self.escape.borrow_mut().take().expect("Esc is held");
        on_press();
    }

    pub fn warning_contains(&self, text: &str) -> bool {
        self.warnings.borrow().iter().any(|w| w.contains(text))
    }

    /// Whether `text` appeared in any log line (info or warning), for the privacy check.
    pub fn log_contains(&self, text: &str) -> bool {
        self.warnings.borrow().iter().chain(self.infos.borrow().iter()).any(|w| w.contains(text))
    }
}

impl UiHost for VoiceTestHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        let state = Rc::new(TimerState {
            delay,
            callback: RefCell::new(Some(f)),
            cancelled: Cell::new(false),
            fired: Cell::new(false),
        });
        self.timers.borrow_mut().push(state.clone());
        TimerHandle::new(move || state.cancelled.set(true))
    }

    fn main_thread_poster(&self) -> MainPoster {
        let queue = self.queue.clone();
        Arc::new(move |task| {
            queue.0.lock().unwrap().push_back(task);
            queue.1.notify_all();
        })
    }

    fn log_info(&self, message: &str) {
        self.infos.borrow_mut().push(message.to_string());
    }

    fn log_warn(&self, message: &str) {
        self.warnings.borrow_mut().push(message.to_string());
    }
}

impl VoiceHost for VoiceTestHost {
    fn pinyin_composing(&self) -> bool {
        self.composing.get() || self.session.borrow().as_ref().is_some_and(|s| s.pinyin_composing())
    }

    fn show_preedit(&self, text: &str) {
        *self.preedit.borrow_mut() = text.to_string();
        if !text.is_empty() {
            self.shown.borrow_mut().push(text.to_string());
        }
    }

    fn clear_preedit(&self) {
        self.preedit.borrow_mut().clear();
    }

    fn commit(&self, text: &str) {
        self.commits.borrow_mut().push(text.to_string());
    }

    fn hold_escape(&self, on_press: Option<Box<dyn Fn()>>) {
        *self.escape.borrow_mut() = on_press;
    }

    fn program(&self) -> Option<String> {
        self.program.borrow().clone()
    }

    fn field_kind(&self) -> pb::InputFieldKind {
        self.field_kind.get()
    }
}

impl PinyinHost for VoiceTestHost {
    fn render(&self, view: &PinyinView) {
        self.renders.borrow_mut().push(view.clone());
        // Pinyin draws its own preedit: shown while composing when the system UI should draw it, otherwise cleared.
        if view.composing && view.system_ui {
            *self.preedit.borrow_mut() = view.preedit.clone();
        } else if !view.composing {
            self.preedit.borrow_mut().clear();
        }
    }

    fn commit(&self, text: &str) {
        self.commits.borrow_mut().push(text.to_string());
    }

    fn caret_rect(&self) -> Option<CaretRect> {
        None
    }
}

/// A voice core under test: fake Gateway, session, fake adapter layer, controller.
///
/// Field order is destruction order: the controller is destroyed first (its shutdown still sends `CloseSession` to the fake Gateway), and the fake Gateway last.
pub struct Rig {
    pub voice: VoiceController,
    pub session: Rc<GatewaySession>,
    pub host: Rc<VoiceTestHost>,
    pub gw: FakeGateway,
}

impl Rig {
    pub fn new() -> Rig {
        Self::with_ui(None)
    }

    pub fn with_ui(ui: Option<Arc<UiClient>>) -> Rig {
        let gw = FakeGateway::start_loopback().expect("fake gateway");
        let host = VoiceTestHost::new();
        let client = client_for(gw.target(), ms(700));
        let warn: WarnFn = {
            let host = host.clone();
            Rc::new(move |m: &str| host.log_warn(m))
        };
        // One input context per Rig: key uses the host address.
        let session = SessionTable::acquire(Rc::as_ptr(&host) as usize, &client, &warn);
        host.attach(session.clone());
        let voice = VoiceController::new(session.clone(), host.clone(), ui);
        Rig { gw, host, session, voice }
    }

    /// Pumps the "main thread" queue until `pred` is true or it times out (5 seconds).
    pub fn pump_until(&self, pred: impl FnMut() -> bool) -> bool {
        self.host.pump_until(pred, WAIT)
    }

    pub fn calls_named(&self, method: &str) -> Vec<Call> {
        self.gw.calls_of(method)
    }

    /// Presses the voice key and confirms that the session and event stream are open; multi-engine events the Gateway pushes afterwards are injected by the test.
    pub fn begin_segment(&self) {
        push_open_session(&self.gw, "choice-1");
        push_speech_press_ok(&self.gw);
        assert!(self.voice.pressed(), "press starts a segment for the choice tests");
    }

    /// Pushes a choice and waits for it to open.
    pub fn start_choice(&self, id: u64, items: &[ItemSpec], highlight: u32, differences: u32) {
        self.gw.push_event(ev_choice(id, items, highlight, 3000, differences, &[]));
        self.host.pump_until(|| self.voice.choice_active(), WAIT);
    }
}

// ---------------------------------------------------------------------------
// Gateway script
// ---------------------------------------------------------------------------

pub fn push_open_session(gw: &FakeGateway, id: &str) {
    gw.open_session.push(Scripted::ok(pb::OpenSessionResponse {
        outcome: Some(pb::open_session_response::Outcome::Result(pb::OpenSessionResult {
            session_id: id.to_string(),
            protocol_version: 1,
        })),
    }));
}

pub fn push_close_session(gw: &FakeGateway) {
    gw.close_session.push(Scripted::ok(pb::CloseSessionResponse {
        outcome: Some(pb::close_session_response::Outcome::Result(())),
    }));
}

pub fn push_speech_press_ok(gw: &FakeGateway) {
    gw.speech_press.push(Scripted::ok(pb::SpeechPressResponse {
        outcome: Some(pb::speech_press_response::Outcome::Result(())),
    }));
}

pub fn push_speech_press_err(gw: &FakeGateway, code: pb::ClientErrorCode) {
    gw.speech_press.push(Scripted::ok(pb::SpeechPressResponse {
        outcome: Some(pb::speech_press_response::Outcome::Error(pb::ClientError {
            code: code as i32,
            message: "unavailable".to_string(),
        })),
    }));
}

pub fn push_speech_release_ok(gw: &FakeGateway) {
    gw.speech_release.push(Scripted::ok(pb::SpeechReleaseResponse {
        outcome: Some(pb::speech_release_response::Outcome::Result(())),
    }));
}

pub fn push_speech_release_err(gw: &FakeGateway, code: pb::ClientErrorCode) {
    gw.speech_release.push(Scripted::ok(pb::SpeechReleaseResponse {
        outcome: Some(pb::speech_release_response::Outcome::Error(pb::ClientError {
            code: code as i32,
            message: "no session".to_string(),
        })),
    }));
}

pub fn push_speech_cancel_ok(gw: &FakeGateway) {
    gw.speech_cancel.push(Scripted::ok(pb::SpeechCancelResponse {
        outcome: Some(pb::speech_cancel_response::Outcome::Result(())),
    }));
}

pub fn push_choose_ok(gw: &FakeGateway) {
    gw.speech_choose.push(Scripted::ok(pb::SpeechChooseResponse {
        outcome: Some(pb::speech_choose_response::Outcome::Result(())),
    }));
}

pub fn push_choose_err(gw: &FakeGateway, code: pb::ClientErrorCode) {
    gw.speech_choose.push(Scripted::ok(pb::SpeechChooseResponse {
        outcome: Some(pb::speech_choose_response::Outcome::Error(pb::ClientError {
            code: code as i32,
            message: "no such choice".to_string(),
        })),
    }));
}

pub fn push_reopen_ok(gw: &FakeGateway) {
    gw.speech_reopen_choice.push(Scripted::ok(pb::SpeechReopenChoiceResponse {
        outcome: Some(pb::speech_reopen_choice_response::Outcome::Result(())),
    }));
}

pub fn push_reopen_err(gw: &FakeGateway, code: pb::ClientErrorCode) {
    gw.speech_reopen_choice.push(Scripted::ok(pb::SpeechReopenChoiceResponse {
        outcome: Some(pb::speech_reopen_choice_response::Outcome::Error(pb::ClientError {
            code: code as i32,
            message: "no previous choice".to_string(),
        })),
    }));
}

pub fn push_reset_ok(gw: &FakeGateway) {
    gw.pinyin_reset.push(Scripted::ok(pb::PinyinResetResponse {
        outcome: Some(pb::pinyin_reset_response::Outcome::Result(())),
    }));
}

/// Answer to a pinyin key: in composition, preedit `preedit`, candidates `texts` (single page).
pub fn push_key_composing(gw: &FakeGateway, preedit: &str, texts: &[&str]) {
    let page = (!texts.is_empty()).then(|| pb::CandidatePage {
        snapshot: 1,
        page_count: 1,
        page_size: 5,
        total: texts.len() as u32,
        texts: texts.iter().map(|t| t.to_string()).collect(),
        ..Default::default()
    });
    gw.pinyin_key.push(Scripted::ok(pb::PinyinKeyResponse {
        outcome: Some(pb::pinyin_key_response::Outcome::Result(pb::PinyinResult {
            code: pb::PinyinOutcome::Composing as i32,
            preedit: preedit.to_string(),
            cursor: preedit.len() as u32,
            page,
            ..Default::default()
        })),
    }));
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

fn ev(event: Event) -> pb::SessionEvent {
    pb::SessionEvent { seq: 0, event: Some(event) }
}

pub fn ev_phase(phase: pb::SpeechPhase) -> pb::SessionEvent {
    ev(Event::SpeechPhase(phase as i32))
}

pub fn ev_draft(text: &str) -> pb::SessionEvent {
    ev(Event::Draft(pb::SpeechDraft { text: text.to_string() }))
}

pub fn ev_final(text: &str) -> pb::SessionEvent {
    ev(Event::FinalResult(pb::SpeechFinal { text: text.to_string(), decision_seq: 0, translation: 0 }))
}

/// A final result that the Gateway recorded under decision number `decision_seq` (decision 0064 step 9).
pub fn ev_final_seq(text: &str, decision_seq: u64) -> pb::SessionEvent {
    ev(Event::FinalResult(pb::SpeechFinal { text: text.to_string(), decision_seq, translation: 0 }))
}

/// A final result that went through the translation step and ended as `status` (decision 0066).
pub fn ev_final_translated(text: &str, status: pb::TranslationStatus) -> pb::SessionEvent {
    ev(Event::FinalResult(pb::SpeechFinal { text: text.to_string(), decision_seq: 0, translation: status as i32 }))
}

pub fn ev_level(level: f32) -> pb::SessionEvent {
    ev(Event::SpeechLevel(pb::SpeechLevel { level }))
}

pub fn ev_no_speech() -> pb::SessionEvent {
    ev(Event::NoSpeech(pb::SpeechNoSpeech {}))
}

pub fn ev_error(code: pb::ClientErrorCode) -> pb::SessionEvent {
    ev(Event::SpeechError(pb::ClientError { code: code as i32, message: "speech failed".to_string() }))
}

/// An event that only leaves a log line and changes no screen: used as the marker for "all earlier events have been handled". The log contains `CAPABILITY_SPEECH=SERVICE_STATE_UNAVAILABLE`.
pub fn ev_marker() -> pb::SessionEvent {
    ev(Event::Status(pb::CapabilityStatus {
        capability: pb::Capability::Speech as i32,
        state: pb::ServiceState::Unavailable as i32,
        reason: pb::StatusReason::None as i32,
        usable: false,
        ..Default::default()
    }))
}

pub const MARKER_LOG: &str = "CAPABILITY_SPEECH=SERVICE_STATE_UNAVAILABLE";

/// Test data for multiple engines.
pub struct LaneSpec {
    pub engine: &'static str,
    pub state: pb::LaneState,
    pub text: &'static str,
}

pub fn lane(engine: &'static str, state: pb::LaneState, text: &'static str) -> LaneSpec {
    LaneSpec { engine, state, text }
}

pub struct ItemSpec {
    pub engines: Vec<&'static str>,
    pub text: &'static str,
}

pub fn item(engines: &[&'static str], text: &'static str) -> ItemSpec {
    ItemSpec { engines: engines.to_vec(), text }
}

pub struct RecordSpec {
    pub engine: &'static str,
    pub places: u32,
    pub won: u32,
}

pub fn rec(engine: &'static str, places: u32, won: u32) -> RecordSpec {
    RecordSpec { engine, places, won }
}

fn records(specs: &[RecordSpec]) -> Vec<pb::EngineRecord> {
    specs
        .iter()
        .map(|r| pb::EngineRecord { engine_id: r.engine.to_string(), places: r.places, won: r.won })
        .collect()
}

pub fn ev_lanes(lanes: &[LaneSpec], record: &[RecordSpec]) -> pb::SessionEvent {
    ev(Event::SpeechLanes(pb::SpeechLanes {
        lanes: lanes
            .iter()
            .map(|l| pb::SpeechLane { engine_id: l.engine.to_string(), state: l.state as i32, text: l.text.to_string() })
            .collect(),
        record: records(record),
    }))
}

pub fn ev_choice(id: u64, items: &[ItemSpec], highlight: u32, countdown_ms: u32, differences: u32, record: &[RecordSpec]) -> pb::SessionEvent {
    ev(Event::SpeechChoice(pb::SpeechChoice {
        choice_id: id,
        items: items
            .iter()
            .map(|i| pb::SpeechChoiceItem { engine_ids: i.engines.iter().map(|e| e.to_string()).collect(), text: i.text.to_string() })
            .collect(),
        highlight,
        auto_index: 0,
        countdown_ms,
        countdown_total_ms: 3000,
        differences,
        translate: String::new(),
        can_translate: false,
        composed: String::new(),
        voice_votes: Vec::new(),
        fork_model: None,
        record: records(record),
    }))
}

pub fn two_items() -> Vec<ItemSpec> {
    vec![item(&["doubao"], "你好"), item(&["xunfei"], "你号")]
}

pub fn key_of(kind: ChoiceKeyKind, digit: i32) -> ChoiceKey {
    ChoiceKey { kind, digit }
}

pub fn kind(kind: ChoiceKeyKind) -> ChoiceKey {
    ChoiceKey { kind, digit: 0 }
}
