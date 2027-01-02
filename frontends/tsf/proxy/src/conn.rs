//! State and protocol handling for one connection. Corresponds to `Connection` in the C++ proxy-server.cpp.
//!
//! All methods are only called on the main loop thread (the reader thread only hands frames over).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::types::{CaretRect, PinyinView as CoreView};
use pinshuo_frontend_core::ui_client::UiClient;

use pinshuo_frontend_core::ascii_mode::{self, SHIFT_L, SHIFT_R};
use pinshuo_frontend_core::voice_key::VoiceKeyWatcher;
use pinshuo_tsf_ipc::{encode_render, FromProxy, Msg, Reader, RenderState, FEATURE_VOICE, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER, PROTOCOL_VERSION};

use pinshuo_symbols::is_symbol_keysym;
use crate::controller::{default_symbol_source, map_key_sym, PinyinController, PinyinHost, PinyinView, PushNotifier, SymbolSource};
use crate::gateway::{Gateway, PinyinPush};
use crate::log;
use crate::server::Job;
use crate::transport::FrameWriter;
use crate::ui::LoopHost;
use crate::voice::{Voice, VoiceSetup};

/// Effects collected while handling one request, sent together before replying with `KeyReply`.
struct Effect {
    is_render: bool,
    frame: Vec<u8>,
}

/// Collects the controller's `render` and `commit` into frames to send, and hands the same state to the candidate card (UI helper process).
///
/// The candidate card rules live in the frontend core's `CardView` (shared with the Linux frontend): only after the helper process confirms the card is shown
/// does the system's own preedit and candidate window yield (`helper_showing`); if not confirmed, on timeout, failure or stream loss, it falls back to the system UI.
/// Both yielding and falling back are reported to the DLL through the `card` flag in the `Render` frame.
pub struct EffectBuffer {
    effects: Vec<Effect>,
    card: Option<CardView>,
    /// The caret rectangle (screen physical pixels) last reported by the DLL.
    caret: Option<CaretRect>,
    /// Text committed during this request, handed to the card to append to the running line.
    pending_commit: String,
    last_view: PinyinView,
    /// Voice reads whether pinyin is composing.
    composing_flag: Rc<Cell<bool>>,
}

impl Default for EffectBuffer {
    fn default() -> Self {
        EffectBuffer { effects: Vec::new(), card: None, caret: None, pending_commit: String::new(), last_view: PinyinView::default(), composing_flag: Rc::default() }
    }
}

impl EffectBuffer {
    fn take(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn with_card(card: CardView) -> Self {
        EffectBuffer { card: Some(card), ..Self::default() }
    }

    /// Request handling finished: if text was committed without a redraw (e.g. a symbol key committed directly), this ends the current run of continuous input and clears the running line.
    fn finish_request(&mut self) {
        if !self.pending_commit.is_empty() {
            self.pending_commit.clear();
            if let Some(card) = &self.card {
                card.end_run(true);
            }
        }
    }

    /// The card's display state changed: redraw the system UI according to the current state (yield or fall back).
    fn redraw(&mut self) {
        let view = self.last_view.clone();
        self.draw_system(&view);
    }

    fn composing(&self) -> bool {
        self.last_view.composing
    }

    /// The helper process connected after composition had started: hand the current composition to the card once more (the running line is unchanged), and redraw the system UI according to the result.
    fn reshow_card(&mut self) {
        let view = self.last_view.clone();
        if let Some(card) = &self.card {
            let core = CoreView { composing: view.composing, preedit: view.preedit.clone(), cursor: view.cursor, page: view.page.clone(), system_ui: true };
            card.show(&core, "", self.caret);
        }
        self.draw_system(&view);
    }

    fn set_caret(&mut self, caret: CaretRect) {
        self.caret = Some(caret);
        if let Some(card) = &self.card {
            card.caret_moved(Some(caret));
        }
    }

    fn set_toolbar_active(&self, active: bool) {
        if let Some(card) = &self.card {
            card.set_toolbar_active(active);
        }
    }

    fn draw_system(&mut self, view: &PinyinView) {
        let card = view.composing && self.card.as_ref().is_some_and(|c| c.helper_showing());
        let state = if view.composing {
            RenderState {
                composing: true,
                preedit: view.preedit.clone(),
                cursor: if view.cursor as usize <= view.preedit.len() { view.cursor } else { view.preedit.len() as u32 },
                highlight: view.page.highlight_in_page,
                candidates: view.page.texts.clone(),
                card,
            }
        } else {
            RenderState::default()
        };
        let frame = encode_render(&state);
        match self.effects.last_mut() {
            // Of several redraws in one request, only the last is kept
            Some(last) if last.is_render => last.frame = frame,
            _ => self.effects.push(Effect { is_render: true, frame }),
        }
    }
}

impl PinyinHost for EffectBuffer {
    fn render(&mut self, view: &PinyinView) {
        let first = view.composing && !self.last_view.composing;
        self.last_view = view.clone();
        self.composing_flag.set(view.composing);
        if let Some(card) = &self.card {
            if first {
                card.warm_up(); // First composition: have the helper process start connecting, without blocking
            }
            let committed = std::mem::take(&mut self.pending_commit);
            let core = CoreView { composing: view.composing, preedit: view.preedit.clone(), cursor: view.cursor, page: view.page.clone(), system_ui: true };
            card.show(&core, &committed, self.caret);
        }
        self.draw_system(view);
    }

    fn commit(&mut self, text: &str) {
        self.pending_commit.push_str(text);
        self.effects.push(Effect { is_render: false, frame: FromProxy::Commit(text.to_string()).encode() });
    }

    fn log_info(&mut self, message: &str) {
        log::info(message);
    }

    fn log_warn(&mut self, message: &str) {
        log::warn(message);
    }
}

pub struct Connection {
    id: u64,
    jobs: Sender<Job>,
    writer: Box<dyn FrameWriter>,
    gateway: Arc<dyn Gateway>,
    pinyin: Option<PinyinController<EffectBuffer>>,
    symbols: SymbolSource,
    ui: Option<(Rc<LoopHost>, Arc<UiClient>)>,
    voice_setup: Option<(Rc<LoopHost>, VoiceSetup)>,
    /// Only for a DLL that announced it speaks the voice messages.
    voice: Option<Voice>,
    voice_key: VoiceKeyWatcher,
    voice_key_name: Option<String>,
    composing: Rc<Cell<bool>>,
    caret_logged: bool,
    /// While the helper process has not connected yet, check every so often: once connected, redraw the ongoing composition as a card.
    helper_wait: Option<(pinshuo_frontend_core::host::TimerHandle, u32)>,
    closed: bool,
}

impl Connection {
    /// `jobs` is the main loop's submission port: after the pinyin event stream's background thread receives an event, it hands the event back to the main loop through this (`handle_push`).
    pub fn new(id: u64, writer: Box<dyn FrameWriter>, gateway: Arc<dyn Gateway>, jobs: Sender<Job>) -> Self {
        Connection { id, jobs, writer, gateway, pinyin: None, symbols: default_symbol_source(), ui: None, voice_setup: None, voice: None, voice_key: VoiceKeyWatcher::new(), voice_key_name: None, composing: Rc::default(), caret_logged: false, helper_wait: None, closed: false }
    }

    /// Replaces the source of symbol mode (by default reads the settings file in the config directory). Must be called before the connection receives Hello.
    pub fn set_symbol_source(&mut self, source: SymbolSource) {
        self.symbols = source;
    }

    /// Attaches the UI helper process (candidate card, floating toolbar). Must be called before receiving Hello.
    pub fn set_ui(&mut self, host: Rc<LoopHost>, ui: Arc<UiClient>) {
        self.ui = Some((host, ui));
    }

    /// Enables voice input. Must be called before receiving Hello.
    pub fn set_voice(&mut self, host: Rc<LoopHost>, setup: VoiceSetup) {
        self.voice_setup = Some((host, setup));
    }

    /// Sends what voice input produced since the last call; called after every job and timer of the main loop.
    pub fn flush_voice(&mut self) {
        self.send_voice(false);
    }

    fn send_voice(&mut self, force: bool) {
        if self.closed {
            return;
        }
        let frames = self.voice.as_mut().map(|v| v.frames(force)).unwrap_or_default();
        for frame in frames {
            self.send(&frame);
        }
    }

    /// Tells the DLL which key is the voice key, when that changes in the settings.
    fn send_voice_key_name(&mut self) {
        if self.voice.is_none() {
            return;
        }
        if let Some(name) = self.voice_key.changed() {
            self.voice_key_name = Some(name);
        }
        if let Some(name) = self.voice_key_name.take() {
            self.send(&FromProxy::VoiceKeyName(name).encode());
        }
    }

    /// On the first composition the helper process may still be starting (Qt cold start takes several seconds): if not connected, check every 400 ms, up to 40 times,
    /// and if connected while composing, draw the composition as a card.
    fn watch_helper(&mut self, tries: u32) {
        let Some((host, ui)) = self.ui.clone() else { return };
        let composing = self.pinyin.as_ref().is_some_and(|p| p.host().composing());
        if !composing || ui.usable() || tries >= 40 {
            self.helper_wait = None;
            return;
        }
        let (jobs, id) = (self.jobs.clone(), self.id);
        let handle = host.start_timer(Duration::from_millis(400), Box::new(move || {
            let _ = jobs.send(Job::HelperPoll(id, tries + 1));
        }));
        self.helper_wait = Some((handle, tries));
    }

    /// The main loop's timer fired (see `watch_helper`).
    pub fn helper_poll(&mut self, tries: u32) {
        if self.closed {
            return;
        }
        self.helper_wait = None;
        let ready = self.ui.as_ref().is_some_and(|(_, ui)| ui.usable());
        let composing = self.pinyin.as_ref().is_some_and(|p| p.host().composing());
        if ready && composing {
            if let Some(p) = self.pinyin.as_mut() {
                p.host_mut().reshow_card();
            }
            self.flush_effects();
        } else if !ready {
            self.watch_helper(tries);
        }
    }

    /// The candidate card's display state changed (display confirmed, timed out, failed, stream lost): redraw the system UI according to the new state and push it to the DLL.
    pub fn redraw(&mut self) {
        if self.closed {
            return;
        }
        let Some(p) = self.pinyin.as_mut() else { return };
        p.host_mut().redraw();
        self.flush_effects();
    }

    /// The main loop received an event pushed by the pinyin event stream: hand it to the controller and proactively send the resulting screen (preedit and candidates) to the DLL.
    /// This is a push with no request waiting: send only Render, not KeyReply.
    pub fn handle_push(&mut self, session_id: &str, push: PinyinPush) {
        if self.closed {
            return;
        }
        let Some(p) = self.pinyin.as_mut() else { return };
        p.handle_push(session_id, push);
        self.flush_effects();
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn handle(&mut self, payload: &[u8]) {
        if self.closed {
            return;
        }
        let mut r = Reader::new(payload);
        let Some(msg) = r.msg() else {
            self.warn("unknown message type");
            return self.close_now();
        };
        match msg {
            Msg::Hello => {
                let version = r.u32();
                r.u64(); // Instance number: for logs only, not recorded here
                r.u32();
                let features = if r.at_end() { 0 } else { r.u32() };
                if !r.ok() || version != PROTOCOL_VERSION {
                    self.warn("hello: protocol mismatch");
                    return self.close_now();
                }
                self.open();
                if features & FEATURE_VOICE != 0 && self.voice.is_none() {
                    if let Some((host, setup)) = &self.voice_setup {
                        let ui = self.ui.as_ref().map(|(_, ui)| ui.clone());
                        self.voice = Voice::new(setup, host.clone(), ui, self.composing.clone());
                    }
                }
                let features = if self.voice.is_some() { FEATURE_VOICE } else { 0 };
                self.send(&FromProxy::HelloAck { version: PROTOCOL_VERSION, gateway_ok: true, features }.encode());
            }
            Msg::Key => {
                let keysym = r.u32();
                let mods = r.u32();
                let release = r.u8() != 0;
                let probe = r.u8() != 0;
                if !r.ok() || self.pinyin.is_none() {
                    return self.reply_and_flush(false);
                }
                let eaten = self.on_key(keysym, mods, release, probe);
                self.send_voice_key_name();
                self.reply_and_flush(eaten);
            }
            Msg::Focus => {
                let focus_in = r.u8() != 0;
                if let Some(p) = self.pinyin.as_mut() {
                    // Focus came in: Pinshuo becomes the current IME and the floating toolbar shows; focus went out: release the session and the toolbar hides (debouncing is done in the helper process).
                    p.host_mut().set_toolbar_active(focus_in);
                    if !focus_in {
                        p.release();
                        self.composing.set(false);
                    }
                }
                if focus_in {
                    self.send_voice_key_name();
                } else if let Some(v) = self.voice.as_mut() {
                    v.shutdown();
                }
                self.reply_and_flush(false);
            }
            Msg::Reset => {
                if let Some(p) = self.pinyin.as_mut() {
                    p.reset_by_application();
                }
                if let Some(v) = &self.voice {
                    v.reset_by_application();
                }
                self.reply_and_flush(false);
            }
            Msg::PickRow => {
                let row = r.u32();
                if let (Some(p), true) = (self.pinyin.as_mut(), r.ok()) {
                    p.pick_row(row as i32 as i64); // C++ uses static_cast<int>: huge values become negative and are likewise ignored
                }
                self.reply_and_flush(true);
            }
            Msg::Caret => {
                // Caret rectangle (screen physical pixels) for the candidate card to position itself; the protocol does not reply to it.
                let (x, y, w, h) = (r.i32(), r.i32(), r.i32(), r.i32());
                let first_caret = !std::mem::replace(&mut self.caret_logged, true);
                if let (Some(p), true) = (self.pinyin.as_mut(), r.ok()) {
                    if first_caret {
                        log::info(&format!("caret reported: {x},{y} {w}x{h}"));
                    }
                    p.host_mut().set_caret(CaretRect { x: x as f32, y: y as f32, width: w as f32, height: h as f32 });
                }
            }
            Msg::VoiceKey => {
                let (down, sensitive) = (r.u8() != 0, r.u8() != 0);
                if let (Some(v), true) = (&self.voice, r.ok()) {
                    v.key(down, sensitive);
                    self.send_voice(true);
                }
            }
            Msg::VoiceCancel => {
                if let Some(v) = &self.voice {
                    v.cancel();
                    self.send_voice(true);
                }
            }
            Msg::Bye => self.close_now(),
            // A proxy-direction message type arrived from the DLL side: protocol error
            Msg::HelloAck | Msg::Render | Msg::Commit | Msg::KeyReply | Msg::Voice | Msg::VoiceKeyName => {
                self.warn("unknown message type");
                self.close_now();
            }
        }
    }

    /// Releases the pinyin side first (during composition: PinyinReset, then CloseSession), then closes the pipe. Can be called repeatedly.
    pub fn close_now(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.voice = None; // Drops the recording and closes the voice session
        self.pinyin = None; // PinyinController's Drop: Reset (if composing), then CloseSession
        self.writer.shutdown();
    }

    fn warn(&self, m: &str) {
        log::warn(m);
    }

    fn open(&mut self) {
        if self.pinyin.is_none() {
            let (id, jobs) = (self.id, self.jobs.clone());
            let notifier: PushNotifier = Arc::new(move |session, push| {
                let _ = jobs.send(Job::Push(id, session, push));
            });
            let mut host = match &self.ui {
                Some((loop_host, ui)) => {
                    let (jobs, id) = (self.jobs.clone(), self.id);
                    let card = CardView::new(loop_host.clone() as Rc<dyn UiHost>, Some(ui.clone()), move || {
                        let _ = jobs.send(Job::Redraw(id));
                    });
                    EffectBuffer::with_card(card)
                }
                None => EffectBuffer::default(),
            };
            host.composing_flag = self.composing.clone();
            let mut controller = PinyinController::with_events(self.gateway.clone(), host, notifier);
            controller.set_symbol_source(self.symbols.clone());
            self.pinyin = Some(controller);
        }
    }

    fn would_eat(&self, keysym: u32) -> bool {
        let composing = self.pinyin.as_ref().is_some_and(|p| p.composing());
        if !composing && ascii_mode::is_ascii() {
            return false;
        }
        // With no composition, symbol keys are converted according to the settings (works without a virtual key too: `!` and `?` need Shift).
        if !composing && self.pinyin.as_ref().is_some_and(|p| p.would_convert_symbol(keysym)) {
            return true;
        }
        let vk = map_key_sym(keysym);
        if vk == 0 {
            return false;
        }
        if self.pinyin.as_ref().is_some_and(|p| p.composing()) {
            return true;
        }
        (b'A' as u32..=b'Z' as u32).contains(&vk) // Without a composition, only letters start one
    }

    fn on_key(&mut self, keysym: u32, mods: u32, release: bool, probe: bool) -> bool {
        if release {
            // The only release the DLL sends is a completed lone Shift tap.
            if let (Some(p), false, SHIFT_L | SHIFT_R) = (self.pinyin.as_mut(), probe, keysym) {
                p.shift_tap(keysym);
            }
            return false;
        }
        let chord = mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0;
        if let Some(taken) = self.voice.as_ref().and_then(|v| v.take_key(keysym, mods & MOD_SHIFT != 0, chord, probe)) {
            return taken;
        }
        // Keys with Ctrl, Alt or Super are handed back to the application; keys with Shift are too, unless they are symbols (`!`, `?`, `(`: full-width/half-width and Chinese punctuation conversion must see them).
        if mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0 || (mods & MOD_SHIFT != 0 && !is_symbol_keysym(keysym)) {
            return false;
        }
        if probe {
            return self.would_eat(keysym);
        }
        let composing = self.pinyin.as_ref().is_some_and(|p| p.composing());
        if self.pinyin.as_mut().is_some_and(|p| p.key(keysym)) {
            return true;
        }
        // The probe already told the DLL this key is ours, and a host drops a key it was told that about: when the backend
        // cannot take it after all (Gateway down, stale session), type it ourselves instead of losing it.
        if !composing && (0x21..=0x7e).contains(&keysym) && self.would_eat(keysym) {
            self.send(&FromProxy::Commit(char::from(keysym as u8).to_string()).encode());
            return true;
        }
        false
    }

    fn flush_effects(&mut self) {
        if let Some(p) = self.pinyin.as_mut() {
            p.host_mut().finish_request();
        }
        if self.helper_wait.is_none() {
            self.watch_helper(0);
        }
        let effects = self.pinyin.as_mut().map(|p| p.host_mut().take()).unwrap_or_default();
        for e in effects {
            self.send(&e.frame);
        }
    }

    fn reply_and_flush(&mut self, eaten: bool) {
        self.send_voice(false);
        self.flush_effects();
        self.send(&FromProxy::KeyReply { eaten }.encode());
    }

    fn send(&mut self, frame: &[u8]) {
        if self.closed {
            return;
        }
        if self.writer.write_frame(frame).is_err() {
            self.close_now();
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close_now();
    }
}
