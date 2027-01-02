//! One engine per IMK client: the core's session and pinyin controller, and the [`PinyinHost`] that draws through a [`Surface`].
//!
//! IMK creates one `IMKInputController` per client (an application's text input connection); the glue keeps one [`Engine`] in each controller, keyed by
//! the controller's address for the core's session table, as the IBus engine does with its engine object. All methods run on the main thread.
//! Pinyin, and push-to-talk voice with the audio recorded here (decision 0085). When the UI helper runs, it draws the candidate card, the voice panel
//! and the floating toolbar (the core's `CardView` and `VoiceView`); without it, `IMKCandidates` and marked text do.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_frontend_core::ascii_mode;
use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::pinyin::{CardSink, ModeFn, PinyinController, PinyinHost};
use pinshuo_frontend_core::session::{GatewaySession, SessionTable, WarnFn};
use pinshuo_frontend_core::types::{CaretRect, PinyinView};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice::OwnEngine;
use pinshuo_frontend_core::voice::{choice_key_from_keysym, ChoiceKeyKind, VoiceController, VoiceHost};
pub use pinshuo_frontend_core::voice::{AudioSink, Recording};

use crate::apple;
use crate::keys::{flags, key_code, route, MacKey, Route};
use crate::main_thread::MainThread;
use crate::marked::{candidate_list, marked_text, row_of, CandidateList};

/// Same deadlines as the other frontends: the call deadline covers the Gateway's backend timeout.
pub const CALL_TIMEOUT: Duration = Duration::from_millis(700);
pub const CAPABILITY_TIMEOUT: Duration = Duration::from_millis(2000);

/// What the IMK glue draws with. Implemented on top of `IMKTextInput` and `IMKCandidates`; called on the main thread only.
pub trait Surface {
    /// `setMarkedText:selectionRange:(caret, 0) replacementRange:NSNotFound`.
    fn set_marked_text(&self, text: &str, caret_utf16: usize);
    /// Removes the marked text without inserting anything (`setMarkedText:@""`).
    fn clear_marked_text(&self);
    /// `insertText:replacementRange:NSNotFound`; replaces the marked text if there is any.
    fn insert_text(&self, text: &str);
    fn show_candidates(&self, list: &CandidateList);
    fn hide_candidates(&self);
    /// Tells the user that the Shift tap switched to English (`ascii`) or back to Chinese mode. `timer` hides it again.
    fn show_mode(&self, _ascii: bool, _timer: &dyn UiHost) {}
    /// Takes the Esc key away from every application (`Some`) or gives it back (`None`); see [`VoiceHost::hold_escape`].
    fn hold_escape(&self, _on_press: Option<Box<dyn Fn()>>) {}
    /// Where the composition is on screen, in global coordinates with the origin at the top left of the primary screen; the UI helper puts the candidate card there.
    fn caret_rect(&self) -> Option<CaretRect> {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
}

/// The microphone, implemented with Core Audio in the app. Recording stops when the returned value is dropped.
pub trait Microphone {
    fn start(&self, sink: AudioSink) -> Option<Box<dyn Recording>>;
}

/// Log sink. Messages carry method names and status codes only, never input content (same rule as `UiHost::log_info`).
pub type LogFn = Arc<dyn Fn(LogLevel, &str) + Send + Sync>;

/// The candidate card: the core's `CardView` behind the controller's `CardSink`.
struct Card(CardView);

impl CardSink for Card {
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

/// The core's adapter for one client.
pub struct MacHost {
    surface: Rc<dyn Surface>,
    main: MainThread,
    log: LogFn,
    /// Whether the client holds marked text from us, so clearing is only sent when there is something to clear.
    marked_shown: Cell<bool>,
    candidates_shown: Cell<bool>,
    microphone: Rc<dyn Microphone>,
    session: Rc<GatewaySession>,
}

impl MacHost {
    pub fn new(surface: Rc<dyn Surface>, main: MainThread, log: LogFn, microphone: Rc<dyn Microphone>, session: Rc<GatewaySession>) -> Self {
        Self {
            microphone,
            session,
            surface,
            main,
            log,
            marked_shown: Cell::new(false),
            candidates_shown: Cell::new(false),
        }
    }

    fn hide_all(&self) {
        if self.marked_shown.replace(false) {
            self.surface.clear_marked_text();
        }
        if self.candidates_shown.replace(false) {
            self.surface.hide_candidates();
        }
    }
}

impl UiHost for MacHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        self.main.start_timer(delay, f)
    }

    fn main_thread_poster(&self) -> MainPoster {
        self.main.poster()
    }

    fn log_info(&self, message: &str) {
        (self.log)(LogLevel::Info, message);
    }

    fn log_warn(&self, message: &str) {
        (self.log)(LogLevel::Warn, message);
    }
}

impl PinyinHost for MacHost {
    fn caret_rect(&self) -> Option<CaretRect> {
        self.surface.caret_rect()
    }

    fn render(&self, view: &PinyinView) {
        match marked_text(view) {
            Some(marked) => {
                self.surface
                    .set_marked_text(&marked.text, marked.caret_utf16);
                self.marked_shown.set(true);
            }
            None if self.marked_shown.replace(false) => self.surface.clear_marked_text(),
            None => {}
        }
        match candidate_list(view) {
            Some(list) => {
                self.surface.show_candidates(&list);
                self.candidates_shown.set(true);
            }
            None if self.candidates_shown.replace(false) => self.surface.hide_candidates(),
            None => {}
        }
    }

    fn commit(&self, text: &str) {
        self.surface.insert_text(text);
        // insertText replaces the marked text, so there is nothing left to clear.
        self.marked_shown.set(false);
    }
}

impl VoiceHost for MacHost {
    fn pinyin_composing(&self) -> bool {
        self.session.pinyin_composing()
    }

    fn show_preedit(&self, text: &str) {
        if text.is_empty() {
            self.clear_preedit();
        } else {
            self.surface.set_marked_text(text, text.encode_utf16().count());
            self.marked_shown.set(true);
        }
    }

    fn clear_preedit(&self) {
        if self.marked_shown.replace(false) {
            self.surface.clear_marked_text();
        }
    }

    fn commit(&self, text: &str) {
        self.surface.insert_text(text);
        self.marked_shown.set(false);
    }

    fn hold_escape(&self, on_press: Option<Box<dyn Fn()>>) {
        self.surface.hold_escape(on_press);
    }

    fn captures_audio(&self) -> bool {
        true
    }

    fn own_engine(&self) -> Option<OwnEngine> {
        apple::engine_from_setting()
    }

    fn start_recording(&self, sink: AudioSink) -> Option<Box<dyn Recording>> {
        self.microphone.start(sink)
    }
}

/// State of one IMK client. Field order matters: the controller is dropped first (`PinyinReset` if composing), the session last (`CloseSession`).
pub struct Engine {
    pinyin: PinyinController,
    voice: VoiceController,
    /// Whether the voice key is down.
    talking: Cell<bool>,
    host: Rc<MacHost>,
    _session: Rc<GatewaySession>,
}

impl Engine {
    /// `key` identifies the client for the core's session table (the controller's address).
    pub fn new(
        key: usize,
        client: &Rc<Client>,
        surface: Rc<dyn Surface>,
        main: MainThread,
        log: LogFn,
        microphone: Rc<dyn Microphone>,
        ui: Option<Arc<UiClient>>,
    ) -> Self {
        let warn_log = log.clone();
        let warn: WarnFn = Rc::new(move |message: &str| warn_log(LogLevel::Warn, message));
        let session = SessionTable::acquire(key, client, &warn);
        let host = Rc::new(MacHost::new(surface, main, log, microphone, session.clone()));
        let voice = VoiceController::new(session.clone(), host.clone(), ui.clone());
        let card_host: Rc<dyn UiHost> = host.clone();
        let pinyin = PinyinController::with_card(session.clone(), host.clone(), move |redraw| {
            Box::new(Card(CardView::new(card_host, ui, move || redraw())))
        });
        Self {
            pinyin,
            voice,
            talking: Cell::new(false),
            host,
            _session: session,
        }
    }

    /// `handleEvent:client:` for a key-down. Returns whether it was consumed; `false` hands the key to the application.
    pub fn key_down(&self, key: &MacKey) -> bool {
        self.pinyin.modifier_tap(0, false, false); // a key typed while Shift is down: not a tap
        // A key typed while the voice key is held makes it an ordinary modifier chord: drop the recording and let the key through.
        if self.talking.replace(false) {
            self.voice.cancel();
            return false;
        }
        // The multi-engine choice card takes the keyboard while it is open.
        if self.voice.choice_active() {
            let shift = key.flags & flags::SHIFT != 0;
            let chord = key.flags & (flags::CONTROL | flags::OPTION | flags::COMMAND) != 0;
            let choice = match route(key) {
                Route::Pinyin(sym) => choice_key_from_keysym(sym, shift, chord),
                Route::App => choice_key_from_keysym(0, shift, chord),
            };
            if choice.kind == ChoiceKeyKind::Modifier {
                return false;
            }
            self.voice.handle_choice_key(choice);
            return true;
        }
        if self.voice.active() && key.key_code == key_code::ESCAPE {
            self.voice.cancel();
            return true;
        }
        match route(key) {
            Route::Pinyin(sym) => self.pinyin.key(sym),
            Route::App => false,
        }
    }

    /// A `flagsChanged` event of any modifier: a lone Shift tap switches between Chinese and English mode.
    pub fn modifiers_changed(&self, key_code: u16, event_flags: u64) {
        let sym = match key_code {
            key_code::SHIFT_L => ascii_mode::SHIFT_L,
            key_code::SHIFT_R => ascii_mode::SHIFT_R,
            _ => 0,
        };
        let other = event_flags & (flags::CONTROL | flags::OPTION | flags::COMMAND) != 0;
        let was_ascii = ascii_mode::is_ascii();
        self.pinyin.modifier_tap(sym, event_flags & flags::SHIFT == 0, other);
        if ascii_mode::is_ascii() != was_ascii {
            self.host.surface.show_mode(!was_ascii, &*self.host);
        }
    }

    /// The voice key went down or up (a `flagsChanged` event). Hold to talk.
    pub fn voice_key(&self, down: bool) {
        if down {
            self.talking.set(self.voice.pressed());
        } else {
            self.talking.set(false);
            self.voice.released();
        }
    }

    /// The user clicked a row of the candidate window (index within the page), same as its digit key.
    pub fn pick_row(&self, row: usize) {
        self.pinyin.pick_row(row as i32);
    }

    /// `candidateSelected:` reports the string; finds its row on the current page. Returns whether it was found.
    pub fn pick_text(&self, text: &str) -> bool {
        match row_of(&self.pinyin.view().page.texts, text) {
            Some(row) => {
                self.pick_row(row);
                true
            }
            None => false,
        }
    }

    /// The texts `IMKCandidates` asks for through `candidates:` (the current page; empty when the window should be hidden).
    pub fn candidate_texts(&self) -> Vec<String> {
        candidate_list(&self.pinyin.view())
            .map(|list| list.texts)
            .unwrap_or_default()
    }

    pub fn composing(&self) -> bool {
        self.pinyin.composing()
    }

    /// `commitComposition:`: the application wants the composition ended (a click elsewhere in the document, for example). The composition is dropped
    /// with `PinyinReset`, as `reset` is handled on IBus; the pinyin letters are not inserted.
    pub fn commit_composition(&self) {
        self.pinyin.reset_by_application();
        self.host.hide_all();
    }

    /// `activateServer:`: Pinshuo is the current input method, so the floating toolbar shows.
    pub fn activate(&self) {
        self.pinyin.set_engine_active(true);
    }

    /// `deactivateServer:`: Pinshuo stops being the input method of this client, or the client lost focus. Releases the session; the next key reopens it.
    pub fn deactivate(&self) {
        self.talking.set(false);
        self.voice.shutdown();
        self.pinyin.set_engine_active(false);
        self.pinyin.release();
        self.host.hide_all();
    }
}
