//! State machine for voice input; independent of any input method framework (decision 0004 / ADR 0004). Corresponds to the C++ `voice-controller.*`.
//!
//! It handles: press, release, cancel; opening and closing the `SessionEvents` stream and handling its events; tap without flicker (the overlay is drawn only after [`VOICE_SHOW_DELAY`] following the press);
//! draft, final result, short hints such as "no speech" and "voice unavailable"; the multi-engine lane view and the choice card (including keyboard takeover while the choice card is open).
//! It does not handle: where the hotkey comes from, how preedit is drawn, how text is committed, or how timers and threads are scheduled. These are provided by the framework adapter through [`VoiceHost`].
//! Where the panel is drawn (the UI helper process or preedit) is decided by [`VoiceView`]; the controller only says "what the panel should be right now".
//! It holds one usage of the session ([`SessionLease`]): acquired when voice first uses the session, released on `shutdown`.
//!
//! # Threading
//! Except for the background read task of `SessionEvents`, all methods are called on the framework's main thread (`Rc`, `RefCell`, not `Send`).
//! The background task hands events back to the main thread only through the function returned by `UiHost::main_thread_poster`; the closure carries only the controller's ID,
//! and on the main thread the controller is looked up again in the thread-local registry; late events after the controller is destroyed are not found and are dropped.
//!
//! # Privacy
//! Draft, final text and choice-card text are placed only in `VoiceHost` calls and panel content; the log contains only method names and status codes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_chain::lifecycle::{Lifecycle, Outcome, Stage, State};
use pinshuo_chain::{Chain, Ctx, Hook, Intent, Kind as ChainKind};
use pinshuo_config::settings::{Store, VOICE_COMMIT_OPTION_SUFFIX, VOICE_COMMIT_OPTION_TRANSLATE, VOICE_SUFFIX_BLACKLIST, VOICE_SUFFIX_ENABLED, VOICE_SUFFIX_TEXT};
use pinshuo_config::suffix_override;
use pinshuo_proto::client::session_event::Event;
use pinshuo_proto::client::{
    Capability, ChooseAction, ClientErrorCode, EngineRecord, InputFieldKind, LaneState, ServiceState, SessionEvent, SpeechChoice, SpeechChoiceItem, SpeechLane,
    SpeechLanes, SpeechPhase,
};
use pinshuo_proto::ui::{CommitOption, CommitOptionKind, ForkKey, VoiceOutcome};

use crate::client::{AudioUpload, SessionEventStream};
use crate::commit_ledger::{commit_text, CommitKind};
use crate::commit_watch::SETTLE_WINDOW;
use crate::host::{TimerHandle, UiHost};
use crate::session::{GatewaySession, SessionLease};
use crate::speech_engines::read_speech_engine_preference;
use crate::ui_client::{Composed, OptionPicks};
use crate::translate_direction::{first_translate_direction, read_translate_direction, untranslated_hint};
use crate::types::{CallKind, CallResult};
use crate::ui_client::UiClient;
use crate::voice_view::{VoiceView, VoiceViewContent};

/// How long after pressing the voice key before "listening" is drawn. A release before this is a tap and draws nothing (the `kTapMaxUs` of the Taijie input method, also 150 ms).
pub const VOICE_SHOW_DELAY: Duration = Duration::from_millis(150);
/// A second press within this time after tapping the record key counts as a double tap: no recording; reopens the previous choice card.
pub const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(400);
/// If held no longer than this, and no recognized content (draft, lane text) has arrived yet, a release counts as a tap. It does not check whether the overlay has been drawn:
/// on press, `SpeechPress` must wait for the engine to start, which blocks the main thread, so the release event queues behind it, and the 150 ms overlay timer may fire before it.
pub const TAP_MAX_HOLD: Duration = Duration::from_millis(350);
/// Upper limit to wait for the Gateway to push the choice card after reopening it. If it has not arrived by then, give up (dismiss the panel and stop ignoring events for the old one).
pub const REOPEN_WAIT: Duration = Duration::from_millis(1500);
/// How long a short hint ("no speech", "voice unavailable", ...) stays.
pub const HINT_DURATION: Duration = Duration::from_millis(1500);
/// Upper limit to open the `SessionEvents` stream and wait for the server's response headers.
pub const STREAM_READY_TIMEOUT: Duration = Duration::from_millis(500);

const HINT_UNAVAILABLE: &str = "语音不可用";
/// Password and other sensitive input fields: voice is refused (decision 0037 addendum).
const HINT_SENSITIVE: &str = "此输入框不支持语音";
const HINT_FAILED: &str = "语音识别失败";
const HINT_NO_SPEECH: &str = "没听清";

/// The suffix is read only when the final result is committed. If the file is missing or unreadable, the recognition result is still committed as usual.
/// The switch first looks at the temporary override written by the "tail" button of the toolbar (runtime directory, cleared at logout), and if there is none, at `voice-suffix-enabled` in the settings.
/// If the current program (`program`, `None` when the framework cannot get it) is in `voice-suffix-blacklist`, no suffix is appended, overriding the switch and override above.
pub(crate) fn voice_suffix(program: Option<&str>) -> Option<String> {
    voice_suffix_chosen(program, None)
}

/// The suffix text for this program, `None` when there is none to offer: no text, or the program is blacklisted.
fn suffix_text(program: Option<&str>) -> Option<String> {
    let store = Store::from_env().ok()?;
    if let Ok(list) = store.get(&VOICE_SUFFIX_BLACKLIST) {
        if suffix_override::blacklisted(&list.value, program) {
            return None;
        }
    }
    let suffix = store.get(&VOICE_SUFFIX_TEXT).ok()?.value;
    (!suffix.is_empty()).then_some(suffix)
}

/// Whether the suffix is on when nothing was chosen for this sentence.
fn suffix_on() -> bool {
    let Ok(store) = Store::from_env() else { return false };
    let Ok(setting) = store.get(&VOICE_SUFFIX_ENABLED) else { return false };
    let overridden = suffix_override::read_override(suffix_override::override_path().as_deref());
    suffix_override::effective(setting.value == "on", overridden)
}

/// [`voice_suffix`], with what was chosen on the choice card for this sentence (decision 0090).
fn voice_suffix_chosen(program: Option<&str>, chosen: Option<bool>) -> Option<String> {
    if !chosen.unwrap_or_else(suffix_on) {
        return None;
    }
    suffix_text(program)
}

/// The switches the choice card offers after its commit button (decision 0090): each only when its setting shows it and it can actually happen.
fn commit_options(choice: &SpeechChoice, program: Option<&str>) -> Vec<CommitOption> {
    let Ok(store) = Store::from_env() else { return Vec::new() };
    let shown = |setting| store.get(setting).is_ok_and(|v| v.value == "on");
    let mut options = Vec::new();
    if shown(&VOICE_COMMIT_OPTION_SUFFIX) && suffix_text(program).is_some() {
        options.push(CommitOption { kind: CommitOptionKind::Suffix as i32, on: suffix_on() });
    }
    let on = !choice.translate.is_empty();
    if shown(&VOICE_COMMIT_OPTION_TRANSLATE) && choice.can_translate && (on || first_translate_direction().is_some()) {
        options.push(CommitOption { kind: CommitOptionKind::Translate as i32, on });
    }
    options
}

/// The voice suffix as the last hook of the frontend chain (decision 0064). It appends `（suffix）` unless the text is blank, the suffix is off, or the program is blacklisted ([`voice_suffix`]).
/// It must stay last: any hook before it must not see the suffix as text, which [`Chain::new`] enforces.
struct SuffixHook {
    chosen: Option<bool>,
}

impl Hook for SuffixHook {
    fn name(&self) -> &'static str {
        "voice-suffix"
    }

    /// The settings and the override are small files; a stall past this drops the suffix and the text is committed without it.
    fn deadline(&self) -> Duration {
        Duration::from_millis(100)
    }

    fn intents(&self) -> &'static [ChainKind] {
        &[ChainKind::Append]
    }

    fn last(&self) -> bool {
        true
    }

    fn run(&self, ctx: &Ctx<'_>) -> Intent {
        if ctx.text.trim().is_empty() {
            return Intent::Skip;
        }
        match voice_suffix_chosen(ctx.program, self.chosen) {
            Some(suffix) => Intent::Append(format!("（{suffix}）")),
            None => Intent::Skip,
        }
    }
}

/// Where recorded audio goes (see [`VoiceHost::start_recording`]).
pub type AudioSink = Box<dyn FnMut(&[u8]) + Send>;

/// A recognizer on this machine that takes part as one more engine (decision 0093).
#[derive(Clone)]
pub struct OwnEngine {
    /// The lane's id, as the choice card shows it.
    pub id: String,
    /// 16 kHz s16le mono PCM to text; runs on a thread of its own. The error is a short reason without content.
    pub recognize: Arc<dyn Fn(&[u8]) -> Result<String, String> + Send + Sync>,
}

/// The same 120 s the recognition services keep.
const OWN_MAX_BYTES: usize = 16_000 * 2 * 120;

/// A running recording; dropping it stops the microphone.
pub trait Recording {}

/// How long a release waits for the Gateway to take the last of the uploaded audio.
const UPLOAD_LIMIT: Duration = Duration::from_millis(1500);

/// Framework adapter. All methods are called on the main thread (except the function returned by `main_thread_poster`, which may be called from any thread).
/// Timers, returning to the main thread and logging come from [`UiHost`], shared with the pinyin adapter.
///
/// An adapter type that implements both `PinyinHost` and `VoiceHost` has `commit(&self, &str)` in both: calling through trait objects
/// (`Rc<dyn PinyinHost>`, `Rc<dyn VoiceHost>`) is not ambiguous.
pub trait VoiceHost: UiHost {
    /// Whether pinyin has a composition in the current input context. When it does, the voice key is passed back to the application (the Gateway also rejects it: `PINYIN_COMPOSING`).
    fn pinyin_composing(&self) -> bool;
    /// Shows one line of underlined text at the preedit position, cursor at the end. Empty text equals clearing.
    fn show_preedit(&self, text: &str);
    /// Clears the preedit drawn by voice (only called when pinyin has no composition).
    fn clear_preedit(&self);
    /// Commits the recognition result into the current input field.
    fn commit(&self, text: &str);
    /// Identifier of the program owning the current input field (app_id on Wayland, WM_CLASS on X11), used by the voice suffix blacklist. Returns `None` when unavailable
    /// (the default is unavailable: IBus's interface does not provide it). Content does not go to logs.
    fn program(&self) -> Option<String> {
        None
    }
    /// The choice card opened (`Some`) or closed (`None`). A frontend whose applications can receive a key the input method already consumed
    /// takes Esc away from them while the card is open and calls `on_press` for it. The default does nothing.
    fn hold_escape(&self, _on_press: Option<Box<dyn Fn()>>) {}
    /// True when this frontend records the microphone itself and uploads the audio (decision 0085, macOS). The default is false: the Gateway or the engine records.
    fn captures_audio(&self) -> bool {
        false
    }
    /// Starts recording; `sink` receives 16 kHz s16le mono PCM, possibly on another thread. Recording stops when the returned value is dropped, which also drops `sink`.
    /// `None`: the microphone cannot be opened.
    fn start_recording(&self, _sink: AudioSink) -> Option<Box<dyn Recording>> {
        None
    }
    /// A recognizer of this frontend's own to run beside the Gateway's engines. Read on every press. Only used when [`captures_audio`](Self::captures_audio).
    fn own_engine(&self) -> Option<OwnEngine> {
        None
    }
    /// Kind of the input field that has focus (decision 0037 addendum). `Sensitive` (password and the like) makes voice refuse to start: nothing is captured, recognised or recorded.
    /// The default is unknown, which behaves as an ordinary field: IBus and the other frontends that cannot tell leave it as it is until they are audited.
    fn field_kind(&self) -> InputFieldKind {
        InputFieldKind::Unspecified
    }
}

/// Kind of key pressed while the choice card is open; independent of the framework.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChoiceKeyKind {
    /// Other keys: the open choice card swallows them and does nothing.
    #[default]
    Other,
    /// A lone modifier key (Shift, Ctrl, Alt, Super, etc.): not swallowed, passed back to the application.
    Modifier,
    /// Digits 1 to 9 (including the keypad); `digit` is 1 to 9.
    Digit,
    /// Tab: highlights the next item.
    Next,
    /// Shift+Tab: highlights the previous item.
    Previous,
    /// The arrow keys: between the forks and their readings while the card shows forks (decision 0088), else Up and Left highlight the previous item
    /// and Down and Right the next.
    Left,
    Right,
    Up,
    Down,
    /// Enter, KP_Enter: confirms the highlighted item.
    Confirm,
    /// Esc: cancels voice (`SpeechCancel`).
    Cancel,
}

/// A key pressed while the choice card is open. The key value is an X11 keysym (fcitx5 and IBus key values both use it; see [`choice_key_from_keysym`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChoiceKey {
    pub kind: ChoiceKeyKind,
    /// When `kind` is `Digit` it is 1 to 9, otherwise 0.
    pub digit: i32,
}

// X11 keysyms (fcitx5's FcitxKey_* and IBus's IBUS_KEY_* have the same values).
const KEY_DIGIT_1: u32 = 0x31;
const KEY_DIGIT_9: u32 = 0x39;
const KEY_LEFT: u32 = 0xff51;
const KEY_UP: u32 = 0xff52;
const KEY_RIGHT: u32 = 0xff53;
const KEY_DOWN: u32 = 0xff54;
const KEY_ESCAPE: u32 = 0xff1b;
const KEY_TAB: u32 = 0xff09;
const KEY_ISO_LEFT_TAB: u32 = 0xfe20;
const KEY_RETURN: u32 = 0xff0d;
const KEY_KP_ENTER: u32 = 0xff8d;
const KEY_KP_1: u32 = 0xffb1;
const KEY_KP_9: u32 = 0xffb9;
const KEY_SHIFT_L: u32 = 0xffe1;
const KEY_HYPER_R: u32 = 0xffee;
const KEY_ISO_LEVEL3_SHIFT: u32 = 0xfe03;

fn is_modifier_keysym(sym: u32) -> bool {
    (KEY_SHIFT_L..=KEY_HYPER_R).contains(&sym) || sym == KEY_ISO_LEVEL3_SHIFT
}

/// Translates one key (keysym, whether Shift is held, whether Ctrl/Alt/Super is held) into a [`ChoiceKey`].
/// Digits and arrow keys with Ctrl/Alt/Super are treated as `Other`.
pub fn choice_key_from_keysym(sym: u32, shift: bool, chord: bool) -> ChoiceKey {
    let mut key = ChoiceKey::default();
    if is_modifier_keysym(sym) {
        key.kind = ChoiceKeyKind::Modifier;
        return key;
    }
    if chord {
        return key; // Ctrl, Alt, Super combinations: swallowed, not treated as a choice
    }
    if (KEY_DIGIT_1..=KEY_DIGIT_9).contains(&sym) {
        key.kind = ChoiceKeyKind::Digit;
        key.digit = (sym - KEY_DIGIT_1) as i32 + 1;
    } else if (KEY_KP_1..=KEY_KP_9).contains(&sym) {
        key.kind = ChoiceKeyKind::Digit;
        key.digit = (sym - KEY_KP_1) as i32 + 1;
    } else if sym == KEY_LEFT {
        key.kind = ChoiceKeyKind::Left;
    } else if sym == KEY_RIGHT {
        key.kind = ChoiceKeyKind::Right;
    } else if sym == KEY_UP {
        key.kind = ChoiceKeyKind::Up;
    } else if sym == KEY_DOWN {
        key.kind = ChoiceKeyKind::Down;
    } else if sym == KEY_TAB {
        key.kind = if shift { ChoiceKeyKind::Previous } else { ChoiceKeyKind::Next };
    } else if sym == KEY_ISO_LEFT_TAB {
        key.kind = ChoiceKeyKind::Previous;
    } else if sym == KEY_RETURN || sym == KEY_KP_ENTER {
        key.kind = ChoiceKeyKind::Confirm;
    } else if sym == KEY_ESCAPE {
        key.kind = ChoiceKeyKind::Cancel;
    }
    key
}

// ---------------------------------------------------------------------------
// Text in preedit
// ---------------------------------------------------------------------------

/// Display names of engines in the UI and preedit. An unknown engine is displayed as its identifier.
fn engine_label(id: &str) -> String {
    match id {
        "doubao" => "豆包".to_string(),
        "xunfei" => "讯飞".to_string(),
        "apple" => "苹果".to_string(),
        other => other.to_string(),
    }
}

/// All engines that produced this text in an item, joined with `+`.
fn item_engines(item: &SpeechChoiceItem) -> String {
    item.engine_ids.iter().map(|id| engine_label(id)).collect::<Vec<_>>().join("+")
}

/// Choice line in preedit: `1 豆包:你好  [2 讯飞:你号]` (the example is the on-screen output); the highlighted item is enclosed in square brackets.
fn choice_line(choice: &SpeechChoice) -> String {
    let mut line = String::new();
    for (i, item) in choice.items.iter().enumerate() {
        let mut entry = format!("{} {}:{}", i + 1, item_engines(item), item.text);
        if i as u32 == choice.highlight {
            entry = format!("[{entry}]");
        }
        if !line.is_empty() {
            line.push_str("  ");
        }
        line.push_str(&entry);
    }
    if choice.differences > 0 {
        line.push_str(&format!("  ({} 处不同)", choice.differences));
    }
    line
}

/// Lane line in preedit: `豆包:你好  讯飞:没听清` (the example is the on-screen output). A lane with no text shows its status.
fn lane_line(lanes: &[SpeechLane]) -> String {
    let mut line = String::new();
    for lane in lanes {
        let word = if !lane.text.is_empty() {
            lane.text.clone()
        } else if lane.state == LaneState::NoSpeech as i32 {
            "没听清".to_string()
        } else if lane.state == LaneState::Failed as i32 {
            "失败".to_string()
        } else {
            "…".to_string()
        };
        if !line.is_empty() {
            line.push_str("  ");
        }
        line.push_str(&format!("{}:{}", engine_label(&lane.engine_id), word));
    }
    line
}

// ---------------------------------------------------------------------------
// Registry for returning to the main thread (same approach as `pinyin`)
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

fn unknown_session(res: &CallResult) -> bool {
    res.kind == CallKind::Business && res.error_code == ClientErrorCode::UnknownSession
}

struct Inner {
    id: u64,
    weak: Weak<Inner>,
    session: Rc<GatewaySession>,
    host: Rc<dyn VoiceHost>,
    /// Where the voice panel is drawn.
    view: VoiceView,
    lease: SessionLease,

    /// Where the current voice input is (decision 0064). The one record behind "a segment is in progress" ([`Inner::active`]) and "the key is down" ([`Inner::key_down`]): `Some` from the press (or from reopening the
    /// previous choice card) until the segment ends locally, and `Captured` is the key being down. The frontend learns the Gateway's stages only through messages, so it moves with `Lifecycle::reach`.
    life: RefCell<Option<Lifecycle>>,
    /// Where the last voice input stood when it ended locally (for tests and diagnostics). A committed text stays at `Committed` here: what becomes of it (`Settled`, `Undone`) is decided later, by the session's commit
    /// watch ([`GatewaySession::watch_commit`]), and [`VoiceController::last_state`] reads it from there through `last_watch`.
    last: Cell<Option<State>>,
    /// The commit watch of the current voice input, once its text was recorded in the ledger and inserted.
    watch: Cell<Option<u64>>,
    /// The commit watch of the input in `last`.
    last_watch: Cell<Option<u64>>,
    /// Ends the commit watch `Settled` when [`SETTLE_WINDOW`] has passed. Not cleared when the segment ends (the window outlives it); replaced by the next commit and dropped on focus out.
    settle_timer: RefCell<Option<TimerHandle>>,
    /// Whether the overlay has been drawn. After the press it is drawn only after [`VOICE_SHOW_DELAY`]: a release before this is a tap (the right Alt is usually a modifier for menus and key combinations).
    /// Phase events pushed by the Gateway are also gated by it. Also set when a draft appears (someone is really speaking).
    shown: Cell<bool>,
    /// The voice key was pressed but `SpeechPress` failed (the key was passed back to the application): while held, do not retry repeatedly on auto-repeat; cleared on release.
    fail_down: Cell<bool>,
    /// What the hint says when `SpeechPress` did not start (see `fail_down`): "voice unavailable" by default, "not supported in this field" for a sensitive field.
    fail_hint: Cell<&'static str>,
    /// A short hint is being displayed. While it shows, ENDED does not clear the panel; `hint_timer` clears it when due.
    hint_active: Cell<bool>,
    /// The value of `GatewaySession::panel_epoch()` when the short hint was drawn.
    hint_epoch: Cell<u64>,
    /// Shown in memory only, never written to the log.
    draft: RefCell<String>,
    /// Most recent recording level (0 to 1); reset to zero when a voice segment ends.
    level: Cell<f32>,
    /// Multi-engine (decision 0007). Both are empty when there is one engine.
    lanes: RefCell<Vec<SpeechLane>>,
    /// Data for the selection-rate bar (the latest one from `SpeechLanes.record` / `SpeechChoice.record`). Only counts, no text.
    record: RefCell<Vec<EngineRecord>>,
    /// The open choice card (highlight and countdown updated by pushes from the Gateway).
    choice: RefCell<Option<SpeechChoice>>,
    /// The sentence the user put together on the choice card (decision 0088); empty when none. Confirming the highlighted item commits it instead.
    composed: RefCell<Composed>,
    /// Switches set on the choice card and not yet confirmed (for Enter), and the suffix switch of the confirmed sentence, until its final result (decision 0090).
    composed_picks: Cell<OptionPicks>,
    confirmed_suffix: Cell<Option<bool>>,
    /// The largest `choice_id` seen in this session; smaller ones are old choices and are ignored.
    last_choice_id: Cell<u64>,
    /// CONFIRM has been sent; waiting for the Gateway to push `SpeechFinal`; keys are only swallowed in the meantime.
    choice_pending: Cell<bool>,
    /// The helper says the choice card shows forks; the last arrow key sent to them.
    forks_shown: Cell<bool>,
    fork_key: Cell<(u32, ForkKey, u32)>,
    /// PICK_LANE has been sent; waiting for the Gateway to push `SpeechFinal`; during this time the voice key's release is only swallowed, and `SpeechRelease` is no longer sent.
    lane_pending: Cell<bool>,
    last_event_seq: Cell<u64>,
    /// When this press began (after `SpeechPress` succeeded).
    pressed_at: Cell<Option<Instant>>,
    /// Decision 0085: the microphone and its upload, while this frontend records itself.
    /// Decision 0093: this press's own recognizer and the audio kept for it.
    own: RefCell<Option<(OwnEngine, Arc<Mutex<Vec<u8>>>)>>,
    own_seq: Cell<u64>,
    capture: RefCell<Option<(Box<dyn Recording>, AudioUpload)>>,
    /// The moment of the most recent tap release (held no longer than [`TAP_MAX_HOLD`] and no recognized content); a second press within the window [`DOUBLE_TAP_WINDOW`] is a double tap.
    last_tap: Cell<Option<Instant>>,
    /// Asked the Gateway to reopen the choice card and has not yet received its `SpeechChoice`. Events arriving in this time come from the segment it ended (opened by the tap),
    /// and apart from capability status they are all ignored, so a late ENDED or no-speech does not dismiss the choice card about to appear.
    awaiting_reopen: Cell<bool>,
    /// Which session the current event stream belongs to. When the session id changes (the session was forgotten or reopened elsewhere), the old stream is void and is reopened.
    stream_session_id: RefCell<String>,
    stream: RefCell<Option<SessionEventStream>>,
    /// Delayed overlay drawing / delayed "voice unavailable" drawing.
    timer: RefCell<Option<TimerHandle>>,
    /// Clears the short hint when due.
    hint_timer: RefCell<Option<TimerHandle>>,
    /// Fallback if the reopened choice card does not arrive.
    reopen_timer: RefCell<Option<TimerHandle>>,
}

/// Voice input controller. One per input context; shares [`GatewaySession`] with the pinyin controller of the same input context.
pub struct VoiceController {
    inner: Rc<Inner>,
}

impl VoiceController {
    /// When `ui` is non-empty, the voice panel is preferably drawn in the UI helper process ([`VoiceView`]); when the helper is unavailable, it is drawn in preedit, the same as when `ui` is empty.
    pub fn new(session: Rc<GatewaySession>, host: Rc<dyn VoiceHost>, ui: Option<Arc<UiClient>>) -> VoiceController {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let inner = Rc::new_cyclic(|weak: &Weak<Inner>| {
            let on_cancel = weak.clone();
            let on_pick = weak.clone();
            let on_lane = weak.clone();
            let on_forks = weak.clone();
            let view = VoiceView::new(
                host.clone(),
                ui,
                move || {
                    // Cancel on the panel (mouse): same as pressing Esc. Only meaningful while voice is in progress.
                    if let Some(inner) = on_cancel.upgrade() {
                        if inner.active() {
                            inner.cancel();
                        }
                    }
                },
                move |index, text, picks| {
                    if let Some(inner) = on_pick.upgrade() {
                        inner.choice_input(index, text, picks);
                    }
                },
                move |index| {
                    if let Some(inner) = on_lane.upgrade() {
                        inner.pick_lane(index);
                    }
                },
                move |shown| {
                    if let Some(inner) = on_forks.upgrade() {
                        inner.forks_shown.set(shown);
                    }
                },
            );
            Inner {
                id,
                weak: weak.clone(),
                lease: SessionLease::new(session.clone()),
                session,
                host,
                view,
                life: RefCell::new(None),
                last: Cell::new(None),
                shown: Cell::new(false),
                fail_down: Cell::new(false),
                fail_hint: Cell::new(HINT_UNAVAILABLE),
                hint_active: Cell::new(false),
                hint_epoch: Cell::new(0),
                draft: RefCell::new(String::new()),
                level: Cell::new(0.0),
                lanes: RefCell::new(Vec::new()),
                record: RefCell::new(Vec::new()),
                choice: RefCell::new(None),
                composed: RefCell::new(Composed::default()),
                composed_picks: Cell::new(OptionPicks::default()),
                confirmed_suffix: Cell::new(None),
                last_choice_id: Cell::new(0),
                choice_pending: Cell::new(false),
                forks_shown: Cell::new(false),
                fork_key: Cell::new((0, ForkKey::Unspecified, 0)),
                lane_pending: Cell::new(false),
                last_event_seq: Cell::new(0),
                pressed_at: Cell::new(None),
                own: RefCell::new(None),
                own_seq: Cell::new(0),
                capture: RefCell::new(None),
                last_tap: Cell::new(None),
                awaiting_reopen: Cell::new(false),
                stream_session_id: RefCell::new(String::new()),
                stream: RefCell::new(None),
                watch: Cell::new(None),
            last_watch: Cell::new(None),
            settle_timer: RefCell::new(None),
            timer: RefCell::new(None),
                hint_timer: RefCell::new(None),
                reopen_timer: RefCell::new(None),
            }
        });
        LIVE.with(|live| live.borrow_mut().insert(id, Rc::downgrade(&inner)));
        VoiceController { inner }
    }

    /// The voice hotkey was pressed (the adapter has already confirmed the modifier state is right). Returns whether the key was consumed; if false, the key is passed back to the application.
    pub fn pressed(&self) -> bool {
        self.inner.pressed()
    }

    /// The voice hotkey was released. Returns whether this release was consumed; if false, the release is passed back to the application.
    pub fn released(&self) -> bool {
        self.inner.released()
    }

    /// The user pressed the cancel key (Esc) during recognition. With a session, sends `SpeechCancel` and clears the voice UI, returning `true`; without a session returns `false`.
    pub fn cancel(&self) -> bool {
        self.inner.cancel()
    }

    /// Whether the multi-engine choice card is open. While open, the keyboard belongs to voice: see [`VoiceController::handle_choice_key`].
    pub fn choice_active(&self) -> bool {
        self.inner.choice.borrow().is_some()
    }

    /// One key press while the choice card is open. Returns whether it was consumed (swallowed); `Modifier` returns false (passed back to the application), the rest return true.
    /// A digit selects that item and confirms it; `Next`/`Previous` move the highlight (changed locally at once, and `SpeechChoose` MOVE is sent); `Confirm` confirms the highlighted item;
    /// `Cancel` goes through [`cancel`](Self::cancel) (`SpeechCancel`, nothing committed). After confirmation, until `SpeechFinal` arrives, all other keys are only swallowed.
    pub fn handle_choice_key(&self, key: ChoiceKey) -> bool {
        self.inner.handle_choice_key(key)
    }

    /// The user mouse-clicked item `index` (0-based) of the choice card. Equivalent to pressing the corresponding digit key. The UI's `ChoicePicked` comes in through here.
    pub fn pick_choice(&self, index: u32) {
        self.inner.pick_choice(index);
    }

    /// While recognition is still in progress (before the choice card appears), the user mouse-clicked lane `index` (0-based, same order as the lane view) of the comparison panel.
    /// Uses that lane's current text at once: sends `SpeechChoose` (PICK_LANE); the Gateway stops the other lanes and pushes `SpeechFinal` to commit. The UI's `LanePicked` comes in through here.
    /// If that lane has no text yet, does nothing.
    pub fn pick_lane(&self, index: u32) {
        self.inner.pick_lane(index);
    }

    /// The application reset the input field: if voice is in progress, cancels voice.
    pub fn reset_by_application(&self) {
        self.inner.reset_by_application();
    }

    /// The input method this is became / stopped being the current input method (only used by voice's engine; when pinyin is present, `PinyinController` manages it):
    /// the floating toolbar shows or hides accordingly. Does nothing without a helper process.
    pub fn set_engine_active(&self, active: bool) {
        self.inner.view.set_toolbar_active(active);
    }

    /// Requests the UI helper process to open the settings panel (`page` empty means the last or first page).
    pub fn open_settings(&self, page: &str) {
        self.inner.view.open_settings(page);
    }

    /// Focus lost or destroyed: stops the event stream and timers, clears all voice state, releases the session (the session closes when the last user releases it). Draws no UI.
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    /// A voice segment is in progress (held, waiting for recognition, or waiting for a result). The same value is mirrored in `GatewaySession::voice_active()`, which pinyin reads.
    pub fn active(&self) -> bool {
        self.inner.active()
    }

    /// Where the current voice input is in its lifecycle; None when no voice input is in progress, or it already has an outcome.
    pub fn stage(&self) -> Option<Stage> {
        self.inner.stage()
    }

    /// How the last voice input stood when it ended locally (for tests and diagnostics): an outcome, or `Committed` while its text is inserted and the undo window is open (then `Settled` or `Undone`, see `commit_watch`).
    pub fn last_state(&self) -> Option<State> {
        let last = self.inner.last.get();
        match (last, self.inner.last_watch.get()) {
            // The text went in; whether it settled or was undone is the commit watch's to say. A watch that a newer commit has replaced ended `Settled`.
            (Some(State::At(Stage::Committed)), Some(seq)) => {
                Some(self.inner.session.commit_watch_state(seq).unwrap_or(State::Done(Outcome::Settled)))
            }
            _ => last,
        }
    }

    /// The helper is showing the voice panel right now, and the preedit has been hidden (for tests and diagnostics).
    pub fn helper_showing(&self) -> bool {
        self.inner.view.helper_showing()
    }
}

impl Drop for VoiceController {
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
    fn warn(&self, res: &CallResult) {
        self.host.log_warn(&format!("pinshuo: {}", res.detail));
    }

    fn pinyin_composing(&self) -> bool {
        self.host.pinyin_composing()
    }

    fn pressed(&self) -> bool {
        if self.key_down() {
            return true; // auto-repeat: swallowed
        }
        if self.fail_down.get() {
            return false; // still held after a failure: auto-repeat does not retry, and does not wait one more timeout
        }
        if self.pinyin_composing() {
            return false;
        }
        // Decision 0037 addendum: no voice in a password or other sensitive field, not even to reopen the previous choice (that would commit recognised text into it).
        // The Gateway refuses the same press by itself; this check comes first so that nothing is opened or captured.
        if self.host.field_kind() == InputFieldKind::Sensitive {
            self.fail_hint.set(HINT_SENSITIVE);
            return self.pass_key_back();
        }
        self.fail_hint.set(HINT_UNAVAILABLE);
        // Double tap: no recording; reopens the previous choice card. The tap's press had already started a voice segment (press records), and the Gateway ends it when reopening.
        if self.double_tap() && self.reopen_choice() {
            return true;
        }
        if self.active() {
            return true;
        }
        if self.start() {
            return true;
        }
        self.pass_key_back()
    }

    /// `SpeechPress` did not succeed (or was not tried), so the key is passed back to the application. Hint only if held longer than VOICE_SHOW_DELAY; a tap (typing a capital) is not disturbed.
    /// Always returns `false`: the key is not swallowed.
    fn pass_key_back(&self) -> bool {
        self.fail_down.set(true);
        let weak = self.weak.clone();
        self.schedule_timer(Box::new(move || {
            if let Some(inner) = weak.upgrade() {
                if inner.fail_down.get() && !inner.pinyin_composing() {
                    inner.show_hint(inner.fail_hint.get());
                }
            }
        }));
        false
    }

    fn released(&self) -> bool {
        if self.fail_down.get() {
            // SpeechPress did not succeed and the key was already passed back to the application: on release only clear the held flag; do not swallow its release.
            self.fail_down.set(false);
            self.reset_timer();
            return false;
        }
        if !self.key_down() {
            return false;
        }
        self.reach(Stage::Recognizing); // the key is up
        self.reset_timer(); // released before the delayed overlay was due: a tap, never drawn
        let held = self.pressed_at.take().map(|at| at.elapsed());
        let spoke = !self.draft.borrow().is_empty() || self.lanes.borrow().iter().any(|lane| !lane.text.is_empty());
        let tap = !spoke && held.is_some_and(|held| held <= TAP_MAX_HOLD);
        self.last_tap.set(if tap { Some(Instant::now()) } else { None });
        if !self.active() || !self.session.is_open() {
            return true;
        }
        if self.lane_pending.get() {
            return true; // a channel was tapped while held: this segment is already ended by the selection; the release no longer sends SpeechRelease, only the release is swallowed
        }
        let capture = self.capture.borrow_mut().take();
        if let Some((mic, upload)) = capture {
            drop(mic); // stops the microphone and closes the channel
            if !upload.finish(UPLOAD_LIMIT) {
                self.host.log_warn("pinshuo: audio upload did not finish");
            }
        }
        if let Err(res) = self.session.client().speech_release(&self.session.id()) {
            self.warn(&res);
            if unknown_session(&res) {
                self.close_event_stream();
                self.session.forget();
            }
            let shown = self.shown.get();
            self.end_with(Outcome::Failed);
            self.end_local();
            self.end_without_result_shown(shown, HINT_UNAVAILABLE);
            return true;
        }
        self.run_own_engine();
        // Tap (overlay not yet drawn): do not draw "recognizing"; wait for the Gateway to report no speech.
        if !self.pinyin_composing() && self.shown.get() {
            self.render_ui(false, true);
        }
        true
    }

    /// Decision 0093: recognises the audio of the segment just released on a thread of its own and hands the text to the Gateway.
    fn run_own_engine(&self) {
        let Some((engine, heard)) = self.own.borrow_mut().take() else { return };
        let pcm = heard.lock().map(|mut all| std::mem::take(&mut *all)).unwrap_or_default();
        let (id, seq, session_id) = (self.id, self.own_seq.get(), self.session.id());
        let post = self.host.main_thread_poster();
        std::thread::spawn(move || {
            let result = (engine.recognize)(&pcm);
            post(Box::new(move || with_live(id, |inner| inner.send_own_result(seq, &session_id, &engine.id, result))));
        });
    }

    fn send_own_result(&self, seq: u64, session_id: &str, engine_id: &str, result: Result<String, String>) {
        // A later press owns the session's segment now: this result belongs to nothing.
        if self.own_seq.get() != seq || self.session.id() != session_id {
            return;
        }
        let (text, failed) = match result {
            Ok(text) => (text, false),
            Err(reason) => {
                self.host.log_warn(&format!("pinshuo: {engine_id} voice: {reason}"));
                (String::new(), true)
            }
        };
        if let Err(res) = self.session.client().speech_client_result(session_id, engine_id, &text, failed) {
            self.warn(&res);
        }
    }

    fn cancel(&self) -> bool {
        if !self.session.is_open() {
            return false;
        }
        if let Err(res) = self.session.client().speech_cancel(&self.session.id()) {
            self.warn(&res);
        }
        self.stop_awaiting_reopen();
        self.end_with(Outcome::Cancelled);
        self.end_local();
        self.clear_panel(true);
        true
    }

    fn reset_by_application(&self) {
        self.session.clear_ledger(); // ADR 0062: application reset, whether or not voice is in progress
        if !self.active() || !self.session.is_open() {
            return;
        }
        if let Err(res) = self.session.client().speech_cancel(&self.session.id()) {
            self.warn(&res);
        }
        self.end_with(Outcome::Cancelled);
        self.end_local();
    }

    fn shutdown(&self) {
        self.session.clear_ledger(); // ADR 0062: focus out (a voice commit still being watched ends Settled)
        self.close_event_stream();
        self.drop_life();
        let timer = self.settle_timer.borrow_mut().take();
        drop(timer);
        self.shown.set(false);
        self.fail_down.set(false);
        self.hint_active.set(false);
        self.last_tap.set(None);
        self.pressed_at.set(None);
        self.stop_awaiting_reopen();
        self.reset_timer();
        self.reset_hint_timer();
        self.draft.borrow_mut().clear();
        self.clear_choice();
        self.view.dismiss(); // the helper's panel is dismissed; preedit is not touched (the application handles it itself)
        self.lease.reset(); // when the last user releases, the session closes here
    }

    /// A voice segment is in progress: from the press until it ends locally. Pinyin reads the same value through `GatewaySession::voice_active`.
    fn active(&self) -> bool {
        self.life.borrow().is_some()
    }

    /// The voice key is down and nothing has been released yet.
    fn key_down(&self) -> bool {
        self.stage() == Some(Stage::Captured)
    }

    fn stage(&self) -> Option<Stage> {
        self.life.borrow().as_ref().and_then(Lifecycle::stage)
    }

    /// A new voice input starts with `life`.
    fn begin(&self, life: Lifecycle) {
        self.watch.set(None);
        *self.life.borrow_mut() = Some(life);
        self.session.set_voice_active(true);
    }

    /// Moves the current voice input forward to `stage` (through the stages the Gateway passed on its own). Nothing in progress is not a move. A move the table forbids changes nothing and is logged by name, never text.
    fn reach(&self, stage: Stage) {
        let rejected = match self.life.borrow_mut().as_mut() {
            Some(life) => life.reach(stage).err(),
            None => None,
        };
        if let Some(rejected) = rejected {
            self.host.log_warn(&format!("pinshuo: utterance lifecycle: rejected move {:?} -> {:?}", rejected.from, rejected.to));
        }
    }

    /// Ends the current voice input with `outcome`, if the table allows it from where it is. Late messages race with local actions (Esc after the text went in, an error after the result), so a refusal is not an error.
    fn end_with(&self, outcome: Outcome) {
        if let Some(life) = self.life.borrow_mut().as_mut() {
            if life.stage().is_some_and(|stage| stage.can_end_with(outcome)) {
                let _ = life.finish(outcome);
            }
        }
    }

    /// The local record of the voice input is over: it leaves `last`, and `active` turns false. Whatever is still in flight is `Lost` (focus left, the stream ended, the Gateway ended it).
    fn drop_life(&self) {
        drop(self.capture.borrow_mut().take()); // whatever ended the input, the microphone goes off
        let Some(mut life) = self.life.borrow_mut().take() else { return };
        if life.stage().is_some_and(|stage| stage != Stage::Committed) {
            self.end_taken(&mut life, Outcome::Lost);
        }
        self.last.set(Some(life.state()));
        self.last_watch.set(self.watch.take());
        self.session.set_voice_active(false);
    }

    fn end_taken(&self, life: &mut Lifecycle, outcome: Outcome) {
        if life.stage().is_some_and(|stage| stage.can_end_with(outcome)) {
            let _ = life.finish(outcome);
        }
    }

    /// The text has just been inserted (decision 0064 step 7). When the ledger holds it, the session watches it: the first key decides (Backspace is `Undone`, anything else `Settled`), and so does the clock.
    /// When the ledger does not hold it (an unknown or sensitive field, IBus and TSF) there was never anything to undo, so the window is over at once: every utterance ends in exactly one outcome.
    /// `decision_seq` is the number `SpeechFinal` carried; it goes back to the Gateway with the outcome.
    fn watch_commit(&self, decision_seq: u64) {
        let recorded = self.session.ledger().last().is_some_and(|entry| entry.kind() == CommitKind::Voice);
        if !recorded {
            self.end_with(Outcome::Settled);
            self.session.report_outcome(Outcome::Settled, decision_seq);
            return;
        }
        let Some(life) = self.life.borrow().clone() else { return };
        let seq = self.session.watch_commit(&life, decision_seq);
        self.watch.set(Some(seq));
        let weak = self.weak.clone();
        let timer = self.host.start_timer(
            SETTLE_WINDOW,
            Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    if inner.session.settle_commit(seq) {
                        inner.host.log_info("pinshuo: utterance lifecycle: Committed -> Settled");
                    }
                }
            }),
        );
        let old = self.settle_timer.borrow_mut().replace(timer);
        drop(old);
    }

    fn reset_timer(&self) {
        let old = self.timer.borrow_mut().take();
        drop(old);
    }

    fn reset_hint_timer(&self) {
        let old = self.hint_timer.borrow_mut().take();
        drop(old);
    }

    fn schedule_timer(&self, action: Box<dyn FnOnce()>) {
        let timer = self.host.start_timer(VOICE_SHOW_DELAY, action);
        let old = self.timer.borrow_mut().replace(timer);
        drop(old);
    }

    /// Whether the short hint is still valid: it becomes invalid if pinyin redrew the panel (the panel version changed).
    fn hint_shown(&self) -> bool {
        if self.hint_active.get() && self.hint_epoch.get() != self.session.panel_epoch() {
            // Pinyin redrew the panel, so the hint is gone: preedit belongs to pinyin, and the hint panel in the helper must be dismissed.
            self.hint_active.set(false);
            self.view.dismiss();
        }
        self.hint_active.get()
    }

    /// Clears the voice panel (both the helper's and the one in preedit), and also invalidates the short hint.
    fn clear_panel(&self, immediate: bool) {
        self.hint_active.set(false);
        self.view.clear(immediate);
    }

    fn start(&self) -> bool {
        self.view.warm_up(); // first activation: launches the helper; connects in the background, does not wait
        self.lease.acquire(); // acquire first, then open: afterwards, even if pinyin releases, the session will not close under voice
        if !self.session.ensure_open() || !self.ensure_event_stream() {
            return false;
        }
        // The engine preference is re-read on every press; if the setting changes, the next press uses it.
        let engines = read_speech_engine_preference();
        self.confirmed_suffix.set(None); // whatever an earlier card chose does not carry over
        // The translation direction is a setting too (decision 0066): read on every press, so a change on the toolbar affects only the next press; empty is off.
        let translate = read_translate_direction();
        let kind = self.host.field_kind();
        // Decision 0085: recording starts before the press, so nothing said while the engines start is lost.
        let mut recording = None;
        let own = self.host.own_engine();
        let own_ids: Vec<String> = own.iter().map(|engine| engine.id.clone()).collect();
        let heard = Arc::new(Mutex::new(Vec::new()));
        self.own.borrow_mut().take();
        self.own_seq.set(self.own_seq.get() + 1);
        if self.host.captures_audio() {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let keep = own.is_some().then(|| heard.clone());
            let sink: AudioSink = Box::new(move |pcm: &[u8]| {
                if let Some(Ok(mut all)) = keep.as_ref().map(|keep| keep.lock()) {
                    let room = OWN_MAX_BYTES.saturating_sub(all.len()).min(pcm.len());
                    all.extend_from_slice(&pcm[..room]);
                }
                let _ = tx.send(pcm.to_vec());
            });
            let Some(mic) = self.host.start_recording(sink) else {
                return false;
            };
            recording = Some((mic, rx));
        }
        let client_audio = recording.is_some();
        let press = |id: String| {
            if client_audio {
                self.session.client().speech_press_client_audio(&id, &engines, kind, &translate, &own_ids)
            } else {
                self.session.client().speech_press(&id, &engines, kind, &translate)
            }
        };
        let mut result = press(self.session.id());
        if matches!(&result, Err(res) if unknown_session(res)) {
            self.close_event_stream();
            self.session.forget();
            if !self.session.ensure_open() || !self.ensure_event_stream() {
                return false;
            }
            result = press(self.session.id());
        }
        if let Err(res) = result {
            self.warn(&res);
            if res.kind == CallKind::Business && res.error_code == ClientErrorCode::SpeechNotAllowed {
                self.fail_hint.set(HINT_SENSITIVE);
            }
            return false;
        }
        self.begin(Lifecycle::new(""));
        if let Some((mic, rx)) = recording {
            let upload = AudioUpload::start(self.session.client().connection(), &self.session.id(), rx);
            *self.capture.borrow_mut() = Some((mic, upload));
            *self.own.borrow_mut() = own.map(|engine| (engine, heard));
        }
        self.pressed_at.set(Some(Instant::now()));
        self.shown.set(false);
        self.stop_awaiting_reopen();
        self.draft.borrow_mut().clear();
        // Recording starts right away (SpeechPress has been sent), but the overlay is delayed by VOICE_SHOW_DELAY: a release in this time is a tap and does not flicker.
        let weak = self.weak.clone();
        self.schedule_timer(Box::new(move || {
            let Some(inner) = weak.upgrade() else { return };
            if !inner.active() || !inner.key_down() || inner.pinyin_composing() {
                return;
            }
            inner.shown.set(true);
            inner.render_ui(true, false);
        }));
        true
    }

    /// Whether this press is the second press of a double tap: the previous tap was within the window. Counted once per press. Whether there is a previous choice card is decided by the Gateway.
    fn double_tap(&self) -> bool {
        let Some(tapped) = self.last_tap.take() else { return false };
        tapped.elapsed() <= DOUBLE_TAP_WINDOW
    }

    /// Asks the Gateway to reopen the previous choice card. On success returns true: the key is consumed and no recording starts; afterwards the choice card arrives through the event stream, and the keyboard belongs to it.
    /// On failure (none to reopen, the session does not recognize it, the call errored) returns false, and the press is handled as usual.
    fn reopen_choice(&self) -> bool {
        self.lease.acquire();
        if !self.session.ensure_open() || !self.ensure_event_stream() {
            return false;
        }
        self.host.log_info("pinshuo: double tap, asking for the previous choice");
        if let Err(res) = self.session.client().speech_reopen_choice(&self.session.id()) {
            if res.kind == CallKind::Business && res.error_code == ClientErrorCode::NoPreviousChoice {
                // The previous result is the same, there is no choice card, or the session is new: handled as a normal press.
                self.host.log_info("pinshuo: no previous choice to reopen");
            } else {
                self.warn(&res);
                if unknown_session(&res) {
                    self.close_event_stream();
                    self.session.forget();
                }
            }
            return false;
        }
        // The segment started by the tap has already ended on the Gateway: clear the local remainder too, then wait for the choice card. The key is not held, so the "held" flag is released (see `handle_choice`).
        self.end_local();
        self.hint_active.set(false);
        self.begin(Lifecycle::reopened("")); // the card is open again: a new lifecycle that starts at Selecting
        self.awaiting_reopen.set(true);
        let weak = self.weak.clone();
        let timer = self.host.start_timer(
            REOPEN_WAIT,
            Box::new(move || {
                let Some(inner) = weak.upgrade() else { return };
                if !inner.awaiting_reopen.get() {
                    return;
                }
                inner.awaiting_reopen.set(false);
                if inner.choice.borrow().is_none() {
                    inner.end_local();
                    inner.clear_panel(false);
                }
            }),
        );
        let old = self.reopen_timer.borrow_mut().replace(timer);
        drop(old);
        true
    }

    fn stop_awaiting_reopen(&self) {
        self.awaiting_reopen.set(false);
        let old = self.reopen_timer.borrow_mut().take();
        drop(old);
    }

    fn ensure_event_stream(&self) -> bool {
        if self.stream.borrow().is_some() && *self.stream_session_id.borrow() == self.session.id() {
            return true;
        }
        self.close_event_stream(); // the session has changed: the old stream subscribes to a session that no longer exists; void it
        let session_id = self.session.id();
        let post = self.host.main_thread_poster();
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
            move |ok: bool| {
                post(Box::new(move || with_live(id, |inner| inner.handle_stream_ended(&end_session, ok))));
            },
        );
        if !stream.wait_ready(STREAM_READY_TIMEOUT) {
            self.host.log_warn("pinshuo: SessionEvents failed to become ready");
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
        self.last_choice_id.set(0); // choice_id counts per session; when the session changes, old numbers no longer apply
    }

    /// The text to commit for a final result: the frontend segment of the inline chain (decision 0064). Today that is the voice suffix alone, as the last hook.
    /// A hook the chain had to ignore (late, panicked) is logged by name; the text is never logged. Annotations have no display yet and are dropped.
    fn finish_text(&self, text: &str, suffix: Option<bool>) -> String {
        let hook = SuffixHook { chosen: suffix };
        let chain = Chain::new(vec![&hook]).expect("the suffix hook is the only one and is last");
        let sensitive = self.host.field_kind() == InputFieldKind::Sensitive;
        let report = chain.run(text, "", self.host.program().as_deref(), sensitive);
        if report.steps.iter().any(|step| step.status.failed_open()) {
            self.host.log_warn(&format!("pinshuo: voice chain {}", report.steps_text()));
        }
        report.text
    }

    fn clear_choice(&self) {
        if self.choice.borrow_mut().take().is_some() {
            self.forks_shown.set(false);
            self.fork_key.set((0, ForkKey::Unspecified, 0));
            self.host.hold_escape(None);
        }
        self.lanes.borrow_mut().clear();
        self.record.borrow_mut().clear();
        self.choice_pending.set(false);
    }

    fn handle_event(&self, session_id: &str, event: &SessionEvent) {
        if self.session.id() != session_id {
            return;
        }
        if event.seq <= self.last_event_seq.get() {
            return;
        }
        self.last_event_seq.set(event.seq);

        let Some(body) = &event.event else { return };
        if self.awaiting_reopen.get() && !matches!(body, Event::Status(_) | Event::SpeechChoice(_)) {
            return; // late event of a segment ended by the reopen
        }
        match body {
            Event::Status(status) => {
                let capability = Capability::try_from(status.capability).map(|c| c.as_str_name()).unwrap_or("?");
                let state = ServiceState::try_from(status.state).map(|s| s.as_str_name()).unwrap_or("?");
                self.host.log_info(&format!("pinshuo: capability {capability}={state}"));
            }
            Event::SpeechPhase(phase) => match SpeechPhase::try_from(*phase) {
                Ok(SpeechPhase::Listening) => {
                    // Whether the overlay is drawn is decided by the delay timer: on a tap this event must not make it flash.
                    if !self.pinyin_composing() && self.shown.get() {
                        self.render_ui(true, false);
                    }
                }
                Ok(SpeechPhase::Recognizing) => {
                    if !self.pinyin_composing() && self.shown.get() {
                        self.render_ui(false, true);
                    }
                }
                Ok(SpeechPhase::Ended) => {
                    self.end_local();
                    // A short hint just given ("no speech" etc.) is kept, to be cleared by hint_timer.
                    if !self.pinyin_composing() && !self.hint_shown() {
                        self.clear_panel(false);
                    }
                }
                _ => {}
            },
            Event::Draft(draft) => {
                if self.active() && !self.pinyin_composing() {
                    *self.draft.borrow_mut() = draft.text.clone();
                    self.shown.set(true); // someone is really speaking; no longer wait for the delay
                    self.reset_timer();
                    self.render_ui(false, !self.key_down());
                }
            }
            Event::SpeechLevel(level) => {
                // Update the volume bar only while held and the overlay is drawn; if there are no such events (the backend cannot provide them) it stays at 0.
                if self.active() && self.key_down() && self.shown.get() && !self.pinyin_composing() {
                    self.level.set(level.level);
                    self.view.set_level(level.level);
                }
            }
            Event::FinalResult(result) => {
                let suffix = self.confirmed_suffix.take();
                self.clear_choice(); // the choice result has been given (SpeechFinal); the choice card ends here
                let last_draft = std::mem::take(&mut *self.draft.borrow_mut());
                if !self.pinyin_composing() {
                    self.hint_active.set(false);
                    self.view.finish(&last_draft, &result.text);
                }
                if result.text.is_empty() {
                    self.end_with(Outcome::Missed); // nothing to insert
                } else {
                    // The frontend segment of the inline chain (ADR 0064): the voice suffix is its last hook. The ledger records the text as committed, suffix included (ADR 0062).
                    self.reach(Stage::Finalizing);
                    let text = self.finish_text(&result.text, suffix);
                    commit_text(&self.session, CommitKind::Voice, self.host.field_kind(), &text, |text| self.host.commit(text));
                    self.reach(Stage::Committed);
                    self.watch_commit(result.decision_seq);
                    // A translation that was asked for and did not happen: the source text went in, and the person is told once, with the reason as a word and never the text (decision 0066).
                    if let Some(hint) = untranslated_hint(result.translation) {
                        if !self.pinyin_composing() {
                            self.show_hint(hint);
                        }
                    }
                }
            }
            Event::NoSpeech(_) => {
                self.end_with(Outcome::Missed);
                self.draft.borrow_mut().clear();
                self.clear_choice();
                self.end_without_result_shown(self.shown.get(), HINT_NO_SPEECH);
            }
            Event::SpeechError(error) => {
                self.host.log_warn(&format!("pinshuo: speech error code {}", error.code));
                self.end_with(Outcome::Failed);
                self.draft.borrow_mut().clear();
                self.clear_choice();
                if error.code == ClientErrorCode::UnknownSession as i32 {
                    self.close_event_stream();
                    self.session.forget();
                }
                if !self.pinyin_composing() {
                    // Errors are always reported (on a tap the Gateway reports no speech rather than an error, so a tap is not disturbed by this).
                    let unavailable = error.code == ClientErrorCode::CapabilityUnavailable as i32;
                    self.show_hint(if unavailable { HINT_UNAVAILABLE } else { HINT_FAILED });
                }
            }
            Event::SpeechLanes(lanes) => self.handle_lanes(lanes),
            Event::Dictation(_) => {} // continuous recording has its own session (`crate::dictation`)
            Event::SpeechChoice(choice) => {
                self.stop_awaiting_reopen();
                self.handle_choice(choice);
            }
        }
    }

    fn handle_stream_ended(&self, session_id: &str, ok: bool) {
        if self.session.id() != session_id {
            return;
        }
        if !ok {
            self.host.log_warn("pinshuo: SessionEvents ended abnormally");
        }
        self.close_event_stream();
        if self.active() {
            let shown = self.shown.get();
            self.end_local();
            self.end_without_result_shown(shown, HINT_UNAVAILABLE);
        }
    }

    /// Multi-engine: the multi-engine view is used only when there are at least two lanes (a single-engine `SpeechLanes` changes no display).
    fn multi_lanes(&self) -> bool {
        self.lanes.borrow().len() >= 2
    }

    fn render_ui(&self, listening: bool, recognizing: bool) {
        let mut shown = self.draft.borrow().clone();
        if shown.is_empty() {
            if listening {
                shown = "正在聆听...".to_string();
            } else if recognizing {
                shown = "正在识别...".to_string();
            }
        }
        // The fallback text in preedit: the choice card first, then lanes, and finally the draft or indicator.
        if let Some(choice) = &*self.choice.borrow() {
            shown = choice_line(choice);
        } else if self.multi_lanes() {
            shown = lane_line(&self.lanes.borrow());
        }
        self.show_panel(if recognizing { SpeechPhase::Recognizing } else { SpeechPhase::Listening }, shown);
    }

    fn show_panel(&self, phase: SpeechPhase, text: String) {
        let mut content = VoiceViewContent {
            phase,
            draft: self.draft.borrow().clone(),
            level: if phase == SpeechPhase::Listening { self.level.get() } else { 0.0 },
            text,
            ..Default::default()
        };
        // The choice card replaces the lane view: when it is open, only the choice card is given.
        if let Some(choice) = &*self.choice.borrow() {
            content.options = commit_options(choice, self.host.program().as_deref());
            content.composed = self.composed.borrow().text.clone();
            content.fork_key = self.fork_key.get();
            content.choice = Some(choice.clone());
            content.record = self.record.borrow().clone();
        } else if self.multi_lanes() {
            content.lanes = self.lanes.borrow().clone();
            content.record = self.record.borrow().clone();
        }
        self.view.show(&content);
    }

    fn end_local(&self) {
        self.lane_pending.set(false);
        self.drop_life();
        self.shown.set(false);
        self.draft.borrow_mut().clear();
        self.level.set(0.0);
        self.reset_timer();
        self.clear_choice();
    }

    fn handle_lanes(&self, lanes: &SpeechLanes) {
        // Once the choice card is open, the lanes are settled and later lane snapshots no longer change the screen; lane snapshots arriving outside voice (late ones) are also ignored.
        if !self.active() || self.choice.borrow().is_some() {
            return;
        }
        *self.lanes.borrow_mut() = lanes.lanes.clone();
        *self.record.borrow_mut() = lanes.record.clone();
        if self.pinyin_composing() {
            return;
        }
        self.shown.set(true); // someone is really speaking (a lane has text or the state changed); no longer wait for the delay
        self.reset_timer();
        self.render_ui(self.key_down(), !self.key_down());
    }

    fn handle_choice(&self, choice: &SpeechChoice) {
        if !self.active() || choice.items.is_empty() {
            return;
        }
        // Each appearance increments the number; smaller means an old choice and is ignored. For the same number, only updates to a choice that is still open and not yet confirmed are accepted (pushes of highlight and countdown).
        if choice.choice_id < self.last_choice_id.get() {
            return;
        }
        if choice.choice_id == self.last_choice_id.get() && (self.choice.borrow().is_none() || self.choice_pending.get()) {
            return;
        }
        if choice.choice_id != self.last_choice_id.get() {
            // A reopened card brings the sentence that was put together last time, if any.
            *self.composed.borrow_mut() = Composed { text: choice.composed.clone(), forks: Vec::new() };
            self.composed_picks.set(OptionPicks::default());
        }
        self.last_choice_id.set(choice.choice_id);
        if self.choice.borrow_mut().replace(choice.clone()).is_none() {
            let weak = self.weak.clone();
            self.host.hold_escape(Some(Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.cancel();
                }
            })));
        }
        if !choice.record.is_empty() {
            *self.record.borrow_mut() = choice.record.clone(); // if not carried, keep the lane snapshot's
        }
        self.choice_pending.set(false);
        // The choice may appear while the voice key is still held (the Gateway pushes it after all lanes end). From then on the keyboard belongs to the choice card, and the voice key's release is no longer delivered to
        // pressed/released, so the "held" flag is cleared here: otherwise the next press would be taken as auto-repeat.
        self.reach(Stage::Selecting);
        self.shown.set(true);
        self.reset_timer();
        if !self.pinyin_composing() {
            self.render_ui(false, true);
        }
    }

    fn handle_choice_key(&self, key: ChoiceKey) -> bool {
        let (count, highlight) = match &*self.choice.borrow() {
            Some(choice) if key.kind != ChoiceKeyKind::Modifier => (choice.items.len() as u32, choice.highlight),
            _ => return false,
        };
        match key.kind {
            ChoiceKeyKind::Digit => {
                // While forks show, the numbers on screen are theirs: a digit must never commit a whole item there.
                if self.forks_showing() {
                    self.fork_press(ForkKey::Column, key.digit as u32, highlight);
                } else if key.digit >= 1 && key.digit as u32 <= count {
                    self.confirm_choice(key.digit as u32 - 1, Composed::default(), OptionPicks::default());
                }
            }
            ChoiceKeyKind::Left => self.arrow(ForkKey::Left, (highlight + count - 1) % count, highlight),
            ChoiceKeyKind::Right => self.arrow(ForkKey::Right, (highlight + 1) % count, highlight),
            ChoiceKeyKind::Up => self.arrow(ForkKey::Up, (highlight + count - 1) % count, highlight),
            ChoiceKeyKind::Down => self.arrow(ForkKey::Down, (highlight + 1) % count, highlight),
            ChoiceKeyKind::Next => {
                if count > 0 {
                    self.move_highlight((highlight + 1) % count);
                }
            }
            ChoiceKeyKind::Previous => {
                if count > 0 {
                    self.move_highlight((highlight + count - 1) % count);
                }
            }
            ChoiceKeyKind::Confirm => {
                let composed = self.composed.borrow().clone();
                self.confirm_choice(highlight, composed, self.composed_picks.get());
            }
            ChoiceKeyKind::Cancel => {
                self.cancel();
            }
            ChoiceKeyKind::Other | ChoiceKeyKind::Modifier => {} // other keys: swallowed, do nothing
        }
        true
    }

    /// An arrow key on the choice card: handed to the forks when the helper is showing them, else the highlight moves to `item`.
    fn arrow(&self, key: ForkKey, item: u32, highlight: u32) {
        if self.forks_showing() {
            self.fork_press(key, 0, highlight);
        } else {
            self.move_highlight(item);
        }
    }

    fn forks_showing(&self) -> bool {
        self.forks_shown.get() && self.view.helper_showing()
    }

    fn fork_press(&self, key: ForkKey, column: u32, highlight: u32) {
        if self.choice_pending.get() {
            return;
        }
        self.fork_key.set((self.fork_key.get().0 + 1, key, column));
        if self.choice.borrow().as_ref().is_some_and(|choice| choice.countdown_ms > 0) {
            self.stop_countdown(highlight);
        } else {
            self.render_ui(false, true);
        }
    }

    fn pick_choice(&self, index: u32) {
        if self.choice.borrow().is_none() || self.choice_pending.get() {
            return;
        }
        self.confirm_choice(index, Composed::default(), OptionPicks::default());
    }

    /// Mouse input on a choice card with forks (decision 0088): `Some(index)` confirms, `None` only remembers the sentence and stops the countdown.
    fn choice_input(&self, index: Option<u32>, text: Composed, picks: OptionPicks) {
        if let Some(index) = index {
            self.confirm_choice(index, text, picks);
            return;
        }
        let (highlight, counting) = match &*self.choice.borrow() {
            Some(choice) if !self.choice_pending.get() => (choice.highlight, choice.countdown_ms > 0),
            _ => return,
        };
        *self.composed.borrow_mut() = text;
        self.composed_picks.set(picks);
        if counting {
            self.stop_countdown(highlight);
        }
    }

    fn pick_lane(&self, index: u32) {
        if !self.active() || self.choice.borrow().is_some() || self.lane_pending.get() {
            return;
        }
        let engine_id = match self.lanes.borrow().get(index as usize) {
            Some(lane) if !lane.text.trim().is_empty() => lane.engine_id.clone(),
            _ => return,
        };
        self.lane_pending.set(true);
        match self.session.client().speech_pick_lane(&self.session.id(), &engine_id) {
            Ok(()) => {} // the Gateway will push SpeechFinal afterwards, which ends it
            Err(res) => {
                self.warn(&res);
                self.lane_pending.set(false);
                if unknown_session(&res) {
                    // This segment has already ended (or the session does not recognize it): handled like other voice calls; the panel is dismissed directly.
                    self.close_event_stream();
                    self.session.forget();
                    self.end_local();
                    self.clear_panel(false);
                }
            }
        }
    }

    fn choice_len(&self) -> Option<u32> {
        self.choice.borrow().as_ref().map(|choice| choice.items.len() as u32)
    }

    fn move_highlight(&self, index: u32) {
        match self.choice_len() {
            Some(len) if !self.choice_pending.get() && index < len => {}
            _ => return,
        }
        // Another item was asked for, so the sentence put together on the earlier one no longer applies.
        *self.composed.borrow_mut() = Composed::default();
        self.composed_picks.set(OptionPicks::default());
        self.stop_countdown(index);
    }

    fn stop_countdown(&self, index: u32) {
        // Move the highlight locally at once and stop the countdown; the SpeechChoice the Gateway pushes later confirms this state.
        if let Some(choice) = self.choice.borrow_mut().as_mut() {
            choice.highlight = index;
            choice.countdown_ms = 0;
        }
        self.send_choose(ChooseAction::Move, index);
        if self.choice.borrow().is_some() {
            self.render_ui(false, true); // the choice has ended; send_choose has already cleared the panel
        }
    }

    fn confirm_choice(&self, index: u32, text: Composed, picks: OptionPicks) {
        match self.choice_len() {
            Some(len) if !self.choice_pending.get() && index < len => {}
            _ => return,
        }
        self.choice_pending.set(true);
        // The wire value for translation: absent keeps the utterance's own direction (decision 0090).
        let current = self.choice.borrow().as_ref().map(|choice| choice.translate.clone()).unwrap_or_default();
        let translate = match picks.translate {
            Some(true) if current.is_empty() => first_translate_direction(),
            Some(false) if !current.is_empty() => Some(String::new()),
            _ => None,
        };
        self.confirmed_suffix.set(picks.suffix);
        let sent = if text.text.is_empty() && translate.is_none() {
            self.send_choose(ChooseAction::Confirm, index)
        } else {
            self.send(|choice_id| self.session.client().speech_confirm_text(&self.session.id(), choice_id, index, text.text, text.forks, translate))
        };
        if sent {
            return; // the Gateway will push SpeechFinal afterwards, which ends it
        }
        if self.choice.borrow().is_some() {
            self.choice_pending.set(false); // the call failed but the choice is still there: allow choosing again
        }
    }

    /// Sends `SpeechChoose`. If the choice no longer exists (`UNKNOWN_SESSION`), clears the choice and voice, and returns false.
    fn send_choose(&self, action: ChooseAction, index: u32) -> bool {
        self.send(|choice_id| self.session.client().speech_choose(&self.session.id(), choice_id, action, index))
    }

    fn send(&self, call: impl FnOnce(u64) -> Result<(), CallResult>) -> bool {
        let Some(choice_id) = self.choice.borrow().as_ref().map(|choice| choice.choice_id) else { return false };
        match call(choice_id) {
            Ok(()) => true,
            Err(res) => {
                self.warn(&res);
                if unknown_session(&res) {
                    // This choice has ended (or the session does not recognize it): handled like voice's UNKNOWN_SESSION; the panel is dismissed directly.
                    self.close_event_stream();
                    self.session.forget();
                    self.end_local();
                    self.clear_panel(false);
                }
                false
            }
        }
    }

    fn show_hint(&self, text: &str) {
        self.draft.borrow_mut().clear();
        let content = VoiceViewContent {
            phase: SpeechPhase::Ended,
            outcome: if text == HINT_NO_SPEECH { VoiceOutcome::NoSpeech } else { VoiceOutcome::Failed },
            text: text.to_string(),
            ..Default::default()
        };
        self.view.show(&content);
        self.hint_active.set(true);
        self.hint_epoch.set(self.session.panel_epoch());
        let weak = self.weak.clone();
        let timer = self.host.start_timer(
            HINT_DURATION,
            Box::new(move || {
                let Some(inner) = weak.upgrade() else { return };
                if !inner.hint_shown() {
                    return;
                }
                // During this time the user has started pinyin or new voice; the panel now belongs to them, so here only the flag is cleared.
                let owns_panel = !inner.pinyin_composing() && !inner.active();
                inner.hint_active.set(false);
                if owns_panel {
                    inner.view.clear(false);
                } else if !inner.active() {
                    inner.view.dismiss(); // pinyin took over: only dismiss the hint in the helper
                }
            }),
        );
        let old = self.hint_timer.borrow_mut().replace(timer);
        drop(old);
    }

    /// When a voice segment ends with no result, what happens depends on whether the overlay was drawn: if it was, a hint is given; otherwise (a tap) nothing is drawn.
    fn end_without_result_shown(&self, shown: bool, hint: &str) {
        if self.pinyin_composing() {
            return;
        }
        if shown {
            self.show_hint(hint);
        } else {
            self.clear_panel(false);
        }
    }
}
