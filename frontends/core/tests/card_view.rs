//! 候选卡片视图(`CardView`)的测试:什么时候发卡片、位置、累计行、退回系统界面、悬浮工具栏和设置入口(视图一侧)。
//! 不含任何输入法框架。对应 C++ `voice-core-harness.cpp` 里的 card-*、toolbar-*、settings-* 场景。
//!
//! C++ 里这些场景经 `PinyinController` + 假 Gateway 驱动;`PinyinController` 属于拼音模块,这里直接用 `PinyinView`
//! 驱动 `CardView`(控制器做的事就是把 Gateway 的结果整理成 `PinyinView` 再调 `CardView::show`)。
//! 控制器侧的那半(按键、Esc、失焦怎么变成 `show`/`end_run`、系统界面怎么跟着 `helper_showing()` 重画)在拼音模块的测试里。
//! 辅助进程是 `tests/common/fake_helper.rs` 的真 tonic 服务端。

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

/// 整个测试进程用一个空的配置目录:`candidate-ui` 设置每次发卡片前都会重读,
/// 不能让开发机上 `~/.config/pinshuo/candidate-ui` 里的 `system` 影响这里的断言。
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

/// 组合中:预编辑 + 候选。
fn composing(preedit: &str, texts: &[&str]) -> PinyinView {
    PinyinView { composing: true, preedit: preedit.into(), cursor: preedit.len() as u32, page: page(texts), system_ui: true, segments: vec![] }
}

/// 没有在组合(两个词之间,或这一轮结束)。
fn idle() -> PinyinView {
    PinyinView::default()
}

/// 一个输入上下文:假适配层 + 候选卡片视图 + `system_ui_changed` 被调用的次数。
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

    /// 日志里没有输入内容(预编辑、候选、累计行)。
    fn log_is_clean(&self) -> bool {
        let all: Vec<String> = self.host.warnings.borrow().iter().chain(self.host.infos.borrow().iter()).cloned().collect();
        all.iter().all(|line| !line.contains("你") && !line.contains("好") && !line.contains("ni"))
    }
}

fn scenes_at_least(ctx: &Ctx, rig: &UiRig, n: usize) -> bool {
    ctx.pump_until(|| rig.helper().scene_count() >= n)
}

/// 先让辅助进程连上(确定性:否则第一个键和连接谁先到不一定),再显示预编辑 "ni" 和三个候选。
/// `expect_shown` 为真时返回前已处理 SHOWN(系统界面已收起)。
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
// 候选卡片
// ---------------------------------------------------------------------------

/// 条件都满足:卡片在辅助进程里,位置先于 Scene 到达,系统候选窗在 SHOWN 之后收起;累计行跨词累计。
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

    // "1" 选了第一个候选,上屏 "你":两个词之间。
    ctx.card.show(&idle(), "你", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2), "the between-words scene reaches the helper");
    let between = rig.helper().scenes()[1].clone();
    assert!(
        between.has_card && between.card_preedit.is_empty() && between.card_texts.is_empty() && between.card_run == "你" && between.exit == ExitStyle::Linger as i32,
        "between two words the card is only the run text, and it lingers"
    );
    assert!(ctx.card.has_run());

    // 下一个词开始:系统界面仍是收起的(一轮之内不闪),这一个 Scene 的 SHOWN 还没到。
    ctx.card.show(&composing("h", &["好", "和"]), "", Some(CARET));
    assert!(ctx.card.helper_showing(), "inside a run the system candidates stay withdrawn at once (no flash between words)");
    assert!(scenes_at_least(&ctx, &rig, 3));
    let third = rig.helper().scenes()[2].clone();
    assert!(third.card_run == "你" && third.card_preedit == "h", "the next card carries the run text so far");
    ctx.card.show(&idle(), "好", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 4) && rig.helper().scenes()[3].card_run == "你好", "the run text accumulates the committed words");

    // 空闲:累计行在辅助进程里淡出的同时,前端也结束这一轮。
    assert!(ctx.host.fire_timers(RUN_IDLE) >= 1, "the idle timer is armed after a commit");
    assert!(scenes_at_least(&ctx, &rig, 5));
    let fifth = rig.helper().scenes()[4].clone();
    assert!(!fifth.has_card && fifth.exit == ExitStyle::Linger as i32, "when the run goes idle the card is dismissed with the linger exit");
    assert!(!ctx.card.has_run(), "the run text is cleared");
    ctx.card.show(&composing("n", &["你"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 6) && rig.helper().scenes()[5].card_run.is_empty(), "a new run starts with an empty run text");
    assert!(ctx.log_is_clean(), "no input content appears in the log");
}

/// 一个新的组合取消"空闲"计时:两个词之间的空闲计时器在下一个词开始时撤掉,不会把这一轮提前结束。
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

/// 多拼音后端的来源信息(决策 0014)经前端原样进卡片 Scene;单后端的结果里没有这些字段,Scene 也没有。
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

    // 没有来源信息的页:Scene 里也没有。
    ctx.card.show(&composing("nih", &["你", "尼"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2), "the second scene reaches the helper");
    let plain = rig.helper().scenes()[1].clone();
    assert!(plain.card_sources.is_empty() && plain.card_lanes.is_empty() && plain.card_preferred == 0, "a single-backend page adds nothing to the scene");

    // 来源信息的长度与候选不符:当作没有。
    let mut skewed = composing("nih", &["你", "尼"]);
    skewed.page.sources = vec![vec!["a".into()]];
    ctx.card.show(&skewed, "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 3));
    assert!(rig.helper().scenes()[2].card_sources.is_empty(), "sources that do not match the candidates one to one are dropped");
}

/// 辅助进程不能跟随光标:不发卡片,系统候选窗照旧。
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

/// Wayland:框架给的光标矩形不是全局坐标,不发卡片。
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

/// Wayland + 辅助进程能自己定位系统候选窗(KWin):发卡片,不带光标;系统候选窗照常画(合成器要看到它),SHOWN 也不收起。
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
    ctx.pump_for(300); // SHOWN 已经到了
    assert!(!ctx.card.helper_showing(), "SHOWN does not withdraw the system candidates: the compositor needs them to locate the card");
    assert_eq!(ctx.changes.get(), 0, "and the controller is not told to redraw");
    ctx.card.caret_moved(Some(CaretRect { x: 300.0, y: 400.0, width: 2.0, height: 20.0 }));
    ctx.pump_for(200);
    assert_eq!(rig.helper().placements().len(), 1, "caret movements are not forwarded on Wayland");
    assert!(ctx.log_is_clean(), "no input content appears in the log");
}

/// 拿不到光标:不发;光标一旦有了,caret_moved 就把卡片发出去并收起系统窗。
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

/// 光标动了:只发新位置,不重发 Scene。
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
    ctx.card.caret_moved(Some(CaretRect { x: 300.0, y: 400.0, width: 2.0, height: 20.0 })); // 位置没变:什么也不发
    ctx.pump_for(150);
    assert_eq!(rig.helper().placements().len(), 2, "an unchanged caret sends nothing");
    // 光标丢了:系统候选窗接手,卡片收起。
    let changes = ctx.changes.get();
    ctx.card.caret_moved(None);
    assert!(!ctx.card.helper_showing(), "a lost caret gives the system candidates back at once");
    assert_eq!(ctx.changes.get(), changes + 1, "and the controller is told");
    assert!(ctx.pump_until(|| rig.helper().scene_count() >= 2) && !rig.helper().scenes().last().unwrap().has_card, "and the card is dismissed");
}

/// 辅助进程回 FAILED:系统候选窗不收起(或收回),日志只有原因。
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

/// 辅助进程不回话:先显示过的,200 毫秒后系统候选窗回来。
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

/// 一个 Scene 的结果迟到了:以最新的 Scene 为准,旧的结果不动系统界面。
#[test]
fn card_ignores_results_of_older_scenes() {
    let rig = UiRig::new();
    rig.helper().set_reply(HelperReply::Silent);
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, false));
    assert!(scenes_at_least(&ctx, &rig, 1));
    ctx.card.show(&composing("nih", &["你好"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2));
    // 第一个 Scene 迟到的 FAILED 不能影响第二个。
    assert!(rig.helper().push_scene_result(1, pinshuo_proto::ui::DisplayState::Failed, pinshuo_proto::ui::DisplayFailure::RenderError));
    ctx.pump_for(200);
    assert!(!ctx.host.warning_contains("not shown by helper"), "an old scene's FAILED is ignored");
    assert!(rig.helper().push_scene_result(2, pinshuo_proto::ui::DisplayState::Shown, pinshuo_proto::ui::DisplayFailure::Unspecified));
    assert!(ctx.pump_until(|| ctx.card.helper_showing()), "the latest scene's SHOWN withdraws the system candidates");
}

/// 流断了:系统候选窗回来。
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

/// 一轮的结束:非字母键、Esc、失焦。
#[test]
fn card_run_ends() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true), "the card is shown");
    ctx.card.show(&idle(), "你", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2) && rig.helper().scenes()[1].card_run == "你", "a word is picked and the run starts");

    // 非字母键(空格)交还应用,控制器告诉视图"没在组合、也没上屏":一轮结束。
    ctx.card.show(&idle(), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 3));
    let third = rig.helper().scenes()[2].clone();
    assert!(!third.has_card && third.exit == ExitStyle::Immediate as i32, "it ends the run: the card is dismissed at once");
    assert!(!ctx.card.has_run() && !ctx.card.helper_showing(), "the run text is gone and the system UI is the owner again");
    ctx.card.show(&composing("h", &["好"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 4) && rig.helper().scenes()[3].card_run.is_empty(), "the next run starts with an empty run text");

    // Esc:组合取消,没有上屏,一轮结束。
    ctx.card.show(&idle(), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 5));
    let fifth = rig.helper().scenes()[4].clone();
    assert!(!fifth.has_card && fifth.exit == ExitStyle::Immediate as i32, "cancelling dismisses the card at once");

    // 失焦:控制器调 end_run,卡片收起。
    ctx.card.show(&composing("n", &["你"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 6), "a new word shows a card");
    ctx.card.end_run(true);
    assert!(scenes_at_least(&ctx, &rig, 7));
    let seventh = rig.helper().scenes()[6].clone();
    assert!(!seventh.has_card && seventh.exit == ExitStyle::Immediate as i32, "losing focus dismisses the card at once");
    // 已经收起:再结束一次不发东西。
    ctx.card.end_run(true);
    ctx.pump_for(200);
    assert_eq!(rig.helper().scene_count(), 7, "ending a run that has no card sends nothing");
}

/// 视图销毁(输入上下文销毁):不留下孤立的卡片,也撤销工具栏状态。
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

/// 辅助进程不在:就是没有这一层。
#[test]
fn card_no_helper() {
    let rig = UiRig::absent();
    let ctx = Ctx::new(Some(rig.client()));
    ctx.card.show(&composing("ni", &["你", "尼"]), "", Some(CARET));
    assert!(!ctx.card.helper_showing(), "the system candidates are drawn as before");
    assert!(!rig.client().usable(), "the client is not usable");
    ctx.card.end_run(true);

    // 没有 UiClient(PINSHUO_UI=off):同样。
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
// 悬浮工具栏和设置入口:Toolbar、OpenSettings(不受 SceneResult 规则约束)
// ---------------------------------------------------------------------------

fn last_toolbar(rig: &UiRig, active: bool) -> bool {
    rig.helper().toolbars().last().is_some_and(|t| t.active == active)
}

/// 拼说成为当前输入法:辅助进程收到 active=true;不再是:收到 false。工具栏消息不带 seq,也不影响 Scene 的序号。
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

/// 激活本身会让辅助进程开始连接(第一次激活时不阻塞),连上后收到当前状态。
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

/// 停用不会为了发"停用"去连辅助进程(没有订阅就什么也不做)。
#[test]
fn deactivating_a_view_that_never_activated_does_not_connect() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    ctx.card.set_toolbar_active(false);
    ctx.pump_for(300);
    assert_eq!(rig.helper().hello_count(), 0, "no connection was started");
}

/// 每个视图各记各的:任一个活动则活动;视图销毁(输入上下文销毁)时它的状态撤销。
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
    drop(b); // 输入上下文销毁
    assert!(a.pump_until(|| last_toolbar(&rig, false)), "when the last active context is destroyed the toolbar goes inactive");
}

/// 辅助进程没报告 toolbar:不发。设置入口同理。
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

/// 辅助进程不在(没装、PINSHUO_UI=off 对应的 ui 为空):什么也不发,也不出错。
#[test]
fn toolbar_no_helper() {
    let rig = UiRig::absent();
    let ctx = Ctx::new(Some(rig.client()));
    ctx.card.set_toolbar_active(true);
    ctx.card.set_toolbar_active(false);
    ctx.card.open_settings("");
    let none = Ctx::new(None); // 没有 UiClient
    none.card.set_toolbar_active(true);
    none.card.open_settings("");
    assert!(!rig.client().usable(), "the client is not usable");
}

/// "设置…":已连上就直接发;页面 id 原样带过去。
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
// 流式分段输入:分段条和鼠标点选
// ---------------------------------------------------------------------------

fn chip(text: &str, resolved: bool, focused: bool) -> SegmentChip {
    SegmentChip { text: text.into(), resolved, focused }
}

/// 带分段条的组合:第一段已解析,第二段(光标所在)还在等。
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
    assert!(rig.helper().scenes()[0].card_segments.is_empty(), "同步组合的卡片没有分段条");

    ctx.card.show(&streaming_view(&["好", "号"]), "", Some(CARET));
    assert!(scenes_at_least(&ctx, &rig, 2));
    let scene = rig.helper().scenes()[1].clone();
    assert_eq!(scene.card_segments, vec!["你".to_string(), "hao?*".to_string()], "未解析的段带 ? 标记,光标所在的段带 * 标记");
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
    let latest = rig.helper().scenes().len() as u64; // 每个 Scene 一个 seq,从 1 起

    assert!(rig.helper().push_segment_picked(latest, 0));
    assert!(rig.helper().push_candidate_picked(latest, 1, 1));
    assert!(ctx.pump_until(|| picks.borrow().len() == 2));
    assert_eq!(*picks.borrow(), vec![CardPick::Segment(0), CardPick::Row(1)]);

    // 点的是上一张卡片(seq 过期),或候选的快照不是此刻这一页的:丢掉,免得点到的和看到的不一样。
    assert!(rig.helper().push_segment_picked(latest - 1, 0));
    assert!(rig.helper().push_candidate_picked(latest, 0, 99));
    assert!(rig.helper().push_segment_picked(0, 0));
    ctx.pump_for(150);
    assert_eq!(picks.borrow().len(), 2, "过期的点选不会送到");
}

#[test]
fn clicks_without_a_picker_or_without_a_card_are_ignored() {
    let rig = UiRig::new();
    let ctx = Ctx::new(Some(rig.client()));
    assert!(start_card(&ctx, &rig, true));
    assert!(rig.helper().push_segment_picked(1, 0), "没有注册点选的去处:什么也不发生");
    ctx.pump_for(100);

    let picks = picks_of(&ctx);
    ctx.card.end_run(true);
    assert!(rig.helper().push_segment_picked(1, 0));
    ctx.pump_for(100);
    assert!(picks.borrow().is_empty(), "卡片已收起,点选无效");
}
