//! 候选卡片视图:拼音的候选窗画在哪里。框架无关(决策 0004、0005、0006),与语音视图(`VoiceView`)并列。对应 C++ 的 `card-view.*`。
//!
//! 两个去处:
//! - 界面辅助进程(pinshuo-ui,经 [`UiClient`]):候选卡片,带累计行(本轮连续输入已上屏的文字),跟着光标走。
//! - 系统自带的预编辑和候选窗(适配层的 `render`):退回路径。
//!
//! # 什么时候用辅助进程(都满足才发 Scene)
//! 0. 设置里的"候选窗样式"不是"系统自带"([`candidate_ui`](crate::candidate_ui),默认是拼说自己的)。选了系统自带就不发,系统候选窗照常画。
//! 1. 辅助进程已连上,并且报告 overlay 和 caret_follow 都为真。卡片取代的系统候选窗是跟着光标的;
//!    换成一个不能盖在别的窗口上、或不跟光标的窗口,是退步,不是升级。
//! 2. 前端能给出全局坐标的光标矩形:X11(fcitx5 和 IBus 在 X11 下给的是根窗口坐标)。
//!    Wayland 下输入法框架给的矩形是相对应用窗口的,换算不出全局位置;但如果辅助进程报告 `locates_system_popup`
//!    (KDE:它经 KWin 脚本知道系统候选窗在哪),就照发,不带光标,并且**系统界面照常画、不收起**(合成器要看到它才能定位,
//!    辅助进程定位成功后自己让它透明)。否则 Wayland 下不发,系统候选窗照旧。
//!
//! 语音面板不受这两条限制:它本来就在固定位置,没有"系统候选窗"可比。
//!
//! # 规则(契约的"辅助进程必须回话")
//! - 系统界面只在收到当前 Scene 的 `SceneResult=SHOWN` 之后才收起([`CardView::helper_showing`] 为真)。
//! - 没收到([`SCENE_RESULT_TIMEOUT`] 内)、收到 FAILED、流断了、条件不再满足:立刻改回系统界面,经 `system_ui_changed` 通知控制器重画。
//! - 这意味着每一轮输入的第一个 Scene 发出到收到 SHOWN 之间,系统候选窗会被画出来一瞬;之后同一轮里的 Scene 不会再闪。
//!
//! # 累计行
//! 前端累计(契约),辅助进程只显示。一轮 = 从第一次组合到停下来:每次上屏的文字接到累计行后面;两个词之间
//! 卡片只剩累计行(退场方式 LINGER)。一轮在这些时候结束:组合结束但没有上屏(Esc、退格到空)、非字母键直接交给应用、
//! 失焦或应用重置、停了 [`RUN_IDLE`] 没有新的组合。结束时累计行清空。
//!
//! # 线程与隐私
//! 全部在框架主线程上调用;`UiClient` 的回调经 `UiHost::main_thread_poster` 回到主线程。
//! 预编辑、候选、累计行只放进 Scene,不写日志。

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::client::{CandidatePage, CandidateSources, PinyinLane, PinyinLaneState};
use pinshuo_proto::ui::{CandidateCard, CardSegment, DisplayFailure, DisplayState, ExitStyle, Placement, Platform, Rect, Scene};

use crate::candidate_ui::custom_candidates_enabled;
use crate::host::{TimerHandle, UiHost};
use crate::types::{CandidatePageView, CardPick, CaretRect, PinyinView, SegmentChip};
use crate::ui_client::{UiClient, UiHandlers, SCENE_RESULT_TIMEOUT};

/// 两个词之间,累计行在辅助进程里停留的时间(与辅助进程的 LINGER 相同),也是一轮输入的空闲上限。
pub const RUN_IDLE: Duration = Duration::from_millis(1500);

/// 此刻应显示的卡片。
struct Content {
    preedit: String,
    cursor: u32,
    page: CandidatePageView,
    segments: Vec<SegmentChip>,
    between_words: bool,
}

#[derive(Default)]
struct State {
    subscription: u64,
    /// 此刻应显示的卡片;`None` 表示没有。
    content: Option<Content>,
    run_text: String,
    caret: Option<CaretRect>,
    last_sent_caret: Option<CaretRect>,
    /// 最近发出且还在等结果(或刚得到结果)的 Scene。
    latest_seq: u64,
    /// 最近一个 Scene 的结果是 SHOWN,且能取代系统界面。
    helper_shown: bool,
    /// 辅助进程那边有我们的卡片(发过 Scene,还没收起)。
    outstanding: bool,
    result_timer: Option<TimerHandle>,
    idle_timer: Option<TimerHandle>,
}

struct Shared {
    host: Rc<dyn UiHost>,
    ui: Option<Arc<UiClient>>,
    system_ui_changed: Box<dyn Fn()>,
    state: RefCell<State>,
    /// 鼠标点选的去处(控制器在流式分段输入时注册);没有就忽略点选。
    picker: RefCell<Option<Rc<dyn Fn(CardPick)>>>,
}

/// 候选卡片视图。每个输入上下文一个。
pub struct CardView {
    shared: Rc<Shared>,
}

impl CardView {
    /// `ui` 为 `None` 表示不用辅助进程。`system_ui_changed`:`helper_showing()` 因为异步原因变了
    /// (SHOWN、超时、失败、断流),控制器要重画系统界面。
    pub fn new(host: Rc<dyn UiHost>, ui: Option<Arc<UiClient>>, system_ui_changed: impl Fn() + 'static) -> CardView {
        CardView {
            shared: Rc::new(Shared { host, ui, system_ui_changed: Box::new(system_ui_changed), state: RefCell::new(State::default()), picker: RefCell::new(None) }),
        }
    }

    /// 第一次组合时调用:让辅助进程开始连接。不阻塞。
    pub fn warm_up(&self) {
        let Some(ui) = &self.shared.ui else { return };
        self.shared.ensure_subscribed();
        ui.warm_up();
    }

    /// 拼说成为/不再是当前输入法(输入上下文里被激活/停用)。经辅助进程的悬浮工具栏显示出来([`UiClient::set_toolbar_active`]),
    /// 激活时顺便让辅助进程开始连接。不受卡片的 SceneResult 规则约束。视图销毁时状态自动撤销。
    pub fn set_toolbar_active(&self, active: bool) {
        let Some(ui) = &self.shared.ui else { return };
        if active {
            self.shared.ensure_subscribed();
            ui.warm_up();
        }
        let subscription = self.shared.state.borrow().subscription;
        if subscription != 0 {
            ui.set_toolbar_active(subscription, active);
        }
    }

    /// 请求打开设置面板(输入法状态区的"设置…")。`page` 空表示上次的或第一页。
    pub fn open_settings(&self, page: &str) {
        if let Some(ui) = &self.shared.ui {
            ui.open_settings(page);
        }
    }

    /// 拼音状态变了。`committed` 是这次结果上屏的文字(没有就空),接到累计行后面。`caret` 是此刻的光标矩形(拿不到就 `None`)。
    pub fn show(&self, view: &PinyinView, committed: &str, caret: Option<CaretRect>) {
        let shared = &self.shared;
        {
            let mut state = shared.state.borrow_mut();
            state.caret = caret;
            if !committed.is_empty() {
                state.run_text.push_str(committed);
            }
        }
        let between_words = !view.composing && !committed.is_empty();
        if !view.composing && !between_words {
            // 组合结束又没有上屏(Esc、退格到空、组合丢失):这一轮结束。
            self.end_run(true);
            return;
        }
        shared.ensure_subscribed();
        let mut content = Content { preedit: String::new(), cursor: 0, page: CandidatePageView::default(), segments: Vec::new(), between_words };
        let old_idle = if view.composing {
            content.preedit = view.preedit.clone();
            content.cursor = view.cursor;
            content.page = view.page.clone();
            content.segments = view.segments.clone();
            shared.state.borrow_mut().idle_timer.take() // 又开始了新的词,这一轮没有空闲
        } else {
            let weak = Rc::downgrade(shared);
            let timer = shared.host.start_timer(
                RUN_IDLE,
                Box::new(move || {
                    if let Some(shared) = weak.upgrade() {
                        shared.end_run(false);
                    }
                }),
            );
            shared.state.borrow_mut().idle_timer.replace(timer)
        };
        drop(old_idle);
        shared.state.borrow_mut().content = Some(content);
        shared.send(false);
    }

    /// 注册鼠标点选的去处(分段条的段、候选页的行)。
    pub fn set_picker(&self, picker: impl Fn(CardPick) + 'static) {
        *self.shared.picker.borrow_mut() = Some(Rc::new(picker));
    }

    /// 光标动了(窗口移动、应用重新报告)。没有卡片在显示时只记下来。
    pub fn caret_moved(&self, caret: Option<CaretRect>) {
        self.shared.caret_moved(caret);
    }

    /// 这一轮结束:收起卡片(`immediate` 为假时按 LINGER 淡出),累计行清空。
    pub fn end_run(&self, immediate: bool) {
        self.shared.end_run(immediate);
    }

    /// 辅助进程此刻在显示候选卡片,系统的预编辑和候选窗应该收起。
    pub fn helper_showing(&self) -> bool {
        self.shared.state.borrow().helper_shown
    }

    /// 累计行有没有内容。累计行的内容不暴露;测试和日志只需要知道有没有。
    pub fn has_run(&self) -> bool {
        !self.shared.state.borrow().run_text.is_empty()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let subscription = self.state.borrow().subscription;
        if let (Some(ui), true) = (&self.ui, subscription != 0) {
            ui.hide(subscription, ExitStyle::Immediate); // 输入上下文销毁时不留下孤立的卡片
            ui.unsubscribe(subscription);
        }
    }
}

impl Shared {
    fn ensure_subscribed(self: &Rc<Self>) {
        let Some(ui) = &self.ui else { return };
        if self.state.borrow().subscription != 0 {
            return;
        }
        let on_result: Weak<Shared> = Rc::downgrade(self);
        let on_lost: Weak<Shared> = Rc::downgrade(self);
        let handlers = UiHandlers {
            scene_result: Some(Box::new(move |seq, state, failure| {
                if let Some(shared) = on_result.upgrade() {
                    shared.on_scene_result(seq, state, failure);
                }
            })),
            // 卡片没有取消按钮:cancel_requested、choice_picked 留空。
            cancel_requested: None,
            choice_picked: None,
            lane_picked: None,
            segment_picked: Some(Box::new({
                let weak = Rc::downgrade(self);
                move |seq, index| {
                    if let Some(shared) = weak.upgrade() {
                        shared.on_pick(seq, CardPick::Segment(index as usize), None);
                    }
                }
            })),
            candidate_picked: Some(Box::new({
                let weak = Rc::downgrade(self);
                move |seq, index, snapshot| {
                    if let Some(shared) = weak.upgrade() {
                        shared.on_pick(seq, CardPick::Row(index as usize), Some(snapshot));
                    }
                }
            })),
            link_lost: Some(Box::new(move |reason| {
                if let Some(shared) = on_lost.upgrade() {
                    shared.on_link_lost(reason);
                }
            })),
        };
        let subscription = ui.subscribe(handlers, self.host.main_thread_poster());
        self.state.borrow_mut().subscription = subscription;
    }

    /// Wayland:卡片按系统候选窗的位置摆放,系统界面照常画。
    fn locator_mode(&self) -> bool {
        self.ui.as_ref().is_some_and(|ui| ui.platform() == Platform::LinuxWayland)
    }

    fn eligible(&self) -> bool {
        let Some(ui) = &self.ui else { return false };
        let state = self.state.borrow();
        if state.subscription == 0 {
            return false;
        }
        // 设置里选了"系统自带":不发卡片,系统预编辑和候选窗照常画(每次重读,改了下一次按键就生效)。
        if !custom_candidates_enabled() {
            return false;
        }
        // X11、Windows:光标矩形是全局坐标(Windows 是屏幕物理像素,辅助进程换算成逻辑像素),直接交给辅助进程。
        if matches!(ui.platform(), Platform::LinuxX11 | Platform::Windows) {
            return state.caret.is_some() && ui.can_follow_caret();
        }
        // Wayland:框架给的矩形是相对应用窗口的,不能当全局位置用。但辅助进程若能自己找到系统候选窗的位置(KWin),就可以发;
        // 此时不看光标。其他情况不发,系统候选窗照旧。
        if self.locator_mode() {
            return ui.can_replace_system_ui() && ui.locates_system_popup();
        }
        false
    }

    fn placement(&self) -> Placement {
        // Wayland:光标矩形是相对应用窗口的,不发。辅助进程按系统候选窗的位置摆放。
        if self.locator_mode() {
            return Placement { caret_known: false, ..Default::default() };
        }
        match self.state.borrow().caret {
            Some(caret) => Placement {
                caret_known: true,
                caret: Some(Rect { x: caret.x, y: caret.y, width: caret.width, height: caret.height }),
                ..Default::default()
            },
            None => Placement { caret_known: false, ..Default::default() },
        }
    }

    fn build_scene(&self) -> Option<Scene> {
        let state = self.state.borrow();
        let content = state.content.as_ref()?;
        let mut card = CandidateCard {
            preedit: content.preedit.clone(),
            cursor: content.cursor,
            run_text: state.run_text.clone(),
            ..Default::default()
        };
        let page = &content.page;
        if !page.texts.is_empty() {
            let mut out = CandidatePage {
                snapshot: page.snapshot,
                page_index: page.page_index,
                page_count: page.page_count,
                page_size: page.page_size,
                total: page.total,
                texts: page.texts.clone(),
                highlight_in_page: page.highlight_in_page,
                ..Default::default()
            };
            // 多拼音后端的来源信息原样转给辅助进程(只有引擎标识,不含拼音和候选文字)。
            if page.sources.len() == page.texts.len() {
                out.sources = page.sources.iter().map(|ids| CandidateSources { engine_ids: ids.clone() }).collect();
            }
            out.lanes = page
                .lanes
                .iter()
                .map(|lane| PinyinLane {
                    engine_id: lane.engine_id.clone(),
                    state: if lane.active { PinyinLaneState::Active } else { PinyinLaneState::Dropped } as i32,
                })
                .collect();
            out.preferred = page.preferred as i32;
            card.page = Some(out);
        }
        card.segments = content
            .segments
            .iter()
            .map(|s| CardSegment { text: s.text.clone(), resolved: s.resolved, focused: s.focused })
            .collect();
        let mut scene = Scene { card: Some(card), ..Default::default() };
        if content.between_words {
            scene.exit = ExitStyle::Linger as i32;
        }
        Some(scene)
    }

    fn send(self: &Rc<Self>, notify: bool) {
        if self.state.borrow().content.is_none() {
            return;
        }
        if !self.eligible() {
            self.retire(notify);
            return;
        }
        let (Some(ui), Some(scene)) = (&self.ui, self.build_scene()) else { return };
        let where_ = self.placement();
        let subscription = {
            let mut state = self.state.borrow_mut();
            state.last_sent_caret = state.caret;
            state.subscription
        };
        let seq = ui.show(subscription, scene, Some(&where_));
        if seq != 0 {
            let weak = Rc::downgrade(self);
            let timer = self.host.start_timer(
                SCENE_RESULT_TIMEOUT,
                Box::new(move || {
                    if let Some(shared) = weak.upgrade() {
                        shared.on_result_timeout();
                    }
                }),
            );
            let old = {
                let mut state = self.state.borrow_mut();
                state.latest_seq = seq;
                state.outstanding = true;
                state.result_timer.replace(timer)
            };
            drop(old);
        } else {
            let old = {
                let mut state = self.state.borrow_mut();
                state.latest_seq = 0;
                state.outstanding = false;
                state.result_timer.take()
            };
            drop(old);
            self.set_shown(false, notify);
        }
    }

    /// 条件不再满足(光标丢了、辅助进程变得不能跟随):收起已经发出去的卡片,系统界面接手。
    fn retire(&self, notify: bool) {
        let (old, hide) = {
            let mut state = self.state.borrow_mut();
            let old = state.result_timer.take();
            state.latest_seq = 0;
            let hide = state.outstanding.then_some(state.subscription).filter(|s| *s != 0);
            state.outstanding = false;
            (old, hide)
        };
        drop(old);
        if let (Some(ui), Some(subscription)) = (&self.ui, hide) {
            ui.hide(subscription, ExitStyle::Immediate);
        }
        self.set_shown(false, notify);
    }

    fn set_shown(&self, shown: bool, notify: bool) {
        {
            let mut state = self.state.borrow_mut();
            if state.helper_shown == shown {
                return;
            }
            state.helper_shown = shown;
        }
        // 回调里控制器会读 helper_showing():这里不能还借着 state。
        if notify {
            (self.system_ui_changed)();
        }
    }

    fn caret_moved(self: &Rc<Self>, caret: Option<CaretRect>) {
        let same = {
            let state = self.state.borrow();
            state.last_sent_caret == caret
        };
        self.state.borrow_mut().caret = caret;
        // Wayland:位置由辅助进程盯着系统候选窗,光标变化与它无关。
        if self.state.borrow().content.is_none() || same || self.locator_mode() {
            return;
        }
        let outstanding = self.state.borrow().outstanding;
        if self.eligible() && outstanding {
            let subscription = {
                let mut state = self.state.borrow_mut();
                state.last_sent_caret = state.caret;
                state.subscription
            };
            if let Some(ui) = &self.ui {
                ui.place(subscription, &self.placement());
            }
        } else {
            self.send(true); // 条件变了:要么现在可以发了,要么该收起了
        }
    }

    fn end_run(&self, immediate: bool) {
        let (old_timers, hide) = {
            let mut state = self.state.borrow_mut();
            state.run_text.clear();
            let idle = state.idle_timer.take();
            state.content = None;
            state.last_sent_caret = None;
            let result = state.result_timer.take();
            state.latest_seq = 0;
            let hide = state.outstanding.then_some(state.subscription).filter(|s| *s != 0);
            state.outstanding = false;
            ((idle, result), hide)
        };
        drop(old_timers);
        if let (Some(ui), Some(subscription)) = (&self.ui, hide) {
            ui.hide(subscription, if immediate { ExitStyle::Immediate } else { ExitStyle::Linger });
        }
        // 没有卡片了:系统界面本来也没有东西要画,但状态要还原,下一轮从"没确认"开始。
        self.set_shown(false, false); // 同步调用:控制器接着会重画
    }

    fn on_scene_result(&self, seq: u64, state: DisplayState, failure: DisplayFailure) {
        let old = {
            let mut st = self.state.borrow_mut();
            if seq == 0 || seq != st.latest_seq {
                return; // 旧 Scene 的结果:以最新的为准
            }
            st.result_timer.take()
        };
        drop(old);
        if state == DisplayState::Shown {
            let can_replace = self.ui.as_ref().is_some_and(|ui| ui.can_replace_system_ui());
            if !can_replace {
                return; // 预览模式等:它显示它的,系统界面照旧
            }
            // Wayland:系统候选窗是辅助进程定位的依据,必须继续画。辅助进程自己在定位成功后让它透明,
            // 它不见了或停止回话,系统候选窗自动恢复(契约 locates_system_popup)。所以这里不收起系统界面。
            if self.locator_mode() {
                return;
            }
            self.set_shown(true, true);
            return;
        }
        self.host.log_warn(&format!(
            "pinshuo: candidate card not shown by helper (failure {}); using system candidates",
            failure as i32
        ));
        self.fall_back();
    }

    /// 辅助进程报告用户点了卡片。只认最新那一张卡片上的点选:`scene_seq` 不是最新的(用户点的时候内容已经变了),
    /// 或者候选的快照与此刻的页不符,都丢掉,免得点到的和看到的不是一回事。
    fn on_pick(&self, scene_seq: u64, pick: CardPick, snapshot: Option<u64>) {
        {
            let state = self.state.borrow();
            let Some(content) = state.content.as_ref() else { return };
            if scene_seq == 0 || scene_seq != state.latest_seq {
                return;
            }
            if snapshot.is_some_and(|s| s != content.page.snapshot) {
                return;
            }
        }
        let picker = self.picker.borrow().clone();
        if let Some(picker) = picker {
            picker(pick);
        }
    }

    fn on_result_timeout(&self) {
        self.host.log_warn("pinshuo: candidate card got no scene result in time; using system candidates");
        self.fall_back();
    }

    fn on_link_lost(&self, reason: &str) {
        self.host.log_info(&format!("pinshuo: candidate card helper unavailable ({reason}); using system candidates"));
        let old = {
            let mut state = self.state.borrow_mut();
            state.latest_seq = 0;
            state.outstanding = false;
            state.result_timer.take()
        };
        drop(old);
        self.fall_back();
    }

    fn fall_back(&self) {
        self.set_shown(false, true);
    }
}
