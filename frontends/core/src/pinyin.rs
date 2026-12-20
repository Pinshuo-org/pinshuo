//! State machine for pinyin input; independent of any input method framework (decision 0004 / ADR 0004). Corresponds to the C++ `pinyin-controller.*` and `pinyin-view.h`.
//!
//! It handles: how keys are routed (a letter starts a composition, space, digits 1 to 5 select a candidate, other keys with a virtual key go to the Gateway), composition state (preedit, cursor, candidate page),
//! discarding the composition when a call fails, the composition being lost on the Gateway, and ownership of the session.
//! It does not handle: modifier keys and release events (the adapter filters them first), how preedit and the candidate window are drawn, or how text is committed. These go to the adapter layer through [`PinyinHost`].
//! The candidate card in the UI helper process is attached through [`CardSink`] (implemented by `card_view`).
//!
//! Threading: everything is called on the framework's main thread. The event stream is read in a background task, and the controller is touched only after it returns to the main thread through [`crate::host::MainPoster`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use pinshuo_proto::client::pinyin_event::Event as PinyinEventKind;
use pinshuo_proto::client::{ClientErrorCode, InputFieldKind, PinyinEvent, PinyinOutcome};
use pinshuo_symbols::{is_symbol_keysym, QuoteState, SymbolMode};

use crate::client::{candidate_page_view, PinyinEventStream};
use crate::commit_ledger::{commit_text, records_in, CommitKind, TailCheck};
use std::time::Duration;

use crate::host::{MainPoster, TimerHandle, UiHost};
use crate::segment_input::SegmentedInput;
use crate::segment_resolver::GatewayResolver;
use crate::segments::{CommitPolicy, Resolution};
use crate::session::{GatewaySession, SessionLease};
use crate::symbol_settings::current_symbol_mode;
use crate::types::{
    CallKind, CallResult, CandidatePageView, CardPick, CaretRect, PinyinReply, PinyinView,
};

// Windows virtual key codes.
const VK_BACKSPACE: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PAGE_UP: u32 = 0x21;
const VK_PAGE_DOWN: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_INSERT: u32 = 0x2D;
const VK_DELETE: u32 = 0x2E;
const VK_NUMPAD0: u32 = 0x60; // VK_NUMPAD0 through VK_NUMPAD9

// X11 keysyms (same values as fcitx5's FcitxKey_* and IBus's IBUS_KEY_*).
const KEY_BACKSPACE: u32 = 0xff08;
const KEY_TAB: u32 = 0xff09;
const KEY_RETURN: u32 = 0xff0d;
const KEY_ESCAPE: u32 = 0xff1b;
const KEY_HOME: u32 = 0xff50;
const KEY_LEFT: u32 = 0xff51;
const KEY_UP: u32 = 0xff52;
const KEY_RIGHT: u32 = 0xff53;
const KEY_DOWN: u32 = 0xff54;
const KEY_PAGE_UP: u32 = 0xff55;
const KEY_PAGE_DOWN: u32 = 0xff56;
const KEY_END: u32 = 0xff57;
const KEY_INSERT: u32 = 0xff63;
const KEY_KP_ENTER: u32 = 0xff8d;
const KEY_KP_0: u32 = 0xffb0;
const KEY_KP_9: u32 = 0xffb9;
const KEY_DELETE: u32 = 0xffff;

/// Candidate-selection digit keys 1 to 5: `PinyinSelect`, with the index within the page. The Gateway's page size is 5; the digits 0 and 6 to 9 are not selection keys.
const FIRST_SELECT_DIGIT: u32 = b'1' as u32;
const LAST_SELECT_DIGIT: u32 = b'5' as u32;

fn is_letter(virtual_key: u32) -> bool {
    (b'A' as u32..=b'Z' as u32).contains(&virtual_key)
}

/// Keys with only Shift that must still go to the controller: printable ASCII symbols (`!`, `?`, `(`, `_` all need Shift).
/// The adapter used to pass all Shift keys back to the application; symbols must be let through, because full/half-width and Chinese punctuation conversion has to see them.
/// When the controller does not convert (default settings, or during a composition) its answer for them is as before: not handled, and the key is passed back to the application. Shift with a letter is still passed back by the adapter.
pub fn is_symbol_key(keysym: u32) -> bool {
    is_symbol_keysym(keysym)
}

/// Key symbol (X11 keysym; fcitx5 and IBus use the same numbers) → Windows virtual key code (the `KeyEvent.virtual_key` convention of `client.proto`).
/// Returns 0 if there is no corresponding virtual key: the key is not sent to the Gateway and is passed back to the application.
///
/// The mapping table is aligned with the Gateway's key path (`key_locked` in `gateway/src/frontend/pinyin.rs`). During a composition, the result of each key the Gateway receives is decided by the Gateway:
/// up/down and paging move the highlight, 0 and 6 to 9 return unhandled, and the rest go to the engine (backspace, enter, Esc, punctuation, ...).
/// So all keys that have a virtual key are sent, not just a few that the plugin itself knows. Function keys without a virtual key (F1 to F12, Caps Lock,
/// keypad operators, etc.) are not in the table: they never enter the Gateway and are passed back to the application. This is the declared scope.
pub fn map_key_sym(sym: u32) -> u32 {
    match sym {
        0x61..=0x7a => sym - 0x61 + 0x41, // lowercase letters: the virtual key is the uppercase letter
        0x41..=0x5a => sym,
        0x30..=0x39 => sym, // digits on the main keyboard
        KEY_KP_0..=KEY_KP_9 => VK_NUMPAD0 + (sym - KEY_KP_0),
        0x20 => VK_SPACE,
        KEY_BACKSPACE => VK_BACKSPACE,
        KEY_TAB => VK_TAB,
        KEY_RETURN | KEY_KP_ENTER => VK_RETURN,
        KEY_ESCAPE => VK_ESCAPE,
        KEY_PAGE_UP => VK_PAGE_UP,
        KEY_PAGE_DOWN => VK_PAGE_DOWN,
        KEY_END => VK_END,
        KEY_HOME => VK_HOME,
        KEY_LEFT => VK_LEFT,
        KEY_UP => VK_UP,
        KEY_RIGHT => VK_RIGHT,
        KEY_DOWN => VK_DOWN,
        KEY_INSERT => VK_INSERT,
        KEY_DELETE => VK_DELETE,
        // US keyboard punctuation (the positions without Shift); the virtual keys are VK_OEM_*. '-' and '=' are not page keys in the Gateway, just ordinary keys.
        0x3b => 0xBA, // ';'  VK_OEM_1
        0x3d => 0xBB, // '='  VK_OEM_PLUS
        0x2c => 0xBC, // ','  VK_OEM_COMMA
        0x2d => 0xBD, // '-'  VK_OEM_MINUS
        0x2e => 0xBE, // '.'  VK_OEM_PERIOD
        0x2f => 0xBF, // '/'  VK_OEM_2
        0x60 => 0xC0, // '`'  VK_OEM_3
        0x5b => 0xDB, // '['  VK_OEM_4
        0x5c => 0xDC, // '\'  VK_OEM_5
        0x5d => 0xDD, // ']'  VK_OEM_6
        0x27 => 0xDE, // '\'' VK_OEM_7
        _ => 0,
    }
}

/// Framework adapter. Timers, returning to the main thread and logging come from [`UiHost`], shared with the voice adapter.
pub trait PinyinHost: UiHost {
    /// State changed; redraw. When `composing` is false the adapter clears preedit and the candidate window; when `system_ui` is false, nothing is drawn even if `composing` is true
    /// (the UI helper process's candidate card draws them; see `card_view`).
    fn render(&self, view: &PinyinView);
    fn commit(&self, text: &str);
    /// Caret rectangle in global logical pixels; returns `None` when the framework did not give one or it is not trusted. Whether it is in global coordinates is judged per platform by the card; the adapter passes it as is.
    fn caret_rect(&self) -> Option<CaretRect> {
        None
    }
    /// Kind of the focused field, as the framework reports it, independent of the input context sent to the Gateway (ADR 0062 phase 2): the adapter reports it even with `PINSHUO_CONTEXT` off,
    /// and it is never sent anywhere. `Unspecified` (the default) means the adapter cannot tell, so nothing is recorded unless an input context says otherwise.
    fn field_kind(&self) -> InputFieldKind {
        InputFieldKind::Unspecified
    }
    /// The local read path (ADR 0062 phase 2): up to `max_chars` code points of the text right before the cursor, or `None` when the application gives no surrounding text.
    /// The text stays in the process: it is only compared with the ledger, never sent to the Gateway and never logged, whatever `PINSHUO_CONTEXT` says.
    fn text_before_cursor(&self, _max_chars: usize) -> Option<String> {
        None
    }
}

/// Interface to the candidate card (the candidate window drawn in the UI helper process), implemented by `card_view::CardView`. The controller speaks to it only through this,
/// so the pinyin state machine's tests need no helper process. All methods are called on the main thread.
pub trait CardSink {
    /// First composition: makes the helper process start connecting; does not block.
    fn warm_up(&self);
    /// A round of continuous input ends with a key passed back to the application: the running total is cleared.
    fn end_run(&self);
    /// State changed: `committed` is the text this result committed (empty if none), which the card appends to the running total.
    fn show(&self, view: &PinyinView, committed: &str, caret: Option<CaretRect>);
    /// The helper process has confirmed it is showing the candidate card, so the system's own preedit and candidate window should yield.
    fn helper_showing(&self) -> bool;
    /// The framework reports the caret moved; while the card is shown, the new position is handed to the helper process.
    fn caret_moved(&self, caret: Option<CaretRect>);
    /// Pinshuo becomes / stops being the current input method: the floating toolbar shows or hides accordingly.
    fn set_toolbar_active(&self, active: bool);
    /// Requests the UI helper process to open the settings panel; an empty `page` opens the default page.
    fn open_settings(&self, page: &str);
    /// Registers the destination for mouse selections: the user clicked a segment on the segment bar or a candidate row on the card (streaming segmented input). The card has already checked that the click is on the latest card.
    /// By default does nothing (a card without mouse selection).
    fn set_picker(&self, _picker: Box<dyn Fn(CardPick)>) {}
}

/// The card asks the controller to redraw the system UI according to the current state (`helper_showing` changed for an asynchronous reason: shown confirmed, timeout, failure, stream break).
pub type RedrawFn = Rc<dyn Fn()>;

// ---------------------------------------------------------------------------
// Registry for returning to the main thread
// ---------------------------------------------------------------------------
//
// The event stream is read in a background task. Closures delivered to the main thread must be `Send`, but the controller is not (`Rc`), so a closure carries only the controller's ID,
// and on the main thread the controller is looked up again in this thread-local table; when a controller is destroyed its entry is removed, so late events are naturally not found and are dropped.

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static LIVE: RefCell<HashMap<u64, Weak<Inner>>> = RefCell::new(HashMap::new());
}

fn with_live(id: u64, f: impl FnOnce(&Inner)) {
    let inner = LIVE.with(|live| live.borrow().get(&id).and_then(Weak::upgrade));
    if let Some(inner) = inner {
        f(&inner);
    }
}

struct Inner {
    id: u64,
    session: Rc<GatewaySession>,
    host: Rc<dyn PinyinHost>,
    lease: SessionLease,
    card: Option<Box<dyn CardSink>>,
    view: RefCell<PinyinView>,
    events: RefCell<Option<PinyinEventStream>>,
    /// The session `events` subscribes to; re-opened if the session changes.
    events_session: RefCell<String>,
    /// The largest event sequence number handled so far, to prevent duplicates or reordering.
    last_event_seq: Cell<u64>,
    /// Streaming segmented input (decision 0021 / ADR 0021). When `Some`, keys and mouse selections are both handed to it, not through `PinyinKey`; none by default.
    streaming: RefCell<Option<Rc<SegmentedInput>>>,
    /// In streaming mode, the text committed before this round's rendering, handed to the candidate card to be appended to the running total.
    stream_commit: RefCell<String>,
    /// Where the symbol mode (full/half-width, Chinese/English punctuation) comes from: by default the two settings files in the configuration directory are read on each use; tests can replace it.
    symbols: RefCell<SymbolSource>,
    /// Whether the Chinese quotation marks are open or closed.
    quotes: QuoteState,
    /// Input context (decision 0022 / ADR 0022): the adapter updates it on focus and when the surrounding text changes; the first key press of a composition carries it.
    input_context: RefCell<Option<pinshuo_proto::client::InputContext>>,
    /// Whether the setting requests panel input (decision 0046 / ADR 0046): by default read from the config file; tests can replace it.
    mode_source: RefCell<Rc<dyn Fn() -> bool>>,
    /// Whether streaming mode is on because the `pinyin-input` setting turned it on (it can also turn it off), not because a caller explicitly requested it with `set_streaming`.
    mode_owned: Cell<bool>,
    /// The previous key press committed a word (and no other key has been pressed since): if the next key is backspace, it is "delete right after commit" (decision 0037 / ADR 0037).
    just_committed: Cell<bool>,
    /// A caret event this soon after our own commit is taken to be the commit moving the caret and does not clear the ledger (ADR 0062 decision B). Zero, the default, clears on every caret event, as in phase 1:
    /// the real-application measurement that sets the value has not been done.
    own_commit_caret_window: Cell<Duration>,
}

/// Gets the symbol mode right now.
pub type SymbolSource = Rc<dyn Fn() -> SymbolMode>;

/// The adapter seen by streaming segmented input: rendering and commit return to the controller, which handles the candidate card and the system UI (`system_ui`) uniformly.
struct StreamHost {
    inner: Weak<Inner>,
    host: Rc<dyn PinyinHost>,
    /// The input context's session, whose ledger records what this path commits (ADR 0062).
    session: Rc<GatewaySession>,
}

impl UiHost for StreamHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        self.host.start_timer(delay, f)
    }
    fn main_thread_poster(&self) -> MainPoster {
        self.host.main_thread_poster()
    }
    fn log_info(&self, message: &str) {
        self.host.log_info(message)
    }
    fn log_warn(&self, message: &str) {
        self.host.log_warn(message)
    }
}

impl PinyinHost for StreamHost {
    fn render(&self, view: &PinyinView) {
        if let Some(inner) = self.inner.upgrade() {
            inner.stream_rendered(view);
        }
    }
    fn commit(&self, text: &str) {
        // Streaming segmented input (decision 0046) is the panel path: its commits, including the ones segment_input makes, all come through here.
        let field = self.inner.upgrade().map_or(InputFieldKind::Unspecified, |inner| inner.field_kind());
        commit_text(&self.session, CommitKind::Panel, field, text, |text| self.host.commit(text));
        if let Some(inner) = self.inner.upgrade() {
            inner.stream_commit.borrow_mut().push_str(text);
        }
    }
    fn caret_rect(&self) -> Option<CaretRect> {
        self.host.caret_rect()
    }
}

pub struct PinyinController {
    inner: Rc<Inner>,
}

impl PinyinController {
    /// No UI helper process: preedit and the candidate window are always drawn in the system's own UI.
    pub fn new(session: Rc<GatewaySession>, host: Rc<dyn PinyinHost>) -> Self {
        Self::build(session, host, |_| None)
    }

    /// With a candidate card. `make_card` receives a redraw function (called when the card's `helper_showing` changes) and returns the card.
    /// The redraw function holds only a weak reference to the controller; after the controller is destroyed, calling it does nothing.
    pub fn with_card(
        session: Rc<GatewaySession>,
        host: Rc<dyn PinyinHost>,
        make_card: impl FnOnce(RedrawFn) -> Box<dyn CardSink>,
    ) -> Self {
        Self::build(session, host, |redraw| Some(make_card(redraw)))
    }

    fn build(
        session: Rc<GatewaySession>,
        host: Rc<dyn PinyinHost>,
        make_card: impl FnOnce(RedrawFn) -> Option<Box<dyn CardSink>>,
    ) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let inner = Rc::new_cyclic(|weak: &Weak<Inner>| {
            let redraw: RedrawFn = {
                let weak = weak.clone();
                Rc::new(move || {
                    if let Some(inner) = weak.upgrade() {
                        inner.redraw();
                    }
                })
            };
            Inner {
                id,
                lease: SessionLease::new(session.clone()),
                session: session.clone(),
                host,
                card: make_card(redraw),
                view: RefCell::new(PinyinView::default()),
                events: RefCell::new(None),
                events_session: RefCell::new(String::new()),
                last_event_seq: Cell::new(0),
                streaming: RefCell::new(None),
                stream_commit: RefCell::new(String::new()),
                symbols: RefCell::new(Rc::new(current_symbol_mode)),
                quotes: QuoteState::new(),
                input_context: RefCell::new(None),
                mode_owned: Cell::new(false),
                mode_source: RefCell::new(Rc::new(|| {
                    crate::pinyin_input::panel_requested()
                        && crate::candidate_ui::custom_candidates_enabled()
                })),
                just_committed: Cell::new(false),
                own_commit_caret_window: Cell::new(Duration::ZERO),
            }
        });
        LIVE.with(|live| live.borrow_mut().insert(id, Rc::downgrade(&inner)));
        if let Some(card) = &inner.card {
            // Mouse selections on the card return to streaming segmented input. When streaming is off the card has no segment bar (clicks pass through), so there are no selections; if any arrive they are ignored.
            let weak = Rc::downgrade(&inner);
            card.set_picker(Box::new(move |pick| {
                let Some(inner) = weak.upgrade() else { return };
                let Some(input) = inner.streaming_input() else {
                    return;
                };
                match pick {
                    CardPick::Segment(index) => input.pick_segment(index),
                    CardPick::Row(row) => input.pick_row(row),
                }
            }));
        }
        Self { inner }
    }

    /// A key was pressed (the adapter has already excluded releases, keys with Ctrl/Alt/Super, and keys with Shift that are not symbols; see [`is_symbol_key`]).
    /// Returns whether it was consumed; if false, the key is passed back to the application.
    ///
    /// Symbol conversion: when there is no composition, symbol keys are converted per the full/half-width and Chinese/English punctuation settings, committed by the controller and consumed. When the setting is the default (half-width, English punctuation)
    /// or the symbol has no counterpart, no conversion happens and the key is passed back to the application. Punctuation during a composition still goes to the Gateway and backend.
    ///
    /// Where the key goes. For the division of work with the Gateway key path, see the key table in the README; the main points:
    /// - Voice in progress: pinyin keys are not handled (the Gateway also rejects them); Esc is cancelled by the voice side.
    /// - No composition: only a letter starts a composition (`PinyinKey`); other keys are passed back to the application and no request is sent. The Gateway's answer for these keys is also unhandled.
    /// - During a composition, space: `PinyinKey(0x20)`. The Gateway selects the highlighted item (`SelectKey::Space`); the adapter does not select on its behalf.
    /// - During a composition, digits 1 to 5: `PinyinSelect(index in page, snapshot)`. If the page has no nth item, the digit is swallowed and the composition is unchanged.
    /// - During a composition, other keys with a virtual key: `PinyinKey`. The result is decided by the Gateway; on `UNHANDLED` the key is passed back to the application.
    pub fn key(&self, keysym: u32) -> bool {
        self.sync_input_mode();
        self.inner.key(keysym)
    }

    /// Decides, per the `pinyin-input` setting, whether this composition segment uses panel input or the classic path (decision 0046 / ADR 0046). Switched only when there is no composition.
    /// Panel input requires: the setting is `panel`, Pinshuo's own candidate card is available (a card exists and the candidate window style is not system), and the input field is not a sensitive one.
    fn sync_input_mode(&self) {
        if self.composing() || self.inner.is_composing() {
            return;
        }
        let source = self.inner.mode_source.borrow().clone();
        let want = source() && self.inner.card.is_some() && !self.inner.sensitive_field();
        let streaming = self.streaming();
        if want && !streaming {
            if self.set_streaming(true) {
                if let Some(input) = self.inner.streaming_input() {
                    input.set_auto_chunk(true);
                }
                self.inner.mode_owned.set(true); // set_streaming clears this to "caller-managed"; re-detect it here
            }
        } else if !want && streaming && self.inner.mode_owned.get() {
            self.set_streaming(false);
        }
    }

    /// Replaces the source of "does the setting want panel input" (by default reads `pinyin-input` and `candidate-ui` in the configuration directory). For tests.
    pub fn set_panel_mode_source(&self, source: Rc<dyn Fn() -> bool>) {
        *self.inner.mode_source.borrow_mut() = source;
    }

    /// Mouse click on row `row` of the candidate window (index within the page); same as pressing the digit key.
    pub fn pick_row(&self, row: i32) {
        self.inner.pick_row(row);
    }

    /// Switch for streaming segmented input (decision 0021 / ADR 0021), off by default. Switched only when there is no composition: calling it during a composition is ignored and returns `false`.
    /// When on, letters, space and cursor keys are all echoed locally first, and resolve requests are sent to the Gateway in the background (`PinyinResolve`), with results coming back through the event stream;
    /// key presses wait for no round trip. Turning it off returns to the old path of one synchronous round trip per key press.
    pub fn set_streaming(&self, on: bool) -> bool {
        if self.composing() {
            return false;
        }
        self.inner.mode_owned.set(false); // a switch explicitly requested by the caller; the `pinyin-input` setting no longer overrides it
        let mut streaming = self.inner.streaming.borrow_mut();
        if on == streaming.is_some() {
            return true;
        }
        *streaming = if on {
            let host = Rc::new(StreamHost {
                inner: Rc::downgrade(&self.inner),
                host: self.inner.host.clone(),
                session: self.inner.session.clone(),
            });
            let resolver = Rc::new(GatewayResolver::new(self.inner.session.clone()));
            Some(Rc::new(SegmentedInput::new(host, resolver)))
        } else {
            None
        };
        true
    }

    /// Whether streaming segmented input is on right now.
    pub fn streaming(&self) -> bool {
        self.inner.streaming.borrow().is_some()
    }

    /// Commit policy for streaming segmented input (see [`CommitPolicy`]); does nothing when streaming is off.
    pub fn set_commit_policy(&self, policy: CommitPolicy) {
        if let Some(input) = self.inner.streaming.borrow().as_ref() {
            input.set_commit_policy(policy);
        }
    }

    /// Keys with Ctrl during streaming segmented input: only Ctrl+←, Ctrl+→ (jump by segment) are recognized; others return `false` and are passed back to the application. Always `false` when streaming is off.
    /// The adapter now filters keys with Ctrl; to use segment jumping, during a streaming-mode composition the adapter passes Ctrl+←, Ctrl+→ to this method.
    pub fn key_with_ctrl(&self, keysym: u32) -> bool {
        let input = self.inner.streaming.borrow().clone();
        input.is_some_and(|input| input.key(keysym, true))
    }

    /// Mouse click on segment `index` (streaming segmented input): focuses it and switches the candidate page to its page. Does nothing when streaming is off.
    pub fn pick_segment(&self, index: i32) {
        let input = self.inner.streaming.borrow().clone();
        if let (Some(input), Ok(index)) = (input, usize::try_from(index)) {
            input.pick_segment(index);
        }
    }

    /// Replaces the source of the symbol mode (by default reads `symbol-width` and `punctuation` in the configuration directory). Used by tests and by adapters that do not use files.
    pub fn set_symbol_source(&self, source: SymbolSource) {
        *self.inner.symbols.borrow_mut() = source;
    }

    /// Updates the input context (decision 0022 / ADR 0022). `None` clears it. Only affects compositions that start afterwards; the adapter should first use `input_context::enabled` to decide whether to collect.
    pub fn set_input_context(&self, context: Option<pinshuo_proto::client::InputContext>) {
        *self.inner.input_context.borrow_mut() = context;
    }

    /// The application reset the input field: during a composition, `PinyinReset` is sent and the composition cleared; the session is kept.
    pub fn reset_by_application(&self) {
        self.inner.reset_by_application();
    }

    /// Focus lost, or input method switched: `PinyinReset` (if composing) and release the session, clearing the composition. The next input reopens it.
    pub fn release(&self) {
        self.inner.release_session();
        self.inner.drop_composition();
    }

    /// Only clears the local composition and redraws; sends no request.
    pub fn drop_composition(&self) {
        self.inner.drop_composition();
    }

    /// Pinshuo becomes / stops being the current input method: the floating toolbar shows or hides accordingly (does nothing without a UI helper process).
    pub fn set_engine_active(&self, active: bool) {
        if let Some(card) = &self.inner.card {
            card.set_toolbar_active(active);
        }
    }

    /// "Settings..." in the input method status area: requests the UI helper process to open the settings panel.
    pub fn open_settings(&self, page: &str) {
        if let Some(card) = &self.inner.card {
            card.open_settings(page);
        }
    }

    /// The framework reports the caret moved (the adapter calls this). During a composition and while the card is shown, the new position is handed to the helper process.
    pub fn caret_moved(&self) {
        self.inner.note_caret_moved();
        if let Some(card) = &self.inner.card {
            if self.inner.view.borrow().composing {
                card.caret_moved(self.inner.host.caret_rect());
            }
        }
    }

    /// ADR 0062 decision B: how soon after our own commit a caret event is ignored by the ledger. Zero (the default) clears on every caret event.
    pub fn set_own_commit_caret_window(&self, window: Duration) {
        self.inner.own_commit_caret_window.set(window);
    }

    /// ADR 0062 phase 2, the local read path: compares the text before the cursor with the most recent ledger entry.
    /// `Unknown` when the ledger is empty, the field kind is not one that records, or the adapter has no read path or no surrounding text. Reads and compares only; the text is not kept, logged or sent.
    pub fn last_commit_check(&self) -> TailCheck {
        self.inner.last_commit_check()
    }

    /// A copy of the current state.
    pub fn view(&self) -> PinyinView {
        self.inner.view.borrow().clone()
    }

    pub fn composing(&self) -> bool {
        self.inner.view.borrow().composing
    }

    /// Whether the event stream is subscribed right now (for tests and diagnostics).
    pub fn events_subscribed(&self) -> bool {
        self.inner.events.borrow().is_some()
    }
}

impl Drop for PinyinController {
    fn drop(&mut self) {
        self.inner.release_session();
        LIVE.with(|live| live.borrow_mut().remove(&self.inner.id));
    }
}

impl Inner {
    /// Whether the current input field is sensitive (password etc.): local echo for panel input and the candidate card should not appear there.
    fn sensitive_field(&self) -> bool {
        self.input_context.borrow().as_ref().is_some_and(|c| {
            c.field_kind == pinshuo_proto::client::InputFieldKind::Sensitive as i32
        })
    }

    /// The kind of the focused field, for the ledger's default-deny (ADR 0062). Two sources: the host (the adapter reports it always, even with `PINSHUO_CONTEXT` off; decision A) and the input context the adapter set.
    /// `Sensitive` from either one wins; otherwise the host's answer, then the context's. `Unspecified` when neither knows, so nothing is recorded.
    fn field_kind(&self) -> InputFieldKind {
        let from_context = self
            .input_context
            .borrow()
            .as_ref()
            .and_then(|c| InputFieldKind::try_from(c.field_kind).ok())
            .unwrap_or(InputFieldKind::Unspecified);
        let from_host = self.host.field_kind();
        if from_host == InputFieldKind::Sensitive || from_context == InputFieldKind::Sensitive {
            InputFieldKind::Sensitive
        } else if from_host != InputFieldKind::Unspecified {
            from_host
        } else {
            from_context
        }
    }

    /// A caret event. Our own commit can move the caret (decision B), so an event within `own_commit_caret_window` of the last commit is not the user moving it and leaves the ledger alone.
    /// The delay is logged (a number only) so the window can be set from real applications.
    fn note_caret_moved(&self) {
        let age = self
            .session
            .ledger()
            .last()
            .map(|entry| entry.at().elapsed());
        if let Some(age) = age {
            self.host.log_info(&format!(
                "caret event {} ms after the last commit",
                age.as_millis()
            ));
            if age < self.own_commit_caret_window.get() {
                return;
            }
        }
        self.session.clear_ledger(); // ADR 0062: caret move ends what can be undone
    }

    fn last_commit_check(&self) -> TailCheck {
        let (needed, field) = match self.session.ledger().last() {
            Some(last) => (last.code_points(), last.field()),
            None => return TailCheck::Unknown,
        };
        // Default-deny again at read time: never read in a field that may not record, or one that has become sensitive since.
        if !records_in(field) || !records_in(self.field_kind()) {
            return TailCheck::Unknown;
        }
        match self.host.text_before_cursor(needed) {
            Some(before) => self.session.ledger().check_tail(&before),
            None => TailCheck::Unknown,
        }
    }

    fn streaming_input(&self) -> Option<Rc<SegmentedInput>> {
        self.streaming.borrow().clone()
    }

    /// Key presses for streaming segmented input: the session and event stream are opened only when a composition starts (later keys have no round trip at all); everything else is local.
    fn streaming_key(&self, input: &SegmentedInput, keysym: u32) -> bool {
        if !input.composing() {
            if !matches!(keysym, 0x41..=0x5a | 0x61..=0x7a) {
                if let Some(card) = &self.card {
                    card.end_run();
                }
                return false;
            }
            if let Some(card) = &self.card {
                card.warm_up();
            }
            self.lease.acquire();
            if !self.session.ensure_open() {
                return false;
            }
            self.ensure_events();
        }
        let consumed = input.key(keysym, false);
        if !consumed && !input.composing() {
            // Punctuation commits the composition and passes the key back to the application: this round of continuous input ends. When a symbol is converted to full-width or Chinese punctuation per the setting, we commit it ourselves.
            if let Some(text) = self.convert_symbol(keysym) {
                self.commit_symbol(&text);
                return true;
            }
            if let Some(card) = &self.card {
                card.end_run();
            }
        }
        consumed
    }

    /// Whether this key has a composition right now.
    fn is_composing(&self) -> bool {
        match self.streaming_input() {
            Some(input) => input.composing(),
            None => self.view.borrow().composing,
        }
    }

    /// The text a symbol key should commit per the current setting; if no conversion happens (not a symbol, the setting is half-width English punctuation, or there is no counterpart), it is `None`.
    fn convert_symbol(&self, keysym: u32) -> Option<String> {
        if !is_symbol_keysym(keysym) {
            return None; // letters, digits and function keys never touch the settings file
        }
        let source = self.symbols.borrow().clone();
        source().convert(keysym, &self.quotes)
    }

    /// Commits the converted symbol. Like a key passed back to the application, it ends this round of continuous input.
    fn commit_symbol(&self, text: &str) {
        if let Some(card) = &self.card {
            card.end_run();
        }
        commit_text(&self.session, CommitKind::Symbol, self.field_kind(), text, |text| self.host.commit(text));
    }

    /// Screen update in streaming mode: the state is copied into the controller's view, then goes through the same card and system UI path as the synchronous path.
    fn stream_rendered(&self, view: &PinyinView) {
        self.set_composing(view.composing);
        {
            let mut mine = self.view.borrow_mut();
            mine.preedit = view.preedit.clone();
            mine.cursor = view.cursor;
            mine.page = view.page.clone();
            mine.segments = view.segments.clone();
        }
        let committed = std::mem::take(&mut *self.stream_commit.borrow_mut());
        self.render(&committed);
    }

    fn key(&self, keysym: u32) -> bool {
        let after_commit = self.just_committed.replace(false); // any key press ends the "right after commit" window
        // The same window for a voice commit (decision 0064 step 7): Backspace as the first key is Undone, any other key Settled. Only the outcome's name is logged.
        if let Some(outcome) = self.session.note_key_after_commit(map_key_sym(keysym) == VK_BACKSPACE) {
            self.host.log_info(&format!("pinshuo: utterance lifecycle: Committed -> {outcome:?}"));
        }
        if self.session.voice_active() {
            return false;
        }
        // Picture prefix trigger (ADR 0067): when idle and allowed, send the configured prefix to the Gateway before symbol conversion.
        if !self.is_composing() && !self.sensitive_field() {
            if let Some((vk, shift)) = crate::image_paste::active_prefix_key(keysym) {
                if let Some(card) = &self.card {
                    card.warm_up();
                }
                return self.send_key_event(vk, shift);
            }
        }
        // A symbol key with no composition: converted per the full/half-width and Chinese/English punctuation settings, and committed by us. Punctuation during a composition belongs to the backend (it decides what is committed).
        if !self.is_composing() {
            if let Some(text) = self.convert_symbol(keysym) {
                self.commit_symbol(&text);
                return true;
            }
        }
        if let Some(input) = self.streaming_input() {
            return self.streaming_key(&input, keysym);
        }
        let virtual_key = map_key_sym(keysym);
        if virtual_key == 0 {
            return false;
        }

        if !self.view.borrow().composing {
            if virtual_key == VK_BACKSPACE && after_commit {
                self.retract_last_commit();
            }
            if !is_letter(virtual_key) {
                if let Some(card) = &self.card {
                    card.end_run(); // a round of continuous input ends with a key passed back to the application: the running total is cleared
                }
                return false;
            }
            if let Some(card) = &self.card {
                card.warm_up(); // first composition: makes the helper process start connecting; does not block
            }
            return self.send_key(virtual_key);
        }
        if virtual_key == VK_SPACE {
            return self.send_key(VK_SPACE); // space does not go through PinyinSelect; it goes through the Gateway's SelectKey::Space path
        }
        // Picture prefix mode (ADR 0067): digits 0 to 9 filter by picture number instead of selecting a candidate.
        if crate::image_paste::is_prefix_preedit(&self.view.borrow().preedit) {
            return self.send_key(virtual_key);
        }
        if (FIRST_SELECT_DIGIT..=LAST_SELECT_DIGIT).contains(&virtual_key) {
            let row = virtual_key - FIRST_SELECT_DIGIT;
            if row as usize >= self.view.borrow().page.texts.len() {
                return true; // this page has no such candidate: the digit is swallowed and the composition is unchanged
            }
            return self.select_row(row);
        }
        // Digits 6 to 9 select an appended picture candidate on page 0 when present (ADR 0067).
        if (b'6' as u32..=b'9' as u32).contains(&virtual_key) {
            let row = virtual_key - FIRST_SELECT_DIGIT;
            let view = self.view.borrow();
            let is_pic = view
                .page
                .picture_ids
                .get(row as usize)
                .is_some_and(|id| !id.is_empty());
            drop(view);
            if is_pic {
                return self.select_row(row);
            }
        }
        self.send_key(virtual_key)
    }

    fn pick_row(&self, row: i32) {
        if let Some(input) = self.streaming_input() {
            if let Ok(row) = usize::try_from(row) {
                input.pick_row(row);
            }
            return;
        }
        let rows = {
            let view = self.view.borrow();
            if !view.composing {
                return;
            }
            view.page.texts.len()
        };
        if row < 0 || row as usize >= rows {
            return;
        }
        self.select_row(row as u32);
    }

    fn reset_by_application(&self) {
        self.just_committed.set(false);
        self.session.clear_ledger(); // ADR 0062: application reset
        if let Some(input) = self.streaming_input() {
            input.reset(); // cancels the resolve request that has not come back yet; the Gateway side has no composition to reset
            return;
        }
        if self.view.borrow().composing && self.session.is_open() {
            if let Err(failure) = self.session.client().pinyin_reset(&self.session.id()) {
                self.host.log_warn(&format!("pinshuo: {}", failure.detail));
            }
        }
        self.drop_composition();
    }

    /// Backspace right after a commit: tells the Gateway to undo that count. The backspace itself is still passed back to the application (it deletes the text just committed). Failure is only logged.
    fn retract_last_commit(&self) {
        if !self.session.is_open() {
            return;
        }
        if let Err(failure) = self
            .session
            .client()
            .pinyin_retract_last_commit(&self.session.id())
        {
            self.host.log_warn(&format!("pinshuo: {}", failure.detail));
        }
    }

    fn release_session(&self) {
        self.just_committed.set(false);
        self.session.clear_ledger(); // ADR 0062: focus out
        if let Some(input) = self.streaming_input() {
            input.reset();
        } else if self.view.borrow().composing && self.session.is_open() {
            if let Err(failure) = self.session.client().pinyin_reset(&self.session.id()) {
                self.host.log_warn(&format!("pinshuo: {}", failure.detail));
            }
        }
        self.close_events();
        self.session.set_pinyin_composing(false);
        self.lease.reset();
    }

    fn send_key(&self, virtual_key: u32) -> bool {
        self.send_key_event(virtual_key, false)
    }

    fn send_key_event(&self, virtual_key: u32, shift: bool) -> bool {
        self.lease.acquire(); // acquire before opening
        if !self.session.ensure_open() {
            return false;
        }
        self.ensure_events();
        // The input context is sent only with the first key press of a composition (decision 0022 / ADR 0022); keys within a composition do not carry it.
        let context = if self.view.borrow().composing {
            None
        } else {
            self.input_context.borrow().clone()
        };
        if let Some(context) = &context {
            self.host.log_info(&crate::input_context::summary(context));
        }
        match self.session.client().pinyin_key_event(
            &self.session.id(),
            virtual_key,
            shift,
            context,
        ) {
            Ok(reply) => self.apply(reply),
            Err(failure) => {
                self.failed(&failure);
                false
            }
        }
    }

    fn select_row(&self, row: u32) -> bool {
        let snapshot = self.view.borrow().page.snapshot;
        match self
            .session
            .client()
            .pinyin_select(&self.session.id(), row, snapshot)
        {
            Ok(reply) => {
                self.apply(reply);
                true
            }
            Err(failure) => {
                self.failed(&failure);
                false
            }
        }
    }

    fn apply(&self, reply: PinyinReply) -> bool {
        if reply.composition_lost {
            // The composition was lost on the Gateway: clear preedit and candidates. The user can keep typing afterwards.
            self.host
                .log_info("pinshuo: composition lost on the gateway; preedit cleared");
            self.drop_composition();
        }
        if reply.outcome == PinyinOutcome::Unhandled {
            return false; // composition unchanged; the key is passed back to the application
        }
        let mut committed = String::new();
        if reply.outcome == PinyinOutcome::Committed && !reply.commit_image.is_empty() {
            // Picture commit (ADR 0067 item 9): not recorded in the commit ledger and does not arm Backspace retraction.
            if self.field_kind() != InputFieldKind::Sensitive {
                crate::image_paste::offer_id_in_background(
                    reply.commit_image.clone(),
                    crate::image_paste::display_from_env(),
                );
            }
        } else if reply.outcome == PinyinOutcome::Committed && !reply.commit_text.is_empty() {
            commit_text(&self.session, CommitKind::Pinyin, self.field_kind(), &reply.commit_text, |text| self.host.commit(text));
            committed = reply.commit_text.clone();
            self.just_committed.set(true);
        }
        let composing = !reply.preedit.is_empty();
        self.set_composing(composing);
        {
            let mut view = self.view.borrow_mut();
            view.preedit = reply.preedit;
            view.cursor = reply.cursor;
            view.page = if composing && reply.has_page {
                reply.page
            } else {
                CandidatePageView::default()
            };
        }
        self.render(&committed);
        true
    }

    fn failed(&self, failure: &CallResult) {
        self.host.log_warn(&format!(
            "pinshuo: {}; the key goes to the application",
            failure.detail
        ));
        if failure.kind == CallKind::Business
            && failure.error_code == ClientErrorCode::UnknownSession
        {
            self.session.forget(); // the Gateway no longer recognizes this session (e.g. it restarted): reopen on the next key press
        }
        self.drop_composition();
    }

    fn drop_composition(&self) {
        if let Some(input) = self.streaming_input() {
            if input.composing() {
                input.reset(); // redrawn via StreamHost; the cleanup below is idempotent
            }
        }
        self.set_composing(false);
        {
            let mut view = self.view.borrow_mut();
            view.preedit.clear();
            view.cursor = 0;
            view.page = CandidatePageView::default();
            view.segments.clear();
        }
        self.render("");
    }

    fn set_composing(&self, value: bool) {
        self.view.borrow_mut().composing = value;
        self.session.set_pinyin_composing(value);
    }

    /// `committed`: the text this result committed (empty if none), handed to the candidate card to be appended to the running total.
    fn render(&self, committed: &str) {
        self.session.bump_panel_epoch(); // the panel is to be redrawn: voice's short hint is no longer valid
        if let Some(card) = &self.card {
            let view = self.view.borrow().clone();
            card.show(&view, committed, self.host.caret_rect());
        }
        self.redraw();
    }

    /// Only redraws the system UI according to the current state (the helper process's display state changed).
    fn redraw(&self) {
        let system_ui = !self.card.as_ref().is_some_and(|card| card.helper_showing());
        let snapshot = {
            let mut view = self.view.borrow_mut();
            view.system_ui = system_ui;
            view.clone()
        };
        self.host.render(&snapshot);
    }

    // -- Pinyin event stream --------------------------------------------------------

    /// After the session opens, opens one pinyin event stream (`PinyinEvents`, separate from voice's `SessionEvents`); opened only once per session;
    /// events arrive in a background task and, after being delivered to the main thread, are handled in `handle_pinyin_event`.
    fn ensure_events(&self) {
        let session_id = self.session.id();
        if self.events.borrow().is_some() && *self.events_session.borrow() == session_id {
            return;
        }
        self.close_events(); // the session changed: the old stream subscribes to a session that no longer exists
        let id = self.id;
        let post = self.host.main_thread_poster();
        let post_end = post.clone();
        let event_session = session_id.clone();
        let end_session = session_id.clone();
        let stream = PinyinEventStream::start(
            self.session.client().connection(),
            &session_id,
            move |event| {
                let session_id = event_session.clone();
                post(Box::new(move || {
                    with_live(id, |inner| inner.handle_pinyin_event(&session_id, &event))
                }));
            },
            move |ok| {
                if ok {
                    return;
                }
                let session_id = end_session;
                post_end(Box::new(move || {
                    with_live(id, |inner| {
                        if inner.session.id() == session_id {
                            inner.host.log_warn(
                                "pinshuo: PinyinEvents ended; composition loss is reported by the next key",
                            );
                        }
                    })
                }));
            },
        );
        *self.events.borrow_mut() = Some(stream);
        *self.events_session.borrow_mut() = session_id;
    }

    fn close_events(&self) {
        // Take it out first, then destroy: destroying waits for the background task to finish, and during that time no RefCell borrow may be held.
        let stream = self.events.borrow_mut().take();
        drop(stream);
        self.events_session.borrow_mut().clear();
        self.last_event_seq.set(0);
    }

    fn handle_pinyin_event(&self, session_id: &str, event: &PinyinEvent) {
        if self.session.id() != session_id || *self.events_session.borrow() != session_id {
            return;
        }
        if event.seq <= self.last_event_seq.get() {
            return;
        }
        self.last_event_seq.set(event.seq);
        match &event.event {
            Some(PinyinEventKind::CompositionLost(_)) => {
                // The Gateway dropped the composition (backend disconnected, reconnected or unavailable): clear preedit and candidates.
                self.host
                    .log_info("pinshuo: composition lost on the gateway; preedit cleared");
                if self.view.borrow().composing {
                    self.drop_composition();
                }
            }
            Some(PinyinEventKind::CandidatesUpdated(update)) => {
                // Candidates updated after background merging: replaces the current page only during a composition and only when the update is newer than what is shown (the snapshot number only increases).
                // Preedit unchanged; page 1's content also unchanged; what changed is the page count, the total, and the snapshot number (a selection sends back a new snapshot).
                let Some(page) = update.page.as_ref() else {
                    return;
                };
                {
                    let mut view = self.view.borrow_mut();
                    if !view.composing {
                        return;
                    }
                    let page = candidate_page_view(page);
                    if page.snapshot <= view.page.snapshot {
                        return;
                    }
                    view.page = page;
                }
                self.render("");
            }
            Some(PinyinEventKind::SegmentResolved(resolved)) => {
                // A segment's resolve result (streaming segmented input): handed to the state machine, which discards stale ones by revision and snapshot number.
                if let Some(input) = self.streaming_input() {
                    input.resolved(
                        resolved.segment_id,
                        resolved.revision,
                        Resolution {
                            snapshot: resolved.snapshot,
                            texts: resolved.texts.clone(),
                            consumed: resolved.consumed.clone(),
                        },
                    );
                }
            }
            Some(PinyinEventKind::Error(error)) => {
                self.host.log_warn(&format!(
                    "pinshuo: PinyinEvents refused with ClientError code {}",
                    error.code
                ));
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::map_key_sym;

    #[test]
    fn letters_map_to_uppercase_virtual_keys() {
        for (i, lower) in (b'a'..=b'z').enumerate() {
            assert_eq!(
                map_key_sym(lower as u32),
                0x41 + i as u32,
                "{}",
                lower as char
            );
            assert_eq!(
                map_key_sym((lower - 32) as u32),
                0x41 + i as u32,
                "{}",
                (lower - 32) as char
            );
        }
    }

    #[test]
    fn digits_and_the_keypad() {
        for d in b'0'..=b'9' {
            assert_eq!(map_key_sym(d as u32), d as u32);
        }
        for n in 0..=9u32 {
            assert_eq!(map_key_sym(0xffb0 + n), 0x60 + n, "KP_{n}");
        }
        assert_eq!(map_key_sym(0xffaf), 0, "KP_Divide has no virtual key");
        assert_eq!(map_key_sym(0xffba), 0);
    }

    #[test]
    #[rustfmt::skip]
    fn editing_and_navigation_keys() {
        let table = [
            (0x20, 0x20), (0xff08, 0x08), (0xff09, 0x09), (0xff0d, 0x0D), (0xff8d, 0x0D), (0xff1b, 0x1B),
            (0xff55, 0x21), (0xff56, 0x22), (0xff57, 0x23), (0xff50, 0x24), (0xff51, 0x25), (0xff52, 0x26),
            (0xff53, 0x27), (0xff54, 0x28), (0xff63, 0x2D), (0xffff, 0x2E),
        ];
        for (sym, vk) in table {
            assert_eq!(map_key_sym(sym), vk, "keysym {sym:#x}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn us_layout_punctuation_maps_to_the_oem_keys() {
        let table = [
            (b';', 0xBA), (b'=', 0xBB), (b',', 0xBC), (b'-', 0xBD), (b'.', 0xBE), (b'/', 0xBF),
            (b'`', 0xC0), (b'[', 0xDB), (b'\\', 0xDC), (b']', 0xDD), (b'\'', 0xDE),
        ];
        for (ch, vk) in table {
            assert_eq!(map_key_sym(ch as u32), vk, "{}", ch as char);
        }
    }

    #[test]
    fn keys_without_a_virtual_key_map_to_zero() {
        for sym in [
            0, 0xffbe, /* F1 */
            0xffe5, /* Caps_Lock */
            0xffab, /* KP_Add */
            0xffe1, /* Shift_L */
            0x21,   /* ! */
            0x7e,   /* ~ */
            0x4e00,
        ] {
            assert_eq!(map_key_sym(sym), 0, "keysym {sym:#x}");
        }
    }
}
