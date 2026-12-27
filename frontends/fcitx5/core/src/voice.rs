//! Voice for one input context: the core's `VoiceController` plus the shell adapter, and the voice hotkey check (previously `onKey` in the C++ shell).
//!
//! The shell passes in only the key's "normalized key, raw key, raw modifiers, and whether it is a release". Which key is the hotkey (`PINSHUO_VOICE_KEY` or the `voice-key` config file,
//! changes made in the settings panel take effect within a second), which modifiers disable the hotkey, who gets the keyboard while the choice card is open, and Esc cancel, are all decided here.
//! The key-name-to-keysym conversion (`Alt_R` → keysym) is fcitx5's own table, fetched through the shell's `keysym_from_name` callback; the core does not keep a copy.

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::dictation::{stop_key_names, toggle_mode, DictationController, KeyRoute, StopKey, ToggleKey};
use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::session::{GatewaySession, SessionTable, WarnFn};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice::{
    choice_key_from_keysym, ChoiceKeyKind, VoiceController, VoiceHost,
};
use pinshuo_frontend_core::voice_key::{VoiceKeyWatcher, VOICE_KEY_ENV, VOICE_KEY_FILE};

use pinshuo_proto::client::InputFieldKind;

use crate::host::{PluginShared, ShellHost};
use crate::pinyin::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};
use crate::FRONTEND_ID;

pub const WIRED: bool = true;

const KEY_ESCAPE: u32 = 0xff1b;
const KEY_BACKSPACE: u32 = 0xff08;
const KEY_SHIFT_L: u32 = 0xffe1;
const KEY_SHIFT_R: u32 = 0xffe2;
const KEY_CONTROL_L: u32 = 0xffe3;
const KEY_CONTROL_R: u32 = 0xffe4;
const KEY_ALT_L: u32 = 0xffe9;
const KEY_ALT_R: u32 = 0xffea;
const KEY_SUPER_L: u32 = 0xffeb;
const KEY_SUPER_R: u32 = 0xffec;

/// State used by the hotkey, shared across the process (used on the main thread; all input contexts see the same hotkey).
struct HotKey {
    watcher: VoiceKeyWatcher,
    sym: u32,
    held: bool,
    read_once: bool,
}

/// What continuous recording (decision 0078) is created from: a shell object bound to no input context, for timers and the way back to the main thread.
struct DictationSeat {
    plugin: Arc<PluginShared>,
    client: Rc<Client>,
    ic_user: *mut c_void,
}

thread_local! {
    static TOGGLE: RefCell<ToggleKey> = RefCell::new(ToggleKey::default());
    static STOP: RefCell<StopKey> = RefCell::new(StopKey::default());
    static SEAT: RefCell<Option<DictationSeat>> = const { RefCell::new(None) };
    /// Created by the first tap; one per process, so it outlives focus changes.
    static DICTATION: RefCell<Option<Rc<DictationController>>> = const { RefCell::new(None) };
    static HOTKEY: RefCell<HotKey> = RefCell::new(HotKey { watcher: VoiceKeyWatcher::new(), sym: KEY_ALT_R, held: false, read_once: false });
}

pub fn open_dictation(plugin: Arc<PluginShared>, client: &Rc<Client>, ic_user: *mut c_void) {
    close_dictation();
    SEAT.with(|seat| {
        *seat.borrow_mut() = Some(DictationSeat {
            plugin,
            client: client.clone(),
            ic_user,
        })
    });
}

/// Before the shell drops the seat's object: cancels a dictation in progress.
pub fn close_dictation() {
    let old = DICTATION.with(|d| d.borrow_mut().take());
    if let Some(old) = old {
        old.shutdown();
    }
    SEAT.with(|seat| seat.borrow_mut().take());
}

/// The controller, if there is one. No borrow is held while the caller uses it (commits can re-enter).
fn dictation() -> Option<Rc<DictationController>> {
    DICTATION.with(|d| d.borrow().clone())
}

fn dictation_or_new() -> Option<Rc<DictationController>> {
    if let Some(existing) = dictation() {
        return Some(existing);
    }
    let created = SEAT.with(|seat| {
        seat.borrow().as_ref().map(|seat| {
            Rc::new(DictationController::new(
                seat.client.clone(),
                ShellHost::new(seat.plugin.clone(), seat.ic_user),
                UiClient::shared(FRONTEND_ID),
            ))
        })
    })?;
    DICTATION.with(|d| *d.borrow_mut() = Some(created.clone()));
    Some(created)
}

/// Parses a hotkey name into a keysym. An empty name means the default, right Alt; a name the shell does not recognize warns once and falls back to right Alt.
fn resolve(plugin: &PluginShared, name: &str) -> u32 {
    if name.is_empty() {
        return KEY_ALT_R;
    }
    match plugin.keysym_from_name(name) {
        0 => {
            plugin.log(1, &format!("pinshuo-voice: invalid voice key '{name}' ({VOICE_KEY_ENV} or the {VOICE_KEY_FILE} file); using Alt_R"));
            KEY_ALT_R
        }
        sym => sym,
    }
}

/// When the hotkey is pressed, if any of these modifiers is present it does not count as the hotkey (when the hotkey is itself a modifier, that modifier does not count against it).
fn disallowed_modifiers(sym: u32) -> u32 {
    let mut disallowed = 0;
    if !matches!(sym, KEY_SHIFT_L | KEY_SHIFT_R) {
        disallowed |= MOD_SHIFT;
    }
    if !matches!(sym, KEY_CONTROL_L | KEY_CONTROL_R) {
        disallowed |= MOD_CTRL;
    }
    if !matches!(sym, KEY_ALT_L | KEY_ALT_R) {
        disallowed |= MOD_ALT;
    }
    if !matches!(sym, KEY_SUPER_L | KEY_SUPER_R) {
        disallowed |= MOD_SUPER;
    }
    disallowed
}

fn is_modifier(sym: u32) -> bool {
    choice_key_from_keysym(sym, false, false).kind == ChoiceKeyKind::Modifier
}

/// `VoiceHost`: the preedit and commit go through the shell; "is a pinyin composition in progress" is read from the shared session.
struct Adapter {
    host: Rc<ShellHost>,
    session: Rc<GatewaySession>,
}

impl UiHost for Adapter {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        self.host.start_timer(delay, f)
    }
    fn main_thread_poster(&self) -> MainPoster {
        self.host.main_thread_poster()
    }
    fn log_info(&self, message: &str) {
        self.host.log_info(message);
    }
    fn log_warn(&self, message: &str) {
        self.host.log_warn(message);
    }
}

impl VoiceHost for Adapter {
    fn pinyin_composing(&self) -> bool {
        self.session.pinyin_composing()
    }
    fn show_preedit(&self, text: &str) {
        self.host.render_preedit(text);
    }
    fn clear_preedit(&self) {
        self.host.render_preedit("");
    }
    fn commit(&self, text: &str) {
        self.host.commit_text(text);
    }
    fn program(&self) -> Option<String> {
        self.host.program()
    }
    fn field_kind(&self) -> InputFieldKind {
        self.host.field_kind()
    }
}

pub struct Voice {
    // Field order is the drop order: the controller is dropped before the session and adapters it uses.
    controller: VoiceController,
    adapter: Rc<dyn VoiceHost>,
    ic_key: usize,
    plugin: Arc<PluginShared>,
    _session: Rc<GatewaySession>,
}

impl Voice {
    pub fn new(
        plugin: Arc<PluginShared>,
        client: &Rc<Client>,
        ic_key: usize,
        ic_user: *mut c_void,
    ) -> Self {
        let host = ShellHost::new(plugin.clone(), ic_user);
        let warn_host = host.clone();
        let warn: WarnFn = Rc::new(move |message: &str| warn_host.log_warn(message));
        let session = SessionTable::acquire(ic_key, client, &warn);
        let adapter: Rc<dyn VoiceHost> = Rc::new(Adapter {
            host,
            session: session.clone(),
        });
        let controller = VoiceController::new(
            session.clone(),
            adapter.clone(),
            UiClient::shared(FRONTEND_ID),
        );
        Self {
            controller,
            adapter,
            ic_key,
            plugin,
            _session: session,
        }
    }

    /// Where a key goes:
    /// - While the choice card is open, the keyboard belongs to voice (whichever input method is active): a lone modifier is handed back to the application, other keys are handled on press and swallowed on release;
    /// - The voice hotkey (default right Alt): `pressed` on press, `released` on release; does not count when unrelated modifiers are held;
    /// - A tap of the voice key with Ctrl (or a plain tap when `voice-key-mode` is `toggle`, or while already dictating): continuous recording on or off (decision 0078);
    /// - While dictating, a stop key (`voice-stop-keys`, Return unless changed) ends it and is kept from the application (decision 0081);
    /// - Esc while voice is in progress: cancel. While dictating, Esc goes to the application unless it is a stop key.
    pub fn key(&self, sym: u32, raw_sym: u32, raw_states: u32, is_release: bool) -> bool {
        let hotkey = self.refresh_hotkey();
        if self.controller.choice_active() {
            let key = choice_key_from_keysym(
                raw_sym,
                raw_states & MOD_SHIFT != 0,
                raw_states & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0,
            );
            if key.kind == ChoiceKeyKind::Modifier {
                return false;
            }
            if !is_release {
                self.controller.handle_choice_key(key);
            }
            return true;
        }
        let dictation = dictation();
        if let Some(dictation) = &dictation {
            dictation.focus(self.ic_key, &self.adapter);
        }
        let voice_key = raw_sym == hotkey;
        // A key being held to speak keeps its own release: it is not a tap.
        if !(voice_key && HOTKEY.with(|h| h.borrow().held)) {
            let wanted = dictation.as_ref().is_some_and(|d| d.wanted());
            let route = TOGGLE.with(|t| {
                t.borrow_mut().key(
                    voice_key,
                    is_release,
                    raw_states & MOD_CTRL != 0,
                    raw_states & disallowed_modifiers(hotkey) & !MOD_CTRL != 0,
                    || wanted || toggle_mode(),
                )
            });
            match route {
                KeyRoute::NotMine => {}
                KeyRoute::Swallow => return true,
                KeyRoute::Toggle => {
                    if let Some(dictation) = dictation_or_new() {
                        dictation.focus(self.ic_key, &self.adapter);
                        dictation.toggle();
                    }
                    return true;
                }
            }
        }
        if let Some(dictation) = dictation.as_ref().filter(|_| !voice_key) {
            let route = STOP.with(|s| {
                s.borrow_mut().key(raw_sym, is_release, is_modifier(raw_sym), raw_states & disallowed_modifiers(raw_sym) != 0, || {
                    dictation.takes_stop_keys() && stop_key_names().iter().any(|name| self.plugin.keysym_from_name(name) == raw_sym)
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
            if !is_release && !is_modifier(raw_sym) {
                dictation.note_key(raw_sym == KEY_BACKSPACE);
            }
        }
        if voice_key {
            if is_release {
                HOTKEY.with(|h| h.borrow_mut().held = false);
                return self.controller.released();
            }
            if raw_states & disallowed_modifiers(hotkey) != 0 {
                return false;
            }
            HOTKEY.with(|h| h.borrow_mut().held = true);
            return self.controller.pressed();
        }
        !is_release && self.controller.active() && sym == KEY_ESCAPE && self.controller.cancel()
    }

    /// The key was changed in the settings panel: checked once a second, and switched if changed. Not switched while the hotkey is held, so the released key does not mismatch (recognition still in progress does not count as held).
    fn refresh_hotkey(&self) -> u32 {
        let held = HOTKEY.with(|h| h.borrow().held);
        if held && !self.controller.active() {
            HOTKEY.with(|h| h.borrow_mut().held = false); // Held but no voice in progress: the release event was lost
        }
        let changed = HOTKEY.with(|h| {
            let mut h = h.borrow_mut();
            if h.held {
                return None;
            }
            h.watcher.changed()
        });
        if let Some(name) = changed {
            let next = resolve(&self.plugin, &name);
            HOTKEY.with(|h| {
                let mut h = h.borrow_mut();
                if h.read_once && h.sym != next {
                    self.plugin.log(0, "pinshuo-voice: the voice key changed");
                }
                h.sym = next;
                h.read_once = true;
            });
        }
        HOTKEY.with(|h| h.borrow().sym)
    }

    pub fn focus_in(&self) {
        if let Some(dictation) = dictation() {
            dictation.focus(self.ic_key, &self.adapter);
        }
    }

    pub fn focus_out(&self) {
        TOGGLE.with(|t| t.borrow_mut().reset());
        STOP.with(|s| s.borrow_mut().reset());
        if let Some(dictation) = dictation() {
            dictation.blur(self.ic_key);
        }
        self.controller.shutdown();
    }

    pub fn reset(&self) {
        self.controller.reset_by_application();
    }

    pub fn open_settings(&self) {
        self.controller.open_settings("voice");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_key_is_disturbed_by_every_modifier() {
        assert_eq!(
            disallowed_modifiers(0xffbe /* F1 */),
            MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER
        );
    }

    #[test]
    fn a_modifier_key_is_not_disturbed_by_itself() {
        assert_eq!(
            disallowed_modifiers(KEY_ALT_R),
            MOD_SHIFT | MOD_CTRL | MOD_SUPER
        );
        assert_eq!(
            disallowed_modifiers(KEY_ALT_L),
            MOD_SHIFT | MOD_CTRL | MOD_SUPER
        );
        assert_eq!(
            disallowed_modifiers(KEY_SHIFT_R),
            MOD_CTRL | MOD_ALT | MOD_SUPER
        );
        assert_eq!(
            disallowed_modifiers(KEY_CONTROL_L),
            MOD_SHIFT | MOD_ALT | MOD_SUPER
        );
        assert_eq!(
            disallowed_modifiers(KEY_SUPER_R),
            MOD_SHIFT | MOD_CTRL | MOD_ALT
        );
    }
}
