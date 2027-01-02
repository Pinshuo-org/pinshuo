//! Voice input of one connection: the frontend core's `VoiceController` (the same one Linux and macOS use) with a host that records here in the proxy
//! and sends what should appear in the application to the DLL (decision 0094).
//!
//! The Store apps the DLL may run in have no microphone, and the DLL starts no threads, so the proxy records and uploads the audio to the Gateway
//! (`SpeechPressRequest.client_audio`, decision 0085). The voice session is separate from the pinyin controller's session.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_frontend_core::address::GatewayAddress;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::connection::Connection as GatewayConnection;
use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::session::{GatewaySession, WarnFn};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice::{choice_key_from_keysym, AudioSink, ChoiceKeyKind, Recording, VoiceController, VoiceHost};
use pinshuo_proto::client::InputFieldKind;
use pinshuo_tsf_ipc::FromProxy;

use crate::audio::Microphone;
use crate::log;
use crate::ui::LoopHost;

/// Same call deadline as pinyin and the other frontends.
const CALL_TIMEOUT: Duration = Duration::from_millis(700);
const XK_ESCAPE: u32 = 0xff1b;

/// What every connection's voice input is built from.
#[derive(Clone)]
pub struct VoiceSetup {
    pub address: GatewayAddress,
    pub microphone: Arc<dyn Microphone>,
}

enum Out {
    Preedit(String),
    Commit(String),
}

struct Host {
    main: Rc<LoopHost>,
    microphone: Arc<dyn Microphone>,
    /// Written by the pinyin side on every redraw.
    composing: Rc<Cell<bool>>,
    sensitive: Cell<bool>,
    out: RefCell<Vec<Out>>,
}

impl UiHost for Host {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        self.main.start_timer(delay, f)
    }
    fn main_thread_poster(&self) -> MainPoster {
        self.main.main_thread_poster()
    }
    fn log_info(&self, message: &str) {
        log::info(message);
    }
    fn log_warn(&self, message: &str) {
        log::warn(message);
    }
}

impl VoiceHost for Host {
    fn pinyin_composing(&self) -> bool {
        self.composing.get()
    }
    fn show_preedit(&self, text: &str) {
        self.out.borrow_mut().push(Out::Preedit(text.to_string()));
    }
    fn clear_preedit(&self) {
        self.out.borrow_mut().push(Out::Preedit(String::new()));
    }
    fn commit(&self, text: &str) {
        self.out.borrow_mut().push(Out::Commit(text.to_string()));
    }
    fn captures_audio(&self) -> bool {
        true
    }
    fn start_recording(&self, sink: AudioSink) -> Option<Box<dyn Recording>> {
        self.microphone.start(sink)
    }
    fn field_kind(&self) -> InputFieldKind {
        if self.sensitive.get() {
            InputFieldKind::Sensitive
        } else {
            InputFieldKind::Unspecified
        }
    }
}

pub struct Voice {
    controller: VoiceController,
    host: Rc<Host>,
    preedit: String,
    /// What the DLL was last told: (active, choice, preedit).
    sent: (bool, bool, String),
}

impl Voice {
    /// `None` (logged) when the Gateway address cannot be used; pinyin is unaffected.
    pub fn new(setup: &VoiceSetup, main: Rc<LoopHost>, ui: Option<Arc<UiClient>>, composing: Rc<Cell<bool>>) -> Option<Voice> {
        let connection = match GatewayConnection::new(&setup.address) {
            Ok(c) => c,
            Err(e) => {
                log::warn(&format!("voice is off: {e}"));
                return None;
            }
        };
        let client = Rc::new(Client::new(connection, CALL_TIMEOUT, "tsf"));
        let warn: WarnFn = Rc::new(|message: &str| log::warn(message));
        let session = Rc::new(GatewaySession::new(client, warn));
        let host = Rc::new(Host { main, microphone: setup.microphone.clone(), composing, sensitive: Cell::new(false), out: RefCell::new(Vec::new()) });
        let controller = VoiceController::new(session, host.clone(), ui);
        Some(Voice { controller, host, preedit: String::new(), sent: (false, false, String::new()) })
    }

    pub fn key(&self, down: bool, sensitive: bool) {
        if down {
            // A release always follows a press, and only a press changes what the field is.
            self.host.sensitive.set(sensitive);
            self.controller.pressed();
        } else {
            self.controller.released();
        }
    }

    pub fn cancel(&self) {
        self.controller.cancel();
    }

    pub fn reset_by_application(&self) {
        self.controller.reset_by_application();
    }

    /// Focus left: drops the recording and the session and draws nothing; the DLL removes its own preedit.
    pub fn shutdown(&mut self) {
        self.controller.shutdown();
        self.host.out.borrow_mut().clear();
        self.preedit.clear();
        self.sent = (false, false, String::new());
    }

    /// A key press that voice takes over: the choice card takes the whole keyboard, Esc cancels. `None`: not voice's business.
    /// While a voice input is in progress every other key goes to the application (`Some(false)`), as on Linux.
    pub fn take_key(&self, keysym: u32, shift: bool, chord: bool, probe: bool) -> Option<bool> {
        if !self.controller.active() {
            return None;
        }
        if self.controller.choice_active() {
            let key = choice_key_from_keysym(keysym, shift, chord);
            if key.kind == ChoiceKeyKind::Modifier {
                return Some(false);
            }
            if !probe {
                self.controller.handle_choice_key(key);
            }
            return Some(true);
        }
        if keysym == XK_ESCAPE && !chord && !shift {
            if !probe {
                self.controller.cancel();
            }
            return Some(true);
        }
        Some(false)
    }

    /// The frames to send since the last call. `force`: tell the DLL where things stand even if nothing changed (it assumes a press is active until told).
    pub fn frames(&mut self, force: bool) -> Vec<Vec<u8>> {
        let (active, choice) = (self.controller.active(), self.controller.choice_active());
        let out = std::mem::take(&mut *self.host.out.borrow_mut());
        let mut frames = Vec::new();
        for item in out {
            match item {
                Out::Preedit(text) => {
                    self.preedit = text;
                    self.sent = (active, choice, self.preedit.clone());
                    frames.push(FromProxy::Voice { active, choice, preedit: self.preedit.clone() }.encode());
                }
                Out::Commit(text) => {
                    self.preedit.clear();
                    frames.push(FromProxy::Commit(text).encode());
                }
            }
        }
        let now = (active, choice, self.preedit.clone());
        if force || now != self.sent {
            frames.push(FromProxy::Voice { active, choice, preedit: self.preedit.clone() }.encode());
            self.sent = now;
        }
        frames
    }
}
