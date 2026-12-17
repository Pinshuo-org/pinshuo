//! 拼音输入的状态机,不依赖任何输入法框架(决策 0004)。对应 C++ 的 `pinyin-controller.*` 和 `pinyin-view.h`。
//!
//! 它管:按键怎么分流(字母开始组合、空格、数字 1 到 5 选词、其余有虚拟键的键交给 Gateway)、组合状态(预编辑、光标、候选页)、
//! 调用失败时丢弃组合、组合在 Gateway 上丢失、会话的使用权。
//! 它不管:修饰键和抬起事件(适配层先过滤)、预编辑和候选窗怎么画、文字怎么上屏。这些经 [`PinyinHost`] 交给适配层。
//! 界面辅助进程里的候选卡片经 [`CardSink`] 接入(由 `card_view` 实现)。
//!
//! 线程:全部在框架的主线程上调用。事件流在后台任务里读,经 [`crate::host::MainPoster`] 回到主线程后才碰控制器。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};

use pinshuo_proto::client::pinyin_event::Event as PinyinEventKind;
use pinshuo_proto::client::{ClientErrorCode, PinyinEvent, PinyinOutcome};
use pinshuo_symbols::{is_symbol_keysym, QuoteState, SymbolMode};

use crate::client::{candidate_page_view, PinyinEventStream};
use std::time::Duration;

use crate::host::{MainPoster, TimerHandle, UiHost};
use crate::segment_input::SegmentedInput;
use crate::segment_resolver::GatewayResolver;
use crate::segments::{CommitPolicy, Resolution};
use crate::session::{GatewaySession, SessionLease};
use crate::symbol_settings::current_symbol_mode;
use crate::types::{
    CallKind, CallResult, CandidatePageView, CardPick, CaretRect, PinyinReply, PinyinView,
};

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
const VK_NUMPAD0: u32 = 0x60; // VK_NUMPAD0 到 VK_NUMPAD9

// X11 keysym(与 fcitx5 的 FcitxKey_* 和 IBus 的 IBUS_KEY_* 同值)。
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
const KEY_KP_0: u32 = 0xffb0;
const KEY_KP_9: u32 = 0xffb9;
const KEY_DELETE: u32 = 0xffff;

/// 选词数字键 1 到 5:`PinyinSelect`,下标是页内下标。Gateway 的页大小是 5;数字 0、6 到 9 不是选词键。
const FIRST_SELECT_DIGIT: u32 = b'1' as u32;
const LAST_SELECT_DIGIT: u32 = b'5' as u32;

fn is_letter(virtual_key: u32) -> bool {
    (b'A' as u32..=b'Z' as u32).contains(&virtual_key)
}

/// 只带 Shift 的键也要交给控制器的那一类:可打印的 ASCII 符号(`!`、`?`、`(`、`_` 都要 Shift)。
/// 适配层原来把所有带 Shift 的键交还应用;符号要放行,因为全角/半角、中文标点的转换要看到它们。
/// 控制器不转换(默认设置、组合中)时对它们的回答与原来一样:不处理,键交还应用。字母加 Shift 仍由适配层交还。
pub fn is_symbol_key(keysym: u32) -> bool {
    is_symbol_keysym(keysym)
}

/// 键符号(X11 keysym,fcitx5 和 IBus 用同一套数值)→ Windows 虚拟键码(`client.proto` 的 `KeyEvent.virtual_key` 约定)。
/// 返回 0 表示没有对应的虚拟键:该键不发给 Gateway,交还应用。
///
/// 映射表与 Gateway 键路径(`gateway/src/frontend/pinyin.rs` 的 `key_locked`)对齐。组合中 Gateway 收到的每个键都由
/// Gateway 决定结果:上下键和翻页移动高亮,0 和 6 到 9 回未处理,其余交给引擎(退格、回车、Esc、标点……)。
/// 所以这里把所有有虚拟键的键都发过去,而不是只挑插件自己认识的几个。没有虚拟键的功能键(F1 到 F12、Caps Lock、
/// 小键盘运算符等)不在表里:它们从来不进入 Gateway,交还应用。这是声明的范围。
pub fn map_key_sym(sym: u32) -> u32 {
    match sym {
        0x61..=0x7a => sym - 0x61 + 0x41, // 小写字母:虚拟键是大写字母
        0x41..=0x5a => sym,
        0x30..=0x39 => sym, // 主键盘数字
        KEY_KP_0..=KEY_KP_9 => VK_NUMPAD0 + (sym - KEY_KP_0),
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
        // 美式键盘的标点(不带 Shift 的位置),虚拟键是 VK_OEM_*。'-' 和 '=' 在 Gateway 里不是翻页键,只是普通的键。
        0x3b => 0xBA, // ';'  VK_OEM_1
        0x3d => 0xBB, // '='  VK_OEM_PLUS
        0x2c => 0xBC, // ','  VK_OEM_COMMA
        0x2d => 0xBD, // '-'  VK_OEM_MINUS
        0x2e => 0xBE, // '.'  VK_OEM_PERIOD
        0x2f => 0xBF, // '/'  VK_OEM_2
        0x60 => 0xC0, // '`'  VK_OEM_3
        0x5b => 0xDB, // '['  VK_OEM_4
        0x5c => 0xDC, // '\'  VK_OEM_5
        0x5d => 0xDD, // ']'  VK_OEM_6
        0x27 => 0xDE, // '\'' VK_OEM_7
        _ => 0,
    }
}

/// 框架适配层。定时器、回到主线程和日志来自 [`UiHost`],与语音的适配层共用。
pub trait PinyinHost: UiHost {
    /// 状态变了,重画。`composing` 为假时,适配层清空预编辑和候选窗;`system_ui` 为假时,`composing` 为真也不画
    /// (界面辅助进程的候选卡片在画,见 `card_view`)。
    fn render(&self, view: &PinyinView);
    fn commit(&self, text: &str);
    /// 光标矩形,全局逻辑像素;框架没给或不可信时返回 `None`。是不是全局坐标由卡片按平台判断,适配层原样给。
    fn caret_rect(&self) -> Option<CaretRect> {
        None
    }
}

/// 候选卡片(界面辅助进程里画的候选窗)的接口,由 `card_view::CardView` 实现。控制器只通过它说话,
/// 所以拼音状态机的测试不需要辅助进程。所有方法都在主线程上调用。
pub trait CardSink {
    /// 第一次组合:让辅助进程开始连接,不阻塞。
    fn warm_up(&self);
    /// 一轮连续输入以一个交还应用的键结束:累计行清空。
    fn end_run(&self);
    /// 状态变了:`committed` 是这次结果上屏的文字(没有就空),卡片接到累计行。
    fn show(&self, view: &PinyinView, committed: &str, caret: Option<CaretRect>);
    /// 辅助进程已确认显示了候选卡片,系统自带的预编辑和候选窗要让位。
    fn helper_showing(&self) -> bool;
    /// 框架报告光标动了;卡片在显示时把新位置交给辅助进程。
    fn caret_moved(&self, caret: Option<CaretRect>);
    /// 拼说成为/不再是当前输入法:悬浮工具栏随之显示或收起。
    fn set_toolbar_active(&self, active: bool);
    /// 请求界面辅助进程打开设置面板;`page` 为空打开默认页。
    fn open_settings(&self, page: &str);
    /// 注册鼠标点选的去处:用户点了卡片上的分段条或候选行(流式分段输入)。卡片已校验过点的是最新那一张。
    /// 默认什么也不做(没有鼠标点选的卡片)。
    fn set_picker(&self, _picker: Box<dyn Fn(CardPick)>) {}
}

/// 卡片要求控制器按当前状态重画系统界面(`helper_showing` 因为异步原因变了:确认显示、超时、失败、断流)。
pub type RedrawFn = Rc<dyn Fn()>;

// ---------------------------------------------------------------------------
// 回到主线程的登记表
// ---------------------------------------------------------------------------
//
// 事件流在后台任务里读。投递到主线程的闭包必须是 `Send` 的,而控制器不是(`Rc`),所以闭包只带控制器的编号,
// 到了主线程再从这张线程局部的表里找回控制器;控制器销毁时表项删掉,迟到的事件自然找不到、被丢弃。

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static LIVE: RefCell<HashMap<u64, Weak<Inner>>> = RefCell::new(HashMap::new());
}

fn with_live(id: u64, f: impl FnOnce(&Inner)) {
    let inner = LIVE.with(|live| live.borrow().get(&id).and_then(Weak::upgrade));
    if let Some(inner) = inner {
        f(&inner);
    }
}

struct Inner {
    id: u64,
    session: Rc<GatewaySession>,
    host: Rc<dyn PinyinHost>,
    lease: SessionLease,
    card: Option<Box<dyn CardSink>>,
    view: RefCell<PinyinView>,
    events: RefCell<Option<PinyinEventStream>>,
    /// `events` 订阅的会话;换了会话就重开。
    events_session: RefCell<String>,
    /// 已处理的最大事件序号,防止重复或乱序。
    last_event_seq: Cell<u64>,
    /// 流式分段输入(决策 0021)。`Some` 时按键、鼠标点选都交给它,不走 `PinyinKey`;默认没有。
    streaming: RefCell<Option<Rc<SegmentedInput>>>,
    /// 流式模式下这一轮渲染之前上屏的文字,交给候选卡片接到累计行。
    stream_commit: RefCell<String>,
    /// 符号模式(全角/半角、中英文标点)从哪里来:默认每次读配置目录里的两个设置文件,测试可以换。
    symbols: RefCell<SymbolSource>,
    /// 中文引号的开合。
    quotes: QuoteState,
    /// 输入上下文(决策 0022):适配层在聚焦和周围文字变化时更新,一次组合的第一个按键带上它。
    input_context: RefCell<Option<pinshuo_proto::client::InputContext>>,
    /// 设置是否要求面板输入(决策 0046):默认读配置文件,测试可以换。
    mode_source: RefCell<Rc<dyn Fn() -> bool>>,
    /// 当前的流式模式是设置项 `pinyin-input` 打开的(可以由它关掉),不是调用方用 `set_streaming` 明确要求的。
    mode_owned: Cell<bool>,
    /// 上一次按键让一个词上屏了(并且之后没有别的按键):下一个键若是退格,就是"刚上屏就删掉"(决策 0037)。
    just_committed: Cell<bool>,
}

/// 取此刻的符号模式。
pub type SymbolSource = Rc<dyn Fn() -> SymbolMode>;

/// 流式分段输入看到的适配层:渲染和上屏回到控制器,由它统一处理候选卡片和系统界面(`system_ui`)。
struct StreamHost {
    inner: Weak<Inner>,
    host: Rc<dyn PinyinHost>,
}

impl UiHost for StreamHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        self.host.start_timer(delay, f)
    }
    fn main_thread_poster(&self) -> MainPoster {
        self.host.main_thread_poster()
    }
    fn log_info(&self, message: &str) {
        self.host.log_info(message)
    }
    fn log_warn(&self, message: &str) {
        self.host.log_warn(message)
    }
}

impl PinyinHost for StreamHost {
    fn render(&self, view: &PinyinView) {
        if let Some(inner) = self.inner.upgrade() {
            inner.stream_rendered(view);
        }
    }
    fn commit(&self, text: &str) {
        self.host.commit(text);
        if let Some(inner) = self.inner.upgrade() {
            inner.stream_commit.borrow_mut().push_str(text);
        }
    }
    fn caret_rect(&self) -> Option<CaretRect> {
        self.host.caret_rect()
    }
}

pub struct PinyinController {
    inner: Rc<Inner>,
}

impl PinyinController {
    /// 没有界面辅助进程:预编辑和候选窗一直画在系统自带的界面里。
    pub fn new(session: Rc<GatewaySession>, host: Rc<dyn PinyinHost>) -> Self {
        Self::build(session, host, |_| None)
    }

    /// 带候选卡片。`make_card` 收到一个重画函数(卡片的 `helper_showing` 变了就调它),返回卡片。
    /// 重画函数只持有控制器的弱引用,控制器销毁后调它什么也不做。
    pub fn with_card(
        session: Rc<GatewaySession>,
        host: Rc<dyn PinyinHost>,
        make_card: impl FnOnce(RedrawFn) -> Box<dyn CardSink>,
    ) -> Self {
        Self::build(session, host, |redraw| Some(make_card(redraw)))
    }

    fn build(
        session: Rc<GatewaySession>,
        host: Rc<dyn PinyinHost>,
        make_card: impl FnOnce(RedrawFn) -> Option<Box<dyn CardSink>>,
    ) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let inner = Rc::new_cyclic(|weak: &Weak<Inner>| {
            let redraw: RedrawFn = {
                let weak = weak.clone();
                Rc::new(move || {
                    if let Some(inner) = weak.upgrade() {
                        inner.redraw();
                    }
                })
            };
            Inner {
                id,
                lease: SessionLease::new(session.clone()),
                session: session.clone(),
                host,
                card: make_card(redraw),
                view: RefCell::new(PinyinView::default()),
                events: RefCell::new(None),
                events_session: RefCell::new(String::new()),
                last_event_seq: Cell::new(0),
                streaming: RefCell::new(None),
                stream_commit: RefCell::new(String::new()),
                symbols: RefCell::new(Rc::new(current_symbol_mode)),
                quotes: QuoteState::new(),
                input_context: RefCell::new(None),
                mode_owned: Cell::new(false),
                mode_source: RefCell::new(Rc::new(|| {
                    crate::pinyin_input::panel_requested()
                        && crate::candidate_ui::custom_candidates_enabled()
                })),
                just_committed: Cell::new(false),
            }
        });
        LIVE.with(|live| live.borrow_mut().insert(id, Rc::downgrade(&inner)));
        if let Some(card) = &inner.card {
            // 卡片上的鼠标点选回到流式分段输入;没开流式时卡片没有分段条(点击穿透),不会有点选,有也忽略。
            let weak = Rc::downgrade(&inner);
            card.set_picker(Box::new(move |pick| {
                let Some(inner) = weak.upgrade() else { return };
                let Some(input) = inner.streaming_input() else {
                    return;
                };
                match pick {
                    CardPick::Segment(index) => input.pick_segment(index),
                    CardPick::Row(row) => input.pick_row(row),
                }
            }));
        }
        Self { inner }
    }

    /// 一个按下的键(适配层已排除抬起、带 Ctrl/Alt/Super 的键,以及带 Shift 但不是符号的键,见 [`is_symbol_key`])。
    /// 返回是否消费;为假时键交还应用。
    ///
    /// 符号转换:没有组合时,符号键按全角/半角、中文/英文标点的设置转换,由控制器上屏并消费;设置是默认(半角、英文标点)
    /// 或这个符号没有对应时不转换,键交还应用。组合中的标点仍交给 Gateway 和后端。
    ///
    /// 按键的去向。与 Gateway 键路径的分工见 README 的按键表;要点:
    /// - 语音进行中:拼音键不处理(Gateway 也会拒绝),Esc 由语音一侧取消。
    /// - 没有组合:只有字母开始组合(`PinyinKey`),其余键交还应用且不发请求。Gateway 对这些键的回答也是未处理。
    /// - 组合中,空格:`PinyinKey(0x20)`。Gateway 选中高亮项(`SelectKey::Space`)。适配层不替它选。
    /// - 组合中,数字 1 到 5:`PinyinSelect(页内下标, 快照)`。该页没有第 n 个时数字被吞掉,组合不变。
    /// - 组合中,其余有虚拟键的键:`PinyinKey`。结果由 Gateway 决定;`UNHANDLED` 时交还应用。
    pub fn key(&self, keysym: u32) -> bool {
        self.sync_input_mode();
        self.inner.key(keysym)
    }

    /// 按设置 `pinyin-input` 决定这一段组合走面板输入还是经典路径(决策 0046)。只在没有组合时切换。
    /// 面板输入要求:设置是 `panel`、拼说自己的候选卡片可用(有卡片且候选窗样式不是 system)、输入框不是敏感输入框。
    fn sync_input_mode(&self) {
        if self.composing() || self.inner.is_composing() {
            return;
        }
        let source = self.inner.mode_source.borrow().clone();
        let want = source() && self.inner.card.is_some() && !self.inner.sensitive_field();
        let streaming = self.streaming();
        if want && !streaming {
            if self.set_streaming(true) {
                if let Some(input) = self.inner.streaming_input() {
                    input.set_auto_chunk(true);
                }
                self.inner.mode_owned.set(true); // set_streaming 把它清成"调用方管",这里再认回来
            }
        } else if !want && streaming && self.inner.mode_owned.get() {
            self.set_streaming(false);
        }
    }

    /// 换掉"设置要不要面板输入"的来源(默认读配置目录里的 `pinyin-input` 和 `candidate-ui`)。测试用。
    pub fn set_panel_mode_source(&self, source: Rc<dyn Fn() -> bool>) {
        *self.inner.mode_source.borrow_mut() = source;
    }

    /// 鼠标点中候选窗的第 `row` 行(页内下标),与按数字键相同。
    pub fn pick_row(&self, row: i32) {
        self.inner.pick_row(row);
    }

    /// 流式分段输入(决策 0021)的开关,默认关。只在没有组合时切换:正在组合中调用会被忽略,返回 `false`。
    /// 开了之后字母、空格、光标键都先在本地回显,解析请求在后台发给 Gateway(`PinyinResolve`),结果经事件流回来;
    /// 按键不等任何往返。关掉就回到一次按键一次同步往返的老路径。
    pub fn set_streaming(&self, on: bool) -> bool {
        if self.composing() {
            return false;
        }
        self.inner.mode_owned.set(false); // 调用方明确要求的开关,设置项 `pinyin-input` 不再替它改
        let mut streaming = self.inner.streaming.borrow_mut();
        if on == streaming.is_some() {
            return true;
        }
        *streaming = if on {
            let host = Rc::new(StreamHost {
                inner: Rc::downgrade(&self.inner),
                host: self.inner.host.clone(),
            });
            let resolver = Rc::new(GatewayResolver::new(self.inner.session.clone()));
            Some(Rc::new(SegmentedInput::new(host, resolver)))
        } else {
            None
        };
        true
    }

    /// 流式分段输入此刻是否开着。
    pub fn streaming(&self) -> bool {
        self.inner.streaming.borrow().is_some()
    }

    /// 流式分段输入的上屏策略(见 [`CommitPolicy`]);没开流式时什么也不做。
    pub fn set_commit_policy(&self, policy: CommitPolicy) {
        if let Some(input) = self.inner.streaming.borrow().as_ref() {
            input.set_commit_policy(policy);
        }
    }

    /// 流式分段输入下带 Ctrl 的键:只认 Ctrl+←、Ctrl+→(按段跳转),其余返回 `false` 交还应用。没开流式时恒为 `false`。
    /// 适配层现在会过滤带 Ctrl 的键;要用按段跳转,适配层在流式模式组合中把 Ctrl+←、Ctrl+→ 交给这个方法。
    pub fn key_with_ctrl(&self, keysym: u32) -> bool {
        let input = self.inner.streaming.borrow().clone();
        input.is_some_and(|input| input.key(keysym, true))
    }

    /// 鼠标点中第 `index` 段(流式分段输入):聚焦它,候选页换成它的。没开流式时什么也不做。
    pub fn pick_segment(&self, index: i32) {
        let input = self.inner.streaming.borrow().clone();
        if let (Some(input), Ok(index)) = (input, usize::try_from(index)) {
            input.pick_segment(index);
        }
    }

    /// 换掉符号模式的来源(默认读配置目录里的 `symbol-width` 和 `punctuation`)。测试和不用文件的适配层用。
    pub fn set_symbol_source(&self, source: SymbolSource) {
        *self.inner.symbols.borrow_mut() = source;
    }

    /// 更新输入上下文(决策 0022)。`None` 清空。只影响之后开始的组合;适配层应先用 `input_context::enabled` 判断要不要采集。
    pub fn set_input_context(&self, context: Option<pinshuo_proto::client::InputContext>) {
        *self.inner.input_context.borrow_mut() = context;
    }

    /// 应用重置了输入框:组合中就 `PinyinReset` 并清空;会话保留。
    pub fn reset_by_application(&self) {
        self.inner.reset_by_application();
    }

    /// 失焦、切换输入法:`PinyinReset`(若在组合中)并放手会话,清空组合。下一次输入时重新打开。
    pub fn release(&self) {
        self.inner.release_session();
        self.inner.drop_composition();
    }

    /// 只清本地组合并重画,不发请求。
    pub fn drop_composition(&self) {
        self.inner.drop_composition();
    }

    /// 拼说成为/不再是当前输入法:悬浮工具栏随之显示或收起(没有界面辅助进程时什么也不做)。
    pub fn set_engine_active(&self, active: bool) {
        if let Some(card) = &self.inner.card {
            card.set_toolbar_active(active);
        }
    }

    /// 输入法状态区的"设置…":请求界面辅助进程打开设置面板。
    pub fn open_settings(&self, page: &str) {
        if let Some(card) = &self.inner.card {
            card.open_settings(page);
        }
    }

    /// 框架报告光标动了(适配层调用)。组合中且卡片在显示时,把新位置交给辅助进程。
    pub fn caret_moved(&self) {
        if let Some(card) = &self.inner.card {
            if self.inner.view.borrow().composing {
                card.caret_moved(self.inner.host.caret_rect());
            }
        }
    }

    /// 当前状态的副本。
    pub fn view(&self) -> PinyinView {
        self.inner.view.borrow().clone()
    }

    pub fn composing(&self) -> bool {
        self.inner.view.borrow().composing
    }

    /// 事件流现在是否订阅着(测试和诊断用)。
    pub fn events_subscribed(&self) -> bool {
        self.inner.events.borrow().is_some()
    }
}

impl Drop for PinyinController {
    fn drop(&mut self) {
        self.inner.release_session();
        LIVE.with(|live| live.borrow_mut().remove(&self.inner.id));
    }
}

impl Inner {
    /// 当前输入框是敏感输入框(密码等):面板输入的本地回显和候选卡片不该出现在那里。
    fn sensitive_field(&self) -> bool {
        self.input_context.borrow().as_ref().is_some_and(|c| {
            c.field_kind == pinshuo_proto::client::InputFieldKind::Sensitive as i32
        })
    }

    fn streaming_input(&self) -> Option<Rc<SegmentedInput>> {
        self.streaming.borrow().clone()
    }

    /// 流式分段输入的按键:开始组合时才打开会话和事件流(之后的键不再有任何往返),其余全在本地。
    fn streaming_key(&self, input: &SegmentedInput, keysym: u32) -> bool {
        if !input.composing() {
            if !matches!(keysym, 0x41..=0x5a | 0x61..=0x7a) {
                if let Some(card) = &self.card {
                    card.end_run();
                }
                return false;
            }
            if let Some(card) = &self.card {
                card.warm_up();
            }
            self.lease.acquire();
            if !self.session.ensure_open() {
                return false;
            }
            self.ensure_events();
        }
        let consumed = input.key(keysym, false);
        if !consumed && !input.composing() {
            // 标点把组合上屏后交还应用:这一轮连续输入结束。符号按设置转换成全角或中文标点时,由我们上屏它。
            if let Some(text) = self.convert_symbol(keysym) {
                self.commit_symbol(&text);
                return true;
            }
            if let Some(card) = &self.card {
                card.end_run();
            }
        }
        consumed
    }

    /// 这个键现在有没有组合。
    fn is_composing(&self) -> bool {
        match self.streaming_input() {
            Some(input) => input.composing(),
            None => self.view.borrow().composing,
        }
    }

    /// 符号键按当前设置要上屏的文字;不转换(不是符号、设置是半角英文标点、没有对应)就是 `None`。
    fn convert_symbol(&self, keysym: u32) -> Option<String> {
        if !is_symbol_keysym(keysym) {
            return None; // 字母、数字、功能键不碰设置文件
        }
        let source = self.symbols.borrow().clone();
        source().convert(keysym, &self.quotes)
    }

    /// 上屏转换后的符号。它交还了应用的键一样,结束这一轮连续输入。
    fn commit_symbol(&self, text: &str) {
        if let Some(card) = &self.card {
            card.end_run();
        }
        self.host.commit(text);
    }

    /// 流式模式的画面更新:状态抄进控制器的视图,再走和同步路径一样的卡片和系统界面。
    fn stream_rendered(&self, view: &PinyinView) {
        self.set_composing(view.composing);
        {
            let mut mine = self.view.borrow_mut();
            mine.preedit = view.preedit.clone();
            mine.cursor = view.cursor;
            mine.page = view.page.clone();
            mine.segments = view.segments.clone();
        }
        let committed = std::mem::take(&mut *self.stream_commit.borrow_mut());
        self.render(&committed);
    }

    fn key(&self, keysym: u32) -> bool {
        let after_commit = self.just_committed.replace(false); // 任何按键都结束"紧接着"的窗口
        if self.session.voice_active() {
            return false;
        }
        // 没有组合时的符号键:按全角/半角、中英文标点的设置转换,由我们上屏。组合中的标点归后端(它们决定上屏什么)。
        if !self.is_composing() {
            if let Some(text) = self.convert_symbol(keysym) {
                self.commit_symbol(&text);
                return true;
            }
        }
        if let Some(input) = self.streaming_input() {
            return self.streaming_key(&input, keysym);
        }
        let virtual_key = map_key_sym(keysym);
        if virtual_key == 0 {
            return false;
        }

        if !self.view.borrow().composing {
            if virtual_key == VK_BACKSPACE && after_commit {
                self.retract_last_commit();
            }
            if !is_letter(virtual_key) {
                if let Some(card) = &self.card {
                    card.end_run(); // 一轮连续输入以一个交还应用的键结束:累计行清空
                }
                return false;
            }
            if let Some(card) = &self.card {
                card.warm_up(); // 第一次组合:让辅助进程开始连接,不阻塞
            }
            return self.send_key(virtual_key);
        }
        if virtual_key == VK_SPACE {
            return self.send_key(VK_SPACE); // 空格不走 PinyinSelect,走 Gateway 的 SelectKey::Space 路径
        }
        if (FIRST_SELECT_DIGIT..=LAST_SELECT_DIGIT).contains(&virtual_key) {
            let row = virtual_key - FIRST_SELECT_DIGIT;
            if row as usize >= self.view.borrow().page.texts.len() {
                return true; // 该页没有这个候选:数字被吞掉,组合不变
            }
            return self.select_row(row);
        }
        self.send_key(virtual_key)
    }

    fn pick_row(&self, row: i32) {
        if let Some(input) = self.streaming_input() {
            if let Ok(row) = usize::try_from(row) {
                input.pick_row(row);
            }
            return;
        }
        let rows = {
            let view = self.view.borrow();
            if !view.composing {
                return;
            }
            view.page.texts.len()
        };
        if row < 0 || row as usize >= rows {
            return;
        }
        self.select_row(row as u32);
    }

    fn reset_by_application(&self) {
        self.just_committed.set(false);
        if let Some(input) = self.streaming_input() {
            input.reset(); // 取消还没回来的解析请求;Gateway 一侧没有组合要重置
            return;
        }
        if self.view.borrow().composing && self.session.is_open() {
            if let Err(failure) = self.session.client().pinyin_reset(&self.session.id()) {
                self.host.log_warn(&format!("pinshuo: {}", failure.detail));
            }
        }
        self.drop_composition();
    }

    /// 刚上屏就按退格:告诉 Gateway 撤销那次计数。退格本身仍交还应用(它删掉刚上屏的字)。失败只记日志。
    fn retract_last_commit(&self) {
        if !self.session.is_open() {
            return;
        }
        if let Err(failure) = self
            .session
            .client()
            .pinyin_retract_last_commit(&self.session.id())
        {
            self.host.log_warn(&format!("pinshuo: {}", failure.detail));
        }
    }

    fn release_session(&self) {
        self.just_committed.set(false);
        if let Some(input) = self.streaming_input() {
            input.reset();
        } else if self.view.borrow().composing && self.session.is_open() {
            if let Err(failure) = self.session.client().pinyin_reset(&self.session.id()) {
                self.host.log_warn(&format!("pinshuo: {}", failure.detail));
            }
        }
        self.close_events();
        self.session.set_pinyin_composing(false);
        self.lease.reset();
    }

    fn send_key(&self, virtual_key: u32) -> bool {
        self.lease.acquire(); // 先占用再打开
        if !self.session.ensure_open() {
            return false;
        }
        self.ensure_events();
        // 输入上下文只随一次组合的第一个按键发出(决策 0022);组合中的按键不带。
        let context = if self.view.borrow().composing {
            None
        } else {
            self.input_context.borrow().clone()
        };
        if let Some(context) = &context {
            self.host.log_info(&crate::input_context::summary(context));
        }
        match self.session.client().pinyin_key_with_context(
            &self.session.id(),
            virtual_key,
            context,
        ) {
            Ok(reply) => self.apply(reply),
            Err(failure) => {
                self.failed(&failure);
                false
            }
        }
    }

    fn select_row(&self, row: u32) -> bool {
        let snapshot = self.view.borrow().page.snapshot;
        match self
            .session
            .client()
            .pinyin_select(&self.session.id(), row, snapshot)
        {
            Ok(reply) => {
                self.apply(reply);
                true
            }
            Err(failure) => {
                self.failed(&failure);
                false
            }
        }
    }

    fn apply(&self, reply: PinyinReply) -> bool {
        if reply.composition_lost {
            // 组合在 Gateway 上已丢失:清空预编辑和候选。之后用户可以继续输入。
            self.host
                .log_info("pinshuo: composition lost on the gateway; preedit cleared");
            self.drop_composition();
        }
        if reply.outcome == PinyinOutcome::Unhandled {
            return false; // 组合不变,按键交还应用
        }
        let mut committed = String::new();
        if reply.outcome == PinyinOutcome::Committed && !reply.commit_text.is_empty() {
            self.host.commit(&reply.commit_text);
            committed = reply.commit_text.clone();
            self.just_committed.set(true);
        }
        let composing = !reply.preedit.is_empty();
        self.set_composing(composing);
        {
            let mut view = self.view.borrow_mut();
            view.preedit = reply.preedit;
            view.cursor = reply.cursor;
            view.page = if composing && reply.has_page {
                reply.page
            } else {
                CandidatePageView::default()
            };
        }
        self.render(&committed);
        true
    }

    fn failed(&self, failure: &CallResult) {
        self.host.log_warn(&format!(
            "pinshuo: {}; the key goes to the application",
            failure.detail
        ));
        if failure.kind == CallKind::Business
            && failure.error_code == ClientErrorCode::UnknownSession
        {
            self.session.forget(); // Gateway 不再认得这个会话(例如它重启过):下一次按键重新打开
        }
        self.drop_composition();
    }

    fn drop_composition(&self) {
        if let Some(input) = self.streaming_input() {
            if input.composing() {
                input.reset(); // 经 StreamHost 重画;下面的清理是幂等的
            }
        }
        self.set_composing(false);
        {
            let mut view = self.view.borrow_mut();
            view.preedit.clear();
            view.cursor = 0;
            view.page = CandidatePageView::default();
            view.segments.clear();
        }
        self.render("");
    }

    fn set_composing(&self, value: bool) {
        self.view.borrow_mut().composing = value;
        self.session.set_pinyin_composing(value);
    }

    /// `committed`:这次结果上屏的文字(没有就空),交给候选卡片接到累计行。
    fn render(&self, committed: &str) {
        self.session.bump_panel_epoch(); // 面板要重画了:语音的短提示不再有效
        if let Some(card) = &self.card {
            let view = self.view.borrow().clone();
            card.show(&view, committed, self.host.caret_rect());
        }
        self.redraw();
    }

    /// 只按当前状态重画系统界面(辅助进程的显示状态变了)。
    fn redraw(&self) {
        let system_ui = !self.card.as_ref().is_some_and(|card| card.helper_showing());
        let snapshot = {
            let mut view = self.view.borrow_mut();
            view.system_ui = system_ui;
            view.clone()
        };
        self.host.render(&snapshot);
    }

    // -- 拼音事件流 --------------------------------------------------------

    /// 会话打开后开一条拼音事件流(`PinyinEvents`,与语音的 `SessionEvents` 分开),同一会话只开一次;
    /// 事件在后台任务里到达,经主线程投递后在 `handle_pinyin_event` 里处理。
    fn ensure_events(&self) {
        let session_id = self.session.id();
        if self.events.borrow().is_some() && *self.events_session.borrow() == session_id {
            return;
        }
        self.close_events(); // 会话换过:旧流订阅的是不存在的会话
        let id = self.id;
        let post = self.host.main_thread_poster();
        let post_end = post.clone();
        let event_session = session_id.clone();
        let end_session = session_id.clone();
        let stream = PinyinEventStream::start(
            self.session.client().connection(),
            &session_id,
            move |event| {
                let session_id = event_session.clone();
                post(Box::new(move || {
                    with_live(id, |inner| inner.handle_pinyin_event(&session_id, &event))
                }));
            },
            move |ok| {
                if ok {
                    return;
                }
                let session_id = end_session;
                post_end(Box::new(move || {
                    with_live(id, |inner| {
                        if inner.session.id() == session_id {
                            inner.host.log_warn(
                                "pinshuo: PinyinEvents ended; composition loss is reported by the next key",
                            );
                        }
                    })
                }));
            },
        );
        *self.events.borrow_mut() = Some(stream);
        *self.events_session.borrow_mut() = session_id;
    }

    fn close_events(&self) {
        // 先取出再销毁:销毁会等后台任务结束,期间不能持有 RefCell 的借用。
        let stream = self.events.borrow_mut().take();
        drop(stream);
        self.events_session.borrow_mut().clear();
        self.last_event_seq.set(0);
    }

    fn handle_pinyin_event(&self, session_id: &str, event: &PinyinEvent) {
        if self.session.id() != session_id || *self.events_session.borrow() != session_id {
            return;
        }
        if event.seq <= self.last_event_seq.get() {
            return;
        }
        self.last_event_seq.set(event.seq);
        match &event.event {
            Some(PinyinEventKind::CompositionLost(_)) => {
                // Gateway 丢弃了组合(后端断开、重连或不可用):清空预编辑和候选。
                self.host
                    .log_info("pinshuo: composition lost on the gateway; preedit cleared");
                if self.view.borrow().composing {
                    self.drop_composition();
                }
            }
            Some(PinyinEventKind::CandidatesUpdated(update)) => {
                // 候选在后台整合后更新:只在组合中、且比正显示的更新(快照号只增不减)时替换当前页。
                // 预编辑不变;第 1 页的内容也不变,变的是页数、总数和快照号(选词回传新快照)。
                let Some(page) = update.page.as_ref() else {
                    return;
                };
                {
                    let mut view = self.view.borrow_mut();
                    if !view.composing {
                        return;
                    }
                    let page = candidate_page_view(page);
                    if page.snapshot <= view.page.snapshot {
                        return;
                    }
                    view.page = page;
                }
                self.render("");
            }
            Some(PinyinEventKind::SegmentResolved(resolved)) => {
                // 一段的解析结果(流式分段输入):交给状态机,它按修订号和快照号丢弃过期的。
                if let Some(input) = self.streaming_input() {
                    input.resolved(
                        resolved.segment_id,
                        resolved.revision,
                        Resolution {
                            snapshot: resolved.snapshot,
                            texts: resolved.texts.clone(),
                            consumed: resolved.consumed.clone(),
                        },
                    );
                }
            }
            Some(PinyinEventKind::Error(error)) => {
                self.host.log_warn(&format!(
                    "pinshuo: PinyinEvents refused with ClientError code {}",
                    error.code
                ));
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::map_key_sym;

    #[test]
    fn letters_map_to_uppercase_virtual_keys() {
        for (i, lower) in (b'a'..=b'z').enumerate() {
            assert_eq!(
                map_key_sym(lower as u32),
                0x41 + i as u32,
                "{}",
                lower as char
            );
            assert_eq!(
                map_key_sym((lower - 32) as u32),
                0x41 + i as u32,
                "{}",
                (lower - 32) as char
            );
        }
    }

    #[test]
    fn digits_and_the_keypad() {
        for d in b'0'..=b'9' {
            assert_eq!(map_key_sym(d as u32), d as u32);
        }
        for n in 0..=9u32 {
            assert_eq!(map_key_sym(0xffb0 + n), 0x60 + n, "KP_{n}");
        }
        assert_eq!(map_key_sym(0xffaf), 0, "KP_Divide has no virtual key");
        assert_eq!(map_key_sym(0xffba), 0);
    }

    #[test]
    #[rustfmt::skip]
    fn editing_and_navigation_keys() {
        let table = [
            (0x20, 0x20), (0xff08, 0x08), (0xff09, 0x09), (0xff0d, 0x0D), (0xff8d, 0x0D), (0xff1b, 0x1B),
            (0xff55, 0x21), (0xff56, 0x22), (0xff57, 0x23), (0xff50, 0x24), (0xff51, 0x25), (0xff52, 0x26),
            (0xff53, 0x27), (0xff54, 0x28), (0xff63, 0x2D), (0xffff, 0x2E),
        ];
        for (sym, vk) in table {
            assert_eq!(map_key_sym(sym), vk, "keysym {sym:#x}");
        }
    }

    #[test]
    #[rustfmt::skip]
    fn us_layout_punctuation_maps_to_the_oem_keys() {
        let table = [
            (b';', 0xBA), (b'=', 0xBB), (b',', 0xBC), (b'-', 0xBD), (b'.', 0xBE), (b'/', 0xBF),
            (b'`', 0xC0), (b'[', 0xDB), (b'\\', 0xDC), (b']', 0xDD), (b'\'', 0xDE),
        ];
        for (ch, vk) in table {
            assert_eq!(map_key_sym(ch as u32), vk, "{}", ch as char);
        }
    }

    #[test]
    fn keys_without_a_virtual_key_map_to_zero() {
        for sym in [
            0, 0xffbe, /* F1 */
            0xffe5, /* Caps_Lock */
            0xffab, /* KP_Add */
            0xffe1, /* Shift_L */
            0x21,   /* ! */
            0x7e,   /* ~ */
            0x4e00,
        ] {
            assert_eq!(map_key_sym(sym), 0, "keysym {sym:#x}");
        }
    }
}
