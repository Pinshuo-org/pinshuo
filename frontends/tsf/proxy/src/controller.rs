//! 拼音状态机,不依赖任何输入法框架。对应 C++ 的 pinyin-controller.* 与 gateway-session.*。
//!
//! 它管:按键怎么分流(字母开始组合、空格、数字 1 到 5 选词、其余有虚拟键的键交给 Gateway)、组合状态
//! (预编辑、光标、候选页)、调用失败时丢弃组合、组合在 Gateway 上丢失、会话的打开和放手。
//! 它不管:修饰键和抬起事件(连接一层先过滤)、预编辑和候选窗怎么画、文字怎么上屏:这些经 [`PinyinHost`] 交出去。
//!
//! 线程:全部在主循环的线程上调用。
//!
//! 与 C++ 版的差别:代理里一个连接只有一个使用者,所以 `GatewaySession` 的使用者计数和 `SessionLease`
//! 缩成一个 `lease_held` 标志;没有界面辅助进程(`card_`)和语音,`systemUi` 恒为真。

use std::sync::Arc;

use pinshuo_symbols::{is_symbol_keysym, QuoteState, SymbolMode, PUNCTUATION_FILE, SYMBOL_WIDTH_FILE};

use crate::addr::config_directory;
use crate::gateway::{CallError, CandidatePageView, Gateway, PinyinPush, PinyinReply, PushSink, Subscription};

// Windows 虚拟键码。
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

// X11 keysym(与 fcitx5 的 FcitxKey_*、IBus 的 IBUS_KEY_* 同值)。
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

// 选词数字键 1 到 5:PinyinSelect,下标是页内下标。Gateway 的页大小是 5;0、6 到 9 不是选词键。
const FIRST_SELECT_DIGIT: u32 = b'1' as u32;
const LAST_SELECT_DIGIT: u32 = b'5' as u32;

fn is_letter(vk: u32) -> bool {
    (b'A' as u32..=b'Z' as u32).contains(&vk)
}

/// 键符号(X11 keysym)→ Windows 虚拟键码。返回 0 表示没有对应的虚拟键:该键不发给 Gateway,交还应用。
pub fn map_key_sym(s: u32) -> u32 {
    if (b'a' as u32..=b'z' as u32).contains(&s) {
        return s - b'a' as u32 + b'A' as u32; // 字母:虚拟键是大写字母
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
        // 美式键盘的标点(不带 Shift 的位置),虚拟键是 VK_OEM_*。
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

/// 符号模式(全角/半角、中英文标点)从哪里来。默认每次读配置目录里的 `symbol-width` 和 `punctuation`
/// (与界面辅助进程的悬浮工具栏写的是同一对文件;Windows 上没有悬浮工具栏,用户直接改文件)。
pub type SymbolSource = Arc<dyn Fn() -> SymbolMode + Send + Sync>;

/// 读配置目录里的两个设置文件;读不了、没有都是默认(半角、英文标点,即不转换)。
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

/// 当前要画的状态。
#[derive(Clone, Debug, Default)]
pub struct PinyinView {
    pub composing: bool,
    pub preedit: String,
    pub cursor: u32,
    pub page: CandidatePageView,
}

/// 框架适配层:状态变了重画,上屏文字。
pub trait PinyinHost {
    /// `view.composing` 为假时,适配层清空预编辑和候选窗。
    fn render(&mut self, view: &PinyinView);
    fn commit(&mut self, text: &str);
    fn log_info(&mut self, message: &str);
    fn log_warn(&mut self, message: &str);
}

/// 事件到达时的通知:参数是事件所属的会话和事件本身。在后台线程上调用,只做投递(主循环收到后调 `handle_push`)。
pub type PushNotifier = Arc<dyn Fn(String, PinyinPush) + Send + Sync>;

pub struct PinyinController<H: PinyinHost> {
    gateway: Arc<dyn Gateway>,
    host: H,
    session_id: String, // 空表示没有打开的会话
    lease_held: bool,
    view: PinyinView,
    /// 没有就不订阅拼音事件流(没有推送,行为与订阅之前相同)。
    notifier: Option<PushNotifier>,
    events: Option<Box<dyn Subscription>>,
    events_session: String, // events 订阅的会话;会话换了就重订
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

    /// 换掉符号模式的来源(测试用,或不读文件的宿主)。
    pub fn set_symbol_source(&mut self, source: SymbolSource) {
        self.symbols = source;
    }

    /// 符号键按当前设置要上屏的文字;不转换(不是符号、默认设置、没有对应)是 `None`。会推进引号的开合。
    fn convert_symbol(&mut self, keysym: u32) -> Option<String> {
        if !is_symbol_keysym(keysym) {
            return None;
        }
        (self.symbols)().convert(keysym, &self.quotes)
    }

    /// 没有组合时,这个符号键会不会被转换(探测用:不推进引号的开合,不上屏)。
    pub fn would_convert_symbol(&self, keysym: u32) -> bool {
        is_symbol_keysym(keysym) && (self.symbols)().convert(keysym, &QuoteState::new()).is_some()
    }

    /// 带拼音事件流的构造:会话打开后订阅 PinyinEvents,事件经 `notifier` 回到主循环。
    pub fn with_events(gateway: Arc<dyn Gateway>, host: H, notifier: PushNotifier) -> Self {
        let mut controller = Self::new(gateway, host);
        controller.notifier = Some(notifier);
        controller
    }

    /// 主循环收到一个推送事件。事件属于别的(已放手的)会话时丢弃。
    /// 组合丢弃:清空组合。候选更新:只在组合中、且快照号比正显示的新时替换当前页(预编辑不变)。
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
        self.events = None; // 会话换过:旧订阅作废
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

    /// 一个按下的键(连接一层已排除抬起、带 Ctrl/Alt/Super 的键和带 Shift 的非符号键)。返回是否消费;为假时键交还应用。
    ///
    /// - 没有组合:字母开始组合(PinyinKey);符号键按全角/半角、中英文标点的设置转换并上屏(默认设置不转换);其余键交还应用且不发请求。
    /// - 组合中,空格:PinyinKey(0x20),由 Gateway 选中高亮项。
    /// - 组合中,数字 1 到 5:PinyinSelect(页内下标, 快照)。该页没有第 n 个时数字被吞掉,组合不变。
    /// - 组合中,其余有虚拟键的键:PinyinKey。结果由 Gateway 决定;UNHANDLED 时交还应用。
    pub fn key(&mut self, keysym: u32) -> bool {
        // 没有组合时的符号键:按全角/半角、中英文标点的设置转换,由我们上屏。组合中的标点归后端。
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
                return true; // 该页没有这个候选:数字被吞掉,组合不变
            }
            return self.select_row(row);
        }
        self.send_key(vk)
    }

    /// 鼠标点中候选窗的第 row 行(页内下标),与按数字键相同。
    pub fn pick_row(&mut self, row: i64) {
        if !self.view.composing || row < 0 || row as usize >= self.view.page.texts.len() {
            return;
        }
        self.select_row(row as u32);
    }

    /// 应用重置了输入框:组合中就 PinyinReset 并清空;会话保留。
    pub fn reset_by_application(&mut self) {
        if self.view.composing && self.is_open() {
            if let Err(e) = self.gateway.pinyin_reset(&self.session_id) {
                self.warn(&e);
            }
        }
        self.drop_composition();
    }

    /// 失焦、切换输入法:PinyinReset(若在组合中)并放手会话,清空组合。下一次输入时重新打开。
    pub fn release(&mut self) {
        self.release_session();
        self.drop_composition();
    }

    /// 只清本地组合并重画,不发请求。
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
        // 最后一个(也是唯一的)使用者放手:关闭会话(不再带 PinyinReset)。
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
        self.lease_held = true; // 先占用再打开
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
            // 组合在 Gateway 上已丢失:清空预编辑和候选。之后用户可以继续输入。
            self.host.log_info("pinshuo: composition lost on the gateway; preedit cleared");
            self.drop_composition();
        }
        if reply.outcome == PinyinReply::UNHANDLED {
            return false; // 组合不变,按键交还应用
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
            self.session_id.clear(); // Gateway 不再认得这个会话(例如它重启过):下一次按键重新打开
        }
        self.drop_composition();
    }

    fn render(&mut self) {
        self.host.render(&self.view);
    }
}

impl<H: PinyinHost> Drop for PinyinController<H> {
    /// 放手会话(组合还在先 PinyinReset)。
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
        assert_eq!(map_key_sym(0xffb3), 0x63); // 小键盘 3
        assert_eq!(map_key_sym(0xff0d), 0x0D);
        assert_eq!(map_key_sym(0xff8d), 0x0D);
        assert_eq!(map_key_sym(0xffff), 0x2E);
        assert_eq!(map_key_sym(' ' as u32), 0x20);
        for (c, vk) in [(';', 0xBA), ('=', 0xBB), (',', 0xBC), ('-', 0xBD), ('.', 0xBE), ('/', 0xBF), ('`', 0xC0), ('[', 0xDB), ('\\', 0xDC), (']', 0xDD), ('\'', 0xDE)] {
            assert_eq!(map_key_sym(c as u32), vk, "{c}");
        }
        // 没有虚拟键:F1、Caps Lock、小键盘乘号、非 ASCII
        for s in [0xffbe, 0xffe5, 0xffaa, 0x4e2d, 0, '!' as u32] {
            assert_eq!(map_key_sym(s), 0, "{s:#x}");
        }
    }
}
