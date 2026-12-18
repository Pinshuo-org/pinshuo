//! 一个输入上下文里的语音:核心的 `VoiceController` 加壳适配,以及语音热键的判断(原来在 C++ 壳里的 `onKey`)。
//!
//! 壳只把按键的"归一化键、原始键、原始修饰键、是否抬起"交过来;热键是哪个键(`PINSHUO_VOICE_KEY` 或配置文件 `voice-key`,
//! 设置面板里改了隔一秒生效)、哪些修饰键会让热键失效、选择卡打开时键盘归谁、Esc 取消,都在这里判断。
//! 键名到键值的转换(`Alt_R` → keysym)是 fcitx5 自己的表,经壳的 `keysym_from_name` 回调取,核心不抄一份。

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::session::{GatewaySession, SessionTable, WarnFn};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice::{
    choice_key_from_keysym, ChoiceKeyKind, VoiceController, VoiceHost,
};
use pinshuo_frontend_core::voice_key::{VoiceKeyWatcher, VOICE_KEY_ENV, VOICE_KEY_FILE};

use crate::host::{PluginShared, ShellHost};
use crate::pinyin::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};
use crate::FRONTEND_ID;

pub const WIRED: bool = true;

const KEY_ESCAPE: u32 = 0xff1b;
const KEY_SHIFT_L: u32 = 0xffe1;
const KEY_SHIFT_R: u32 = 0xffe2;
const KEY_CONTROL_L: u32 = 0xffe3;
const KEY_CONTROL_R: u32 = 0xffe4;
const KEY_ALT_L: u32 = 0xffe9;
const KEY_ALT_R: u32 = 0xffea;
const KEY_SUPER_L: u32 = 0xffeb;
const KEY_SUPER_R: u32 = 0xffec;

/// 热键用到的、全进程共用的状态(主线程上用;所有输入上下文看同一个热键)。
struct HotKey {
    watcher: VoiceKeyWatcher,
    sym: u32,
    held: bool,
    read_once: bool,
}

thread_local! {
    static HOTKEY: RefCell<HotKey> = RefCell::new(HotKey { watcher: VoiceKeyWatcher::new(), sym: KEY_ALT_R, held: false, read_once: false });
}

/// 热键键名解析成键值。空名字是默认的右 Alt;壳不认识的名字警告一次并退回右 Alt。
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

/// 热键按下时,哪些修饰键在场就不算热键(热键自己是修饰键时,它自己的那个不算)。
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

/// `VoiceHost`:预编辑和上屏经壳,"拼音有没有组合"从共用的会话读。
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
}

pub struct Voice {
    // 字段顺序即销毁顺序:控制器先于它用到的会话和适配器销毁。
    controller: VoiceController,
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
        let controller =
            VoiceController::new(session.clone(), adapter, UiClient::shared(FRONTEND_ID));
        Self {
            controller,
            plugin,
            _session: session,
        }
    }

    /// 按键的去向:
    /// - 选择卡打开时键盘归语音(不论当前是哪个输入法):单独的修饰键交还应用,其余键按下时处理、抬起时吞掉;
    /// - 语音热键(默认右 Alt):按下 `pressed`,抬起 `released`;带不相干的修饰键时不算;
    /// - 语音进行中按 Esc:取消。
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
        if raw_sym == hotkey {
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

    /// 设置面板里改了键:隔一秒看一次,改了就换。热键正按着时不换,免得松开的键对不上(识别还在进行不算按着)。
    fn refresh_hotkey(&self) -> u32 {
        let held = HOTKEY.with(|h| h.borrow().held);
        if held && !self.controller.active() {
            HOTKEY.with(|h| h.borrow_mut().held = false); // 按着却没有语音在进行:松开事件丢了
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

    pub fn focus_out(&self) {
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
