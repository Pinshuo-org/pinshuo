//! 语音视图:语音面板画在哪里。框架无关(决策 0004、0005、0006),与候选卡片视图(`CardView`)并列。对应 C++ 的 `voice-view.*`。
//!
//! 两个去处:
//! - 界面辅助进程(pinshuo-ui,经 [`UiClient`]):独立的面板,不占应用的预编辑,所以不会盖掉别的输入法的预编辑。
//! - 预编辑([`VoiceHost::show_preedit`]):系统自带的退回路径,辅助进程不可用时用。
//!
//! # 规则(契约 `protocol/ui/ui.proto` 的"辅助进程必须回话")
//! - 预编辑只在收到当前 Scene 的 `SceneResult=SHOWN` 之后才收起,而且辅助进程必须报告 overlay 能力(`can_replace_system_ui`)。
//! - Scene 发出后、结果到达前不画预编辑(辅助进程正常时,预编辑里不该闪出文字)。
//! - 没收到([`SCENE_RESULT_TIMEOUT`] 内)、收到 FAILED、流断了:立刻在预编辑里画当前内容,之后每次更新接着画,直到收到 SHOWN。
//! - 辅助进程此刻不可用(没发出 Scene)时,每次更新直接画预编辑。
//! - 辅助进程不可用时(没装、没拉起来、版本不同、不能覆盖)就是纯预编辑,与没有这一层时完全一样。
//!
//! # 线程与隐私
//! 全部在框架主线程上调用;`UiClient` 的回调经 `UiHost::main_thread_poster` 回到主线程。
//! 草稿和最终文字只放进 Scene 和预编辑,不写日志。

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use pinshuo_proto::client::{EngineRecord, LaneState, SpeechChoice, SpeechLane, SpeechPhase};
use pinshuo_proto::ui::{DisplayFailure, DisplayState, ExitStyle, Scene, VoiceChoice, VoiceLane, VoiceOutcome, VoicePanel};

use crate::host::TimerHandle;
use crate::ui_client::{UiClient, UiHandlers, SCENE_RESULT_TIMEOUT};
use crate::voice::VoiceHost;

/// 面板此刻应有的内容。`text` 是退回到预编辑时画的那一行(指示、草稿或短提示)。
#[derive(Debug, Clone)]
pub struct VoiceViewContent {
    pub phase: SpeechPhase,
    pub draft: String,
    /// 录音中的输入电平 0 到 1;后端不能提供时恒为 0。
    pub level: f32,
    /// `phase` 为 `Ended` 时有效。
    pub outcome: VoiceOutcome,
    pub text: String,
    /// 多引擎(决策 0007):通道至少两条时才有 `lanes`;`choice` 有值时画选择卡。都为空时就是单引擎面板。
    pub lanes: Vec<SpeechLane>,
    pub choice: Option<SpeechChoice>,
    /// 选中率条:每个引擎近 90 天被人选中的次数(通道视图和选择卡都带);空则界面不画这一条。
    pub record: Vec<EngineRecord>,
}

impl Default for VoiceViewContent {
    fn default() -> Self {
        Self {
            phase: SpeechPhase::Listening,
            draft: String::new(),
            level: 0.0,
            outcome: VoiceOutcome::Unspecified,
            text: String::new(),
            lanes: Vec::new(),
            choice: None,
            record: Vec::new(),
        }
    }
}

#[derive(Default)]
struct State {
    subscription: u64,
    /// 画着选择卡的 Scene 的 seq。鼠标点击只认这些 Scene 上的选择(旧的或别的选择的点击忽略)。
    choice_scenes: BTreeSet<u64>,
    /// 画着对比面板(通道视图,选择卡还没出现)的 Scene 的 seq。识别中的点选只认这些 Scene。
    lane_scenes: BTreeSet<u64>,
    /// 此刻应显示的面板;`None` 表示没有。
    current: Option<VoiceViewContent>,
    /// 最近发出且还在等结果(或刚得到结果)的 Scene。
    latest_seq: u64,
    /// 最近一个 Scene 的结果是 SHOWN,且能取代系统界面。
    helper_shown: bool,
    /// 预编辑里现在是我们画的。
    preedit_drawn: bool,
    result_timer: Option<TimerHandle>,
}

struct Shared {
    host: Rc<dyn VoiceHost>,
    ui: Option<Arc<UiClient>>,
    cancel_requested: Box<dyn Fn()>,
    choice_picked: Box<dyn Fn(u32)>,
    lane_picked: Box<dyn Fn(u32)>,
    state: RefCell<State>,
}

/// 语音面板视图。每个输入上下文一个(由 `VoiceController` 持有)。
pub struct VoiceView {
    shared: Rc<Shared>,
}

impl VoiceView {
    /// `ui` 为 `None` 表示不用辅助进程(纯预编辑)。`cancel_requested`:用户点了面板上的取消。
    /// `choice_picked`:用户用鼠标点了选择卡的第 `index` 项(只在辅助进程画着这张选择卡时才会发生)。
    /// `lane_picked`:识别还在进行时,用户用鼠标点了对比面板的第 `index` 路通道(只在辅助进程画着通道视图时才会发生)。
    pub fn new(
        host: Rc<dyn VoiceHost>,
        ui: Option<Arc<UiClient>>,
        cancel_requested: impl Fn() + 'static,
        choice_picked: impl Fn(u32) + 'static,
        lane_picked: impl Fn(u32) + 'static,
    ) -> VoiceView {
        VoiceView {
            shared: Rc::new(Shared {
                host,
                ui,
                cancel_requested: Box::new(cancel_requested),
                choice_picked: Box::new(choice_picked),
                lane_picked: Box::new(lane_picked),
                state: RefCell::new(State::default()),
            }),
        }
    }

    /// 第一次激活(按下语音键)时调用:让辅助进程开始连接。不阻塞。
    pub fn warm_up(&self) {
        let Some(ui) = &self.shared.ui else { return };
        self.shared.ensure_subscribed();
        ui.warm_up();
    }

    /// 显示或更新面板。辅助进程可用时,结果到达前预编辑保持不动;超时、失败、不可用时才画预编辑。
    pub fn show(&self, content: &VoiceViewContent) {
        self.shared.show(content);
    }

    /// 录音中的输入电平变了:只更新辅助进程的面板(音量条)。预编辑里没有音量条,所以辅助进程没在显示时什么也不做。
    pub fn set_level(&self, level: f32) {
        let current = {
            let state = self.shared.state.borrow();
            match &state.current {
                Some(current) if state.helper_shown && current.phase == SpeechPhase::Listening => current.clone(),
                _ => return,
            }
        };
        let mut content = current;
        content.level = level;
        self.shared.show(&content); // helper_shown 为真,所以 show 不会碰预编辑
    }

    /// 面板用完了:辅助进程按 LINGER 或 IMMEDIATE 离场;预编辑是我们画的就清掉。
    pub fn clear(&self, immediate: bool) {
        self.shared.clear(immediate);
    }

    /// 识别完成,最终文字已上屏:先把"草稿 + 最终文字"作为 ENDED/FINAL 面板交给辅助进程(它拿两者做校验动画),
    /// 再按 LINGER 收起。辅助进程没在显示时等同 `clear(false)`。文字只放进 Scene,不写日志。
    pub fn finish(&self, draft: &str, final_text: &str) {
        let shared = &self.shared;
        let send = {
            let state = shared.state.borrow();
            shared.ui.is_some() && state.subscription != 0 && state.helper_shown && !final_text.is_empty()
        };
        if send {
            let panel = VoicePanel {
                phase: SpeechPhase::Ended as i32,
                draft: draft.to_string(),
                outcome: VoiceOutcome::Final as i32,
                final_text: final_text.to_string(),
                ..Default::default()
            };
            let scene = Scene { voice: Some(panel), ..Default::default() };
            let subscription = shared.state.borrow().subscription;
            if let Some(ui) = &shared.ui {
                ui.show(subscription, scene, None); // 结果不用等:紧接着的 clear() 把它当作旧 Scene
            }
        }
        shared.clear(false);
    }

    /// 悬浮工具栏:所在输入法(只有语音的引擎,如 IBus 的 pinshuo-voice)是否为当前输入法。经
    /// [`UiClient::set_toolbar_active`];激活时顺便开始连接。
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

    /// 请求打开设置面板(`page` 为页面 id,空表示上次的或第一页)。
    pub fn open_settings(&self, page: &str) {
        if let Some(ui) = &self.shared.ui {
            ui.open_settings(page);
        }
    }

    /// 面板不再属于语音(失焦、被拼音接管):收起辅助进程的面板,但不碰预编辑。
    pub fn dismiss(&self) {
        let shared = &self.shared;
        let (timer, subscription) = {
            let mut state = shared.state.borrow_mut();
            state.current = None;
            state.choice_scenes.clear();
            state.lane_scenes.clear();
            state.latest_seq = 0;
            state.helper_shown = false;
            state.preedit_drawn = false;
            (state.result_timer.take(), state.subscription)
        };
        drop(timer);
        if let (Some(ui), true) = (&shared.ui, subscription != 0) {
            ui.hide(subscription, ExitStyle::Immediate);
        }
    }

    /// 辅助进程此刻在显示语音面板,并且预编辑已收起(测试用)。
    pub fn helper_showing(&self) -> bool {
        self.shared.state.borrow().helper_shown
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let subscription = self.state.borrow().subscription;
        if let (Some(ui), true) = (&self.ui, subscription != 0) {
            ui.hide(subscription, ExitStyle::Immediate); // 输入上下文销毁时不留下孤立的面板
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
        let on_cancel: Weak<Shared> = Rc::downgrade(self);
        let on_pick: Weak<Shared> = Rc::downgrade(self);
        let on_lane: Weak<Shared> = Rc::downgrade(self);
        let on_lost: Weak<Shared> = Rc::downgrade(self);
        let handlers = UiHandlers {
            scene_result: Some(Box::new(move |seq, state, failure| {
                if let Some(shared) = on_result.upgrade() {
                    shared.on_scene_result(seq, state, failure);
                }
            })),
            cancel_requested: Some(Box::new(move || {
                if let Some(shared) = on_cancel.upgrade() {
                    (shared.cancel_requested)();
                }
            })),
            choice_picked: Some(Box::new(move |scene_seq, index| {
                if let Some(shared) = on_pick.upgrade() {
                    shared.on_choice_picked(scene_seq, index);
                }
            })),
            lane_picked: Some(Box::new(move |scene_seq, index| {
                if let Some(shared) = on_lane.upgrade() {
                    shared.on_lane_picked(scene_seq, index);
                }
            })),
            link_lost: Some(Box::new(move |reason| {
                if let Some(shared) = on_lost.upgrade() {
                    shared.on_link_lost(reason);
                }
            })),
            ..Default::default()
        };
        let subscription = ui.subscribe(handlers, self.host.main_thread_poster());
        self.state.borrow_mut().subscription = subscription;
    }

    fn draw_preedit(&self, text: &str) {
        self.host.show_preedit(text);
        self.state.borrow_mut().preedit_drawn = true;
    }

    fn build_scene(content: &VoiceViewContent) -> Scene {
        let mut panel = VoicePanel { phase: content.phase as i32, draft: content.draft.clone(), ..Default::default() };
        if content.phase == SpeechPhase::Listening {
            panel.level = content.level;
        }
        if content.phase == SpeechPhase::Ended {
            panel.outcome = content.outcome as i32;
        }
        for lane in &content.lanes {
            let mut out = VoiceLane { engine_id: lane.engine_id.clone(), state: lane.state, text: lane.text.clone(), level: 0.0 };
            if lane.state == LaneState::Listening as i32 {
                out.level = content.level;
            }
            panel.lanes.push(out);
        }
        panel.record = content.record.clone();
        if let Some(choice) = &content.choice {
            panel.choice = Some(VoiceChoice {
                items: choice.items.clone(),
                highlight: choice.highlight,
                countdown_ms: choice.countdown_ms,
                countdown_total_ms: choice.countdown_total_ms,
                auto_index: choice.auto_index,
                differences: choice.differences,
            });
        }
        Scene { voice: Some(panel), ..Default::default() }
    }

    fn show(self: &Rc<Self>, content: &VoiceViewContent) {
        self.state.borrow_mut().current = Some(content.clone());
        let mut seq = 0;
        if let Some(ui) = &self.ui {
            let subscription = self.state.borrow().subscription;
            if subscription != 0 {
                seq = ui.show(subscription, Self::build_scene(content), None); // 0:辅助进程此刻不可用
            }
        }
        let stale_timer = {
            let mut state = self.state.borrow_mut();
            if content.choice.is_none() {
                state.choice_scenes.clear(); // 选择卡已经收起或被替换:之前 Scene 上的点击不再有效
            } else if seq != 0 {
                state.choice_scenes.insert(seq);
            }
            if content.choice.is_none() && content.lanes.len() >= 2 {
                if seq != 0 {
                    state.lane_scenes.insert(seq);
                }
            } else {
                state.lane_scenes.clear(); // 通道视图已经收起或换成选择卡:之前 Scene 上的点击不再有效
            }
            if seq != 0 {
                state.latest_seq = seq;
                None
            } else {
                state.latest_seq = 0;
                state.helper_shown = false;
                state.result_timer.take()
            }
        };
        drop(stale_timer);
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
            let old = self.state.borrow_mut().result_timer.replace(timer);
            drop(old);
        }
        // 确认过的:预编辑保持收起,辅助进程更新自己的面板。
        // 辅助进程不可用(没发出 Scene)或已经退回到预编辑:接着画。
        // Scene 刚发出、结果还没到:先不画,等 SHOWN 或超时/失败(`fall_back`)再决定,否则辅助进程正常时预编辑也会闪一下。
        // 预览模式(辅助进程不能取代系统界面)里预编辑本来就一直画,不等回话。
        let (helper_shown, preedit_drawn) = {
            let state = self.state.borrow();
            (state.helper_shown, state.preedit_drawn)
        };
        let can_replace = self.ui.as_ref().is_some_and(|ui| ui.can_replace_system_ui());
        if !helper_shown && (seq == 0 || preedit_drawn || !can_replace) {
            self.draw_preedit(&content.text);
        }
    }

    fn clear(&self, immediate: bool) {
        let (timer, subscription, wipe) = {
            let mut state = self.state.borrow_mut();
            state.current = None;
            state.choice_scenes.clear();
            state.lane_scenes.clear();
            state.latest_seq = 0;
            // 只清我们自己画的预编辑。没画过(点按、辅助进程在显示、已经清过一次)就不碰:那里可能是应用或别的输入法的预编辑。
            let wipe = state.preedit_drawn;
            state.helper_shown = false;
            state.preedit_drawn = false;
            (state.result_timer.take(), state.subscription, wipe)
        };
        drop(timer);
        if let (Some(ui), true) = (&self.ui, subscription != 0) {
            ui.hide(subscription, if immediate { ExitStyle::Immediate } else { ExitStyle::Linger });
        }
        if wipe {
            self.host.clear_preedit();
        }
    }

    fn fall_back(&self) {
        let text = {
            let mut state = self.state.borrow_mut();
            state.helper_shown = false;
            match &state.current {
                Some(current) if !state.preedit_drawn => Some(current.text.clone()),
                _ => None,
            }
        };
        if let Some(text) = text {
            self.draw_preedit(&text);
        }
    }

    fn on_scene_result(&self, seq: u64, state: DisplayState, failure: DisplayFailure) {
        let timer = {
            let mut s = self.state.borrow_mut();
            if seq == 0 || seq != s.latest_seq {
                return; // 旧 Scene 的结果:以最新的为准
            }
            s.result_timer.take()
        };
        drop(timer);
        if state == DisplayState::Shown {
            // 预览模式(辅助进程不能覆盖):它显示它的,系统界面照旧。
            if !self.ui.as_ref().is_some_and(|ui| ui.can_replace_system_ui()) {
                return;
            }
            let was_drawn = {
                let mut s = self.state.borrow_mut();
                s.helper_shown = true;
                std::mem::take(&mut s.preedit_drawn)
            };
            if was_drawn && !self.host.pinyin_composing() {
                self.host.clear_preedit(); // 拼音接管了预编辑就不能清
            }
            return;
        }
        // HIDDEN(带面板的 Scene 却被收起)和 FAILED:辅助进程没有显示它,系统界面接手。
        self.host.log_warn(&format!("pinshuo: voice view not shown by helper (failure {}); using preedit", failure as i32));
        self.fall_back();
    }

    fn on_choice_picked(&self, scene_seq: u64, index: u32) {
        if scene_seq == 0 || !self.state.borrow().choice_scenes.contains(&scene_seq) {
            return;
        }
        (self.choice_picked)(index);
    }

    fn on_lane_picked(&self, scene_seq: u64, index: u32) {
        if scene_seq == 0 || !self.state.borrow().lane_scenes.contains(&scene_seq) {
            return;
        }
        (self.lane_picked)(index);
    }

    fn on_result_timeout(&self) {
        self.host.log_warn("pinshuo: voice view got no scene result in time; using preedit");
        self.fall_back();
    }

    fn on_link_lost(&self, reason: &str) {
        self.host.log_info(&format!("pinshuo: voice view helper unavailable ({reason}); using preedit"));
        let timer = {
            let mut state = self.state.borrow_mut();
            state.latest_seq = 0;
            state.result_timer.take()
        };
        drop(timer);
        self.fall_back();
    }
}
