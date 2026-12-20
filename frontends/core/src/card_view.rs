//! Candidate card view: where the pinyin candidate window is drawn. Framework-independent (decisions 0004, 0005, 0006), parallel to the voice view (`VoiceView`). Corresponds to the C++ `card-view.*`.
//!
//! Two destinations:
//! - The UI helper process (pinshuo-ui, via [`UiClient`]): the candidate card, with a running total line (text already committed in this round of continuous input), following the caret.
//! - The input framework's own preedit and candidate window (the adapter's `render`): the fallback path.
//!
//! # When the helper process is used (a Scene is sent only if all of these hold)
//! 0. The setting "candidate window style" is not "system" ([`candidate_ui`](crate::candidate_ui), default is Pinshuo's own). If system is chosen, nothing is sent and the system candidate window is drawn as usual.
//! 1. The helper process is connected and reports that both overlay and caret_follow are true. The system candidate window that the card replaces follows the caret;
//!    replacing it with a window that cannot overlay other windows, or that does not follow the caret, would be a regression, not an upgrade.
//! 2. The frontend can supply a caret rectangle in global coordinates: X11 (fcitx5 and IBus give root-window coordinates under X11).
//!    Under Wayland the rectangle the framework gives is relative to the application window and cannot be converted to a global position; but if the helper process reports `locates_system_popup`
//!    (KDE: it knows where the system candidate window is through a KWin script), the card is sent anyway, without a caret, and the **system UI is still drawn and not hidden** (the compositor must see it to position it;
//!    after the helper positions it successfully, it makes it transparent itself). Otherwise under Wayland nothing is sent, and the system candidate window stays as it is.
//!
//! The voice panel is not subject to these two rules: it is always at a fixed position, so there is no "system candidate window" to compare with.
//!
//! # Rules (the contract's "the helper process must reply")
//! - The system UI is hidden only after `SceneResult=SHOWN` is received for the current Scene (while [`CardView::helper_showing`] is true).
//! - If none is received (within [`SCENE_RESULT_TIMEOUT`]), FAILED is received, the stream breaks, or the conditions no longer hold: the system UI is restored at once, and the controller is notified via `system_ui_changed` to redraw.
//! - This means that between sending the first Scene of each round of input and receiving SHOWN, the system candidate window is drawn for an instant; later Scenes in the same round do not flicker again.
//!
//! # Running total line
//! The frontend keeps the total (contract); the helper process only displays it. A round runs from the first composition to a stop: each committed text is appended to the running total; between two words
//! the card keeps only the running total (dismissal style LINGER). A round ends when the composition ends without a commit (Esc, backspace to empty), a non-letter key is passed straight to the application,
//! focus is lost or the application resets, or [`RUN_IDLE`] passes with no new composition. On end, the running total is cleared.
//!
//! # Threading and privacy
//! Everything is called on the framework's main thread; `UiClient`'s callbacks return to the main thread via `UiHost::main_thread_poster`.
//! Preedit, candidates and the running total are placed only in the Scene and are never written to logs.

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

/// The time the running total stays on the helper process between two words (same as the helper's LINGER); also the idle limit of one round of input.
pub const RUN_IDLE: Duration = Duration::from_millis(1500);

/// The card that should be shown right now.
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
    /// The card that should be shown right now; `None` means none.
    content: Option<Content>,
    run_text: String,
    caret: Option<CaretRect>,
    last_sent_caret: Option<CaretRect>,
    /// The most recently sent Scene that is still awaiting a result (or has just received one).
    latest_seq: u64,
    /// The latest Scene's result was SHOWN, and it can replace the system UI.
    helper_shown: bool,
    /// The helper process has our card (a Scene was sent and it has not been hidden).
    outstanding: bool,
    result_timer: Option<TimerHandle>,
    idle_timer: Option<TimerHandle>,
}

struct Shared {
    host: Rc<dyn UiHost>,
    ui: Option<Arc<UiClient>>,
    system_ui_changed: Box<dyn Fn()>,
    state: RefCell<State>,
    /// Destination for mouse selections (the controller registers it during streaming segmented input); if none, selections are ignored.
    picker: RefCell<Option<Rc<dyn Fn(CardPick)>>>,
}

/// The candidate card view. One per input context.
pub struct CardView {
    shared: Rc<Shared>,
}

impl CardView {
    /// `ui` is `None` when the helper process is not used. `system_ui_changed`: `helper_showing()` changed for an asynchronous reason
    /// (SHOWN, timeout, failure, stream break), and the controller must redraw the system UI.
    pub fn new(host: Rc<dyn UiHost>, ui: Option<Arc<UiClient>>, system_ui_changed: impl Fn() + 'static) -> CardView {
        CardView {
            shared: Rc::new(Shared { host, ui, system_ui_changed: Box::new(system_ui_changed), state: RefCell::new(State::default()), picker: RefCell::new(None) }),
        }
    }

    /// Called on the first composition: makes the helper process start connecting. Does not block.
    pub fn warm_up(&self) {
        let Some(ui) = &self.shared.ui else { return };
        self.shared.ensure_subscribed();
        ui.warm_up();
    }

    /// Pinshuo becomes / stops being the current input method (activated / deactivated in the input context). Shown through the helper process's floating toolbar ([`UiClient::set_toolbar_active`]),
    /// activation also makes the helper process start connecting. Not subject to the card's SceneResult rules. The state is revoked automatically when the view is destroyed.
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

    /// Requests opening the settings panel ("Settings..." in the input method status area). An empty `page` means the last one or the first page.
    pub fn open_settings(&self, page: &str) {
        if let Some(ui) = &self.shared.ui {
            ui.open_settings(page);
        }
    }

    /// Pinyin state changed. `committed` is the text this result committed (empty if none), appended to the running total. `caret` is the current caret rectangle (`None` if unavailable).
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
            // Composition ended without a commit (Esc, backspace to empty, composition lost): this round ends.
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
            shared.state.borrow_mut().idle_timer.take() // a new word has started; this round is not idle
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

    /// Registers the destination for mouse selections (segments of the segment bar, rows of the candidate page).
    pub fn set_picker(&self, picker: impl Fn(CardPick) + 'static) {
        *self.shared.picker.borrow_mut() = Some(Rc::new(picker));
    }

    /// The caret moved (window moved, application reported again). If no card is shown, it is only noted.
    pub fn caret_moved(&self, caret: Option<CaretRect>) {
        self.shared.caret_moved(caret);
    }

    /// This round ends: dismisses the card (fades out per LINGER when `immediate` is false) and clears the running total.
    pub fn end_run(&self, immediate: bool) {
        self.shared.end_run(immediate);
    }

    /// The helper process is showing the candidate card right now, so the system preedit and candidate window should be hidden.
    pub fn helper_showing(&self) -> bool {
        self.shared.state.borrow().helper_shown
    }

    /// Whether the running total has content. Its content is not exposed; tests and logs only need to know whether it exists.
    pub fn has_run(&self) -> bool {
        !self.shared.state.borrow().run_text.is_empty()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let subscription = self.state.borrow().subscription;
        if let (Some(ui), true) = (&self.ui, subscription != 0) {
            ui.hide(subscription, ExitStyle::Immediate); // when the input context is destroyed, no orphan card is left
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
            // The card has no cancel button: cancel_requested and choice_picked are left empty.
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

    /// Wayland: the card is placed at the system candidate window's position; the system UI is drawn as usual.
    fn locator_mode(&self) -> bool {
        self.ui.as_ref().is_some_and(|ui| ui.platform() == Platform::LinuxWayland)
    }

    fn eligible(&self) -> bool {
        let Some(ui) = &self.ui else { return false };
        let state = self.state.borrow();
        if state.subscription == 0 {
            return false;
        }
        // The setting is "system": no card is sent; the system preedit and candidate window are drawn as usual (re-read every time; a change takes effect on the next key press).
        if !custom_candidates_enabled() {
            return false;
        }
        // X11, Windows: the caret rectangle is in global coordinates (on Windows it is screen physical pixels, which the helper converts to logical pixels); pass it straight to the helper process.
        if matches!(ui.platform(), Platform::LinuxX11 | Platform::Windows) {
            return state.caret.is_some() && ui.can_follow_caret();
        }
        // Wayland: the rectangle the framework gives is relative to the application window and cannot be used as a global position. But if the helper process can find the system candidate window's position itself (KWin), a card can be sent;
        // in that case the caret is not used. In other cases nothing is sent, and the system candidate window stays as it is.
        if self.locator_mode() {
            return ui.can_replace_system_ui() && ui.locates_system_popup();
        }
        false
    }

    fn placement(&self) -> Placement {
        // Wayland: the caret rectangle is relative to the application window, so nothing is sent. The helper process places it at the system candidate window's position.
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
            // Source information from multi-pinyin-backend setups is passed to the helper process as is (only engine ids, no pinyin or candidate text).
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
            if page.picture_ids.len() == page.texts.len()
                && page.picture_ids.iter().any(|id| !id.is_empty())
            {
                out.picture_ids = page.picture_ids.clone();
                card.thumbnails = crate::image_paste::resolve_thumbnails(&page.picture_ids);
            }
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

    /// The conditions no longer hold (caret lost, helper process can no longer follow): dismisses the card already sent, and the system UI takes over.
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
        // In the callback the controller reads helper_showing(): here the state must not still be borrowed.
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
        // Wayland: the position is tracked by the helper process against the system candidate window; caret changes are unrelated to it.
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
            self.send(true); // conditions changed: either it can be sent now, or it should be hidden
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
        // No card now: the system UI has nothing to draw anyway, but the state must be restored, so the next round starts from "not confirmed".
        self.set_shown(false, false); // synchronous call: the controller redraws next
    }

    fn on_scene_result(&self, seq: u64, state: DisplayState, failure: DisplayFailure) {
        let old = {
            let mut st = self.state.borrow_mut();
            if seq == 0 || seq != st.latest_seq {
                return; // result of an old Scene: the newest one wins
            }
            st.result_timer.take()
        };
        drop(old);
        if state == DisplayState::Shown {
            let can_replace = self.ui.as_ref().is_some_and(|ui| ui.can_replace_system_ui());
            if !can_replace {
                return; // preview mode etc.: it shows its own, and the system UI stays as it is
            }
            // Wayland: the system candidate window is what the helper process positions against, so it must keep being drawn. The helper makes it transparent itself after positioning succeeds;
            // if it disappears or stops replying, the system candidate window comes back automatically (contract locates_system_popup). So the system UI is not hidden here.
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

    /// The helper process reports that the user clicked the card. Only clicks on the latest card are accepted: if `scene_seq` is not the latest (the content had changed by the time the user clicked),
    /// or the candidate snapshot does not match the current page, the click is dropped, so that what was clicked is not something other than what was seen.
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
