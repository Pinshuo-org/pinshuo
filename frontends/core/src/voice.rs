//! 语音输入的状态机,不依赖任何输入法框架(决策 0004)。对应 C++ 的 `voice-controller.*`。
//!
//! 它管:按下、松开、取消;`SessionEvents` 流的开关和事件处理;点按不闪(按下后延迟 [`VOICE_SHOW_DELAY`] 才画浮层);
//! 草稿、最终结果、"没听清"、"语音不可用"等短提示;多引擎的通道视图和选择卡(含选择卡打开时的键盘接管)。
//! 它不管:热键从哪里来、预编辑怎么画、文字怎么上屏、定时器和线程怎么调度。这些由框架适配层经 [`VoiceHost`] 提供。
//! 面板画在哪里(界面辅助进程还是预编辑)由 [`VoiceView`] 决定,控制器只说"此刻面板应是什么"。
//! 它对会话持有一份使用权([`SessionLease`]):语音第一次用到会话时取得,`shutdown` 时放手。
//!
//! # 线程
//! 除 `SessionEvents` 的后台读任务外,所有方法都在框架的主线程上调用(`Rc`、`RefCell`,不是 `Send`)。
//! 后台任务只经 `UiHost::main_thread_poster` 返回的函数把事件交回主线程;闭包里只带控制器的编号,
//! 到了主线程再从线程局部的登记表里找回控制器,控制器销毁后迟到的事件找不到、被丢弃。
//!
//! # 隐私
//! 草稿、最终文字、选择卡文字只放进 `VoiceHost` 的调用和面板内容,日志里只有方法名和状态码。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_config::settings::{Store, VOICE_SUFFIX_BLACKLIST, VOICE_SUFFIX_ENABLED, VOICE_SUFFIX_TEXT};
use pinshuo_config::suffix_override;
use pinshuo_proto::client::session_event::Event;
use pinshuo_proto::client::{
    Capability, ChooseAction, ClientErrorCode, EngineRecord, LaneState, ServiceState, SessionEvent, SpeechChoice, SpeechChoiceItem, SpeechLane,
    SpeechLanes, SpeechPhase,
};
use pinshuo_proto::ui::VoiceOutcome;

use crate::client::SessionEventStream;
use crate::host::{TimerHandle, UiHost};
use crate::session::{GatewaySession, SessionLease};
use crate::speech_engines::read_speech_engine_preference;
use crate::types::{CallKind, CallResult};
use crate::ui_client::UiClient;
use crate::voice_view::{VoiceView, VoiceViewContent};

/// 按下语音键后多久才画"正在聆听"。这之前松开是点按,不画(台阶输入法的 `kTapMaxUs`,同为 150 ms)。
pub const VOICE_SHOW_DELAY: Duration = Duration::from_millis(150);
/// 点按录音键之后多久内再按一次算双击:不录音,重新打开上一次的选择卡。
pub const DOUBLE_TAP_WINDOW: Duration = Duration::from_millis(400);
/// 按住不超过这个时长、并且还没有任何识别内容(草稿、通道文字)就松开,算点按。不看浮层是否已画出:
/// 按下时 `SpeechPress` 要等引擎起来,它阻塞主线程,松开事件排在后面,150 ms 的浮层定时器可能先于它触发。
pub const TAP_MAX_HOLD: Duration = Duration::from_millis(350);
/// 重新打开选择卡后,等 Gateway 把它推来的上限。到点还没来就放弃(收起面板、解除对旧事件的忽略)。
pub const REOPEN_WAIT: Duration = Duration::from_millis(1500);
/// 短提示("没听清"、"语音不可用"……)停留多久。
pub const HINT_DURATION: Duration = Duration::from_millis(1500);
/// 打开 `SessionEvents` 流并等待服务端响应头的上限。
pub const STREAM_READY_TIMEOUT: Duration = Duration::from_millis(500);

const HINT_UNAVAILABLE: &str = "语音不可用";
const HINT_FAILED: &str = "语音识别失败";
const HINT_NO_SPEECH: &str = "没听清";

/// 只在最终上屏时读后缀。文件缺失或不可读时仍照常提交识别结果。
/// 开关先看工具栏"尾"钮写的临时覆盖(运行时目录,登出即清),没有再看设置里的 `voice-suffix-enabled`。
/// 当前程序(`program`,框架拿不到时为 `None`)在 `voice-suffix-blacklist` 里就不追加,压过上面的开关和覆盖。
fn voice_suffix(program: Option<&str>) -> Option<String> {
    let store = Store::from_env().ok()?;
    if let Ok(list) = store.get(&VOICE_SUFFIX_BLACKLIST) {
        if suffix_override::blacklisted(&list.value, program) {
            return None;
        }
    }
    let setting_on = store.get(&VOICE_SUFFIX_ENABLED).ok()?.value == "on";
    let overridden = suffix_override::read_override(suffix_override::override_path().as_deref());
    if !suffix_override::effective(setting_on, overridden) {
        return None;
    }
    let suffix = store.get(&VOICE_SUFFIX_TEXT).ok()?.value;
    (!suffix.is_empty()).then_some(suffix)
}

/// 框架适配层。所有方法都在主线程上被调用(`main_thread_poster` 返回的函数除外,它可以从任意线程调用)。
/// 定时器、回到主线程和日志来自 [`UiHost`],与拼音的适配层共用。
///
/// 一个适配层类型同时实现 `PinyinHost` 和 `VoiceHost` 时两者都有 `commit(&self, &str)`:用 trait 对象
/// (`Rc<dyn PinyinHost>`、`Rc<dyn VoiceHost>`)调用不会歧义。
pub trait VoiceHost: UiHost {
    /// 当前输入上下文里拼音是否有组合。有组合时语音键交还应用(Gateway 也会拒绝:`PINYIN_COMPOSING`)。
    fn pinyin_composing(&self) -> bool;
    /// 在预编辑位置显示一行带下划线的文字,光标在末尾。空文字等于清空。
    fn show_preedit(&self, text: &str);
    /// 清掉语音画出的预编辑(拼音没有组合时才会被调用)。
    fn clear_preedit(&self);
    /// 把识别结果上屏到当前输入框。
    fn commit(&self, text: &str);
    /// 当前输入框所属程序的标识(Wayland 的 app_id、X11 的 WM_CLASS),语音后缀黑名单用。拿不到返回 `None`
    /// (缺省就是拿不到:IBus 的接口不提供)。内容不进日志。
    fn program(&self) -> Option<String> {
        None
    }
}

/// 选择卡打开时用户按下的键的种类,与框架无关。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChoiceKeyKind {
    /// 其余键:打开的选择卡吞掉,不做事。
    #[default]
    Other,
    /// 单独的修饰键(Shift、Ctrl、Alt、Super 等):不吞,交还应用。
    Modifier,
    /// 数字 1 到 9(含小键盘),`digit` 为 1 到 9。
    Digit,
    /// Down、Right、Tab:高亮下一项。
    Next,
    /// Up、Left、Shift+Tab:高亮上一项。
    Previous,
    /// Enter、KP_Enter:确认高亮项。
    Confirm,
    /// Esc:取消语音(`SpeechCancel`)。
    Cancel,
}

/// 选择卡打开时用户按下的键。键值用 X11 keysym(fcitx5 和 IBus 的键值都是它,见 [`choice_key_from_keysym`])。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChoiceKey {
    pub kind: ChoiceKeyKind,
    /// `kind` 为 `Digit` 时是 1 到 9,否则为 0。
    pub digit: i32,
}

// X11 keysym(fcitx5 的 FcitxKey_* 和 IBus 的 IBUS_KEY_* 与它同值)。
const KEY_DIGIT_1: u32 = 0x31;
const KEY_DIGIT_9: u32 = 0x39;
const KEY_LEFT: u32 = 0xff51;
const KEY_UP: u32 = 0xff52;
const KEY_RIGHT: u32 = 0xff53;
const KEY_DOWN: u32 = 0xff54;
const KEY_ESCAPE: u32 = 0xff1b;
const KEY_TAB: u32 = 0xff09;
const KEY_ISO_LEFT_TAB: u32 = 0xfe20;
const KEY_RETURN: u32 = 0xff0d;
const KEY_KP_ENTER: u32 = 0xff8d;
const KEY_KP_1: u32 = 0xffb1;
const KEY_KP_9: u32 = 0xffb9;
const KEY_SHIFT_L: u32 = 0xffe1;
const KEY_HYPER_R: u32 = 0xffee;
const KEY_ISO_LEVEL3_SHIFT: u32 = 0xfe03;

fn is_modifier_keysym(sym: u32) -> bool {
    (KEY_SHIFT_L..=KEY_HYPER_R).contains(&sym) || sym == KEY_ISO_LEVEL3_SHIFT
}

/// 把一个按键(keysym、是否按着 Shift、是否按着 Ctrl/Alt/Super)翻译成 [`ChoiceKey`]。
/// 带 Ctrl/Alt/Super 的数字和方向键按 `Other` 处理。
pub fn choice_key_from_keysym(sym: u32, shift: bool, chord: bool) -> ChoiceKey {
    let mut key = ChoiceKey::default();
    if is_modifier_keysym(sym) {
        key.kind = ChoiceKeyKind::Modifier;
        return key;
    }
    if chord {
        return key; // Ctrl、Alt、Super 组合键:吞掉,不当作选择
    }
    if (KEY_DIGIT_1..=KEY_DIGIT_9).contains(&sym) {
        key.kind = ChoiceKeyKind::Digit;
        key.digit = (sym - KEY_DIGIT_1) as i32 + 1;
    } else if (KEY_KP_1..=KEY_KP_9).contains(&sym) {
        key.kind = ChoiceKeyKind::Digit;
        key.digit = (sym - KEY_KP_1) as i32 + 1;
    } else if sym == KEY_DOWN || sym == KEY_RIGHT {
        key.kind = ChoiceKeyKind::Next;
    } else if sym == KEY_UP || sym == KEY_LEFT {
        key.kind = ChoiceKeyKind::Previous;
    } else if sym == KEY_TAB {
        key.kind = if shift { ChoiceKeyKind::Previous } else { ChoiceKeyKind::Next };
    } else if sym == KEY_ISO_LEFT_TAB {
        key.kind = ChoiceKeyKind::Previous;
    } else if sym == KEY_RETURN || sym == KEY_KP_ENTER {
        key.kind = ChoiceKeyKind::Confirm;
    } else if sym == KEY_ESCAPE {
        key.kind = ChoiceKeyKind::Cancel;
    }
    key
}

// ---------------------------------------------------------------------------
// 预编辑里的文字
// ---------------------------------------------------------------------------

/// 界面和预编辑里引擎的显示名。不认识的引擎原样显示它的标识。
fn engine_label(id: &str) -> String {
    match id {
        "doubao" => "豆包".to_string(),
        "xunfei" => "讯飞".to_string(),
        other => other.to_string(),
    }
}

/// 一项里说出这种文字的所有引擎,用 `+` 连起来。
fn item_engines(item: &SpeechChoiceItem) -> String {
    item.engine_ids.iter().map(|id| engine_label(id)).collect::<Vec<_>>().join("+")
}

/// 预编辑里的选择行:`1 豆包:你好  [2 讯飞:你号]`,高亮项用方括号括起来。
fn choice_line(choice: &SpeechChoice) -> String {
    let mut line = String::new();
    for (i, item) in choice.items.iter().enumerate() {
        let mut entry = format!("{} {}:{}", i + 1, item_engines(item), item.text);
        if i as u32 == choice.highlight {
            entry = format!("[{entry}]");
        }
        if !line.is_empty() {
            line.push_str("  ");
        }
        line.push_str(&entry);
    }
    if choice.differences > 0 {
        line.push_str(&format!("  ({} 处不同)", choice.differences));
    }
    line
}

/// 预编辑里的通道行:`豆包:你好  讯飞:没听清`。没有文字的通道显示它的状态。
fn lane_line(lanes: &[SpeechLane]) -> String {
    let mut line = String::new();
    for lane in lanes {
        let word = if !lane.text.is_empty() {
            lane.text.clone()
        } else if lane.state == LaneState::NoSpeech as i32 {
            "没听清".to_string()
        } else if lane.state == LaneState::Failed as i32 {
            "失败".to_string()
        } else {
            "…".to_string()
        };
        if !line.is_empty() {
            line.push_str("  ");
        }
        line.push_str(&format!("{}:{}", engine_label(&lane.engine_id), word));
    }
    line
}

// ---------------------------------------------------------------------------
// 回到主线程的登记表(与 `pinyin` 同样的做法)
// ---------------------------------------------------------------------------

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static LIVE: RefCell<HashMap<u64, Weak<Inner>>> = RefCell::new(HashMap::new());
}

fn with_live(id: u64, f: impl FnOnce(&Rc<Inner>)) {
    let inner = LIVE.with(|live| live.borrow().get(&id).and_then(Weak::upgrade));
    if let Some(inner) = inner {
        f(&inner);
    }
}

fn unknown_session(res: &CallResult) -> bool {
    res.kind == CallKind::Business && res.error_code == ClientErrorCode::UnknownSession
}

struct Inner {
    id: u64,
    weak: Weak<Inner>,
    session: Rc<GatewaySession>,
    host: Rc<dyn VoiceHost>,
    /// 语音面板画在哪里。
    view: VoiceView,
    lease: SessionLease,

    key_down: Cell<bool>,
    active: Cell<bool>,
    /// 浮层是否已经画出。按下后延迟 [`VOICE_SHOW_DELAY`] 才画:这之前松开是点按(右 Alt 平时是菜单和组合键的修饰键)。
    /// Gateway 推来的阶段事件也受它控制。出现草稿(真的有人说话)时也置位。
    shown: Cell<bool>,
    /// 按下语音键但 `SpeechPress` 失败(键已交还应用):按住期间不再因自动重复反复重试;松开时清除。
    fail_down: Cell<bool>,
    /// 短提示正在显示。显示期间 ENDED 不清面板,由 `hint_timer` 到时清除。
    hint_active: Cell<bool>,
    /// 画短提示时 `GatewaySession::panel_epoch()` 的值。
    hint_epoch: Cell<u64>,
    /// 仅在内存中显示,绝不写入日志。
    draft: RefCell<String>,
    /// 最近一次录音电平(0 到 1),一段语音结束时归零。
    level: Cell<f32>,
    /// 多引擎(决策 0007)。单引擎时两者都为空。
    lanes: RefCell<Vec<SpeechLane>>,
    /// 选中率条的数据(`SpeechLanes.record` / `SpeechChoice.record` 里最近一次带来的)。只有次数,没有文字。
    record: RefCell<Vec<EngineRecord>>,
    /// 打开的选择卡(高亮、倒计时随 Gateway 的回推更新)。
    choice: RefCell<Option<SpeechChoice>>,
    /// 本会话见过的最大 `choice_id`;更小的是旧选择,忽略。
    last_choice_id: Cell<u64>,
    /// 已发 CONFIRM,等 Gateway 推 `SpeechFinal`;这段时间键只吞掉。
    choice_pending: Cell<bool>,
    /// 已发 PICK_LANE,等 Gateway 推 `SpeechFinal`;这段时间语音键的抬起只吞掉,不再发 `SpeechRelease`。
    lane_pending: Cell<bool>,
    last_event_seq: Cell<u64>,
    /// 这一次按住是什么时候开始的(`SpeechPress` 成功之后)。
    pressed_at: Cell<Option<Instant>>,
    /// 最近一次点按(按住不超过 [`TAP_MAX_HOLD`] 且没有识别内容)松开的时刻;窗口 [`DOUBLE_TAP_WINDOW`] 内再按一次就是双击。
    last_tap: Cell<Option<Instant>>,
    /// 已让 Gateway 重新打开选择卡,还没等到它的 `SpeechChoice`。这段时间里到达的事件都来自被它结束的那一段(点按开的),
    /// 除能力状态外一律忽略,免得迟到的 ENDED、无语音把刚要出现的选择卡收掉。
    awaiting_reopen: Cell<bool>,
    /// 当前事件流属于哪个会话。会话 id 变了(别处遗忘或重开了会话)时旧流作废,重新打开。
    stream_session_id: RefCell<String>,
    stream: RefCell<Option<SessionEventStream>>,
    /// 延迟画浮层 / 延迟画"语音不可用"。
    timer: RefCell<Option<TimerHandle>>,
    /// 短提示到时清除。
    hint_timer: RefCell<Option<TimerHandle>>,
    /// 重新打开选择卡等不到时的兜底。
    reopen_timer: RefCell<Option<TimerHandle>>,
}

/// 语音输入控制器。每个输入上下文一个,与同一输入上下文的拼音控制器共用 [`GatewaySession`]。
pub struct VoiceController {
    inner: Rc<Inner>,
}

impl VoiceController {
    /// `ui` 不为空时,语音面板优先画在界面辅助进程里([`VoiceView`]);辅助进程不可用时画在预编辑里,与 `ui` 为空一样。
    pub fn new(session: Rc<GatewaySession>, host: Rc<dyn VoiceHost>, ui: Option<Arc<UiClient>>) -> VoiceController {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let inner = Rc::new_cyclic(|weak: &Weak<Inner>| {
            let on_cancel = weak.clone();
            let on_pick = weak.clone();
            let on_lane = weak.clone();
            let view = VoiceView::new(
                host.clone(),
                ui,
                move || {
                    // 面板上的取消(鼠标):和按 Esc 一样取消语音。只在语音进行中有意义。
                    if let Some(inner) = on_cancel.upgrade() {
                        if inner.active.get() {
                            inner.cancel();
                        }
                    }
                },
                move |index| {
                    if let Some(inner) = on_pick.upgrade() {
                        inner.pick_choice(index);
                    }
                },
                move |index| {
                    if let Some(inner) = on_lane.upgrade() {
                        inner.pick_lane(index);
                    }
                },
            );
            Inner {
                id,
                weak: weak.clone(),
                lease: SessionLease::new(session.clone()),
                session,
                host,
                view,
                key_down: Cell::new(false),
                active: Cell::new(false),
                shown: Cell::new(false),
                fail_down: Cell::new(false),
                hint_active: Cell::new(false),
                hint_epoch: Cell::new(0),
                draft: RefCell::new(String::new()),
                level: Cell::new(0.0),
                lanes: RefCell::new(Vec::new()),
                record: RefCell::new(Vec::new()),
                choice: RefCell::new(None),
                last_choice_id: Cell::new(0),
                choice_pending: Cell::new(false),
                lane_pending: Cell::new(false),
                last_event_seq: Cell::new(0),
                pressed_at: Cell::new(None),
                last_tap: Cell::new(None),
                awaiting_reopen: Cell::new(false),
                stream_session_id: RefCell::new(String::new()),
                stream: RefCell::new(None),
                timer: RefCell::new(None),
                hint_timer: RefCell::new(None),
                reopen_timer: RefCell::new(None),
            }
        });
        LIVE.with(|live| live.borrow_mut().insert(id, Rc::downgrade(&inner)));
        VoiceController { inner }
    }

    /// 语音热键按下(适配层已经确认修饰键合适)。返回是否消费了这个键;为假时键交还应用。
    pub fn pressed(&self) -> bool {
        self.inner.pressed()
    }

    /// 语音热键松开。返回是否消费了这个抬起;为假时抬起交还应用。
    pub fn released(&self) -> bool {
        self.inner.released()
    }

    /// 识别期间用户按了取消键(Esc)。有会话时发 `SpeechCancel` 并清掉语音界面,返回 `true`;没有会话返回 `false`。
    pub fn cancel(&self) -> bool {
        self.inner.cancel()
    }

    /// 多引擎选择卡是否打开。打开时键盘归语音:见 [`VoiceController::handle_choice_key`]。
    pub fn choice_active(&self) -> bool {
        self.inner.choice.borrow().is_some()
    }

    /// 选择卡打开时的一次按键。返回是否消费(吞掉)这个键;`Modifier` 返回假(交还应用),其余返回真。
    /// 数字选中该项并确认;`Next`/`Previous` 移动高亮(本地立即变,同时发 `SpeechChoose` MOVE);`Confirm` 确认高亮项;
    /// `Cancel` 走 [`cancel`](Self::cancel)(`SpeechCancel`,不上屏)。确认之后直到 `SpeechFinal` 到达之前,其余键都只吞掉。
    pub fn handle_choice_key(&self, key: ChoiceKey) -> bool {
        self.inner.handle_choice_key(key)
    }

    /// 鼠标点了选择卡的第 `index` 项(0 起)。等同于按下对应数字键。界面的 `ChoicePicked` 经它进来。
    pub fn pick_choice(&self, index: u32) {
        self.inner.pick_choice(index);
    }

    /// 识别还在进行时(选择卡出现之前),鼠标点了对比面板的第 `index` 路通道(0 起,与通道视图同序)。
    /// 立即选用这一路此刻的文字:发 `SpeechChoose`(PICK_LANE),Gateway 停掉其余通道、推 `SpeechFinal` 上屏。界面的 `LanePicked` 经它进来。
    /// 这一路还没有文字时什么也不做。
    pub fn pick_lane(&self, index: u32) {
        self.inner.pick_lane(index);
    }

    /// 应用重置了输入框:若在语音中则取消语音。
    pub fn reset_by_application(&self) {
        self.inner.reset_by_application();
    }

    /// 所在的输入法成为/不再是当前输入法(只有语音的引擎用;有拼音时由 `PinyinController` 管):
    /// 悬浮工具栏随之显示或收起。无辅助进程时什么也不做。
    pub fn set_engine_active(&self, active: bool) {
        self.inner.view.set_toolbar_active(active);
    }

    /// 请求界面辅助进程打开设置面板(`page` 空表示上次的或第一页)。
    pub fn open_settings(&self, page: &str) {
        self.inner.view.open_settings(page);
    }

    /// 失焦或销毁:停掉事件流和定时器,清掉所有语音状态,放手会话(最后一个使用者放手时会话关闭)。不画任何界面。
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    /// 语音段进行中(按住、等待识别或等待结果)。同一个值镜像在 `GatewaySession::voice_active()`,拼音一侧读它。
    pub fn active(&self) -> bool {
        self.inner.active.get()
    }

    /// 辅助进程此刻在显示语音面板,并且预编辑已收起(测试和诊断用)。
    pub fn helper_showing(&self) -> bool {
        self.inner.view.helper_showing()
    }
}

impl Drop for VoiceController {
    fn drop(&mut self) {
        self.inner.shutdown();
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        LIVE.with(|live| {
            if let Ok(mut live) = live.try_borrow_mut() {
                live.remove(&self.id);
            }
        });
    }
}

impl Inner {
    fn warn(&self, res: &CallResult) {
        self.host.log_warn(&format!("pinshuo: {}", res.detail));
    }

    fn pinyin_composing(&self) -> bool {
        self.host.pinyin_composing()
    }

    fn pressed(&self) -> bool {
        if self.key_down.get() {
            return true; // 自动重复:吞掉
        }
        if self.fail_down.get() {
            return false; // 失败后仍按住:自动重复不再重试,也不再多等一次超时
        }
        if self.pinyin_composing() {
            return false;
        }
        // 双击:不录音,重新打开上一次的选择卡。点按那一下已经开了一段语音(按下就录),Gateway 在重新打开时把它结束。
        if self.double_tap() && self.reopen_choice() {
            return true;
        }
        if self.active.get() {
            return true;
        }
        if self.start() {
            return true;
        }
        // SpeechPress 没成功,键交还应用。按住超过 VOICE_SHOW_DELAY 才提示,点按(打大写)不打扰。
        self.fail_down.set(true);
        let weak = self.weak.clone();
        self.schedule_timer(Box::new(move || {
            if let Some(inner) = weak.upgrade() {
                if inner.fail_down.get() && !inner.pinyin_composing() {
                    inner.show_hint(HINT_UNAVAILABLE);
                }
            }
        }));
        false
    }

    fn released(&self) -> bool {
        if self.fail_down.get() {
            // SpeechPress 没成功,键早已交还应用:松开时只清按住标记,不要再吞它的抬起。
            self.fail_down.set(false);
            self.reset_timer();
            return false;
        }
        if !self.key_down.get() {
            return false;
        }
        self.key_down.set(false);
        self.reset_timer(); // 延迟浮层还没到点就松开:点按,永远不画
        let held = self.pressed_at.take().map(|at| at.elapsed());
        let spoke = !self.draft.borrow().is_empty() || self.lanes.borrow().iter().any(|lane| !lane.text.is_empty());
        let tap = !spoke && held.is_some_and(|held| held <= TAP_MAX_HOLD);
        self.last_tap.set(if tap { Some(Instant::now()) } else { None });
        if !self.active.get() || !self.session.is_open() {
            return true;
        }
        if self.lane_pending.get() {
            return true; // 按住时点了一路通道:这一段已经由点选结束,松键不再发 SpeechRelease,只吞掉抬起
        }
        if let Err(res) = self.session.client().speech_release(&self.session.id()) {
            self.warn(&res);
            if unknown_session(&res) {
                self.close_event_stream();
                self.session.forget();
            }
            let shown = self.shown.get();
            self.end_local();
            self.end_without_result_shown(shown, HINT_UNAVAILABLE);
            return true;
        }
        // 点按(浮层还没画出):不画"正在识别",等 Gateway 回无语音。
        if !self.pinyin_composing() && self.shown.get() {
            self.render_ui(false, true);
        }
        true
    }

    fn cancel(&self) -> bool {
        if !self.session.is_open() {
            return false;
        }
        if let Err(res) = self.session.client().speech_cancel(&self.session.id()) {
            self.warn(&res);
        }
        self.stop_awaiting_reopen();
        self.end_local();
        self.clear_panel(true);
        true
    }

    fn reset_by_application(&self) {
        if !self.active.get() || !self.session.is_open() {
            return;
        }
        if let Err(res) = self.session.client().speech_cancel(&self.session.id()) {
            self.warn(&res);
        }
        self.end_local();
    }

    fn shutdown(&self) {
        self.close_event_stream();
        self.key_down.set(false);
        self.set_active(false);
        self.shown.set(false);
        self.fail_down.set(false);
        self.hint_active.set(false);
        self.last_tap.set(None);
        self.pressed_at.set(None);
        self.stop_awaiting_reopen();
        self.reset_timer();
        self.reset_hint_timer();
        self.draft.borrow_mut().clear();
        self.clear_choice();
        self.view.dismiss(); // 辅助进程的面板收起;预编辑不碰(应用自己会处理)
        self.lease.reset(); // 最后一个使用者放手时,会话在这里关闭
    }

    fn set_active(&self, active: bool) {
        self.active.set(active);
        self.session.set_voice_active(active);
    }

    fn reset_timer(&self) {
        let old = self.timer.borrow_mut().take();
        drop(old);
    }

    fn reset_hint_timer(&self) {
        let old = self.hint_timer.borrow_mut().take();
        drop(old);
    }

    fn schedule_timer(&self, action: Box<dyn FnOnce()>) {
        let timer = self.host.start_timer(VOICE_SHOW_DELAY, action);
        let old = self.timer.borrow_mut().replace(timer);
        drop(old);
    }

    /// 短提示是否仍然有效:拼音重画过面板(面板版本变了)就失效。
    fn hint_shown(&self) -> bool {
        if self.hint_active.get() && self.hint_epoch.get() != self.session.panel_epoch() {
            // 拼音重画过面板,提示已经不在了:预编辑归拼音,辅助进程里的提示面板要收起。
            self.hint_active.set(false);
            self.view.dismiss();
        }
        self.hint_active.get()
    }

    /// 清掉语音面板(辅助进程的和预编辑里的),同时让短提示失效。
    fn clear_panel(&self, immediate: bool) {
        self.hint_active.set(false);
        self.view.clear(immediate);
    }

    fn start(&self) -> bool {
        self.view.warm_up(); // 第一次激活时拉起辅助进程;后台连接,不等它
        self.lease.acquire(); // 先占用再打开:之后即使拼音一侧放手,会话也不会在语音脚下关闭
        if !self.session.ensure_open() || !self.ensure_event_stream() {
            return false;
        }
        // 引擎偏好每次按下都重读,设置改了下一次按下就生效。
        let engines = read_speech_engine_preference();
        let mut result = self.session.client().speech_press(&self.session.id(), &engines);
        if matches!(&result, Err(res) if unknown_session(res)) {
            self.close_event_stream();
            self.session.forget();
            if !self.session.ensure_open() || !self.ensure_event_stream() {
                return false;
            }
            result = self.session.client().speech_press(&self.session.id(), &engines);
        }
        if let Err(res) = result {
            self.warn(&res);
            return false;
        }
        self.key_down.set(true);
        self.pressed_at.set(Some(Instant::now()));
        self.set_active(true);
        self.shown.set(false);
        self.stop_awaiting_reopen();
        self.draft.borrow_mut().clear();
        // 录音马上开始(SpeechPress 已发出),但浮层延迟 VOICE_SHOW_DELAY:期间松开就是点按,不闪。
        let weak = self.weak.clone();
        self.schedule_timer(Box::new(move || {
            let Some(inner) = weak.upgrade() else { return };
            if !inner.active.get() || !inner.key_down.get() || inner.pinyin_composing() {
                return;
            }
            inner.shown.set(true);
            inner.render_ui(true, false);
        }));
        true
    }

    /// 这一次按下是不是双击的第二下:上一次点按在窗口内。每次按下只算一次。有没有上一次的选择卡由 Gateway 说了算。
    fn double_tap(&self) -> bool {
        let Some(tapped) = self.last_tap.take() else { return false };
        tapped.elapsed() <= DOUBLE_TAP_WINDOW
    }

    /// 请 Gateway 重新打开上一次的选择卡。成功返回真:键被消费,不录音;之后选择卡经事件流到达,键盘归它。
    /// 失败(没有可打开的、会话不认识、调用出错)返回假,按下照常处理。
    fn reopen_choice(&self) -> bool {
        self.lease.acquire();
        if !self.session.ensure_open() || !self.ensure_event_stream() {
            return false;
        }
        self.host.log_info("pinshuo: double tap, asking for the previous choice");
        if let Err(res) = self.session.client().speech_reopen_choice(&self.session.id()) {
            if res.kind == CallKind::Business && res.error_code == ClientErrorCode::NoPreviousChoice {
                // 上一次的结果一致、没有选择卡,或会话是新的:按普通按下处理。
                self.host.log_info("pinshuo: no previous choice to reopen");
            } else {
                self.warn(&res);
                if unknown_session(&res) {
                    self.close_event_stream();
                    self.session.forget();
                }
            }
            return false;
        }
        // 点按开的那一段在 Gateway 已经结束:本地的残留也清掉,再等选择卡。键没有按住,放下"按住"标记(见 `handle_choice`)。
        self.end_local();
        self.hint_active.set(false);
        self.set_active(true);
        self.awaiting_reopen.set(true);
        let weak = self.weak.clone();
        let timer = self.host.start_timer(
            REOPEN_WAIT,
            Box::new(move || {
                let Some(inner) = weak.upgrade() else { return };
                if !inner.awaiting_reopen.get() {
                    return;
                }
                inner.awaiting_reopen.set(false);
                if inner.choice.borrow().is_none() {
                    inner.end_local();
                    inner.clear_panel(false);
                }
            }),
        );
        let old = self.reopen_timer.borrow_mut().replace(timer);
        drop(old);
        true
    }

    fn stop_awaiting_reopen(&self) {
        self.awaiting_reopen.set(false);
        let old = self.reopen_timer.borrow_mut().take();
        drop(old);
    }

    fn ensure_event_stream(&self) -> bool {
        if self.stream.borrow().is_some() && *self.stream_session_id.borrow() == self.session.id() {
            return true;
        }
        self.close_event_stream(); // 会话已经换过:旧流订阅的是不存在的会话,作废
        let session_id = self.session.id();
        let post = self.host.main_thread_poster();
        let id = self.id;
        let event_post = post.clone();
        let event_session = session_id.clone();
        let end_session = session_id.clone();
        let stream = SessionEventStream::start(
            self.session.client().connection(),
            &session_id,
            move |event: SessionEvent| {
                let session_id = event_session.clone();
                event_post(Box::new(move || with_live(id, |inner| inner.handle_event(&session_id, &event))));
            },
            move |ok: bool| {
                post(Box::new(move || with_live(id, |inner| inner.handle_stream_ended(&end_session, ok))));
            },
        );
        if !stream.wait_ready(STREAM_READY_TIMEOUT) {
            self.host.log_warn("pinshuo: SessionEvents failed to become ready");
            stream.stop();
            return false;
        }
        *self.stream.borrow_mut() = Some(stream);
        *self.stream_session_id.borrow_mut() = session_id;
        true
    }

    fn close_event_stream(&self) {
        let stream = self.stream.borrow_mut().take();
        drop(stream);
        self.stream_session_id.borrow_mut().clear();
        self.last_event_seq.set(0);
        self.last_choice_id.set(0); // choice_id 按会话计数:会话换了,旧的编号不再适用
    }

    fn clear_choice(&self) {
        *self.choice.borrow_mut() = None;
        self.lanes.borrow_mut().clear();
        self.record.borrow_mut().clear();
        self.choice_pending.set(false);
    }

    fn handle_event(&self, session_id: &str, event: &SessionEvent) {
        if self.session.id() != session_id {
            return;
        }
        if event.seq <= self.last_event_seq.get() {
            return;
        }
        self.last_event_seq.set(event.seq);

        let Some(body) = &event.event else { return };
        if self.awaiting_reopen.get() && !matches!(body, Event::Status(_) | Event::SpeechChoice(_)) {
            return; // 被重新打开结束的那一段的迟到事件
        }
        match body {
            Event::Status(status) => {
                let capability = Capability::try_from(status.capability).map(|c| c.as_str_name()).unwrap_or("?");
                let state = ServiceState::try_from(status.state).map(|s| s.as_str_name()).unwrap_or("?");
                self.host.log_info(&format!("pinshuo: capability {capability}={state}"));
            }
            Event::SpeechPhase(phase) => match SpeechPhase::try_from(*phase) {
                Ok(SpeechPhase::Listening) => {
                    self.set_active(true);
                    // 浮层是否画由延迟定时器决定:点按时这个事件不能让它闪出来。
                    if !self.pinyin_composing() && self.shown.get() {
                        self.render_ui(true, false);
                    }
                }
                Ok(SpeechPhase::Recognizing) => {
                    self.set_active(true);
                    if !self.pinyin_composing() && self.shown.get() {
                        self.render_ui(false, true);
                    }
                }
                Ok(SpeechPhase::Ended) => {
                    self.end_local();
                    // 刚给出的短提示("没听清"等)留着,由 hint_timer 清除。
                    if !self.pinyin_composing() && !self.hint_shown() {
                        self.clear_panel(false);
                    }
                }
                _ => {}
            },
            Event::Draft(draft) => {
                if self.active.get() && !self.pinyin_composing() {
                    *self.draft.borrow_mut() = draft.text.clone();
                    self.shown.set(true); // 真的有人在说话,不再等延迟
                    self.reset_timer();
                    self.render_ui(false, !self.key_down.get());
                }
            }
            Event::SpeechLevel(level) => {
                // 只在按住、浮层已画出时更新音量条;没有这类事件(后端不能提供)就一直是 0。
                if self.active.get() && self.key_down.get() && self.shown.get() && !self.pinyin_composing() {
                    self.level.set(level.level);
                    self.view.set_level(level.level);
                }
            }
            Event::FinalResult(result) => {
                self.clear_choice(); // 选择的结果已经给出(SpeechFinal),选择卡到此结束
                let last_draft = std::mem::take(&mut *self.draft.borrow_mut());
                if !self.pinyin_composing() {
                    self.hint_active.set(false);
                    self.view.finish(&last_draft, &result.text);
                }
                if !result.text.is_empty() {
                    match voice_suffix(self.host.program().as_deref()) {
                        Some(suffix) if !result.text.trim().is_empty() => self.host.commit(&format!("{}（{suffix}）", result.text)),
                        _ => self.host.commit(&result.text),
                    }
                }
            }
            Event::NoSpeech(_) => {
                self.draft.borrow_mut().clear();
                self.clear_choice();
                self.end_without_result_shown(self.shown.get(), HINT_NO_SPEECH);
            }
            Event::SpeechError(error) => {
                self.host.log_warn(&format!("pinshuo: speech error code {}", error.code));
                self.draft.borrow_mut().clear();
                self.clear_choice();
                if error.code == ClientErrorCode::UnknownSession as i32 {
                    self.close_event_stream();
                    self.session.forget();
                }
                if !self.pinyin_composing() {
                    // 出错总是要让人知道(点按时 Gateway 报无语音而不是错误,所以不会打扰打大写)。
                    let unavailable = error.code == ClientErrorCode::CapabilityUnavailable as i32;
                    self.show_hint(if unavailable { HINT_UNAVAILABLE } else { HINT_FAILED });
                }
            }
            Event::SpeechLanes(lanes) => self.handle_lanes(lanes),
            Event::SpeechChoice(choice) => {
                self.stop_awaiting_reopen();
                self.handle_choice(choice);
            }
        }
    }

    fn handle_stream_ended(&self, session_id: &str, ok: bool) {
        if self.session.id() != session_id {
            return;
        }
        if !ok {
            self.host.log_warn("pinshuo: SessionEvents ended abnormally");
        }
        self.close_event_stream();
        if self.active.get() {
            let shown = self.shown.get();
            self.end_local();
            self.end_without_result_shown(shown, HINT_UNAVAILABLE);
        }
    }

    /// 多引擎:至少两条通道时才是多引擎视图(单引擎的 `SpeechLanes` 不改变任何显示)。
    fn multi_lanes(&self) -> bool {
        self.lanes.borrow().len() >= 2
    }

    fn render_ui(&self, listening: bool, recognizing: bool) {
        let mut shown = self.draft.borrow().clone();
        if shown.is_empty() {
            if listening {
                shown = "正在聆听...".to_string();
            } else if recognizing {
                shown = "正在识别...".to_string();
            }
        }
        // 预编辑里的退回文字:选择卡优先,其次通道,最后才是草稿或指示。
        if let Some(choice) = &*self.choice.borrow() {
            shown = choice_line(choice);
        } else if self.multi_lanes() {
            shown = lane_line(&self.lanes.borrow());
        }
        self.show_panel(if recognizing { SpeechPhase::Recognizing } else { SpeechPhase::Listening }, shown);
    }

    fn show_panel(&self, phase: SpeechPhase, text: String) {
        let mut content = VoiceViewContent {
            phase,
            draft: self.draft.borrow().clone(),
            level: if phase == SpeechPhase::Listening { self.level.get() } else { 0.0 },
            text,
            ..Default::default()
        };
        // 选择卡取代通道视图:打开时只给选择卡。
        if let Some(choice) = &*self.choice.borrow() {
            content.choice = Some(choice.clone());
            content.record = self.record.borrow().clone();
        } else if self.multi_lanes() {
            content.lanes = self.lanes.borrow().clone();
            content.record = self.record.borrow().clone();
        }
        self.view.show(&content);
    }

    fn end_local(&self) {
        self.lane_pending.set(false);
        self.key_down.set(false);
        self.set_active(false);
        self.shown.set(false);
        self.draft.borrow_mut().clear();
        self.level.set(0.0);
        self.reset_timer();
        self.clear_choice();
    }

    fn handle_lanes(&self, lanes: &SpeechLanes) {
        // 选择卡打开时通道已经定了,之后的通道快照不再改变画面;不在语音中的快照(迟到)也忽略。
        if !self.active.get() || self.choice.borrow().is_some() {
            return;
        }
        *self.lanes.borrow_mut() = lanes.lanes.clone();
        *self.record.borrow_mut() = lanes.record.clone();
        if self.pinyin_composing() {
            return;
        }
        self.shown.set(true); // 真的有人在说话(通道有文字或状态变化),不再等延迟
        self.reset_timer();
        self.render_ui(self.key_down.get(), !self.key_down.get());
    }

    fn handle_choice(&self, choice: &SpeechChoice) {
        if !self.active.get() || choice.items.is_empty() {
            return;
        }
        // 每次出现选择递增;更小的是旧选择,忽略。相同编号时只接受仍然打开、尚未确认的选择的更新(高亮、倒计时的回推)。
        if choice.choice_id < self.last_choice_id.get() {
            return;
        }
        if choice.choice_id == self.last_choice_id.get() && (self.choice.borrow().is_none() || self.choice_pending.get()) {
            return;
        }
        self.last_choice_id.set(choice.choice_id);
        *self.choice.borrow_mut() = Some(choice.clone());
        if !choice.record.is_empty() {
            *self.record.borrow_mut() = choice.record.clone(); // 没带就沿用通道快照的
        }
        self.choice_pending.set(false);
        // 选择可能在语音键还按着的时候出现(Gateway 在通道全部结束后推来)。之后键盘归选择卡,语音键的抬起不再送到
        // pressed/released,所以这里先放下"按住"标记:否则下一次按下会被当成自动重复。
        self.key_down.set(false);
        self.shown.set(true);
        self.reset_timer();
        if !self.pinyin_composing() {
            self.render_ui(false, true);
        }
    }

    fn handle_choice_key(&self, key: ChoiceKey) -> bool {
        let (count, highlight) = match &*self.choice.borrow() {
            Some(choice) if key.kind != ChoiceKeyKind::Modifier => (choice.items.len() as u32, choice.highlight),
            _ => return false,
        };
        match key.kind {
            ChoiceKeyKind::Digit => {
                if key.digit >= 1 && key.digit as u32 <= count {
                    self.confirm_choice(key.digit as u32 - 1);
                }
            }
            ChoiceKeyKind::Next => {
                if count > 0 {
                    self.move_highlight((highlight + 1) % count);
                }
            }
            ChoiceKeyKind::Previous => {
                if count > 0 {
                    self.move_highlight((highlight + count - 1) % count);
                }
            }
            ChoiceKeyKind::Confirm => self.confirm_choice(highlight),
            ChoiceKeyKind::Cancel => {
                self.cancel();
            }
            ChoiceKeyKind::Other | ChoiceKeyKind::Modifier => {} // 其余键吞掉,什么也不做
        }
        true
    }

    fn pick_choice(&self, index: u32) {
        if self.choice.borrow().is_none() || self.choice_pending.get() {
            return;
        }
        self.confirm_choice(index);
    }

    fn pick_lane(&self, index: u32) {
        if !self.active.get() || self.choice.borrow().is_some() || self.lane_pending.get() {
            return;
        }
        let engine_id = match self.lanes.borrow().get(index as usize) {
            Some(lane) if !lane.text.trim().is_empty() => lane.engine_id.clone(),
            _ => return,
        };
        self.lane_pending.set(true);
        match self.session.client().speech_pick_lane(&self.session.id(), &engine_id) {
            Ok(()) => {} // 之后 Gateway 推 SpeechFinal,由它结束
            Err(res) => {
                self.warn(&res);
                self.lane_pending.set(false);
                if unknown_session(&res) {
                    // 这一段已经结束(或会话不认识了):与其余语音调用同样处理,面板直接收起。
                    self.close_event_stream();
                    self.session.forget();
                    self.end_local();
                    self.clear_panel(false);
                }
            }
        }
    }

    fn choice_len(&self) -> Option<u32> {
        self.choice.borrow().as_ref().map(|choice| choice.items.len() as u32)
    }

    fn move_highlight(&self, index: u32) {
        match self.choice_len() {
            Some(len) if !self.choice_pending.get() && index < len => {}
            _ => return,
        }
        // 本地立即移动高亮、停止倒计时;Gateway 随后推来的 SpeechChoice 会确认这一状态。
        if let Some(choice) = self.choice.borrow_mut().as_mut() {
            choice.highlight = index;
            choice.countdown_ms = 0;
        }
        self.send_choose(ChooseAction::Move, index);
        if self.choice.borrow().is_some() {
            self.render_ui(false, true); // 选择已结束时 send_choose 已经清掉了面板
        }
    }

    fn confirm_choice(&self, index: u32) {
        match self.choice_len() {
            Some(len) if !self.choice_pending.get() && index < len => {}
            _ => return,
        }
        self.choice_pending.set(true);
        if self.send_choose(ChooseAction::Confirm, index) {
            return; // 之后 Gateway 推 SpeechFinal,由它结束
        }
        if self.choice.borrow().is_some() {
            self.choice_pending.set(false); // 调用失败但选择还在:允许再选一次
        }
    }

    /// 发 `SpeechChoose`。选择已不存在(`UNKNOWN_SESSION`)时清掉选择和语音,返回假。
    fn send_choose(&self, action: ChooseAction, index: u32) -> bool {
        let Some(choice_id) = self.choice.borrow().as_ref().map(|choice| choice.choice_id) else { return false };
        match self.session.client().speech_choose(&self.session.id(), choice_id, action, index) {
            Ok(()) => true,
            Err(res) => {
                self.warn(&res);
                if unknown_session(&res) {
                    // 这次选择已经结束(或会话不认识了):与语音的 UNKNOWN_SESSION 同样处理,面板直接收起。
                    self.close_event_stream();
                    self.session.forget();
                    self.end_local();
                    self.clear_panel(false);
                }
                false
            }
        }
    }

    fn show_hint(&self, text: &str) {
        self.draft.borrow_mut().clear();
        let content = VoiceViewContent {
            phase: SpeechPhase::Ended,
            outcome: if text == HINT_NO_SPEECH { VoiceOutcome::NoSpeech } else { VoiceOutcome::Failed },
            text: text.to_string(),
            ..Default::default()
        };
        self.view.show(&content);
        self.hint_active.set(true);
        self.hint_epoch.set(self.session.panel_epoch());
        let weak = self.weak.clone();
        let timer = self.host.start_timer(
            HINT_DURATION,
            Box::new(move || {
                let Some(inner) = weak.upgrade() else { return };
                if !inner.hint_shown() {
                    return;
                }
                // 期间用户已经开始拼音或新的语音时,面板归它们所有,这里只清标记。
                let owns_panel = !inner.pinyin_composing() && !inner.active.get();
                inner.hint_active.set(false);
                if owns_panel {
                    inner.view.clear(false);
                } else if !inner.active.get() {
                    inner.view.dismiss(); // 拼音接管了:只收辅助进程里的提示
                }
            }),
        );
        let old = self.hint_timer.borrow_mut().replace(timer);
        drop(old);
    }

    /// 语音一段没有结果就结束时,按浮层是否画出过决定:画过就给提示,否则(点按)什么都不画。
    fn end_without_result_shown(&self, shown: bool, hint: &str) {
        if self.pinyin_composing() {
            return;
        }
        if shown {
            self.show_hint(hint);
        } else {
            self.clear_panel(false);
        }
    }
}
