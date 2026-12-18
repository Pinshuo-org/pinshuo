//! 语音测试装置:假适配层(`VoiceTestHost`:手动触发的定时器、测试自己的"主线程"队列、预编辑记在内存里)、
//! 一个被测的语音核心(`Rig`:假 Gateway + 会话 + 控制器),以及 Gateway 脚本和事件的构造函数。
//! 对应 C++ `voice-core-harness.cpp` 里的 `FakeHost`、`Rig` 和 `push*`、`ev*` 小函数。
//!
//! 用法:测试文件顶部
//! ```ignore
//! mod common;
//! #[path = "common/voice_rig.rs"]
//! mod voice_rig;
//! ```
//! (这个文件通过 `crate::common::...` 引用假 Gateway。需要假辅助进程的测试另外引入 `fake_helper.rs` 和 `ui_rig.rs`。)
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

/// 假的框架适配层。同时是拼音的适配层(`PinyinHost`):拼音的预编辑和语音的预编辑画在同一个地方,与真的适配层一样。
pub struct VoiceTestHost {
    /// 测试直接设置的"拼音有组合"。真的适配层读拼音控制器或会话上的标志;这里两者取或。
    pub composing: Cell<bool>,
    /// 绑定了会话时,`pinyin_composing()` 还看会话上拼音写的标志,
    session: RefCell<Option<Rc<GatewaySession>>>,
    /// 当前预编辑,空表示没有。
    pub preedit: RefCell<String>,
    /// 历史上显示过的所有非空文字。
    pub shown: RefCell<Vec<String>>,
    pub commits: RefCell<Vec<String>>,
    pub warnings: RefCell<Vec<String>>,
    pub infos: RefCell<Vec<String>>,
    /// 测试设定的"当前程序标识"(语音后缀黑名单用),缺省拿不到。
    pub program: RefCell<Option<String>>,
    /// 拼音最后一次 `render` 的内容。
    pub renders: RefCell<Vec<PinyinView>>,
    timers: RefCell<Vec<Rc<TimerState>>>,
    queue: Arc<(Mutex<VecDeque<Task>>, Condvar)>,
}

impl VoiceTestHost {
    pub fn new() -> Rc<VoiceTestHost> {
        Rc::new(VoiceTestHost {
            composing: Cell::new(false),
            session: RefCell::new(None),
            preedit: RefCell::new(String::new()),
            shown: RefCell::new(Vec::new()),
            commits: RefCell::new(Vec::new()),
            warnings: RefCell::new(Vec::new()),
            infos: RefCell::new(Vec::new()),
            program: RefCell::new(None),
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

    /// 触发所有还没取消、延迟不超过 `up_to` 的定时器(按创建顺序),每个只触发一次。返回触发了几个。
    pub fn fire_timers(&self, up_to: Duration) -> usize {
        let current: Vec<Rc<TimerState>> = self.timers.borrow().clone(); // 回调里可能再创建定时器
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

    /// 触发所有还没取消的定时器(不论延迟)。
    pub fn fire_all_timers(&self) -> usize {
        self.fire_timers(Duration::from_secs(10_000))
    }

    /// 还在等待触发的定时器数。
    pub fn pending_timers(&self) -> usize {
        self.timers.borrow().iter().filter(|t| !t.cancelled.get() && !t.fired.get()).count()
    }

    /// 执行"主线程"队列里已有的任务。返回执行了几个。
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

    /// 一直 `drain`,直到 `pred` 为真或超时。返回 `pred` 是否成立。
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

    /// 只是泵一会儿(处理到达的消息),不等条件。
    pub fn pump_for(&self, duration: Duration) {
        self.pump_until(|| false, duration);
    }

    pub fn warning_contains(&self, text: &str) -> bool {
        self.warnings.borrow().iter().any(|w| w.contains(text))
    }

    /// 所有日志(信息和警告)里是否出现过 `text`(隐私检查用)。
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

    fn program(&self) -> Option<String> {
        self.program.borrow().clone()
    }
}

impl PinyinHost for VoiceTestHost {
    fn render(&self, view: &PinyinView) {
        self.renders.borrow_mut().push(view.clone());
        // 拼音自己画的预编辑:组合中且系统界面要画时显示,否则清空。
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

/// 一个被测的语音核心:假 Gateway、会话、假适配层、控制器。
///
/// 字段顺序就是销毁顺序:控制器先销毁(它的 shutdown 还要对假 Gateway 发 `CloseSession`),假 Gateway 最后。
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
        // 每个 Rig 一个输入上下文:key 用 host 的地址。
        let session = SessionTable::acquire(Rc::as_ptr(&host) as usize, &client, &warn);
        host.attach(session.clone());
        let voice = VoiceController::new(session.clone(), host.clone(), ui);
        Rig { gw, host, session, voice }
    }

    /// 泵"主线程"队列,直到 `pred` 为真或超时(5 秒)。
    pub fn pump_until(&self, pred: impl FnMut() -> bool) -> bool {
        self.host.pump_until(pred, WAIT)
    }

    pub fn calls_named(&self, method: &str) -> Vec<Call> {
        self.gw.calls_of(method)
    }

    /// 按下语音键并确认开了会话、事件流;之后 Gateway 推的多引擎事件由测试自己放。
    pub fn begin_segment(&self) {
        push_open_session(&self.gw, "choice-1");
        push_speech_press_ok(&self.gw);
        assert!(self.voice.pressed(), "press starts a segment for the choice tests");
    }

    /// 推一个选择并等它打开。
    pub fn start_choice(&self, id: u64, items: &[ItemSpec], highlight: u32, differences: u32) {
        self.gw.push_event(ev_choice(id, items, highlight, 3000, differences, &[]));
        self.host.pump_until(|| self.voice.choice_active(), WAIT);
    }
}

// ---------------------------------------------------------------------------
// Gateway 脚本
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

/// 拼音按键的回答:组合中,预编辑 `preedit`,候选 `texts`(单页)。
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
// 事件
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
    ev(Event::FinalResult(pb::SpeechFinal { text: text.to_string() }))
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

/// 一个只会留下日志、不改变任何画面的事件:用作"前面的事件都处理完了"的标记。日志里是 `CAPABILITY_SPEECH=SERVICE_STATE_UNAVAILABLE`。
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

/// 多引擎的测试数据。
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
    pub picks: u32,
    pub won: u32,
}

pub fn rec(engine: &'static str, picks: u32, won: u32) -> RecordSpec {
    RecordSpec { engine, picks, won }
}

fn records(specs: &[RecordSpec]) -> Vec<pb::EngineRecord> {
    specs
        .iter()
        .map(|r| pb::EngineRecord { engine_id: r.engine.to_string(), picks: r.picks, won: r.won })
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
