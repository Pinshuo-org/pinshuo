//! 引擎本身:`PinshuoEngine`,`IBusEngine` 的 Rust 子类。
//!
//! IBus 的引擎是 `ibus-daemon` 启动的独立进程,同一时间只有一个当前引擎,所以拼音和语音在同一个进程里、共用一个会话。
//! 一个可执行文件提供两个引擎,用 `--engine` 选一个,各有自己的组件文件(可以分开安装):
//! - `pinshuo`:拼音加语音
//! - `pinshuo-voice`:只有语音;其余按键全部放行(返回 false),不影响用户的正常输入
//!
//! 引擎实例对应一个"输入上下文"(会话键 = 引擎对象的地址)。状态在第一次回调时创建,引擎销毁时随之销毁。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use glib::prelude::*;
use glib::subclass::prelude::*;
use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::pinyin::{CardSink, PinyinController};
use pinshuo_frontend_core::session::{GatewaySession, SessionTable, WarnFn};
use pinshuo_frontend_core::types::{CardPick, CaretRect, PinyinView};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_frontend_core::voice::{choice_key_from_keysym, ChoiceKeyKind, VoiceController, VoiceHost};
use pinshuo_frontend_core::voice_key::VoiceKeyWatcher;

use crate::engine_base::{IBusEngine, IBusEngineImpl};
use crate::ffi;
use crate::host::{log_warn, IbusHost, IbusVoiceHost};
use crate::keys::{blocks_pinyin, disallowed_modifiers_for_voice, is_segment_jump, keyval_from_name, resolve_voice_key, CHORD_MASK};

// 与 fcitx5 插件同值:截止时间覆盖 Gateway 的后端超时。
pub const CALL_TIMEOUT: Duration = Duration::from_millis(700);
pub const SPEECH_CALL_TIMEOUT: Duration = Duration::from_millis(1500);
pub const CAPABILITY_TIMEOUT: Duration = Duration::from_millis(2000);

/// 引擎属性里"设置…"按钮的键。
pub const SETTINGS_PROPERTY: &str = "pinshuo-settings";

/// 进程范围的配置,启动时设一次。只在主线程上读(`Rc<Client>` 不是 `Send`)。
pub struct Config {
    /// `--engine pinshuo` 为真,`pinshuo-voice` 为假。
    pub with_pinyin: bool,
    pub client: Rc<Client>,
}

/// 语音热键:启动时读一次,之后按键时由 `VoiceKeyWatcher` 隔一秒再看,所以设置面板里改了键不用重启引擎。
/// 整个进程一份(所有引擎实例共用,与 C++ 版相同)。
struct VoiceKeyState {
    key: u32,
    /// 热键正按着(按下被处理、还没松开)。按着时不换键,免得松开的键对不上。
    held: bool,
    watcher: VoiceKeyWatcher,
}

thread_local! {
    static CONFIG: RefCell<Option<Rc<Config>>> = const { RefCell::new(None) };
    static VOICE_KEY: RefCell<Option<VoiceKeyState>> = const { RefCell::new(None) };
}

pub fn configure(config: Config) {
    CONFIG.with(|c| *c.borrow_mut() = Some(Rc::new(config)));
    let mut watcher = VoiceKeyWatcher::new();
    let name = watcher.changed().unwrap_or_default();
    let key = resolve_voice_key(&name, keyval_from_name, log_warn);
    VOICE_KEY.with(|v| *v.borrow_mut() = Some(VoiceKeyState { key, held: false, watcher }));
}

/// 此刻的语音热键和是否按着。`active` 是语音是否在进行:按着却没有语音在进行,说明松开事件丢了,把"按着"清掉。
/// 热键没按着时顺便检查配置有没有改。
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

/// 候选卡片:核心的 `CardView` 接到控制器的 `CardSink` 上。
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
    fn set_picker(&self, picker: Box<dyn Fn(CardPick)>) {
        self.0.set_picker(picker);
    }
}

/// 一个引擎实例的状态。字段顺序有意义:先放手拼音(组合中先 `PinyinReset`),会话最后放手(最后一个放手的 `CloseSession`)。
pub struct EngineState {
    pub pinyin: Option<PinyinController>,
    pub voice: VoiceController,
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
        let voice = VoiceController::new(session.clone(), voice_host, UiClient::shared("ibus"));
        let pinyin = config.with_pinyin.then(|| {
            let ui = UiClient::shared("ibus");
            let card_host: Rc<dyn UiHost> = host.clone();
            PinyinController::with_card(session.clone(), host.clone(), move |redraw| {
                Box::new(IbusCard(CardView::new(card_host, ui, move || redraw())))
            })
        });
        Self { pinyin, voice, host, session }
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
        /// 第一次回调时创建。返回副本,调用期间不持有 `RefCell` 的借用(控制器的回调里可能再进入引擎)。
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

        /// 悬浮工具栏的活动状态:引擎成为(不再是)当前输入法。没有界面辅助进程时什么也不做。
        /// 用 enable/disable 而不是 focus_in/out:工具栏表示"当前输入法是拼说",在窗口之间切焦点(包括点到设置面板)时它应该留着。
        fn set_toolbar_active(&self, state: &EngineState, active: bool) {
            if let Some(pinyin) = &state.pinyin {
                pinyin.set_engine_active(active);
            } else {
                state.voice.set_engine_active(active);
            }
        }

        /// 引擎属性里的"设置…"按钮(IBus 面板里引擎名旁边的菜单)。点击触发 `property_activate`。
        fn register_settings_property(&self) {
            let engine: IBusEngine = self.obj().clone().upcast();
            engine.register_button(SETTINGS_PROPERTY, "设置…", "preferences-system", "拼说设置");
        }

        /// 失焦或停用:拼音重置组合并放手,语音停掉事件流并放手。下一次输入时重新打开会话。
        fn release_all(&self, state: &EngineState) {
            if let Some(pinyin) = &state.pinyin {
                pinyin.release();
            }
            state.voice.shutdown();
        }
    }

    impl IBusEngineImpl for PinshuoEngine {
        /// 按键的去向:
        /// - 多引擎选择卡打开时键盘归语音:单独的修饰键交还应用,其余键按下时处理、抬起时都吞掉。
        /// - 语音热键(默认右 Alt):按下 `SpeechPress`,松开 `SpeechRelease`,结果经 `SessionEvents` 上屏。
        /// - 语音进行中按 Esc:取消。
        /// - 其余:`pinshuo` 引擎交给拼音(`PinyinController` 分流);`pinshuo-voice` 引擎一律放行(返回 false)。
        fn process_key_event(&self, keyval: u32, _keycode: u32, state: u32) -> bool {
            let s = self.state();
            let release = state & ffi::IBUS_RELEASE_MASK != 0;
            let (voice_key, _held) = current_voice_key(s.voice.active());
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
            if keyval == voice_key {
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
            if is_segment_jump(keyval, state) {
                return pinyin.key_with_ctrl(keyval); // 只在面板输入的组合中有用,否则交还应用
            }
            if blocks_pinyin(keyval, state) {
                return false; // 带 Ctrl、Alt、Super 的键,和带 Shift 的非符号键,交还应用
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
            self.set_toolbar_active(&s, true);
            self.register_settings_property();
        }

        fn focus_out(&self) {
            let s = self.state();
            self.release_all(&s);
        }

        fn disable(&self) {
            let s = self.state();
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

        /// 鼠标点中候选表的一行:`index` 是页内下标,与按数字键相同。
        fn candidate_clicked(&self, index: u32, _button: u32, _state: u32) {
            let s = self.state();
            if let Some(pinyin) = &s.pinyin {
                pinyin.pick_row(index as i32);
            }
        }

        /// 应用报告光标位置:拼音的候选卡片跟着走。语音面板在固定位置,不用它。
        fn set_cursor_location(&self, x: i32, y: i32, width: i32, height: i32) {
            let s = self.state();
            let Some(pinyin) = &s.pinyin else { return };
            s.host.set_caret(x, y, width, height);
            pinyin.caret_moved();
        }

        fn property_activate(&self, name: &str, _state: u32) {
            if name != SETTINGS_PROPERTY {
                return;
            }
            let s = self.state();
            // 有拼音的引擎打开第一页(上次的页),只有语音的引擎打开语音页。
            if let Some(pinyin) = &s.pinyin {
                pinyin.open_settings("");
            } else {
                s.voice.open_settings("voice");
            }
        }
    }
}
