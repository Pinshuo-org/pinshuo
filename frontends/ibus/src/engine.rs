//! The engine itself: `PinshuoEngine`, a Rust subclass of `IBusEngine`.
//!
//! An IBus engine is a separate process started by `ibus-daemon`, and only one engine is current at a time, so pinyin and voice share one process and one session.
//! One executable provides two engines, selected with `--engine`, each with its own component file (they can be installed separately):
//! - `pinshuo`: pinyin plus voice
//! - `pinshuo-voice`: voice only; all other keys pass through (return false), so normal typing is unaffected
//!
//! Each engine instance corresponds to one "input context" (session key = the address of the engine object). State is created on the first callback and destroyed together with the engine.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use glib::prelude::*;
use glib::subclass::prelude::*;
use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::dictation::{stop_key_names, toggle_mode, DictationController, KeyRoute, StopKey, ToggleKey};
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::pinyin::{CardSink, ModeFn, PinyinController};
use pinshuo_frontend_core::session::{GatewaySession, SessionTable, WarnFn};
use pinshuo_frontend_core::types::{CaretRect, PinyinView};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice::{choice_key_from_keysym, ChoiceKeyKind, VoiceController, VoiceHost};
use pinshuo_frontend_core::voice_key::VoiceKeyWatcher;

use crate::engine_base::{IBusEngine, IBusEngineImpl};
use crate::ffi;
use crate::host::{log_warn, GlibHost, IbusHost, IbusVoiceHost};
use crate::keys::{blocks_pinyin, disallowed_modifiers_for_voice, keyval_from_name, resolve_voice_key, CHORD_MASK};

// Same value as the fcitx5 plugin: the deadline covers the Gateway's backend timeout.
pub const CALL_TIMEOUT: Duration = Duration::from_millis(700);
pub const SPEECH_CALL_TIMEOUT: Duration = Duration::from_millis(1500);
pub const CAPABILITY_TIMEOUT: Duration = Duration::from_millis(2000);

/// Key of the "设置…" (Settings) button in the engine properties.
pub const SETTINGS_PROPERTY: &str = "pinshuo-settings";

/// Process-wide configuration, set once at startup. Only read on the main thread (`Rc<Client>` is not `Send`).
pub struct Config {
    /// True for `--engine pinshuo`, false for `pinshuo-voice`.
    pub with_pinyin: bool,
    pub client: Rc<Client>,
}

/// Voice hotkey: read once at startup; `VoiceKeyWatcher` then re-checks it once a second, so changing the key in the settings panel does not require an engine restart.
/// One per process, shared by all engine instances (as in the C++ version).
struct VoiceKeyState {
    key: u32,
    /// The hotkey is held down (the press was handled, not yet released). The key is not swapped while held, so the release cannot mismatch.
    held: bool,
    watcher: VoiceKeyWatcher,
}

thread_local! {
    static CONFIG: RefCell<Option<Rc<Config>>> = const { RefCell::new(None) };
    static VOICE_KEY: RefCell<Option<VoiceKeyState>> = const { RefCell::new(None) };
    static TOGGLE: RefCell<ToggleKey> = RefCell::new(ToggleKey::default());
    static STOP: RefCell<StopKey> = RefCell::new(StopKey::default());
    /// Continuous recording (decision 0078): created by the first tap; one per process, so it outlives focus changes.
    static DICTATION: RefCell<Option<Rc<DictationController>>> = const { RefCell::new(None) };
}

pub fn configure(config: Config) {
    CONFIG.with(|c| *c.borrow_mut() = Some(Rc::new(config)));
    let mut watcher = VoiceKeyWatcher::new();
    let name = watcher.changed().unwrap_or_default();
    let key = resolve_voice_key(&name, keyval_from_name, log_warn);
    VOICE_KEY.with(|v| *v.borrow_mut() = Some(VoiceKeyState { key, held: false, watcher }));
}

/// The current voice hotkey and whether it is held. `active` is whether voice is in progress: held with no voice in progress means the release event was lost, so the "held" state is cleared.
/// When the hotkey is not held, also check whether the configuration has changed.
fn current_voice_key(active: bool) -> (u32, bool) {
    VOICE_KEY.with(|v| {
        let mut v = v.borrow_mut();
        let state = v.as_mut().expect("engine::configure must run first");
        if state.held && !active {
            state.held = false;
        }
        if !state.held {
            if let Some(name) = state.watcher.changed() {
                state.key = resolve_voice_key(&name, keyval_from_name, log_warn);
            }
        }
        (state.key, state.held)
    })
}

fn set_voice_key_held(held: bool) {
    VOICE_KEY.with(|v| {
        if let Some(state) = v.borrow_mut().as_mut() {
            state.held = held;
        }
    });
}

fn config() -> Rc<Config> {
    CONFIG.with(|c| c.borrow().clone()).expect("engine::configure must run before the first engine is created")
}

/// The controller, if there is one. No borrow is held while the caller uses it (commits can re-enter).
fn dictation() -> Option<Rc<DictationController>> {
    DICTATION.with(|d| d.borrow().clone())
}

fn dictation_or_new() -> Rc<DictationController> {
    if let Some(existing) = dictation() {
        return existing;
    }
    let created = Rc::new(DictationController::new(config().client.clone(), Rc::new(GlibHost), UiClient::shared("ibus")));
    DICTATION.with(|d| *d.borrow_mut() = Some(created.clone()));
    created
}

fn is_modifier(keyval: u32) -> bool {
    choice_key_from_keysym(keyval, false, false).kind == ChoiceKeyKind::Modifier
}

/// Candidate card: the core's `CardView` connected to the controller's `CardSink`.
struct IbusCard(CardView);

impl CardSink for IbusCard {
    fn warm_up(&self) {
        self.0.warm_up();
    }
    fn end_run(&self) {
        self.0.end_run(true);
    }
    fn show(&self, view: &PinyinView, committed: &str, caret: Option<CaretRect>) {
        self.0.show(view, committed, caret);
    }
    fn helper_showing(&self) -> bool {
        self.0.helper_showing()
    }
    fn caret_moved(&self, caret: Option<CaretRect>) {
        self.0.caret_moved(caret);
    }
    fn set_toolbar_active(&self, active: bool) {
        self.0.set_toolbar_active(active);
    }
    fn open_settings(&self, page: &str) {
        self.0.open_settings(page);
    }
    fn set_mode_handler(&self, pick: ModeFn) {
        self.0.set_mode_handler(pick);
    }
    fn mode_changed(&self) {
        self.0.mode_changed();
    }
}

/// State of one engine instance. Field order matters: pinyin is released first (`PinyinReset` if composing), and the session is released last (`CloseSession`).
pub struct EngineState {
    pub pinyin: Option<PinyinController>,
    pub voice: VoiceController,
    voice_host: Rc<dyn VoiceHost>,
    key: usize,
    pub host: Rc<IbusHost>,
    pub session: Rc<GatewaySession>,
}

impl EngineState {
    fn new(engine: &IBusEngine, key: usize) -> Self {
        let config = config();
        let warn: WarnFn = Rc::new(|message: &str| log_warn(message));
        let session = SessionTable::acquire(key, &config.client, &warn);
        let host = Rc::new(IbusHost::new(engine));
        let voice_host: Rc<dyn VoiceHost> = Rc::new(IbusVoiceHost::new(host.clone(), session.clone()));
        let voice = VoiceController::new(session.clone(), voice_host.clone(), UiClient::shared("ibus"));
        let pinyin = config.with_pinyin.then(|| {
            let ui = UiClient::shared("ibus");
            let card_host: Rc<dyn UiHost> = host.clone();
            PinyinController::with_card(session.clone(), host.clone(), move |redraw| {
                Box::new(IbusCard(CardView::new(card_host, ui, move || redraw())))
            })
        });
        Self { pinyin, voice, voice_host, key, host, session }
    }
}

glib::wrapper! {
    pub struct PinshuoEngine(ObjectSubclass<imp::PinshuoEngine>) @extends IBusEngine;
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct PinshuoEngine {
        state: RefCell<Option<Rc<EngineState>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PinshuoEngine {
        const NAME: &'static str = "PinshuoEngine";
        type Type = super::PinshuoEngine;
        type ParentType = IBusEngine;
    }

    impl ObjectImpl for PinshuoEngine {}

    impl PinshuoEngine {
        /// Created on the first callback. Returns a copy and holds no `RefCell` borrow during the call (controller callbacks may re-enter the engine).
        fn state(&self) -> Rc<EngineState> {
            if let Some(state) = self.state.borrow().as_ref() {
                return state.clone();
            }
            let engine: IBusEngine = self.obj().clone().upcast();
            let key = self.obj().as_ptr() as usize;
            let state = Rc::new(EngineState::new(&engine, key));
            *self.state.borrow_mut() = Some(state.clone());
            state
        }

        /// Active state of the floating toolbar: the engine became (or stopped being) the current input method. Does nothing when there is no UI helper process.
        /// Uses enable/disable rather than focus_in/out: the toolbar means "the current input method is Pinshuo", so it should stay visible when focus moves between windows (including clicks on the settings panel).
        fn set_toolbar_active(&self, state: &EngineState, active: bool) {
            if let Some(pinyin) = &state.pinyin {
                pinyin.set_engine_active(active);
            } else {
                state.voice.set_engine_active(active);
            }
        }

        /// The "设置…" (Settings) button in the engine properties (the menu next to the engine name in the IBus panel). Clicking triggers `property_activate`.
        fn register_settings_property(&self) {
            let engine: IBusEngine = self.obj().clone().upcast();
            engine.register_button(SETTINGS_PROPERTY, "设置…", "preferences-system", "拼说设置");
        }

        /// On focus-out or disable: pinyin resets its composition and releases, voice stops its event stream and releases. The session is reopened on the next input.
        fn release_all(&self, state: &EngineState) {
            if let Some(pinyin) = &state.pinyin {
                pinyin.release();
            }
            state.voice.shutdown();
        }
    }

    impl IBusEngineImpl for PinshuoEngine {
        /// Where a key goes:
        /// - While the multi-engine choice card is open, the keyboard belongs to voice: lone modifier keys go back to the app; other keys are handled on press and swallowed on release.
        /// - Voice hotkey (default right Alt): press sends `SpeechPress`, release sends `SpeechRelease`; the result is committed through `SessionEvents`.
        /// - A tap of the voice key with Ctrl (or a plain tap when `voice-key-mode` is `toggle`, or while already dictating): continuous recording on or off (decision 0078).
        /// - While dictating, a stop key (`voice-stop-keys`, Return unless changed) ends it and is kept from the application (decision 0081).
        /// - Esc while voice is in progress: cancel. While dictating, Esc goes to the application unless it is a stop key.
        /// - Everything else: the `pinshuo` engine hands it to pinyin (`PinyinController` dispatches); the `pinshuo-voice` engine always passes it through (returns false).
        fn process_key_event(&self, keyval: u32, _keycode: u32, state: u32) -> bool {
            let s = self.state();
            let release = state & ffi::IBUS_RELEASE_MASK != 0;
            if let Some(pinyin) = &s.pinyin {
                pinyin.modifier_tap(keyval, release, state & CHORD_MASK != 0);
            }
            let (voice_key, held) = current_voice_key(s.voice.active());
            if s.voice.choice_active() {
                let key = choice_key_from_keysym(keyval, state & ffi::IBUS_SHIFT_MASK != 0, state & CHORD_MASK != 0);
                if key.kind == ChoiceKeyKind::Modifier {
                    return false;
                }
                if !release {
                    s.voice.handle_choice_key(key);
                }
                return true;
            }
            let dictation = dictation();
            if let Some(dictation) = &dictation {
                dictation.focus(s.key, &s.voice_host);
            }
            let is_voice = keyval == voice_key;
            // A key being held to speak keeps its own release: it is not a tap.
            if !(is_voice && held) {
                let wanted = dictation.as_ref().is_some_and(|d| d.wanted());
                let route = TOGGLE.with(|t| {
                    t.borrow_mut().key(
                        is_voice,
                        release,
                        state & ffi::IBUS_CONTROL_MASK != 0,
                        state & disallowed_modifiers_for_voice(voice_key) & !ffi::IBUS_CONTROL_MASK != 0,
                        || wanted || toggle_mode(),
                    )
                });
                match route {
                    KeyRoute::NotMine => {}
                    KeyRoute::Swallow => return true,
                    KeyRoute::Toggle => {
                        let dictation = dictation_or_new();
                        dictation.focus(s.key, &s.voice_host);
                        dictation.toggle();
                        return true;
                    }
                }
            }
            if let Some(dictation) = dictation.as_ref().filter(|_| !is_voice) {
                let route = STOP.with(|t| {
                    t.borrow_mut().key(keyval, release, is_modifier(keyval), state & disallowed_modifiers_for_voice(keyval) != 0, || {
                        dictation.takes_stop_keys() && stop_key_names().iter().any(|name| keyval_from_name(name) == keyval)
                    })
                });
                match route {
                    KeyRoute::NotMine => {}
                    KeyRoute::Swallow => return true,
                    KeyRoute::Toggle => {
                        dictation.stop();
                        return true;
                    }
                }
                if !release && !is_modifier(keyval) {
                    dictation.note_key(keyval == ffi::IBUS_KEY_BACKSPACE);
                }
            }
            if is_voice {
                if release {
                    set_voice_key_held(false);
                    return s.voice.released();
                }
                if state & disallowed_modifiers_for_voice(voice_key) != 0 {
                    return false;
                }
                set_voice_key_held(true);
                return s.voice.pressed();
            }
            if release {
                return false;
            }
            if s.voice.active() {
                return keyval == ffi::IBUS_KEY_ESCAPE && s.voice.cancel();
            }
            let Some(pinyin) = &s.pinyin else { return false };
            if blocks_pinyin(keyval, state) {
                return false; // Keys with Ctrl, Alt or Super, and non-symbol keys with Shift, go back to the app
            }
            pinyin.key(keyval)
        }

        fn enable(&self) {
            let s = self.state();
            self.set_toolbar_active(&s, true);
            self.register_settings_property();
        }

        fn focus_in(&self) {
            let s = self.state();
            if let Some(dictation) = dictation() {
                dictation.focus(s.key, &s.voice_host);
            }
            self.set_toolbar_active(&s, true);
            self.register_settings_property();
        }

        fn focus_out(&self) {
            let s = self.state();
            TOGGLE.with(|t| t.borrow_mut().reset());
            STOP.with(|t| t.borrow_mut().reset());
            if let Some(dictation) = dictation() {
                dictation.blur(s.key);
            }
            self.release_all(&s);
        }

        fn disable(&self) {
            let s = self.state();
            // The voice key only reaches this engine while it is the current one, so a dictation left on could not be ended with it.
            if let Some(dictation) = dictation() {
                if dictation.wanted() {
                    dictation.toggle();
                }
            }
            self.release_all(&s);
            self.set_toolbar_active(&s, false);
        }

        fn reset(&self) {
            let s = self.state();
            s.voice.reset_by_application();
            if let Some(pinyin) = &s.pinyin {
                pinyin.reset_by_application();
            }
        }

        /// Mouse click on a row of the candidate table: `index` is the index within the page, the same as pressing a number key.
        fn candidate_clicked(&self, index: u32, _button: u32, _state: u32) {
            let s = self.state();
            if let Some(pinyin) = &s.pinyin {
                pinyin.pick_row(index as i32);
            }
        }

        /// The app reports the cursor position: the pinyin candidate card follows it. The voice panel stays at a fixed position and does not use it.
        fn set_cursor_location(&self, x: i32, y: i32, width: i32, height: i32) {
            let s = self.state();
            let Some(pinyin) = &s.pinyin else { return };
            s.host.set_caret(x, y, width, height);
            pinyin.caret_moved();
        }

        fn set_content_type(&self, purpose: u32, hints: u32) {
            let sensitive = matches!(purpose, ffi::IBUS_INPUT_PURPOSE_PASSWORD | ffi::IBUS_INPUT_PURPOSE_PIN) || hints & ffi::IBUS_INPUT_HINT_PRIVATE != 0;
            let s = self.state();
            s.host.set_sensitive(sensitive);
            if let Some(dictation) = dictation() {
                dictation.focus(s.key, &s.voice_host);
            }
        }

        fn property_activate(&self, name: &str, _state: u32) {
            if name != SETTINGS_PROPERTY {
                return;
            }
            let s = self.state();
            // The engine with pinyin opens the first page (the page used last time); the voice-only engine opens the voice page.
            if let Some(pinyin) = &s.pinyin {
                pinyin.open_settings("");
            } else {
                s.voice.open_settings("voice");
            }
        }
    }
}
