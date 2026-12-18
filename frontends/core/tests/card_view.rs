//! Tests for the candidate card view (`CardView`): when a card is sent, position, the cumulative run line, falling back to the system UI, and the floating toolbar and settings entry (view side).
//! No input method framework is involved. Corresponds to the card-*, toolbar-* and settings-* scenarios in C++ `voice-core-harness.cpp`.
//!
//! In C++ these scenarios are driven through `PinyinController` + the fake Gateway. `PinyinController` belongs to the pinyin module, so here `PinyinView` drives `CardView` directly
//! (what the controller does is turn the Gateway results into a `PinyinView` and then call `CardView::show`).
//! The controller side of this (keys, Esc, focus-out turning into `show`/`end_run`, and how the system UI is redrawn following `helper_showing()`) is in the pinyin module's tests.
//! The helper process is the real tonic server in `tests/common/fake_helper.rs`.

#[path = "common/fake_helper.rs"]
mod fake_helper;
#[path = "common/ui_rig.rs"]
mod ui_rig;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, OnceLock};

use pinshuo_frontend_core::card_view::{CardView, RUN_IDLE};
use pinshuo_frontend_core::types::{CandidatePageView, CardPick, CaretRect, Lane, PinyinView, SegmentChip};
use pinshuo_frontend_core::ui_client::{UiClient, SCENE_RESULT_TIMEOUT};
use pinshuo_proto::client::PreferredReason;
use pinshuo_proto::ui::{ExitStyle, Platform};

use fake_helper::HelperReply;
use ui_rig::{ms, TestHost, UiRig, WAIT};

/// The whole test process uses one empty config directory: the `candidate-ui` setting is re-read before every card is sent,
/// so a `system` in `~/.config/pinshuo/candidate-ui` on the developer machine must not affect the assertions here.
fn isolate_config() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        dir
    });
}

const CARET: CaretRect = CaretRect { x: 100.0, y: 200.0, width: 2.0, height: 20.0 };

fn page(texts: &[&str]) -> CandidatePageView {
    CandidatePageView {
        snapshot: 1,
        page_count: 1,
        page_size: 5,
        total: texts.len() as u32,
        texts: texts.iter().map(|t| t.to_string()).collect(),
        ..Default::default()
    }
}

/// Composing: preedit + candidates.
fn composing(preedit: &str, texts: &[&str]) -> PinyinView {
    PinyinView { composing: true, preedit: preedit.into(), cursor: preedit.len() as u32, page: page(texts), system_ui: true, segments: vec![] }
}

/// Not composing (between two words, or this run has ended).
fn idle() -> PinyinView {
    PinyinView::default()
}

/// One input context: a fake adapter layer + the candidate card view + the number of times `system_ui_changed` was called.
struct Ctx {
    host: Rc<TestHost>,
    card: CardView,
    changes: Rc<Cell<u32>>,
}

impl Ctx {
    fn new(ui: Option<&Arc<UiClient>>) -> Ctx {
        isolate_config();
        let host = TestHost::new();
        let changes = Rc::new(Cell::new(0));
        let counter = changes.clone();
        let card = CardView::new(host.clone(), ui.cloned(), move || counter.set(counter.get() + 1));
        Ctx { host, card, changes }
    }

    fn pump_until(&self, pred: impl FnMut() -> bool) -> bool {
        self.host.pump_until(pred, WAIT)
    }

    fn pump_for(&self, millis: u64) {
        self.host.pump_for(ms(millis));
    }

    /// No input content in the log (preedit, candidates, run line).
    fn log_is_clean(&self) -> bool {
        let all: Vec<String> = self.host.warnings.borrow().iter().chain(self.host.infos.borrow().iter()).cloned().collect();
        all.iter().all(|line| !line.contains("你") && !line.contains("好") && !line.contains("ni"))
    }
}

fn scenes_at_least(ctx: &Ctx, rig: &UiRig, n: usize) -> bool {
    ctx.pump_until(|| rig.helper().scene_count() >= n)
}

/// First let the helper process connect (deterministic: otherwise it is not certain which arrives first, the first key or the connection), then show preedit "ni" and three candidates.
/// When `expect_shown` is true, SHOWN is processed before returning (the system UI has collapsed).
fn start_card(ctx: &Ctx, rig: &UiRig, expect_shown: bool) -> bool {
    rig.client().warm_up();
    if !ctx.pump_until(|| rig.client().usable()) {
        return false;
    }
    ctx.card.show(&composing("ni", &["你", "尼", "泥"]), "", Some(CARET));
    if !expect_shown {
        return true;
    }
    ctx.pump_until(|| rig.helper().scene_count() >= 1 && ctx.card.helper_showing())
}

// ---------------------------------------------------------------------------
// Candidate card
// ---------------------------------------------------------------------------

/// All conditions hold: the card is in the helper process, the position arrives before the Scene, the system candidate window collapses after SHOWN; the run line accumulates across words.
#[test]
fn card_shown() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true), "the helper connects, gets the card and the system candidates are withdrawn after SHOWN");
    assert_eq!(rig.helper().scene_count(), 1, "one key produced one scene");
    let first = rig.helper().scenes()[0].clone();
    assert!(first.has_card && !first.has_voice, "the scene carries a card and no voice panel");
    assert_eq!(first.card_preedit, "ni");
    assert_eq!(first.card_texts, ["你", "尼", "泥"], "the card has the preedit and the candidate page");
    assert!(first.card_run.is_empty(), "no run text yet");
    assert_eq!(ctx.changes.get(), 1, "the controller was told once that the system UI changed (SHOWN)");
    let where_ = rig.helper().placements();
    assert!(
        where_.len() == 1 && where_[0].known && where_[0].x == 100.0 && where_[0].y == 200.0 && where_[0].width == 2.0 && where_[0].height == 20.0,
        "the caret rectangle is sent as the placement"
    );
    assert_eq!(where_[0].scenes_before, 0, "the placement arrives before the scene");

    // "1" selected the first candidate and committed "你": between two words.
    ctx.card.show(&idle(), "你", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2), "the between-words scene reaches the helper");
    let between = rig.helper().scenes()[1].clone();
    assert!(
        between.has_card && between.card_preedit.is_empty() && between.card_texts.is_empty() && between.card_run == "你" && between.exit == ExitStyle::Linger as i32,
        "between two words the card is only the run text, and it lingers"
    );
    assert!(ctx.card.has_run());

    // The next word begins: the system UI is still collapsed (no flashing within one run), and this Scene's SHOWN has not arrived yet.
    ctx.card.show(&composing("h", &["好", "和"]), "", Some(CARET));
    assert!(ctx.card.helper_showing(), "inside a run the system candidates stay withdrawn at once (no flash between words)");
    assert!(scenes_at_least(&ctx, &rig, 3));
    let third = rig.helper().scenes()[2].clone();
    assert!(third.card_run == "你" && third.card_preedit == "h", "the next card carries the run text so far");
    ctx.card.show(&idle(), "好", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 4) && rig.helper().scenes()[3].card_run == "你好", "the run text accumulates the committed words");

    // Idle: while the run line fades out in the helper process, the frontend also ends this run.
    assert!(ctx.host.fire_timers(RUN_IDLE) >= 1, "the idle timer is armed after a commit");
    assert!(scenes_at_least(&ctx, &rig, 5));
    let fifth = rig.helper().scenes()[4].clone();
    assert!(!fifth.has_card && fifth.exit == ExitStyle::Linger as i32, "when the run goes idle the card is dismissed with the linger exit");
    assert!(!ctx.card.has_run(), "the run text is cleared");
    ctx.card.show(&composing("n", &["你"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 6) && rig.helper().scenes()[5].card_run.is_empty(), "a new run starts with an empty run text");
    assert!(ctx.log_is_clean(), "no input content appears in the log");
}

/// A new composition cancels the "idle" timer: the idle timer between two words is cancelled when the next word begins, so it does not end the run early.
#[test]
fn a_new_word_cancels_the_idle_timer() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true));
    ctx.card.show(&idle(), "你", Some(CARET));
    ctx.card.show(&composing("h", &["好"]), "", Some(CARET));
    ctx.host.fire_timers(RUN_IDLE);
    ctx.pump_for(200);
    assert!(ctx.card.has_run(), "the run is still going after the old idle time would have passed");
    assert!(rig.helper().scenes().iter().all(|s| s.has_card), "no dismiss scene was sent");
}

/// Source information for multi-backend pinyin (decision 0014) passes unchanged into the card Scene; a single-backend result has none of these fields, so the Scene has none either.
#[test]
fn card_carries_pinyin_sources() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    rig.client().warm_up();
    assert!(ctx.pump_until(|| rig.client().usable()), "the helper connects");
    let mut multi = composing("ni", &["你", "霓虹"]);
    multi.page.sources = vec![vec!["a".into(), "b".into()], vec!["b".into()]];
    multi.page.lanes = vec![Lane { engine_id: "a".into(), active: true }, Lane { engine_id: "b".into(), active: false }];
    multi.page.preferred = PreferredReason::Consensus;
    ctx.card.show(&multi, "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 1), "the scene reaches the helper");
    let scene = rig.helper().scenes()[0].clone();
    assert_eq!(scene.card_sources, ["a,b", "b"], "each candidate carries the engines that gave it");
    assert_eq!(scene.card_lanes, ["a", "b!"], "the lanes carry who took part and who dropped out");
    assert_eq!(scene.card_preferred, PreferredReason::Consensus as i32, "the reason for the first candidate is passed on");

    // A page with no source information: the Scene has none either.
    ctx.card.show(&composing("nih", &["你", "尼"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2), "the second scene reaches the helper");
    let plain = rig.helper().scenes()[1].clone();
    assert!(plain.card_sources.is_empty() && plain.card_lanes.is_empty() && plain.card_preferred == 0, "a single-backend page adds nothing to the scene");

    // Source length does not match the candidates: treated as absent.
    let mut skewed = composing("nih", &["你", "尼"]);
    skewed.page.sources = vec![vec!["a".into()]];
    ctx.card.show(&skewed, "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 3));
    assert!(rig.helper().scenes()[2].card_sources.is_empty(), "sources that do not match the candidates one to one are dropped");
}

/// The helper process cannot follow the caret: no card is sent, and the system candidate window stays as it is.
#[test]
fn card_no_follow() {
    let rig = UiRig::new();
    rig.helper().caret_follow.store(false, SeqCst);
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, false), "keys are consumed");
    ctx.pump_for(300);
    let c = rig.client();
    assert!(c.usable() && c.can_replace_system_ui() && !c.can_follow_caret(), "the helper can overlay but cannot follow the caret");
    assert!(rig.helper().scene_count() == 0 && rig.helper().placements().is_empty(), "no card and no placement is sent");
    assert!(!ctx.card.helper_showing(), "the system candidates are drawn");
}

/// Wayland: the caret rectangle the framework gives is not in global coordinates, so no card is sent.
#[test]
fn card_wayland() {
    let rig = UiRig::on(Platform::LinuxWayland);
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, false), "keys are consumed");
    ctx.pump_for(300);
    assert!(rig.client().can_follow_caret(), "the helper itself could follow a caret");
    assert!(rig.helper().scene_count() == 0 && rig.helper().placements().is_empty(), "but on Wayland no card and no placement is sent");
    assert!(!ctx.card.helper_showing(), "the system candidates are drawn");
}

/// Wayland, and the helper process can position the system candidate window itself (KWin): a card is sent without a caret; the system candidate window is still drawn as usual (the compositor needs to see it), and SHOWN does not collapse it either.
#[test]
fn card_wayland_locator() {
    let rig = UiRig::on(Platform::LinuxWayland);
    rig.helper().locates_popup.store(true, SeqCst);
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, false), "keys are consumed");
    assert!(scenes_at_least(&ctx, &rig, 1), "the card is sent on Wayland when the helper locates the system popup");
    assert!(rig.client().locates_system_popup(), "the client knows the helper locates the popup");
    let first = rig.helper().scenes()[0].clone();
    assert!(first.has_card && first.card_preedit == "ni" && first.card_texts.len() == 3, "the card carries the preedit and the candidates");
    let where_ = rig.helper().placements();
    assert!(where_.len() == 1 && !where_[0].known, "the placement says no caret is known (the framework's rectangle is window-relative)");
    ctx.pump_for(300); // SHOWN has already arrived
    assert!(!ctx.card.helper_showing(), "SHOWN does not withdraw the system candidates: the compositor needs them to locate the card");
    assert_eq!(ctx.changes.get(), 0, "and the controller is not told to redraw");
    ctx.card.caret_moved(Some(CaretRect { x: 300.0, y: 400.0, width: 2.0, height: 20.0 }));
    ctx.pump_for(200);
    assert_eq!(rig.helper().placements().len(), 1, "caret movements are not forwarded on Wayland");
    assert!(ctx.log_is_clean(), "no input content appears in the log");
}

/// No caret: nothing is sent; once the caret exists, caret_moved sends the card and collapses the system window.
#[test]
fn card_no_caret() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    rig.client().warm_up();
    assert!(ctx.pump_until(|| rig.client().usable()));
    ctx.card.show(&composing("ni", &["你", "尼", "泥"]), "", None);
    ctx.pump_for(300);
    assert_eq!(rig.helper().scene_count(), 0, "without a caret no card is sent");
    assert!(!ctx.card.helper_showing(), "the system candidates are drawn");
    ctx.card.caret_moved(Some(CaretRect { x: 10.0, y: 20.0, width: 1.0, height: 16.0 }));
    assert!(
        ctx.pump_until(|| rig.helper().scene_count() >= 1 && ctx.card.helper_showing()),
        "when the caret becomes known the card is sent and the system candidates are withdrawn"
    );
    assert_eq!(rig.helper().placements()[0].x, 10.0, "with the new caret as its placement");
}

/// The caret moved: only the new position is sent; no Scene is resent.
#[test]
fn card_caret_moves() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true), "the card is shown");
    ctx.card.caret_moved(Some(CaretRect { x: 300.0, y: 400.0, width: 2.0, height: 20.0 }));
    assert!(ctx.pump_until(|| rig.helper().placements().len() >= 2), "the new caret reaches the helper");
    let where_ = rig.helper().placements();
    assert!(where_[1].x == 300.0 && where_[1].y == 400.0 && where_[1].scenes_before == 1, "it is a placement on its own, after the one scene");
    assert_eq!(rig.helper().scene_count(), 1, "no new scene is sent for a caret move");
    ctx.card.caret_moved(Some(CaretRect { x: 300.0, y: 400.0, width: 2.0, height: 20.0 })); // position unchanged: nothing is sent
    ctx.pump_for(150);
    assert_eq!(rig.helper().placements().len(), 2, "an unchanged caret sends nothing");
    // The caret is lost: the system candidate window takes over and the card collapses.
    let changes = ctx.changes.get();
    ctx.card.caret_moved(None);
    assert!(!ctx.card.helper_showing(), "a lost caret gives the system candidates back at once");
    assert_eq!(ctx.changes.get(), changes + 1, "and the controller is told");
    assert!(ctx.pump_until(|| rig.helper().scene_count() >= 2) && !rig.helper().scenes().last().unwrap().has_card, "and the card is dismissed");
}

/// The helper process replies FAILED: the system candidate window does not collapse (or collapses back), and the log only has the reason.
#[test]
fn card_failed() {
    let rig = UiRig::new();
    rig.helper().set_reply(HelperReply::Failed);
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, false), "keys are consumed");
    assert!(scenes_at_least(&ctx, &rig, 1), "the card is sent");
    assert!(ctx.pump_until(|| ctx.host.warning_contains("not shown by helper")), "the fall-back is logged");
    assert!(!ctx.card.helper_showing(), "FAILED leaves the system candidates drawn");
    assert!(ctx.log_is_clean(), "the log has no input content");
    assert!(ctx.host.pending_timers() == 0, "the result timer was cancelled by the answer");
}

/// The helper process does not reply: after something was shown, the system candidate window comes back 200 ms later.
#[test]
fn card_timeout() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true), "the card is shown");
    rig.helper().set_reply(HelperReply::Silent);
    ctx.card.show(&composing("nih", &["你好"]), "", Some(CARET));
    assert!(ctx.card.helper_showing(), "while the answer is pending the system candidates stay withdrawn");
    assert!(scenes_at_least(&ctx, &rig, 2), "the next card reaches the helper");
    let changes = ctx.changes.get();
    ctx.host.fire_timers(SCENE_RESULT_TIMEOUT);
    assert!(!ctx.card.helper_showing(), "without an answer in 200 ms the system candidates come back");
    assert_eq!(ctx.changes.get(), changes + 1, "and the controller is told");
    assert!(ctx.host.warning_contains("no scene result in time"), "the timeout is logged");
}

/// The result of one Scene arrives late: the latest Scene wins, and an old result does not move the system UI.
#[test]
fn card_ignores_results_of_older_scenes() {
    let rig = UiRig::new();
    rig.helper().set_reply(HelperReply::Silent);
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, false));
    assert!(scenes_at_least(&ctx, &rig, 1));
    ctx.card.show(&composing("nih", &["你好"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2));
    // A late FAILED for the first Scene must not affect the second.
    assert!(rig.helper().push_scene_result(1, pinshuo_proto::ui::DisplayState::Failed, pinshuo_proto::ui::DisplayFailure::RenderError));
    ctx.pump_for(200);
    assert!(!ctx.host.warning_contains("not shown by helper"), "an old scene's FAILED is ignored");
    assert!(rig.helper().push_scene_result(2, pinshuo_proto::ui::DisplayState::Shown, pinshuo_proto::ui::DisplayFailure::Unspecified));
    assert!(ctx.pump_until(|| ctx.card.helper_showing()), "the latest scene's SHOWN withdraws the system candidates");
}

/// The stream drops: the system candidate window comes back.
#[test]
fn card_link_lost() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true), "the card is shown");
    let changes = ctx.changes.get();
    rig.helper().drop_stream();
    assert!(ctx.pump_until(|| !ctx.card.helper_showing()), "when the helper goes away the system candidates come back");
    assert_eq!(ctx.changes.get(), changes + 1, "the controller is told to redraw");
    assert!(!rig.client().usable(), "the client is no longer usable");
    assert!(ctx.host.info_contains("helper unavailable"), "logged with the fixed reason");
    assert!(ctx.log_is_clean());
}

/// End of a run: non-letter keys, Esc, focus-out.
#[test]
fn card_run_ends() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true), "the card is shown");
    ctx.card.show(&idle(), "你", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2) && rig.helper().scenes()[1].card_run == "你", "a word is picked and the run starts");

    // A non-letter key (space) is passed back to the application; the controller tells the view "not composing, nothing committed": the run ends.
    ctx.card.show(&idle(), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 3));
    let third = rig.helper().scenes()[2].clone();
    assert!(!third.has_card && third.exit == ExitStyle::Immediate as i32, "it ends the run: the card is dismissed at once");
    assert!(!ctx.card.has_run() && !ctx.card.helper_showing(), "the run text is gone and the system UI is the owner again");
    ctx.card.show(&composing("h", &["好"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 4) && rig.helper().scenes()[3].card_run.is_empty(), "the next run starts with an empty run text");

    // Esc: composition cancelled, nothing committed, the run ends.
    ctx.card.show(&idle(), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 5));
    let fifth = rig.helper().scenes()[4].clone();
    assert!(!fifth.has_card && fifth.exit == ExitStyle::Immediate as i32, "cancelling dismisses the card at once");

    // Focus out: the controller calls end_run, and the card collapses.
    ctx.card.show(&composing("n", &["你"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 6), "a new word shows a card");
    ctx.card.end_run(true);
    assert!(scenes_at_least(&ctx, &rig, 7));
    let seventh = rig.helper().scenes()[6].clone();
    assert!(!seventh.has_card && seventh.exit == ExitStyle::Immediate as i32, "losing focus dismisses the card at once");
    // Already collapsed: ending again sends nothing.
    ctx.card.end_run(true);
    ctx.pump_for(200);
    assert_eq!(rig.helper().scene_count(), 7, "ending a run that has no card sends nothing");
}

/// View destroyed (input context destroyed): leaves no orphan card, and also revokes the toolbar state.
#[test]
fn dropping_the_view_dismisses_its_card_and_withdraws_its_toolbar() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    ctx.card.set_toolbar_active(true);
    assert!(ctx.pump_until(|| rig.helper().toolbars().last().is_some_and(|t| t.active)), "the toolbar is active");
    assert!(start_card(&ctx, &rig, true));
    let Ctx { host, card, .. } = ctx;
    drop(card);
    assert!(host.pump_until(|| rig.helper().scene_count() >= 2, WAIT), "the card is dismissed");
    let last = rig.helper().scenes().pop().unwrap();
    assert!(!last.has_card && last.exit == ExitStyle::Immediate as i32, "at once, not lingering");
    assert!(host.pump_until(|| rig.helper().toolbars().last().is_some_and(|t| !t.active), WAIT), "and the toolbar state is withdrawn");
}

/// No helper process: this layer simply does not exist.
#[test]
fn card_no_helper() {
    let rig = UiRig::absent();
    let ctx = Ctx::new(Some(rig.client()));
    ctx.card.show(&composing("ni", &["你", "尼"]), "", Some(CARET));
    assert!(!ctx.card.helper_showing(), "the system candidates are drawn as before");
    assert!(!rig.client().usable(), "the client is not usable");
    ctx.card.end_run(true);

    // No UiClient (PINSHUO_UI=off): the same.
    let none = Ctx::new(None);
    none.card.warm_up();
    none.card.set_toolbar_active(true);
    none.card.open_settings("voice");
    none.card.show(&composing("ni", &["你"]), "", Some(CARET));
    assert!(!none.card.helper_showing());
    none.card.show(&idle(), "你", Some(CARET));
    assert!(none.card.has_run(), "the run text is still tracked without a helper");
    none.card.end_run(true);
    assert!(!none.card.has_run());
}

// ---------------------------------------------------------------------------
// Floating toolbar and settings entry: Toolbar, OpenSettings (not bound by the SceneResult rule)
// ---------------------------------------------------------------------------

fn last_toolbar(rig: &UiRig, active: bool) -> bool {
    rig.helper().toolbars().last().is_some_and(|t| t.active == active)
}

/// Pinshuo becomes the current input method: the helper process receives active=true; when it stops being one, it receives false. Toolbar messages carry no seq and do not affect the Scene sequence numbers.
#[test]
fn toolbar_active() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    rig.client().warm_up();
    assert!(ctx.pump_until(|| rig.client().usable()), "the helper connects");
    assert!(rig.client().supports_toolbar() && rig.client().supports_settings_panel(), "the client knows the helper has a toolbar and a settings panel");
    assert!(rig.helper().toolbars().is_empty(), "nothing is sent while no input method is active");
    ctx.card.set_toolbar_active(true);
    assert!(ctx.pump_until(|| last_toolbar(&rig, true)), "activating the engine sends Toolbar active=true");
    ctx.card.set_toolbar_active(true);
    ctx.pump_for(150);
    assert_eq!(rig.helper().toolbars().len(), 1, "an unchanged state is not sent again");
    ctx.card.set_toolbar_active(false);
    assert!(ctx.pump_until(|| last_toolbar(&rig, false)), "deactivating the engine sends Toolbar active=false");
    assert!(rig.helper().toolbars().len() == 2 && rig.helper().scene_count() == 0, "two Toolbar messages and no Scene were sent");
    let t = &rig.helper().toolbars()[0];
    assert!(t.badge.is_empty() && t.busy_label.is_empty(), "the toolbar has no badge and no busy label");
}

/// Activation itself makes the helper process start connecting (the first activation does not block), and after connecting it receives the current state.
#[test]
fn toolbar_activate_connects() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(!rig.client().usable(), "the client has not connected yet");
    ctx.card.set_toolbar_active(true);
    assert!(ctx.pump_until(|| last_toolbar(&rig, true)), "activating warms the client up and the state arrives once it is connected");
    ctx.pump_for(150);
    assert_eq!(rig.helper().toolbars().len(), 1, "the state is sent once");
}

/// Deactivation does not connect to the helper process just to send "deactivated" (with no subscription it does nothing).
#[test]
fn deactivating_a_view_that_never_activated_does_not_connect() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    ctx.card.set_toolbar_active(false);
    ctx.pump_for(300);
    assert_eq!(rig.helper().hello_count(), 0, "no connection was started");
}

/// Each view records its own state: any one active means active; when a view is destroyed (input context destroyed) its state is revoked.
#[test]
fn toolbar_two_contexts() {
    let rig = UiRig::new();
    let a = Ctx::new(Some(rig.client()));
    let b = Ctx::new(Some(rig.client()));
    a.card.set_toolbar_active(true);
    assert!(a.pump_until(|| last_toolbar(&rig, true)), "the first context becomes active");
    b.card.set_toolbar_active(true);
    b.card.set_toolbar_active(false);
    a.pump_for(200);
    assert_eq!(rig.helper().toolbars().len(), 1, "another context coming and going does not change the overall state");
    b.card.set_toolbar_active(true);
    a.card.set_toolbar_active(false);
    a.pump_for(200);
    assert_eq!(rig.helper().toolbars().len(), 1, "the overall state stays active while any context is active");
    drop(b); // input context destroyed
    assert!(a.pump_until(|| last_toolbar(&rig, false)), "when the last active context is destroyed the toolbar goes inactive");
}

/// The helper process reports no toolbar: nothing is sent. Likewise for the settings entry.
#[test]
fn toolbar_unsupported() {
    let rig = UiRig::new();
    rig.helper().toolbar.store(false, SeqCst);
    rig.helper().settings_panel.store(false, SeqCst);
    let ctx = Ctx::new(Some(rig.client()));
    ctx.card.set_toolbar_active(true);
    assert!(ctx.pump_until(|| rig.client().usable()), "the helper connects");
    assert!(!rig.client().supports_toolbar() && !rig.client().supports_settings_panel(), "the client knows the helper cannot do either");
    ctx.card.set_toolbar_active(false);
    ctx.card.set_toolbar_active(true);
    ctx.card.open_settings("");
    ctx.pump_for(300);
    assert!(rig.helper().toolbars().is_empty(), "no Toolbar is sent to a helper without a toolbar");
    assert!(rig.helper().opened_settings().is_empty(), "no OpenSettings is sent to a helper without a settings panel");
}

/// No helper process (not installed, or the ui is empty for PINSHUO_UI=off): nothing is sent and no error occurs.
#[test]
fn toolbar_no_helper() {
    let rig = UiRig::absent();
    let ctx = Ctx::new(Some(rig.client()));
    ctx.card.set_toolbar_active(true);
    ctx.card.set_toolbar_active(false);
    ctx.card.open_settings("");
    let none = Ctx::new(None); // no UiClient
    none.card.set_toolbar_active(true);
    none.card.open_settings("");
    assert!(!rig.client().usable(), "the client is not usable");
}

/// "Settings…": if already connected, it is sent directly; the page id is passed along as is.
#[test]
fn settings_open() {
    let rig = UiRig::new();
    let a = Ctx::new(Some(rig.client()));
    rig.client().warm_up();
    assert!(a.pump_until(|| rig.client().usable()), "the helper connects");
    a.card.open_settings("");
    assert!(a.pump_until(|| rig.helper().opened_settings().len() == 1), "the status-area item sends OpenSettings");
    assert!(rig.helper().opened_settings()[0].is_empty(), "without a page the helper picks (the last one or the first)");
    let b = Ctx::new(Some(rig.client()));
    b.card.open_settings("voice");
    assert!(b.pump_until(|| rig.helper().opened_settings().len() == 2), "another view's item sends OpenSettings too");
    assert_eq!(rig.helper().opened_settings()[1], "voice", "and asks for the voice page");
    assert_eq!(rig.helper().scene_count(), 0, "opening the settings is not a Scene");
}

// ---------------------------------------------------------------------------
// Streaming segmented input: segment bar and mouse picks
// ---------------------------------------------------------------------------

fn chip(text: &str, resolved: bool, focused: bool) -> SegmentChip {
    SegmentChip { text: text.into(), resolved, focused }
}

/// A composition with a segment bar: the first segment is resolved, the second (under the cursor) is still waiting.
fn streaming_view(texts: &[&str]) -> PinyinView {
    PinyinView { segments: vec![chip("你", true, false), chip("hao", false, true)], ..composing("你 hao", texts) }
}

fn picks_of(ctx: &Ctx) -> Rc<std::cell::RefCell<Vec<CardPick>>> {
    let picks = Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = picks.clone();
    ctx.card.set_picker(move |pick| sink.borrow_mut().push(pick));
    picks
}

#[test]
fn the_segment_strip_reaches_the_helper_and_a_plain_card_has_none() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true));
    assert!(rig.helper().scenes()[0].card_segments.is_empty(), "a synchronous composition's card has no segment bar");

    ctx.card.show(&streaming_view(&["好", "号"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2));
    let scene = rig.helper().scenes()[1].clone();
    assert_eq!(scene.card_segments, vec!["你".to_string(), "hao?*".to_string()], "unresolved segments carry a ? marker, the segment under the cursor carries a * marker");
    assert!(rig.client().supports_segment_pick());
    assert!(ctx.log_is_clean());
}

#[test]
fn a_click_on_the_latest_card_reaches_the_picker_and_stale_ones_do_not() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    let picks = picks_of(&ctx);
    assert!(start_card(&ctx, &rig, true));
    ctx.card.show(&streaming_view(&["好", "号"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2));
    let latest = rig.helper().scenes().len() as u64; // one seq per Scene, starting from 1

    assert!(rig.helper().push_segment_picked(latest, 0));
    assert!(rig.helper().push_candidate_picked(latest, 1, 1));
    assert!(ctx.pump_until(|| picks.borrow().len() == 2));
    assert_eq!(*picks.borrow(), vec![CardPick::Segment(0), CardPick::Row(1)]);

    // The pick was on the previous card (seq expired), or the candidate snapshot is not the page on screen at this moment: dropped, so what is clicked is not different from what is seen.
    assert!(rig.helper().push_segment_picked(latest - 1, 0));
    assert!(rig.helper().push_candidate_picked(latest, 0, 99));
    assert!(rig.helper().push_segment_picked(0, 0));
    ctx.pump_for(150);
    assert_eq!(picks.borrow().len(), 2, "stale picks are not delivered");
}

#[test]
fn clicks_without_a_picker_or_without_a_card_are_ignored() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true));
    assert!(rig.helper().push_segment_picked(1, 0), "no pick destination registered: nothing happens");
    ctx.pump_for(100);

    let picks = picks_of(&ctx);
    ctx.card.end_run(true);
    assert!(rig.helper().push_segment_picked(1, 0));
    ctx.pump_for(100);
    assert!(picks.borrow().is_empty(), "card collapsed, pick ignored");
}
