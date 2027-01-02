//! Voice view: where the voice panel is drawn. Framework-independent (decisions 0004, 0005, 0006), parallel to the candidate card view (`CardView`). Corresponds to the C++ `voice-view.*`.
//!
//! Two destinations:
//! - The UI helper process (pinshuo-ui, via [`UiClient`]): a separate panel that does not occupy the application's preedit, so it does not cover another input method's preedit.
//! - Preedit ([`VoiceHost::show_preedit`]): the system's own fallback path, used when the helper process is unavailable.
//!
//! # Rules (contract `protocol/ui/ui.proto`, "the helper process must reply")
//! - Preedit is hidden only after `SceneResult=SHOWN` is received for the current Scene, and the helper must report the overlay capability (`can_replace_system_ui`).
//! - Between sending a Scene and receiving its result, preedit is not drawn (when the helper works normally, no text should flash in preedit).
//! - If none is received (within [`SCENE_RESULT_TIMEOUT`]), FAILED is received, or the stream breaks: the current content is drawn in preedit at once, and each later update keeps drawing there until SHOWN is received.
//! - While the helper is unavailable at this moment (no Scene sent), each update is drawn directly in preedit.
//! - When the helper is unavailable (not installed, not launched, version differs, or cannot overlay), it is pure preedit, exactly as if this layer did not exist.
//!
//! # Threading and privacy
//! Everything is called on the framework's main thread; `UiClient`'s callbacks return to the main thread via `UiHost::main_thread_poster`.
//! Drafts and final text are placed only in Scenes and preedit, and are not written to logs.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_proto::client::{EngineRecord, LaneState, SpeechChoice, SpeechLane, SpeechPhase};
use pinshuo_proto::ui::{CommitOption, DictationState, DisplayFailure, DisplayState, ExitStyle, ForkKey, Scene, VoiceChoice, VoiceLane, VoiceOutcome, VoicePanel};

use crate::host::TimerHandle;
use crate::ui_client::{Composed, OptionPicks, UiClient, UiHandlers, SCENE_RESULT_TIMEOUT};
use crate::voice::VoiceHost;

/// The silence countdown of continuous recording (decision 0079). The panel is told what is left when it is drawn and counts down by itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IdleCountdown {
    pub deadline: Instant,
    pub total: Duration,
}

/// What the panel should show right now. `text` is the line drawn when falling back to preedit (indicator, draft, or short hint).
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceViewContent {
    pub phase: SpeechPhase,
    pub draft: String,
    /// Input level during recording, 0 to 1; always 0 when the backend cannot provide it.
    pub level: f32,
    /// Valid when `phase` is `Ended`.
    pub outcome: VoiceOutcome,
    pub text: String,
    /// Multi-engine (decision 0007): `lanes` is present only when there are at least two lanes; `choice` being set draws the choice card. When both are empty it is a single-engine panel.
    pub lanes: Vec<SpeechLane>,
    pub choice: Option<SpeechChoice>,
    /// Switches offered after the commit button of the choice card (decision 0090).
    pub options: Vec<CommitOption>,
    /// The sentence Enter commits when it is none of the items (decision 0088), and the last key meant for the forks: (running number, key, column of a digit).
    pub composed: String,
    pub fork_key: (u32, ForkKey, u32),
    /// Selection-rate bar: the number of times each engine was picked in the last 90 days (both the lane view and the choice card carry it); empty means the UI does not draw this bar.
    pub record: Vec<EngineRecord>,
    /// Continuous recording (decision 0078): the state the panel shows; `Unspecified` for hold to speak.
    pub dictation: DictationState,
    /// Set while continuous recording stands by and will end by itself.
    pub idle: Option<IdleCountdown>,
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
            options: Vec::new(),
            composed: String::new(),
            fork_key: (0, ForkKey::Unspecified, 0),
            record: Vec::new(),
            dictation: DictationState::Unspecified,
            idle: None,
        }
    }
}

#[derive(Default)]
struct State {
    subscription: u64,
    /// The seq of the Scene that is drawing the choice card. Mouse clicks only accept choices on these Scenes (clicks on old or other choices are ignored).
    choice_scenes: BTreeSet<u64>,
    /// The seq of the Scene that is drawing the comparison panel (lane view, choice card not yet shown). Mouse selection during recognition only accepts these Scenes.
    lane_scenes: BTreeSet<u64>,
    /// The panel that should be shown right now; `None` means none.
    current: Option<VoiceViewContent>,
    /// The most recently sent Scene that is still awaiting a result (or has just received one).
    latest_seq: u64,
    /// The latest Scene's result was SHOWN, and it can replace the system UI.
    helper_shown: bool,
    /// Preedit currently shows what we drew.
    preedit_drawn: bool,
    result_timer: Option<TimerHandle>,
}

struct Shared {
    host: Rc<dyn VoiceHost>,
    ui: Option<Arc<UiClient>>,
    cancel_requested: Box<dyn Fn()>,
    choice_input: Box<dyn Fn(Option<u32>, Composed, OptionPicks)>,
    lane_picked: Box<dyn Fn(u32)>,
    forks_shown: Box<dyn Fn(bool)>,
    state: RefCell<State>,
}

/// Voice panel view. One per input context (held by `VoiceController`).
pub struct VoiceView {
    shared: Rc<Shared>,
}

impl VoiceView {
    /// `ui` is `None` when the helper process is not used (pure preedit). `cancel_requested`: the user clicked cancel on the panel.
    /// `choice_input`: mouse input on the choice card (only happens while the helper is drawing this card): `(Some(index), text)` confirms (`text` empty: that item as it is),
    /// `(None, text)` is a sentence being put together, not yet confirmed.
    /// `lane_picked`: while recognition is still in progress, the user mouse-clicked lane `index` of the comparison panel (only happens while the helper is drawing the lane view).
    pub fn new(
        host: Rc<dyn VoiceHost>,
        ui: Option<Arc<UiClient>>,
        cancel_requested: impl Fn() + 'static,
        choice_input: impl Fn(Option<u32>, Composed, OptionPicks) + 'static,
        lane_picked: impl Fn(u32) + 'static,
        forks_shown: impl Fn(bool) + 'static,
    ) -> VoiceView {
        VoiceView {
            shared: Rc::new(Shared {
                host,
                ui,
                cancel_requested: Box::new(cancel_requested),
                choice_input: Box::new(choice_input),
                lane_picked: Box::new(lane_picked),
                forks_shown: Box::new(forks_shown),
                state: RefCell::new(State::default()),
            }),
        }
    }

    /// Called on the first activation (pressing the voice key): makes the helper process start connecting. Does not block.
    pub fn warm_up(&self) {
        let Some(ui) = &self.shared.ui else { return };
        self.shared.ensure_subscribed();
        ui.warm_up();
    }

    /// Shows or updates the panel. When the helper is available, preedit stays unchanged until a result arrives; preedit is drawn only on timeout, failure, or unavailability.
    pub fn show(&self, content: &VoiceViewContent) {
        self.shared.show(content);
    }

    /// The input level during recording changed: only updates the helper's panel (the volume bar). Preedit has no volume bar, so when the helper is not showing, nothing is done.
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
        self.shared.show(&content); // helper_shown is true, so show does not touch preedit
    }

    /// Panel no longer needed: the helper dismisses it with LINGER or IMMEDIATE; if we drew the preedit, it is cleared.
    pub fn clear(&self, immediate: bool) {
        self.shared.clear(immediate);
    }

    /// Recognition is complete and the final text has been committed: first hand "draft + final text" to the helper as an ENDED/FINAL panel (it uses both for a verification animation),
    /// then dismiss per LINGER. If the helper is not showing, this is the same as `clear(false)`. Text goes only into the Scene, not into logs.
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
                ui.show(subscription, scene, None); // the result need not be waited for: the clear() that follows treats it as an old Scene
            }
        }
        shared.clear(false);
    }

    /// Floating toolbar: whether the input method this is (only the voice engine, e.g. IBus's pinshuo-voice) is the current input method. Sent via
    /// [`UiClient::set_toolbar_active`]; activation also starts connecting.
    pub fn set_toolbar_active(&self, active: bool) {
        let Some(ui) = &self.shared.ui else { return };
        if active {
            self.shared.ensure_subscribed();
            ui.warm_up();
        }
        let subscription = self.shared.state.borrow().subscription;
        if subscription != 0 {
            ui.set_toolbar_active(subscription, active, pinshuo_proto::ui::InputMode::Unspecified);
        }
    }

    /// Requests opening the settings panel (`page` is a page id; empty means the last or first page).
    pub fn open_settings(&self, page: &str) {
        if let Some(ui) = &self.shared.ui {
            ui.open_settings(page);
        }
    }

    /// The panel no longer belongs to voice (focus lost, or taken over by pinyin): dismisses the helper's panel, but does not touch preedit.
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

    /// Clears the preedit this view drew, leaving the helper's panel alone (the field that has it is about to lose focus or receive text).
    pub fn drop_preedit(&self) {
        let drawn = std::mem::take(&mut self.shared.state.borrow_mut().preedit_drawn);
        if drawn {
            self.shared.host.clear_preedit();
        }
    }

    /// Something else now owns the preedit: it is no longer ours to clear.
    pub fn forget_preedit(&self) {
        self.shared.state.borrow_mut().preedit_drawn = false;
    }

    /// The helper is showing the voice panel right now, and preedit is hidden (for tests).
    pub fn helper_showing(&self) -> bool {
        self.shared.state.borrow().helper_shown
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let subscription = self.state.borrow().subscription;
        if let (Some(ui), true) = (&self.ui, subscription != 0) {
            ui.hide(subscription, ExitStyle::Immediate); // when the input context is destroyed, no orphan panel is left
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
        let on_compose = on_pick.clone();
        let on_lane: Weak<Shared> = Rc::downgrade(self);
        let on_forks: Weak<Shared> = Rc::downgrade(self);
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
            choice_picked: Some(Box::new(move |scene_seq, index, text, picks| {
                if let Some(shared) = on_pick.upgrade() {
                    shared.on_choice_input(scene_seq, Some(index), text, picks);
                }
            })),
            choice_composed: Some(Box::new(move |scene_seq, text, picks| {
                if let Some(shared) = on_compose.upgrade() {
                    shared.on_choice_input(scene_seq, None, text, picks);
                }
            })),
            choice_forks: Some(Box::new(move |scene_seq, shown| {
                if let Some(shared) = on_forks.upgrade() {
                    shared.on_choice_forks(scene_seq, shown);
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
        panel.dictation = content.dictation as i32;
        if let Some(idle) = content.idle {
            // At least 1: 0 means there is no countdown.
            panel.idle_left_ms = idle.deadline.saturating_duration_since(Instant::now()).as_millis().max(1) as u32;
            panel.idle_total_ms = idle.total.as_millis() as u32;
        }
        if let Some(choice) = &content.choice {
            panel.choice = Some(VoiceChoice {
                items: choice.items.clone(),
                highlight: choice.highlight,
                countdown_ms: choice.countdown_ms,
                countdown_total_ms: choice.countdown_total_ms,
                auto_index: choice.auto_index,
                differences: choice.differences,
                options: content.options.clone(),
                composed: content.composed.clone(),
                fork_key_seq: content.fork_key.0,
                fork_key: content.fork_key.1 as i32,
                fork_column: content.fork_key.2,
                voice_votes: choice.voice_votes.clone(),
                fork_model: choice.fork_model.clone(),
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
                seq = ui.show(subscription, Self::build_scene(content), None); // 0: the helper is unavailable right now
            }
        }
        let stale_timer = {
            let mut state = self.state.borrow_mut();
            if content.choice.is_none() {
                state.choice_scenes.clear(); // the choice card has been dismissed or replaced: earlier clicks on its Scene are no longer valid
            } else if seq != 0 {
                state.choice_scenes.insert(seq);
            }
            if content.choice.is_none() && content.lanes.len() >= 2 {
                if seq != 0 {
                    state.lane_scenes.insert(seq);
                }
            } else {
                state.lane_scenes.clear(); // the lane view has been dismissed or replaced by the choice card: earlier clicks on its Scene are no longer valid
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
        // Confirmed: preedit stays hidden, and the helper updates its own panel.
        // The helper is unavailable (no Scene sent) or has already fallen back to preedit: draw it.
        // A Scene was just sent and the result has not arrived: do not draw yet; wait for SHOWN or a timeout/failure (`fall_back`) to decide, otherwise preedit would also flash when the helper works normally.
        // In preview mode (the helper cannot replace the system UI), preedit is always drawn anyway, so there is no waiting for a reply.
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
            // Clear only the preedit we drew ourselves. If we never drew one (a tap, the helper is showing, or it was already cleared once), do not touch it: it may be the application's or another input method's preedit.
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
                return; // result of an old Scene: the newest one wins
            }
            s.result_timer.take()
        };
        drop(timer);
        if state == DisplayState::Shown {
            // Preview mode (the helper cannot overlay): it shows its own, and the system UI stays as it is.
            if !self.ui.as_ref().is_some_and(|ui| ui.can_replace_system_ui()) {
                return;
            }
            let was_drawn = {
                let mut s = self.state.borrow_mut();
                s.helper_shown = true;
                std::mem::take(&mut s.preedit_drawn)
            };
            if was_drawn && !self.host.pinyin_composing() {
                self.host.clear_preedit(); // pinyin took over preedit, so it must not be cleared here
            }
            return;
        }
        // HIDDEN (a Scene with a panel was hidden) and FAILED: the helper is not showing it, so the system UI takes over.
        self.host.log_warn(&format!("pinshuo: voice view not shown by helper (failure {}); using preedit", failure as i32));
        self.fall_back();
    }

    fn on_choice_input(&self, scene_seq: u64, index: Option<u32>, text: Composed, picks: OptionPicks) {
        if scene_seq == 0 || !self.state.borrow().choice_scenes.contains(&scene_seq) {
            return;
        }
        (self.choice_input)(index, text, picks);
    }

    fn on_choice_forks(&self, scene_seq: u64, shown: bool) {
        if scene_seq != 0 && self.state.borrow().choice_scenes.contains(&scene_seq) {
            (self.forks_shown)(shown);
        }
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
