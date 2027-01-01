//! Pinyin state machine, independent of any input method framework. Corresponds to the C++ pinyin-controller.* and gateway-session.*.
//!
//! It handles: how keys are routed (letters start a composition, space, digits 1 to 5 select a candidate, other keys with a virtual key go to the Gateway), composition state
//! (preedit, caret, candidate page), discarding the composition when a call fails, the composition being lost on the Gateway, and opening and releasing the session.
//! It does not handle: modifier keys and key-up events (filtered by the connection layer first), how the preedit and candidate window are drawn, or how text is committed; those are handed out through [`PinyinHost`].
//!
//! Threading: all calls happen on the main loop thread.
//!
//! Differences from the C++ version: in the proxy a connection has only one user, so the `GatewaySession` user count and `SessionLease`
//! are reduced to a single `lease_held` flag; with no UI helper process (`card_`) and no voice, `systemUi` is always true.

use std::sync::Arc;

use pinshuo_frontend_core::ascii_mode;
use pinshuo_symbols::{is_symbol_keysym, QuoteState, SymbolMode, PUNCTUATION_FILE, SYMBOL_WIDTH_FILE};

use crate::addr::config_directory;
use crate::gateway::{CallError, CandidatePageView, Gateway, PinyinPush, PinyinReply, PushSink, Subscription};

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
const VK_NUMPAD0: u32 = 0x60;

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
const KEY_KP0: u32 = 0xffb0;
const KEY_KP9: u32 = 0xffb9;
const KEY_DELETE: u32 = 0xffff;

// Candidate selection digit keys 1 to 5: PinyinSelect, the index is the index within the page. The Gateway's page size is 5; 0 and 6 to 9 are not selection keys.
const FIRST_SELECT_DIGIT: u32 = b'1' as u32;
const LAST_SELECT_DIGIT: u32 = b'5' as u32;

fn is_letter(vk: u32) -> bool {
    (b'A' as u32..=b'Z' as u32).contains(&vk)
}

/// Key symbol (X11 keysym) → Windows virtual key code. Returns 0 if there is no matching virtual key: the key is not sent to the Gateway and is handed back to the application.
pub fn map_key_sym(s: u32) -> u32 {
    if (b'a' as u32..=b'z' as u32).contains(&s) {
        return s - b'a' as u32 + b'A' as u32; // Letters: the virtual key is the uppercase letter
    }
    if (b'A' as u32..=b'Z' as u32).contains(&s) || (b'0' as u32..=b'9' as u32).contains(&s) {
        return s;
    }
    if (KEY_KP0..=KEY_KP9).contains(&s) {
        return VK_NUMPAD0 + (s - KEY_KP0);
    }
    match s {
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
        // Punctuation on a US keyboard (the unshifted positions); the virtual keys are VK_OEM_*.
        0x3b => 0xBA, // ;  VK_OEM_1
        0x3d => 0xBB, // =  VK_OEM_PLUS
        0x2c => 0xBC, // ,  VK_OEM_COMMA
        0x2d => 0xBD, // -  VK_OEM_MINUS
        0x2e => 0xBE, // .  VK_OEM_PERIOD
        0x2f => 0xBF, // /  VK_OEM_2
        0x60 => 0xC0, // `  VK_OEM_3
        0x5b => 0xDB, // [  VK_OEM_4
        0x5c => 0xDC, // \  VK_OEM_5
        0x5d => 0xDD, // ]  VK_OEM_6
        0x27 => 0xDE, // '  VK_OEM_7
        _ => 0,
    }
}

/// Where the symbol mode (full-width/half-width, Chinese/English punctuation) comes from. By default it reads `symbol-width` and `punctuation` from the config directory on each use
/// (the same pair of files that the UI helper process's floating toolbar writes; on Windows there is no floating toolbar, so the user edits the files directly).
pub type SymbolSource = Arc<dyn Fn() -> SymbolMode + Send + Sync>;

/// Reads the two settings files in the config directory; if they cannot be read or are missing, the defaults apply (half-width, English punctuation, i.e. no conversion).
pub fn symbol_mode_from_config() -> SymbolMode {
    let get = |name: &str| std::env::var(name).ok();
    let Some(dir) = config_directory(&get) else { return SymbolMode::default() };
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let read = |name: &str| std::fs::read(format!("{dir}{sep}{name}")).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
    SymbolMode::from_files(read(SYMBOL_WIDTH_FILE).as_deref(), read(PUNCTUATION_FILE).as_deref())
}

pub fn default_symbol_source() -> SymbolSource {
    Arc::new(symbol_mode_from_config)
}

/// The state to draw now.
#[derive(Clone, Debug, Default)]
pub struct PinyinView {
    pub composing: bool,
    pub preedit: String,
    pub cursor: u32,
    pub page: CandidatePageView,
}

/// Framework adapter layer: redraws when the state changes, commits text.
pub trait PinyinHost {
    /// When `view.composing` is false, the adapter layer clears the preedit and candidate window.
    fn render(&mut self, view: &PinyinView);
    fn commit(&mut self, text: &str);
    fn log_info(&mut self, message: &str);
    fn log_warn(&mut self, message: &str);
}

/// Notification when an event arrives: the arguments are the session the event belongs to and the event itself. Called on the background thread, and only hands the event over (the main loop calls `handle_push` when it receives it).
pub type PushNotifier = Arc<dyn Fn(String, PinyinPush) + Send + Sync>;

pub struct PinyinController<H: PinyinHost> {
    gateway: Arc<dyn Gateway>,
    host: H,
    session_id: String, // Empty means no open session
    lease_held: bool,
    view: PinyinView,
    /// Without this, the pinyin event stream is not subscribed to (no pushes; behavior is the same as before subscribing).
    notifier: Option<PushNotifier>,
    events: Option<Box<dyn Subscription>>,
    events_session: String, // The session the events subscription is for; re-subscribe when the session changes
    symbols: SymbolSource,
    quotes: QuoteState,
}

impl<H: PinyinHost> PinyinController<H> {
    pub fn new(gateway: Arc<dyn Gateway>, host: H) -> Self {
        PinyinController {
            gateway,
            host,
            session_id: String::new(),
            lease_held: false,
            view: PinyinView::default(),
            notifier: None,
            events: None,
            events_session: String::new(),
            symbols: default_symbol_source(),
            quotes: QuoteState::new(),
        }
    }

    /// Replaces the source of symbol mode (for tests, or for hosts that do not read files).
    pub fn set_symbol_source(&mut self, source: SymbolSource) {
        self.symbols = source;
    }

    /// The text a symbol key commits under the current settings; `None` if it is not converted (not a symbol, default settings, no match). Advances the opening/closing quote state.
    fn convert_symbol(&mut self, keysym: u32) -> Option<String> {
        if !is_symbol_keysym(keysym) {
            return None;
        }
        (self.symbols)().convert(keysym, &self.quotes)
    }

    /// Whether this symbol key would be converted when there is no composition (for probing: does not advance the quote state and does not commit).
    pub fn would_convert_symbol(&self, keysym: u32) -> bool {
        is_symbol_keysym(keysym) && (self.symbols)().convert(keysym, &QuoteState::new()).is_some()
    }

    /// Constructor with the pinyin event stream: once the session opens, subscribes to PinyinEvents, and events come back to the main loop through `notifier`.
    pub fn with_events(gateway: Arc<dyn Gateway>, host: H, notifier: PushNotifier) -> Self {
        let mut controller = Self::new(gateway, host);
        controller.notifier = Some(notifier);
        controller
    }

    /// The main loop received a push event. Discarded if the event belongs to another (already released) session.
    /// Composition dropped: clears the composition. Candidate update: only replaces the current page while composing and only if the snapshot number is newer than the one displayed (the preedit is unchanged).
    pub fn handle_push(&mut self, session_id: &str, push: PinyinPush) {
        if !self.is_open() || self.session_id != session_id {
            return;
        }
        match push {
            PinyinPush::CompositionLost => {
                self.host.log_info("pinshuo: composition lost on the gateway; preedit cleared");
                if self.view.composing {
                    self.drop_composition();
                }
            }
            PinyinPush::CandidatesUpdated(page) => {
                if !self.view.composing || page.snapshot <= self.view.page.snapshot {
                    return;
                }
                self.view.page = page;
                self.render();
            }
        }
    }

    fn ensure_events(&mut self) {
        let Some(notifier) = self.notifier.clone() else { return };
        if self.events.is_some() && self.events_session == self.session_id {
            return;
        }
        self.events = None; // The session changed: the old subscription is void
        let session = self.session_id.clone();
        let sink: PushSink = {
            let session = session.clone();
            Arc::new(move |push| notifier(session.clone(), push))
        };
        self.events = self.gateway.subscribe_pinyin_events(&session, sink);
        self.events_session = session;
    }

    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    pub fn composing(&self) -> bool {
        self.view.composing
    }

    pub fn view(&self) -> &PinyinView {
        &self.view
    }

    fn is_open(&self) -> bool {
        !self.session_id.is_empty()
    }

    /// A key press (the connection layer has already excluded key-ups, keys with Ctrl/Alt/Super, and non-symbol keys with Shift). Returns whether it was consumed; if false, the key is handed back to the application.
    ///
    /// - No composition: a letter starts one (PinyinKey); symbol keys are converted and committed according to the full-width/half-width and Chinese/English punctuation settings (default settings do not convert); other keys are handed back to the application with no request sent.
    /// - Composing, space: PinyinKey(0x20), the Gateway selects the highlighted item.
    /// - Composing, digits 1 to 5: PinyinSelect(index within the page, snapshot). If the page has no nth item, the digit is swallowed and the composition is unchanged.
    /// - Composing, other keys with a virtual key: PinyinKey. The Gateway decides the result; on UNHANDLED it is handed back to the application.
    pub fn key(&mut self, keysym: u32) -> bool {
        // English mode (Shift tap): nothing is converted or composed.
        if !self.view.composing && ascii_mode::is_ascii() {
            return false;
        }
        // Symbol keys with no composition: converted by our side according to the full-width/half-width and Chinese/English punctuation settings and committed here. Punctuation during a composition is handled by the backend.
        if !self.view.composing {
            if let Some(text) = self.convert_symbol(keysym) {
                self.host.commit(&text);
                return true;
            }
        }
        let vk = map_key_sym(keysym);
        if vk == 0 {
            return false;
        }
        if !self.view.composing {
            if !is_letter(vk) {
                return false;
            }
            return self.send_key(vk);
        }
        if vk == VK_SPACE {
            return self.send_key(VK_SPACE);
        }
        if (FIRST_SELECT_DIGIT..=LAST_SELECT_DIGIT).contains(&vk) {
            let row = vk - FIRST_SELECT_DIGIT;
            if row as usize >= self.view.page.texts.len() {
                return true; // The page has no such candidate: the digit is swallowed and the composition is unchanged
            }
            return self.select_row(row);
        }
        self.send_key(vk)
    }

    /// A lone Shift tap (recognised by the DLL): switches between Chinese and English mode, unless the `mode-switch-key` setting is `off` or that Shift is the voice key.
    /// Letters being composed are committed as typed first.
    pub fn shift_tap(&mut self, keysym: u32) {
        ascii_mode::tapped(keysym, false, false);
        if !ascii_mode::tapped(keysym, true, false) {
            return;
        }
        let ascii = !ascii_mode::is_ascii();
        if ascii && self.view.composing {
            self.send_key(VK_RETURN);
        }
        ascii_mode::set(ascii);
    }

    /// A mouse click on row `row` of the candidate window (index within the page); the same as pressing the digit key.
    pub fn pick_row(&mut self, row: i64) {
        if !self.view.composing || row < 0 || row as usize >= self.view.page.texts.len() {
            return;
        }
        self.select_row(row as u32);
    }

    /// The application reset the input box: during a composition, PinyinReset and clear; the session is kept.
    pub fn reset_by_application(&mut self) {
        if self.view.composing && self.is_open() {
            if let Err(e) = self.gateway.pinyin_reset(&self.session_id) {
                self.warn(&e);
            }
        }
        self.drop_composition();
    }

    /// Focus lost or input method switched: PinyinReset (if composing) and release the session, clearing the composition. It reopens on the next input.
    pub fn release(&mut self) {
        self.release_session();
        self.drop_composition();
    }

    /// Only clears the local composition and redraws; sends no request.
    pub fn drop_composition(&mut self) {
        self.view.composing = false;
        self.view.preedit.clear();
        self.view.cursor = 0;
        self.view.page = CandidatePageView::default();
        self.render();
    }

    fn warn(&mut self, e: &CallError) {
        self.host.log_warn(&format!("pinshuo: {}", e.detail));
    }

    fn release_session(&mut self) {
        self.events = None;
        self.events_session.clear();
        if self.view.composing && self.is_open() {
            if let Err(e) = self.gateway.pinyin_reset(&self.session_id) {
                self.warn(&e);
            }
        }
        // The last (and only) user releases: close the session (no PinyinReset this time).
        if self.lease_held {
            self.lease_held = false;
            if self.is_open() {
                if let Err(e) = self.gateway.close_session(&self.session_id) {
                    self.warn(&e);
                }
                self.session_id.clear();
            }
        }
    }

    fn ensure_open(&mut self) -> bool {
        if self.is_open() {
            return true;
        }
        match self.gateway.open_session() {
            Ok(id) => {
                self.session_id = id;
                self.is_open()
            }
            Err(e) => {
                self.warn(&e);
                false
            }
        }
    }

    fn send_key(&mut self, vk: u32) -> bool {
        self.lease_held = true; // Take the lease before opening
        if !self.ensure_open() {
            return false;
        }
        self.ensure_events();
        match self.gateway.pinyin_key(&self.session_id, vk) {
            Ok(reply) => self.apply(reply),
            Err(e) => {
                self.failed(&e);
                false
            }
        }
    }

    fn select_row(&mut self, row: u32) -> bool {
        match self.gateway.pinyin_select(&self.session_id, row, self.view.page.snapshot) {
            Ok(reply) => {
                self.apply(reply);
                true
            }
            Err(e) => {
                self.failed(&e);
                false
            }
        }
    }

    fn apply(&mut self, reply: PinyinReply) -> bool {
        if reply.composition_lost {
            // The composition was lost on the Gateway: clear the preedit and candidates. The user can keep typing afterwards.
            self.host.log_info("pinshuo: composition lost on the gateway; preedit cleared");
            self.drop_composition();
        }
        if reply.outcome == PinyinReply::UNHANDLED {
            return false; // Composition unchanged; the key is handed back to the application
        }
        if reply.outcome == PinyinReply::COMMITTED && !reply.commit_text.is_empty() {
            self.host.commit(&reply.commit_text);
        }
        self.view.composing = !reply.preedit.is_empty();
        self.view.preedit = reply.preedit;
        self.view.cursor = reply.cursor;
        self.view.page = if self.view.composing && reply.has_page { reply.page } else { CandidatePageView::default() };
        self.render();
        true
    }

    fn failed(&mut self, e: &CallError) {
        self.host.log_warn(&format!("pinshuo: {}; the key goes to the application", e.detail));
        if e.is_unknown_session() {
            self.session_id.clear(); // The Gateway no longer recognizes this session (e.g. it restarted): reopen on the next keypress
        }
        self.drop_composition();
    }

    fn render(&mut self) {
        self.host.render(&self.view);
    }
}

impl<H: PinyinHost> Drop for PinyinController<H> {
    /// Releases the session (if composing, PinyinReset first).
    fn drop(&mut self) {
        self.release_session();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_map_matches_the_cpp_table() {
        assert_eq!(map_key_sym('n' as u32), 'N' as u32);
        assert_eq!(map_key_sym('N' as u32), 'N' as u32);
        assert_eq!(map_key_sym('7' as u32), '7' as u32);
        assert_eq!(map_key_sym(0xffb3), 0x63); // keypad 3
        assert_eq!(map_key_sym(0xff0d), 0x0D);
        assert_eq!(map_key_sym(0xff8d), 0x0D);
        assert_eq!(map_key_sym(0xffff), 0x2E);
        assert_eq!(map_key_sym(' ' as u32), 0x20);
        for (c, vk) in [(';', 0xBA), ('=', 0xBB), (',', 0xBC), ('-', 0xBD), ('.', 0xBE), ('/', 0xBF), ('`', 0xC0), ('[', 0xDB), ('\\', 0xDC), (']', 0xDD), ('\'', 0xDE)] {
            assert_eq!(map_key_sym(c as u32), vk, "{c}");
        }
        // No virtual key: F1, Caps Lock, keypad multiply, non-ASCII
        for s in [0xffbe, 0xffe5, 0xffaa, 0x4e2d, 0, '!' as u32] {
            assert_eq!(map_key_sym(s), 0, "{s:#x}");
        }
    }
}
