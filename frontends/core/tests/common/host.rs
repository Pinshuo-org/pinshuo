//! Test adapter layer: records rendering, commits and logs. "Returning to the main thread" is a queue that the test thread drains itself with `pump`.
//! Also provides `Ctx`: a fake Gateway, session and pinyin controller, plus a small table from X11 key names to keysyms (corresponding to `fcitx::Key(name)` in the fcitx5 tests).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pinshuo_frontend_core::address::GatewayAddress;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::connection::Connection;
use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::pinyin::{PinyinController, PinyinHost};
use pinshuo_frontend_core::session::{GatewaySession, SessionTable, WarnFn};
use pinshuo_frontend_core::types::{CaretRect, PinyinView};
use pinshuo_proto::client as pb;

use super::fake_gateway::{FakeGateway, Scripted};

type Posted = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct PostQueue {
    queue: Mutex<VecDeque<Posted>>,
    changed: Condvar,
}

/// A timer the test fires by hand (`TestHost::fire_timers`); until then it waits, like a real one that has not run out.
struct TimerState {
    delay: Duration,
    callback: RefCell<Option<Box<dyn FnOnce()>>>,
    cancelled: Rc<Cell<bool>>,
    fired: Cell<bool>,
}

#[derive(Default)]
pub struct TestHost {
    timers: RefCell<Vec<Rc<TimerState>>>,
    pub renders: RefCell<Vec<PinyinView>>,
    pub commits: RefCell<Vec<String>>,
    pub infos: RefCell<Vec<String>>,
    pub warns: RefCell<Vec<String>>,
    pub caret: Cell<Option<CaretRect>>,
    /// What the host reports as the focused field's kind (an `InputFieldKind` value; 0, the default, is unknown), independent of any input context.
    pub field_kind: Cell<i32>,
    /// What the local read path returns as the text before the cursor; `None` (the default) is an application with no surrounding text.
    pub before_cursor: RefCell<Option<String>>,
    posted: Arc<PostQueue>,
}

impl TestHost {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// Triggers every timer that is not cancelled and whose delay is at most `up_to` (in creation order), each only once. Returns how many were triggered.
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

    /// Number of timers still waiting to fire.
    pub fn pending_timers(&self) -> usize {
        self.timers.borrow().iter().filter(|t| !t.cancelled.get() && !t.fired.get()).count()
    }

    /// Runs the closures already posted on the test thread (acting as the framework main thread). Returns how many were run.
    pub fn run_posted(&self) -> usize {
        let mut ran = 0;
        loop {
            let next = self.posted.queue.lock().unwrap().pop_front();
            match next {
                Some(f) => {
                    f();
                    ran += 1;
                }
                None => return ran,
            }
        }
    }

    /// Repeatedly runs posted closures until `cond` is true or the timeout expires. Returns the last value of `cond`.
    pub fn pump_until(&self, timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.run_posted();
            if cond() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            let guard = self.posted.queue.lock().unwrap();
            let _ = self
                .posted
                .changed
                .wait_timeout(guard, Duration::from_millis(10))
                .unwrap();
        }
    }

    pub fn last_view(&self) -> Option<PinyinView> {
        self.renders.borrow().last().cloned()
    }

    /// The preedit the user sees at this moment (consistent with the fcitx5 adapter: empty when not composing or when the UI helper process takes over).
    pub fn shown_preedit(&self) -> String {
        match self.last_view() {
            Some(v) if v.composing && v.system_ui => v.preedit,
            _ => String::new(),
        }
    }

    pub fn shown_candidates(&self) -> Vec<String> {
        match self.last_view() {
            Some(v) if v.composing && v.system_ui => v.page.texts,
            _ => Vec::new(),
        }
    }

    /// Highlighted row; -1 when there is no candidate window.
    pub fn shown_cursor(&self) -> i32 {
        match self.last_view() {
            Some(v) if v.composing && v.system_ui && !v.page.texts.is_empty() => {
                v.page.highlight_in_page as i32
            }
            _ => -1,
        }
    }

    pub fn all_logs(&self) -> Vec<String> {
        self.infos
            .borrow()
            .iter()
            .chain(self.warns.borrow().iter())
            .cloned()
            .collect()
    }
}

impl UiHost for TestHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        let cancelled = Rc::new(Cell::new(false));
        self.timers.borrow_mut().push(Rc::new(TimerState {
            delay,
            callback: RefCell::new(Some(f)),
            cancelled: cancelled.clone(),
            fired: Cell::new(false),
        }));
        TimerHandle::new(move || cancelled.set(true))
    }

    fn main_thread_poster(&self) -> MainPoster {
        let posted = self.posted.clone();
        Arc::new(move |f: Posted| {
            posted.queue.lock().unwrap().push_back(f);
            posted.changed.notify_all();
        })
    }

    fn log_info(&self, message: &str) {
        self.infos.borrow_mut().push(message.to_string());
    }

    fn log_warn(&self, message: &str) {
        self.warns.borrow_mut().push(message.to_string());
    }
}

impl PinyinHost for TestHost {
    fn render(&self, view: &PinyinView) {
        self.renders.borrow_mut().push(view.clone());
    }

    fn commit(&self, text: &str) {
        self.commits.borrow_mut().push(text.to_string());
    }

    fn caret_rect(&self) -> Option<CaretRect> {
        self.caret.get()
    }

    fn field_kind(&self) -> pb::InputFieldKind {
        pb::InputFieldKind::try_from(self.field_kind.get())
            .unwrap_or(pb::InputFieldKind::Unspecified)
    }

    fn text_before_cursor(&self, max_chars: usize) -> Option<String> {
        // Like the shell: at most max_chars code points, taken from the end.
        let text = self.before_cursor.borrow();
        let text = text.as_deref()?;
        let skip = text.chars().count().saturating_sub(max_chars);
        Some(text.chars().skip(skip).collect())
    }
}

/// X11 key name (same name as fcitx5 `Key("Page_Down")`) -> keysym. Names not in the table panic directly, so a mistyped name in a test cannot pass silently.
pub fn keysym(name: &str) -> u32 {
    match name {
        "space" => 0x20,
        "BackSpace" => 0xff08,
        "Tab" => 0xff09,
        "Return" => 0xff0d,
        "KP_Enter" => 0xff8d,
        "Escape" => 0xff1b,
        "Home" => 0xff50,
        "Left" => 0xff51,
        "Up" => 0xff52,
        "Right" => 0xff53,
        "Down" => 0xff54,
        "Page_Up" => 0xff55,
        "Page_Down" => 0xff56,
        "End" => 0xff57,
        "Insert" => 0xff63,
        "Delete" => 0xffff,
        "KP_0" => 0xffb0,
        "KP_1" => 0xffb1,
        "KP_Add" => 0xffab,
        "F1" => 0xffbe,
        "Caps_Lock" => 0xffe5,
        "semicolon" => 0x3b,
        "equal" => 0x3d,
        "comma" => 0x2c,
        "minus" => 0x2d,
        "period" => 0x2e,
        "slash" => 0x2f,
        "grave" => 0x60,
        "bracketleft" => 0x5b,
        "backslash" => 0x5c,
        "bracketright" => 0x5d,
        "apostrophe" => 0x27,
        one if one.chars().count() == 1 && one.is_ascii() => one.chars().next().unwrap() as u32,
        other => panic!("unknown test key name: {other}"),
    }
}

pub const PAGE_SIZE: usize = 5;
/// Candidates for "ni", 7 of them.
pub const NI: [&str; 7] = ["你", "泥", "尼", "拟", "逆", "呢", "妮"];
/// Candidates for "n", 9 of them.
pub const N: [&str; 9] = ["那", "哪", "呢", "拿", "内", "南", "男", "难", "纳"];

pub fn strings(all: &[&str]) -> Vec<String> {
    all.iter().map(|s| s.to_string()).collect()
}

pub fn first_page(all: &[&str]) -> Vec<String> {
    strings(&all[..all.len().min(PAGE_SIZE)])
}

/// The fake Gateway candidate page (same semantics as `CandidatePage` in `gateway/src/frontend/pinyin.rs`): the page that contains the highlighted item.
pub fn page_of(all: &[&str], highlight: usize, snapshot: u64) -> pb::CandidatePage {
    let start = (highlight / PAGE_SIZE * PAGE_SIZE).min(all.len());
    let end = (start + PAGE_SIZE).min(all.len());
    pb::CandidatePage {
        snapshot,
        page_index: (highlight / PAGE_SIZE) as u32,
        page_count: all.len().div_ceil(PAGE_SIZE) as u32,
        page_size: PAGE_SIZE as u32,
        total: all.len() as u32,
        highlight_in_page: (highlight % PAGE_SIZE) as u32,
        texts: strings(&all[start..end]),
        ..Default::default()
    }
}

pub fn result(
    code: pb::PinyinOutcome,
    commit: &str,
    preedit: &str,
    texts: &[&str],
    highlight: usize,
    snapshot: u64,
) -> pb::PinyinResult {
    pb::PinyinResult {
        code: code as i32,
        commit_text: commit.to_string(),
        preedit: preedit.to_string(),
        cursor: preedit.len() as u32,
        page: if !preedit.is_empty() && !texts.is_empty() {
            Some(page_of(texts, highlight, snapshot))
        } else {
            None
        },
        composition_lost: false,
        commit_image: String::new(),
    }
}

pub fn lost(mut r: pb::PinyinResult) -> pb::PinyinResult {
    r.composition_lost = true;
    r
}

pub fn open_ok(session_id: &str) -> Scripted<pb::OpenSessionResponse> {
    Scripted::ok(pb::OpenSessionResponse {
        outcome: Some(pb::open_session_response::Outcome::Result(
            pb::OpenSessionResult {
                session_id: session_id.to_string(),
                protocol_version: 1,
            },
        )),
    })
}

pub fn open_down(code: tonic::Code) -> Scripted<pb::OpenSessionResponse> {
    Scripted::down(code, pb::OpenSessionResponse::default())
}

pub fn close_ok() -> Scripted<pb::CloseSessionResponse> {
    Scripted::ok(pb::CloseSessionResponse {
        outcome: Some(pb::close_session_response::Outcome::Result(())),
    })
}

pub fn reset_ok() -> Scripted<pb::PinyinResetResponse> {
    Scripted::ok(pb::PinyinResetResponse {
        outcome: Some(pb::pinyin_reset_response::Outcome::Result(())),
    })
}

pub fn key_ok(r: pb::PinyinResult) -> Scripted<pb::PinyinKeyResponse> {
    Scripted::ok(pb::PinyinKeyResponse {
        outcome: Some(pb::pinyin_key_response::Outcome::Result(r)),
    })
}

pub fn key_error(code: pb::ClientErrorCode) -> Scripted<pb::PinyinKeyResponse> {
    Scripted::ok(pb::PinyinKeyResponse {
        outcome: Some(pb::pinyin_key_response::Outcome::Error(pb::ClientError {
            code: code as i32,
            ..Default::default()
        })),
    })
}

pub fn select_ok(r: pb::PinyinResult) -> Scripted<pb::PinyinSelectResponse> {
    Scripted::ok(pb::PinyinSelectResponse {
        outcome: Some(pb::pinyin_select_response::Outcome::Result(r)),
    })
}

/// Fake Gateway + test adapter layer + session + pinyin controller.
pub struct Ctx {
    pub gw: FakeGateway,
    pub host: Rc<TestHost>,
    pub session: Rc<GatewaySession>,
    pub ctl: PinyinController,
    /// The fake Gateway's socket lives in this directory; when the struct is taken apart, keep it too so it is not deleted early.
    pub _dir: tempfile::TempDir,
}

pub fn client_for(target: &str, timeout: Duration) -> Rc<Client> {
    let address = GatewayAddress {
        target: target.to_string(),
    };
    Rc::new(Client::new(
        Connection::new(&address).expect("connection"),
        timeout,
        "fcitx5",
    ))
}

pub fn warn_to(host: &Rc<TestHost>) -> WarnFn {
    let host = host.clone();
    Rc::new(move |m: &str| host.log_warn(m))
}

impl Ctx {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let gw = FakeGateway::start_unix(&dir.path().join("gateway.sock")).expect("fake gateway");
        let host = TestHost::new();
        let client = client_for(gw.target(), Duration::from_millis(700));
        // key uses the host address: one input context per Ctx.
        let session = SessionTable::acquire(Rc::as_ptr(&host) as usize, &client, &warn_to(&host));
        let ctl = PinyinController::new(session.clone(), host.clone());
        // Do not read the machine's symbol-width and punctuation settings: the existing scenarios test behavior without symbol conversion.
        ctl.set_symbol_source(Rc::new(pinshuo_symbols::SymbolMode::default));
        Self {
            gw,
            host,
            session,
            ctl,
            _dir: dir,
        }
    }

    /// Presses one key. Returns whether the controller consumed it.
    pub fn press(&self, name: &str) -> bool {
        self.ctl.key(keysym(name))
    }

    pub fn preedit(&self) -> String {
        self.host.shown_preedit()
    }

    pub fn candidates(&self) -> Vec<String> {
        self.host.shown_candidates()
    }

    pub fn cursor(&self) -> i32 {
        self.host.shown_cursor()
    }

    pub fn keys_sent(&self) -> Vec<u32> {
        self.gw.keys_sent()
    }

    /// Common prelude for typing "ni": opens the session; both key presses are in composition.
    pub fn type_ni(&self, snapshot: u64) {
        self.gw.open_session.push(open_ok("s-1"));
        self.gw.pinyin_key.push(key_ok(result(
            pb::PinyinOutcome::Composing,
            "",
            "n",
            &N,
            0,
            snapshot,
        )));
        self.press("n");
        self.gw.pinyin_key.push(key_ok(result(
            pb::PinyinOutcome::Composing,
            "",
            "ni",
            &NI,
            0,
            snapshot,
        )));
        self.press("i");
    }
}
