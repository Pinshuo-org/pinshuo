//! Release-key continuous voice input (decision 0078): the user taps the voice key, speaks as long as they like, and taps it again. The Gateway splits the recording into sentences at
//! pauses and sends one `SpeechFinal` per sentence; each one is committed at once, into whatever input field has focus by then.
//!
//! One [`DictationController`] per process, not per input context: it outlives focus changes. It has its own Gateway session, so pinyin typing in any input context is unaffected.
//! Adapters tell it which input context has focus ([`DictationController::focus`], [`DictationController::blur`]) and route the voice key through [`ToggleKey`].
//!
//! - Besides the voice key, the keys of the setting `voice-stop-keys` end it (Return unless changed, decision 0081): adapters route them through [`StopKey`].
//! - It ends by itself after the silence timeout (setting `voice-idle-timeout`, decision 0079): the countdown runs from the tap while nobody speaks, and speaking starts it over.
//! - In a sensitive field the recording is stopped and nothing is committed; both resume when another field gets focus.
//! - While pinyin is composing, recognised sentences wait and are committed after it, in order.
//! - The voice suffix is appended once, when the dictation ends, not after every sentence.
//!
//! Threading is as for [`crate::voice`]: main thread only. Text goes only into the panel and the commit; logs hold counts and codes.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_chain::lifecycle::Outcome;
use pinshuo_config::settings::{Store, NO_KEYS, VOICE_IDLE_TIMEOUT, VOICE_KEY_MODE, VOICE_STOP_KEYS};
use pinshuo_proto::client::session_event::Event;
use pinshuo_proto::client::{ClientErrorCode, EngineRecord, InputFieldKind, SessionEvent, SpeechLane, SpeechPhase};
use pinshuo_proto::ui::{DictationState, VoiceOutcome};

use crate::client::{Client, SessionEventStream};
use crate::commit_ledger::{commit_text, CommitKind};
use crate::commit_watch::SETTLE_WINDOW;
use crate::host::{MainPoster, TimerHandle, UiHost};
use crate::session::{GatewaySession, SessionLease, WarnFn};
use crate::speech_engines::read_continuous_engine_preference;
use crate::translate_direction::{read_translate_direction, untranslated_hint};
use crate::types::{CallKind, CallResult};
use crate::ui_client::UiClient;
use crate::voice::{voice_suffix, VoiceHost, HINT_DURATION, STREAM_READY_TIMEOUT};
use crate::voice_view::{IdleCountdown, VoiceView, VoiceViewContent};

/// How often held text, the field kind and the panel are looked at again while dictation is on.
pub const TICK: Duration = Duration::from_millis(100);
/// The Gateway finishes the sentences it has and then says ENDED; if it never does, give up after this long.
const STOP_TIMEOUT: Duration = Duration::from_secs(60);
/// Recognised text that has no field to go into is dropped this long after the recording ended.
const HOLD_TIMEOUT: Duration = Duration::from_secs(30);
/// Most sentences held while they cannot be committed; the oldest are dropped beyond this.
const MAX_HELD: usize = 200;

const HINT_UNAVAILABLE: &str = "语音不可用";
const HINT_SENSITIVE: &str = "此输入框不支持语音";

/// Whether a plain tap of the voice key (no Ctrl) starts continuous recording: the setting `voice-key-mode` is `toggle`.
pub fn toggle_mode() -> bool {
    Store::from_env().ok().and_then(|store| store.get(&VOICE_KEY_MODE).ok()).is_some_and(|value| value.value == "toggle")
}

/// The silence timeout of the setting `voice-idle-timeout`; `None` when it is `off`. Without a config directory, the default.
fn idle_timeout() -> Option<Duration> {
    let value = Store::from_env().ok().and_then(|store| store.get(&VOICE_IDLE_TIMEOUT).ok()).map_or_else(|| "30".to_string(), |value| value.value);
    value.parse().ok().map(Duration::from_secs)
}

// ---------------------------------------------------------------------------
// The voice key
// ---------------------------------------------------------------------------

/// The keys besides the voice key that end continuous recording (setting `voice-stop-keys`), as X11 key names; `Return` brings the keypad's `KP_Enter` with it.
pub fn stop_key_names() -> Vec<String> {
    let value = Store::from_env().ok().and_then(|store| store.get(&VOICE_STOP_KEYS).ok()).map_or_else(|| VOICE_STOP_KEYS.default_value().to_string(), |value| value.value);
    let mut names: Vec<String> = value.split(',').filter(|name| *name != NO_KEYS).map(str::to_string).collect();
    if names.iter().any(|name| name == "Return") {
        names.push("KP_Enter".to_string());
    }
    names
}

/// What to do with one key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRoute {
    /// Not a dictation tap: handle it as before (hold to speak, or pass it on).
    NotMine,
    /// Part of a tap: keep it from the application.
    Swallow,
    /// A tap is complete: keep the release from the application and switch dictation on or off.
    Toggle,
}

/// Recognises a tap of the voice key: pressed and released with no other key in between, so a voice key that is also a modifier (right Alt) does not fire when used in a chord.
/// A tap counts when Ctrl is held, or when the caller says a plain tap toggles (the setting, or dictation already on).
#[derive(Debug, Default)]
pub struct ToggleKey {
    down: bool,
    armed: bool,
}

impl ToggleKey {
    /// `other_modifiers`: a modifier other than Ctrl that disqualifies the voice key is held.
    pub fn key(&mut self, voice_key: bool, release: bool, ctrl: bool, other_modifiers: bool, plain_tap_toggles: impl FnOnce() -> bool) -> KeyRoute {
        if !voice_key {
            if !release {
                self.armed = false;
            }
            return KeyRoute::NotMine;
        }
        if release {
            if !std::mem::take(&mut self.down) {
                return KeyRoute::NotMine;
            }
            return if std::mem::take(&mut self.armed) { KeyRoute::Toggle } else { KeyRoute::Swallow };
        }
        if self.down {
            return KeyRoute::Swallow; // auto-repeat
        }
        if other_modifiers || !(ctrl || plain_tap_toggles()) {
            return KeyRoute::NotMine;
        }
        self.down = true;
        self.armed = true;
        KeyRoute::Swallow
    }

    /// The release may never arrive (focus moved while the key was down): forget the press.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Recognises one of the other stop keys (decision 0081). An ordinary key counts when it is pressed; its repeats and its release are kept from the application too, so
/// holding Return does not send the message that is still being recognised. A modifier counts as a tap, like the voice key, so that typing capitals with a Shift that
/// is a stop key does not end the recording.
#[derive(Debug, Default)]
pub struct StopKey {
    down: Option<u32>,
    /// `down` is a modifier and no other key has been pressed since.
    armed: bool,
}

impl StopKey {
    /// `modifier`: `sym` is a modifier key. `modified`: another modifier is held, which leaves the key to the application (Shift+Return, Ctrl+Return).
    /// `stops`: whether pressing `sym` now ends the recording. [`KeyRoute::Toggle`] means: end it.
    pub fn key(&mut self, sym: u32, release: bool, modifier: bool, modified: bool, stops: impl FnOnce() -> bool) -> KeyRoute {
        if release {
            if self.down != Some(sym) {
                return KeyRoute::NotMine;
            }
            self.down = None;
            return if std::mem::take(&mut self.armed) { KeyRoute::Toggle } else { KeyRoute::Swallow };
        }
        if self.down == Some(sym) {
            return KeyRoute::Swallow; // auto-repeat
        }
        self.armed = false;
        if modified || !stops() {
            return KeyRoute::NotMine;
        }
        self.down = Some(sym);
        self.armed = modifier;
        if modifier {
            KeyRoute::Swallow
        } else {
            KeyRoute::Toggle
        }
    }

    /// The release may never arrive (focus moved while the key was down): forget the press.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

// ---------------------------------------------------------------------------
// The focused field
// ---------------------------------------------------------------------------

/// [`VoiceHost`] for the view: timers and logs come from the process-wide host, everything about the input field from whichever field has focus.
struct Focused {
    base: Rc<dyn UiHost>,
    field: RefCell<Option<(usize, Weak<dyn VoiceHost>)>>,
}

impl Focused {
    fn field(&self) -> Option<Rc<dyn VoiceHost>> {
        self.field.borrow().as_ref().and_then(|(_, host)| host.upgrade())
    }
}

impl UiHost for Focused {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        self.base.start_timer(delay, f)
    }
    fn main_thread_poster(&self) -> MainPoster {
        self.base.main_thread_poster()
    }
    fn log_info(&self, message: &str) {
        self.base.log_info(message);
    }
    fn log_warn(&self, message: &str) {
        self.base.log_warn(message);
    }
}

impl VoiceHost for Focused {
    fn pinyin_composing(&self) -> bool {
        self.field().is_some_and(|field| field.pinyin_composing())
    }
    fn show_preedit(&self, text: &str) {
        if let Some(field) = self.field() {
            if !field.pinyin_composing() && field.field_kind() != InputFieldKind::Sensitive {
                field.show_preedit(text);
            }
        }
    }
    fn clear_preedit(&self) {
        if let Some(field) = self.field() {
            if !field.pinyin_composing() {
                field.clear_preedit();
            }
        }
    }
    fn commit(&self, text: &str) {
        if let Some(field) = self.field() {
            field.commit(text); // forwards only; `flush` calls this through commit_text
        }
    }
    fn program(&self) -> Option<String> {
        self.field().and_then(|field| field.program())
    }
    fn field_kind(&self) -> InputFieldKind {
        self.field().map_or(InputFieldKind::Unspecified, |field| field.field_kind())
    }
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static LIVE: RefCell<HashMap<u64, Weak<Inner>>> = RefCell::new(HashMap::new());
}

fn with_live(id: u64, f: impl FnOnce(&Rc<Inner>)) {
    let inner = LIVE.with(|live| live.borrow().get(&id).and_then(Weak::upgrade));
    if let Some(inner) = inner {
        f(&inner);
    }
}

/// What the Gateway has been told.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Run {
    /// No recording there.
    Idle,
    /// Recording.
    Running,
    /// Released, finishing the sentences it has; waiting for ENDED.
    Stopping(Instant),
}

/// Text waiting to go into a field.
enum Held {
    Sentence { text: String, decision_seq: u64 },
    /// The voice suffix, decided when it is committed (it depends on the program that gets it).
    Suffix,
}

struct Inner {
    id: u64,
    weak: Weak<Inner>,
    session: Rc<GatewaySession>,
    lease: SessionLease,
    focused: Rc<Focused>,
    view: VoiceView,
    /// The user's intent: on from one tap to the next.
    wanted: Cell<bool>,
    run: Cell<Run>,
    hearing: Cell<bool>,
    /// The silence timeout of this dictation, read when it was switched on.
    idle_timeout: Cell<Option<Duration>>,
    /// When silence ends the dictation; set only while it records and nobody speaks.
    idle_deadline: Cell<Option<Instant>>,
    /// Sentences the Gateway has cut but not finished recognising.
    pending: Cell<u32>,
    level: Cell<f32>,
    draft: RefCell<String>,
    lanes: RefCell<Vec<SpeechLane>>,
    record: RefCell<Vec<EngineRecord>>,
    held: RefCell<VecDeque<Held>>,
    /// A sentence of this dictation was recognised, so it gets the suffix when it ends.
    spoke: Cell<bool>,
    /// Text of this dictation went into a field, so the panel closes as "entered"; otherwise it just goes away.
    inserted: Cell<bool>,
    /// Return is among the stop keys, so the panel says so; read when the dictation was switched on.
    return_stops: Cell<bool>,
    /// Since when the recording is over and text is still held.
    stuck_since: Cell<Option<Instant>>,
    /// The last committed sentence while a Backspace would still count as undoing it.
    watching: Cell<Option<(u64, Instant)>>,
    hint: RefCell<Option<(&'static str, Instant)>>,
    /// What the panel was last given; `None` forces a redraw.
    drawn: RefCell<Option<VoiceViewContent>>,
    tick: RefCell<Option<TimerHandle>>,
    stream: RefCell<Option<SessionEventStream>>,
    stream_session_id: RefCell<String>,
    last_event_seq: Cell<u64>,
}

/// Process-wide controller of continuous voice input.
pub struct DictationController {
    inner: Rc<Inner>,
}

impl DictationController {
    /// `host` provides timers, the way back to the main thread and logging, and must work whatever happens to any one input context.
    pub fn new(client: Rc<Client>, host: Rc<dyn UiHost>, ui: Option<Arc<UiClient>>) -> DictationController {
        let warn_host = host.clone();
        let warn: WarnFn = Rc::new(move |message: &str| warn_host.log_warn(message));
        let session = Rc::new(GatewaySession::new(client, warn));
        let focused = Rc::new(Focused { base: host, field: RefCell::new(None) });
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let inner = Rc::new_cyclic(|weak: &Weak<Inner>| {
            let (on_close, on_lane) = (weak.clone(), weak.clone());
            let view = VoiceView::new(
                focused.clone(),
                ui,
                // The panel's close button ends the recording like a tap: what was said is kept.
                move || {
                    if let Some(inner) = on_close.upgrade() {
                        if inner.wanted.get() {
                            inner.toggle();
                        }
                    }
                },
                |_, _, _| {}, // there is no choice card: every sentence is decided at once
                move |index| {
                    if let Some(inner) = on_lane.upgrade() {
                        inner.pick_lane(index);
                    }
                },
                |_| {},
            );
            Inner {
                id,
                weak: weak.clone(),
                lease: SessionLease::new(session.clone()),
                session,
                focused,
                view,
                wanted: Cell::new(false),
                run: Cell::new(Run::Idle),
                hearing: Cell::new(false),
                idle_timeout: Cell::new(None),
                idle_deadline: Cell::new(None),
                pending: Cell::new(0),
                level: Cell::new(0.0),
                draft: RefCell::new(String::new()),
                lanes: RefCell::new(Vec::new()),
                record: RefCell::new(Vec::new()),
                held: RefCell::new(VecDeque::new()),
                spoke: Cell::new(false),
                inserted: Cell::new(false),
                return_stops: Cell::new(false),
                stuck_since: Cell::new(None),
                watching: Cell::new(None),
                hint: RefCell::new(None),
                drawn: RefCell::new(None),
                tick: RefCell::new(None),
                stream: RefCell::new(None),
                stream_session_id: RefCell::new(String::new()),
                last_event_seq: Cell::new(0),
            }
        });
        LIVE.with(|live| live.borrow_mut().insert(id, Rc::downgrade(&inner)));
        DictationController { inner }
    }

    /// The input context `key` has focus. Cheap when nothing changed, so it can be called on every key event.
    pub fn focus(&self, key: usize, host: &Rc<dyn VoiceHost>) {
        self.inner.focus(key, host);
    }

    /// The input context `key` lost focus or is going away.
    pub fn blur(&self, key: usize) {
        self.inner.blur(key);
    }

    /// A tap of the voice key: starts dictation, or ends it.
    pub fn toggle(&self) {
        self.inner.toggle();
    }

    /// Ends the dictation like a tap, keeping what was said; does nothing when it is off.
    pub fn stop(&self) {
        if self.inner.wanted.get() {
            self.inner.toggle();
        }
    }

    /// Whether a stop key other than the voice key ends the dictation right now: it is on, the focused field is not one it is paused for (Return there submits a password),
    /// and no pinyin is being composed (the key belongs to the composition).
    pub fn takes_stop_keys(&self) -> bool {
        self.inner.wanted.get() && self.inner.sensitive() != Some(true) && !self.inner.focused.pinyin_composing()
    }

    /// Dictation is on as far as the user is concerned: the next tap ends it.
    pub fn wanted(&self) -> bool {
        self.inner.wanted.get()
    }

    /// On, or still finishing what was said.
    pub fn busy(&self) -> bool {
        self.inner.busy()
    }

    /// A key on its way to the application (not the voice key, not a modifier). Backspace right after a sentence went in counts as undoing it.
    pub fn note_key(&self, backspace: bool) {
        self.inner.settle(if backspace { Outcome::Undone } else { Outcome::Settled });
    }

    /// The plugin is going away: drops the recording and whatever has not been committed.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

impl Drop for DictationController {
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        LIVE.with(|live| {
            if let Ok(mut live) = live.try_borrow_mut() {
                live.remove(&self.id);
            }
        });
    }
}

impl Inner {
    fn busy(&self) -> bool {
        self.wanted.get() || self.run.get() != Run::Idle || !self.held.borrow().is_empty()
    }

    fn warn(&self, res: &CallResult) {
        self.focused.log_warn(&format!("pinshuo: {}", res.detail));
    }

    /// Whether the focused field refuses voice; `None` when no field has focus.
    fn sensitive(&self) -> Option<bool> {
        self.focused.field().map(|field| field.field_kind() == InputFieldKind::Sensitive)
    }

    fn focus(&self, key: usize, host: &Rc<dyn VoiceHost>) {
        let same = self.focused.field.borrow().as_ref().is_some_and(|(current, field)| *current == key && field.upgrade().is_some());
        if !same {
            self.view.drop_preedit(); // from the field being left
            *self.focused.field.borrow_mut() = Some((key, Rc::downgrade(host)));
            self.drawn.borrow_mut().take();
        }
        if self.busy() {
            self.update(); // entering a password field stops the recording at once
        }
    }

    fn blur(&self, key: usize) {
        if self.focused.field.borrow().as_ref().is_some_and(|(current, _)| *current == key) {
            self.view.drop_preedit();
            *self.focused.field.borrow_mut() = None;
            self.drawn.borrow_mut().take();
        }
    }

    fn toggle(&self) {
        if self.wanted.get() {
            self.wanted.set(false);
        } else if self.sensitive() == Some(true) {
            self.hint(HINT_SENSITIVE);
        } else {
            self.hint.borrow_mut().take();
            self.inserted.set(false);
            self.idle_timeout.set(idle_timeout());
            self.return_stops.set(stop_key_names().iter().any(|name| name == "Return"));
            self.idle_deadline.set(None);
            self.wanted.set(true);
        }
        self.update();
    }

    /// Brings the Gateway, the field and the panel in line with the state, and keeps ticking while there is anything left to do.
    fn update(&self) {
        self.reconcile();
        if self.idle_expired() {
            self.reconcile();
        }
        self.flush();
        self.finish_if_done();
        self.render();
        self.schedule_tick();
    }

    fn schedule_tick(&self) {
        let needed = self.busy() || self.hint.borrow().is_some() || self.watching.get().is_some() || self.lease.held();
        if !needed {
            let old = self.tick.borrow_mut().take();
            drop(old);
            return;
        }
        if self.tick.borrow().is_some() {
            return;
        }
        let weak = self.weak.clone();
        let timer = self.focused.start_timer(
            TICK,
            Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    let old = inner.tick.borrow_mut().take();
                    drop(old);
                    inner.on_tick();
                }
            }),
        );
        *self.tick.borrow_mut() = Some(timer);
    }

    fn on_tick(&self) {
        let expired = self.hint.borrow().is_some_and(|(_, until)| Instant::now() >= until);
        if expired {
            self.hint.borrow_mut().take();
            self.drawn.borrow_mut().take();
        }
        if self.watching.get().is_some_and(|(_, since)| since.elapsed() >= SETTLE_WINDOW) {
            self.settle(Outcome::Settled);
        }
        if matches!(self.run.get(), Run::Stopping(since) if since.elapsed() >= STOP_TIMEOUT) {
            self.focused.log_warn("pinshuo: dictation did not end in time");
            self.run.set(Run::Idle);
            self.wanted.set(false);
            self.close_event_stream();
            self.session.forget();
        }
        self.update();
    }

    /// Keeps the silence countdown, and switches the dictation off like a tap when it has run out.
    fn idle_expired(&self) -> bool {
        let silent = self.wanted.get() && self.run.get() == Run::Running && !self.hearing.get() && self.sensitive() != Some(true);
        let Some(timeout) = self.idle_timeout.get().filter(|_| silent) else {
            self.idle_deadline.set(None);
            return false;
        };
        let deadline = self.idle_deadline.get().unwrap_or_else(|| Instant::now() + timeout);
        self.idle_deadline.set(Some(deadline));
        if Instant::now() < deadline {
            return false;
        }
        self.focused.log_info("pinshuo: dictation ended after the silence timeout");
        self.idle_deadline.set(None);
        self.wanted.set(false);
        true
    }

    /// Starts or stops the Gateway's recording to match what the user wants and where the focus is.
    fn reconcile(&self) {
        let sensitive = self.sensitive();
        match self.run.get() {
            Run::Idle if self.wanted.get() && sensitive == Some(false) => self.start(),
            Run::Running if !self.wanted.get() || sensitive == Some(true) => self.stop(),
            _ => {}
        }
    }

    fn start(&self) {
        self.view.warm_up();
        self.lease.acquire();
        if !self.session.ensure_open() || !self.ensure_event_stream() {
            return self.fail(HINT_UNAVAILABLE);
        }
        let engines = read_continuous_engine_preference();
        let translate = read_translate_direction();
        let kind = self.focused.field_kind();
        let press = || self.session.client().speech_press_continuous(&self.session.id(), &engines, kind, &translate);
        let mut result = press();
        if matches!(&result, Err(res) if unknown_session(res)) {
            self.close_event_stream();
            self.session.forget();
            if !self.session.ensure_open() || !self.ensure_event_stream() {
                return self.fail(HINT_UNAVAILABLE);
            }
            result = press();
        }
        match result {
            Ok(()) => {
                self.run.set(Run::Running);
                self.clear_sentence();
            }
            Err(res) => {
                self.warn(&res);
                let refused = res.kind == CallKind::Business && res.error_code == ClientErrorCode::SpeechNotAllowed;
                self.fail(if refused { HINT_SENSITIVE } else { HINT_UNAVAILABLE });
            }
        }
    }

    fn stop(&self) {
        match self.session.client().speech_release(&self.session.id()) {
            Ok(()) => self.run.set(Run::Stopping(Instant::now())),
            Err(res) => {
                self.warn(&res);
                if unknown_session(&res) {
                    self.close_event_stream();
                    self.session.forget();
                }
                self.run.set(Run::Idle);
                self.fail(HINT_UNAVAILABLE);
            }
        }
    }

    /// Dictation cannot go on: it is switched off and the user is told.
    fn fail(&self, hint: &'static str) {
        self.wanted.set(false);
        self.hint(hint);
    }

    fn hint(&self, text: &'static str) {
        *self.hint.borrow_mut() = Some((text, Instant::now() + HINT_DURATION));
    }

    fn clear_sentence(&self) {
        self.hearing.set(false);
        self.pending.set(0);
        self.level.set(0.0);
        self.draft.borrow_mut().clear();
        self.lanes.borrow_mut().clear();
        self.record.borrow_mut().clear();
    }

    /// Commits held text into the focused field, unless it cannot take it now.
    fn flush(&self) {
        loop {
            let Some(field) = self.focused.field() else { return };
            let kind = field.field_kind();
            if field.pinyin_composing() || kind == InputFieldKind::Sensitive {
                return;
            }
            let Some(item) = self.held.borrow_mut().pop_front() else { return };
            let (text, decision_seq) = match item {
                Held::Sentence { text, decision_seq } => (text, decision_seq),
                Held::Suffix => match voice_suffix(field.program().as_deref()) {
                    Some(suffix) => (format!("（{suffix}）"), 0),
                    None => continue,
                },
            };
            self.settle(Outcome::Settled);
            self.view.drop_preedit();
            commit_text(&self.session, CommitKind::Voice, kind, &text, |text| self.focused.commit(text));
            self.drawn.borrow_mut().take();
            self.inserted.set(true);
            if decision_seq != 0 {
                if kind == InputFieldKind::Unspecified {
                    self.session.report_outcome(Outcome::Settled, decision_seq); // nothing tells us about a later Backspace
                } else {
                    self.watching.set(Some((decision_seq, Instant::now())));
                }
            }
        }
    }

    fn settle(&self, outcome: Outcome) {
        if let Some((decision_seq, _)) = self.watching.take() {
            self.session.report_outcome(outcome, decision_seq);
        }
    }

    /// Once the recording is over: adds the suffix, waits for the held text to go in, then lets go of the session.
    fn finish_if_done(&self) {
        if self.wanted.get() || self.run.get() != Run::Idle {
            self.stuck_since.set(None);
            return;
        }
        if self.spoke.replace(false) {
            self.held.borrow_mut().push_back(Held::Suffix);
            self.flush();
        }
        if !self.held.borrow().is_empty() {
            let since = self.stuck_since.get().unwrap_or_else(Instant::now);
            self.stuck_since.set(Some(since));
            if since.elapsed() < HOLD_TIMEOUT {
                return;
            }
            let dropped = self.held.borrow_mut().drain(..).filter(|item| matches!(item, Held::Sentence { .. })).count();
            self.focused.log_warn(&format!("pinshuo: dictation dropped {dropped} sentences that had no field to go into"));
        }
        self.stuck_since.set(None);
        if self.watching.get().is_some() || self.hint.borrow().is_some() || !self.lease.held() {
            if self.hint.borrow().is_none() && self.drawn.borrow_mut().take().is_some() {
                self.view.clear(!self.inserted.get());
            }
            return;
        }
        self.drawn.borrow_mut().take();
        self.view.clear(!self.inserted.get());
        self.close_event_stream();
        self.lease.reset();
        self.session.forget();
    }

    fn content(&self) -> Option<VoiceViewContent> {
        if let Some((text, _)) = *self.hint.borrow() {
            return Some(VoiceViewContent { phase: SpeechPhase::Ended, outcome: VoiceOutcome::Failed, text: text.to_string(), ..Default::default() });
        }
        if !self.busy() {
            return None;
        }
        let paused = self.wanted.get() && self.sensitive() == Some(true);
        let hearing = self.hearing.get() && self.run.get() == Run::Running;
        let state = if paused {
            DictationState::Paused
        } else if !self.wanted.get() {
            DictationState::Stopping
        } else if hearing {
            DictationState::Hearing
        } else {
            DictationState::Standby
        };
        let recognizing = state == DictationState::Stopping || (!hearing && self.pending.get() > 0);
        let draft = self.draft.borrow().clone();
        let text = match state {
            DictationState::Paused => "语音已暂停".to_string(),
            _ if !draft.is_empty() => draft.clone(),
            _ if recognizing => "正在识别...".to_string(),
            DictationState::Hearing => "正在聆听...".to_string(),
            _ if self.return_stops.get() => "语音待命中，按语音键或回车结束".to_string(),
            _ => "语音待命中，按语音键结束".to_string(),
        };
        let lanes = self.lanes.borrow();
        let multi = lanes.len() >= 2;
        Some(VoiceViewContent {
            phase: if recognizing { SpeechPhase::Recognizing } else { SpeechPhase::Listening },
            draft,
            level: if hearing { self.level.get() } else { 0.0 },
            text,
            lanes: if multi { lanes.clone() } else { Vec::new() },
            record: if multi { self.record.borrow().clone() } else { Vec::new() },
            dictation: state,
            idle: self.idle_deadline.get().zip(self.idle_timeout.get()).filter(|_| state == DictationState::Standby).map(|(deadline, total)| IdleCountdown { deadline, total }),
            ..Default::default()
        })
    }

    fn render(&self) {
        if self.focused.pinyin_composing() {
            // Pinyin owns the preedit and the helper's panel now; draw again when it is done.
            self.view.forget_preedit();
            self.drawn.borrow_mut().take();
            return;
        }
        let Some(content) = self.content() else { return };
        if self.drawn.borrow().as_ref() == Some(&content) {
            return;
        }
        self.view.show(&content);
        *self.drawn.borrow_mut() = Some(content);
    }

    fn pick_lane(&self, index: u32) {
        let engine_id = match self.lanes.borrow().get(index as usize) {
            Some(lane) if !lane.text.trim().is_empty() => lane.engine_id.clone(),
            _ => return,
        };
        if let Err(res) = self.session.client().speech_pick_lane(&self.session.id(), &engine_id) {
            self.warn(&res);
        }
    }

    fn ensure_event_stream(&self) -> bool {
        if self.stream.borrow().is_some() && *self.stream_session_id.borrow() == self.session.id() {
            return true;
        }
        self.close_event_stream();
        let session_id = self.session.id();
        let post = self.focused.main_thread_poster();
        let id = self.id;
        let event_post = post.clone();
        let event_session = session_id.clone();
        let end_session = session_id.clone();
        let stream = SessionEventStream::start(
            self.session.client().connection(),
            &session_id,
            move |event: SessionEvent| {
                let session_id = event_session.clone();
                event_post(Box::new(move || with_live(id, |inner| inner.handle_event(&session_id, &event))));
            },
            move |_ok: bool| {
                post(Box::new(move || with_live(id, |inner| inner.handle_stream_ended(&end_session))));
            },
        );
        if !stream.wait_ready(STREAM_READY_TIMEOUT) {
            self.focused.log_warn("pinshuo: SessionEvents failed to become ready");
            stream.stop();
            return false;
        }
        *self.stream.borrow_mut() = Some(stream);
        *self.stream_session_id.borrow_mut() = session_id;
        true
    }

    fn close_event_stream(&self) {
        let stream = self.stream.borrow_mut().take();
        drop(stream);
        self.stream_session_id.borrow_mut().clear();
        self.last_event_seq.set(0);
    }

    fn handle_stream_ended(&self, session_id: &str) {
        if self.session.id() != session_id {
            return;
        }
        self.focused.log_warn("pinshuo: SessionEvents ended during dictation");
        self.close_event_stream();
        self.session.forget();
        self.run.set(Run::Idle);
        self.clear_sentence();
        if self.wanted.get() {
            self.fail(HINT_UNAVAILABLE);
        }
        self.update();
    }

    fn handle_event(&self, session_id: &str, event: &SessionEvent) {
        if self.session.id() != session_id || event.seq <= self.last_event_seq.get() {
            return;
        }
        self.last_event_seq.set(event.seq);
        let Some(body) = &event.event else { return };
        match body {
            Event::Dictation(state) => {
                self.hearing.set(state.hearing);
                self.pending.set(state.pending);
                if !state.hearing && state.pending == 0 {
                    self.draft.borrow_mut().clear();
                    self.lanes.borrow_mut().clear();
                }
                if state.lost > 0 {
                    self.focused.log_warn(&format!("pinshuo: dictation has lost {} sentences", state.lost));
                }
            }
            Event::SpeechPhase(phase) if *phase == SpeechPhase::Ended as i32 => match self.run.get() {
                Run::Stopping(_) => {
                    self.run.set(Run::Idle);
                    self.clear_sentence();
                }
                Run::Running => {
                    self.run.set(Run::Idle);
                    self.clear_sentence();
                    self.fail(HINT_UNAVAILABLE);
                }
                Run::Idle => {}
            },
            Event::Draft(draft) => *self.draft.borrow_mut() = draft.text.clone(),
            Event::SpeechLevel(level) => self.level.set(level.level),
            Event::SpeechLanes(lanes) => {
                *self.lanes.borrow_mut() = lanes.lanes.clone();
                *self.record.borrow_mut() = lanes.record.clone();
            }
            Event::FinalResult(result) => {
                self.draft.borrow_mut().clear();
                self.lanes.borrow_mut().clear();
                if !result.text.is_empty() {
                    let mut held = self.held.borrow_mut();
                    held.push_back(Held::Sentence { text: result.text.clone(), decision_seq: result.decision_seq });
                    self.spoke.set(true);
                    if held.len() > MAX_HELD {
                        held.pop_front();
                        self.focused.log_warn("pinshuo: dictation holds too much text, dropped the oldest sentence");
                    }
                }
                if let Some(hint) = untranslated_hint(result.translation) {
                    self.hint(hint);
                }
            }
            Event::SpeechError(error) => self.focused.log_warn(&format!("pinshuo: speech error code {}", error.code)),
            _ => {}
        }
        self.update();
    }

    fn shutdown(&self) {
        if self.run.get() != Run::Idle && self.session.is_open() {
            if let Err(res) = self.session.client().speech_cancel(&self.session.id()) {
                self.warn(&res);
            }
        }
        self.wanted.set(false);
        self.run.set(Run::Idle);
        self.held.borrow_mut().clear();
        self.spoke.set(false);
        self.watching.set(None);
        self.hint.borrow_mut().take();
        let tick = self.tick.borrow_mut().take();
        drop(tick);
        if self.drawn.borrow_mut().take().is_some() {
            self.view.dismiss();
        }
        self.close_event_stream();
        self.lease.reset();
    }
}

fn unknown_session(res: &CallResult) -> bool {
    res.kind == CallKind::Business && res.error_code == ClientErrorCode::UnknownSession
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tap_toggles_only_when_nothing_else_was_pressed() {
        let mut key = ToggleKey::default();
        assert_eq!(key.key(true, false, true, false, || false), KeyRoute::Swallow);
        assert_eq!(key.key(true, false, true, false, || false), KeyRoute::Swallow, "auto-repeat");
        assert_eq!(key.key(true, true, true, false, || false), KeyRoute::Toggle);

        // Used in a chord: swallowed, but no toggle.
        assert_eq!(key.key(true, false, true, false, || false), KeyRoute::Swallow);
        assert_eq!(key.key(false, false, true, false, || false), KeyRoute::NotMine);
        assert_eq!(key.key(true, true, true, false, || false), KeyRoute::Swallow);

        // Releasing another key (Ctrl) first does not disarm.
        assert_eq!(key.key(true, false, true, false, || false), KeyRoute::Swallow);
        assert_eq!(key.key(false, true, false, false, || false), KeyRoute::NotMine);
        assert_eq!(key.key(true, true, false, false, || false), KeyRoute::Toggle);
    }

    #[test]
    fn without_ctrl_the_key_is_left_to_hold_to_speak_unless_plain_taps_toggle() {
        let mut key = ToggleKey::default();
        assert_eq!(key.key(true, false, false, false, || false), KeyRoute::NotMine);
        assert_eq!(key.key(true, true, false, false, || false), KeyRoute::NotMine);
        assert_eq!(key.key(true, false, false, false, || true), KeyRoute::Swallow);
        assert_eq!(key.key(true, true, false, false, || true), KeyRoute::Toggle);
        assert_eq!(key.key(true, false, true, true, || true), KeyRoute::NotMine, "Shift or Super held");
    }

    #[test]
    fn an_ordinary_stop_key_ends_on_press_and_keeps_its_repeats_and_release() {
        let mut key = StopKey::default();
        assert_eq!(key.key(0xff0d, false, false, false, || true), KeyRoute::Toggle);
        assert_eq!(key.key(0xff0d, false, false, false, || false), KeyRoute::Swallow, "auto-repeat after the recording ended");
        assert_eq!(key.key(0xff0d, true, false, false, || false), KeyRoute::Swallow);
        assert_eq!(key.key(0xff0d, false, false, false, || false), KeyRoute::NotMine, "off: Return is the application's");
        assert_eq!(key.key(0xff0d, true, false, false, || false), KeyRoute::NotMine);
        assert_eq!(key.key(0xff0d, false, false, true, || true), KeyRoute::NotMine, "Shift+Return");
    }

    #[test]
    fn a_modifier_stop_key_counts_only_as_a_tap() {
        let mut key = StopKey::default();
        assert_eq!(key.key(0xffe2, false, true, false, || true), KeyRoute::Swallow);
        assert_eq!(key.key(0xffe2, true, true, false, || true), KeyRoute::Toggle);

        assert_eq!(key.key(0xffe2, false, true, false, || true), KeyRoute::Swallow);
        assert_eq!(key.key(0x41, false, false, true, || false), KeyRoute::NotMine, "a capital letter");
        assert_eq!(key.key(0xffe2, true, true, false, || true), KeyRoute::Swallow);
    }

    #[test]
    fn a_lost_release_is_forgotten() {
        let mut key = ToggleKey::default();
        key.key(true, false, true, false, || false);
        key.reset();
        assert_eq!(key.key(true, true, false, false, || false), KeyRoute::NotMine);
    }
}
