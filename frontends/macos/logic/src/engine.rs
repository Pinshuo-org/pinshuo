//! One engine per IMK client: the core's session and pinyin controller, and the [`PinyinHost`] that draws through a [`Surface`].
//!
//! IMK creates one `IMKInputController` per client (an application's text input connection); the glue keeps one [`Engine`] in each controller, keyed by
//! the controller's address for the core's session table, as the IBus engine does with its engine object. All methods run on the main thread.
//! Pinyin only, no voice and no UI helper (decision 0074 items 3 and 4).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::pinyin::{PinyinController, PinyinHost};
use pinshuo_frontend_core::session::{GatewaySession, SessionTable, WarnFn};
use pinshuo_frontend_core::types::PinyinView;

use crate::keys::{route, MacKey, Route};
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
}

/// Log sink. Messages carry method names and status codes only, never input content (same rule as `UiHost::log_info`).
pub type LogFn = Arc<dyn Fn(LogLevel, &str) + Send + Sync>;

/// The core's adapter for one client.
pub struct MacHost {
    surface: Rc<dyn Surface>,
    main: MainThread,
    log: LogFn,
    /// Whether the client holds marked text from us, so clearing is only sent when there is something to clear.
    marked_shown: Cell<bool>,
    candidates_shown: Cell<bool>,
}

impl MacHost {
    pub fn new(surface: Rc<dyn Surface>, main: MainThread, log: LogFn) -> Self {
        Self {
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

/// State of one IMK client. Field order matters: the controller is dropped first (`PinyinReset` if composing), the session last (`CloseSession`).
pub struct Engine {
    pinyin: PinyinController,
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
    ) -> Self {
        let warn_log = log.clone();
        let warn: WarnFn = Rc::new(move |message: &str| warn_log(LogLevel::Warn, message));
        let session = SessionTable::acquire(key, client, &warn);
        let host = Rc::new(MacHost::new(surface, main, log));
        let pinyin = PinyinController::new(session.clone(), host.clone());
        Self {
            pinyin,
            host,
            _session: session,
        }
    }

    /// `handleEvent:client:` for a key-down. Returns whether it was consumed; `false` hands the key to the application.
    pub fn key_down(&self, key: &MacKey) -> bool {
        match route(key) {
            Route::Pinyin(sym) => self.pinyin.key(sym),
            Route::App => false,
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

    /// `deactivateServer:`: Pinshuo stops being the input method of this client, or the client lost focus. Releases the session; the next key reopens it.
    pub fn deactivate(&self) {
        self.pinyin.release();
        self.host.hide_all();
    }
}
