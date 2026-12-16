//! Rust 与 QML 之间的桥:一个 QObject(`UiBridge`),属性就是界面要显示的扁平状态。
//!
//! 线程:界面协议的 gRPC 服务跑在自己的线程和 tokio 运行时里,收到 Scene 后经 `qt_thread().queue`
//! 排回 Qt 主线程,在那里一次性更新全部属性。属性只在主线程上被写。

use core::pin::Pin;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use cxx_qt::{CxxQtThread, Threading};
use cxx_qt_lib::QString;
use pinshuo_proto::ui::ui_service_server::UiServiceServer;
use pinshuo_proto::ui::{helper_message, Appearance, CandidatePicked, ChoicePicked, ColorScheme, DisplayFailure, DisplayState, HelperFeatures, HelperMessage, LanePicked, Placement, Scene, SegmentPicked};

use crate::locator::{self, Located};
use crate::overlay;
use crate::settings;
use crate::sound;
use crate::theme;
use crate::server::{Outbox, Reply, Sink, UiServer};
use crate::view::View;

/// 进程级配置,由 main 在启动 Qt 之前写入。
pub struct Config {
    pub listen: PathBuf,
    /// `--list-screens`:只列屏幕就退出,不起服务。
    pub list_screens: bool,
    /// 设置后,每个 Scene 应用完把界面渲染成 PNG 存到这个目录(测试和肉眼检查用)。
    pub snapshot_dir: Option<PathBuf>,
    /// 截图前等多久(毫秒);默认 650,等动画基本落定。
    pub snapshot_delay_ms: i32,
    /// 覆盖层模式(由 main 在创建 QGuiApplication 之前探测)。
    pub overlay: overlay::Mode,
}

pub static CONFIG: OnceLock<Config> = OnceLock::new();

/// 界面协议的发送出口(鼠标点选的选择卡经它回到前端)。由 `run_server` 在开始监听前设置。
pub static OUTBOX: OnceLock<Arc<Outbox>> = OnceLock::new();

/// 当前可点选的面板(语音选择卡、带分段条的候选卡)所在 Scene 的完整序号(协议里是 u64;界面属性里的序号只有 31 位)。
static PICK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 带分段条的候选卡当前页的快照号,点候选时原样回给前端校验。
static CARD_SNAPSHOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(bool, card_visible, cxx_name = "cardVisible")]
        #[qproperty(QString, preedit)]
        #[qproperty(QString, candidates)]
        #[qproperty(i32, highlight)]
        #[qproperty(i32, page_index, cxx_name = "pageIndex")]
        #[qproperty(i32, page_count, cxx_name = "pageCount")]
        #[qproperty(QString, run_text, cxx_name = "runText")]
        #[qproperty(i32, picked)]
        #[qproperty(QString, cand_sources, cxx_name = "candSources")]
        #[qproperty(QString, pinyin_lanes, cxx_name = "pinyinLanes")]
        #[qproperty(i32, pinyin_preferred, cxx_name = "pinyinPreferred")]
        #[qproperty(QString, segments)]
        #[qproperty(bool, voice_visible, cxx_name = "voiceVisible")]
        #[qproperty(i32, voice_phase, cxx_name = "voicePhase")]
        #[qproperty(f32, voice_level, cxx_name = "voiceLevel")]
        #[qproperty(QString, voice_draft, cxx_name = "voiceDraft")]
        #[qproperty(i32, voice_outcome, cxx_name = "voiceOutcome")]
        #[qproperty(QString, voice_final, cxx_name = "voiceFinal")]
        #[qproperty(QString, voice_verify, cxx_name = "voiceVerify")]
        #[qproperty(QString, voice_lanes, cxx_name = "voiceLanes")]
        #[qproperty(QString, voice_choice, cxx_name = "voiceChoice")]
        #[qproperty(QString, voice_record, cxx_name = "voiceRecord")]
        #[qproperty(bool, notice_visible, cxx_name = "noticeVisible")]
        #[qproperty(QString, notice_text, cxx_name = "noticeText")]
        #[qproperty(bool, exit_immediate, cxx_name = "exitImmediate")]
        #[qproperty(i32, scene_seq, cxx_name = "sceneSeq")]
        #[qproperty(i32, voice_size, cxx_name = "voiceSize")]
        #[qproperty(i32, voice_position, cxx_name = "voicePosition")]
        #[qproperty(QString, voice_screens, cxx_name = "voiceScreens")]
        #[qproperty(bool, list_screens, cxx_name = "listScreens")]
        #[qproperty(QString, snapshot_dir, cxx_name = "snapshotDir")]
        #[qproperty(i32, snapshot_delay, cxx_name = "snapshotDelay")]
        #[qproperty(i32, overlay_mode, cxx_name = "overlayMode")]
        #[qproperty(bool, caret_known, cxx_name = "caretKnown")]
        #[qproperty(f32, caret_x, cxx_name = "caretX")]
        #[qproperty(f32, caret_y, cxx_name = "caretY")]
        #[qproperty(f32, caret_w, cxx_name = "caretW")]
        #[qproperty(f32, caret_h, cxx_name = "caretH")]
        #[qproperty(QString, output_name, cxx_name = "outputName")]
        #[qproperty(i32, fallback_position, cxx_name = "fallbackPosition")]
        #[qproperty(bool, popup_known, cxx_name = "popupKnown")]
        #[qproperty(f32, popup_x, cxx_name = "popupX")]
        #[qproperty(f32, popup_y, cxx_name = "popupY")]
        #[qproperty(f32, popup_w, cxx_name = "popupW")]
        #[qproperty(f32, popup_h, cxx_name = "popupH")]
        #[qproperty(QString, popup_output, cxx_name = "popupOutput")]
        #[qproperty(QString, theme)]
        type UiBridge = super::UiBridgeRust;

        /// QML 在根对象创建完成后调用一次,启动界面协议的服务。
        #[qinvokable]
        fn start(self: Pin<&mut UiBridge>);

        /// 选择卡里鼠标点了第 `index` 项:经界面协议回到前端(ChoicePicked),前端转成确认。
        #[qinvokable]
        #[cxx_name = "choicePick"]
        fn choice_pick(self: &UiBridge, index: i32);

        /// 识别还在进行时,对比面板里鼠标点了第 `index` 路通道:经界面协议回到前端(LanePicked),前端立即选用这一路此刻的文字。
        #[qinvokable]
        #[cxx_name = "lanePick"]
        fn lane_pick(self: &UiBridge, index: i32);

        /// 候选卡分段条里鼠标点了第 `index` 段(SegmentPicked):前端把光标移到那一段。
        #[qinvokable]
        #[cxx_name = "segmentPick"]
        fn segment_pick(self: &UiBridge, index: i32);

        /// 候选卡里鼠标点了页内第 `index` 个候选(CandidatePicked):前端按它选词。
        #[qinvokable]
        #[cxx_name = "candidatePick"]
        fn candidate_pick(self: &UiBridge, index: i32);

        /// 语音面板的屏幕偏好(`voiceScreens`)选中哪块屏:`names` 是 Qt 的屏幕名用 U+001F 连起来,返回下标,没有对得上的是 -1。
        #[qinvokable]
        #[cxx_name = "chooseScreen"]
        fn choose_screen(self: &UiBridge, names: &QString) -> i32;

        /// `--list-screens`:QML 为每块屏幕调用一次,打印一行到标准输出。
        #[qinvokable]
        #[cxx_name = "printScreen"]
        fn print_screen(self: &UiBridge, number: i32, name: &QString, width: i32, height: i32, primary: bool);

        /// QML 算出窗口应在的位置后调用(全局逻辑坐标)。覆盖层的摆放在平台薄壳里做。
        #[qinvokable]
        #[cxx_name = "placeWindow"]
        fn place_window(self: &UiBridge, x: i32, y: i32);
    }

    impl cxx_qt::Threading for UiBridge {}
}

#[derive(Default)]
pub struct UiBridgeRust {
    card_visible: bool,
    preedit: QString,
    candidates: QString,
    highlight: i32,
    page_index: i32,
    page_count: i32,
    run_text: QString,
    picked: i32,
    cand_sources: QString,
    pinyin_lanes: QString,
    pinyin_preferred: i32,
    segments: QString,
    voice_visible: bool,
    voice_phase: i32,
    voice_level: f32,
    voice_draft: QString,
    voice_outcome: i32,
    voice_final: QString,
    voice_verify: QString,
    voice_lanes: QString,
    voice_choice: QString,
    voice_record: QString,
    notice_visible: bool,
    notice_text: QString,
    exit_immediate: bool,
    scene_seq: i32,
    voice_size: i32,
    voice_position: i32,
    voice_screens: QString,
    list_screens: bool,
    snapshot_dir: QString,
    snapshot_delay: i32,
    overlay_mode: i32,
    caret_known: bool,
    caret_x: f32,
    caret_y: f32,
    caret_w: f32,
    caret_h: f32,
    output_name: QString,
    fallback_position: i32,
    popup_known: bool,
    popup_x: f32,
    popup_y: f32,
    popup_w: f32,
    popup_h: f32,
    popup_output: QString,
    theme: QString,
}

impl qobject::UiBridge {
    /// 把扁平状态写进属性。顺序:先内容,再可见性,最后序号(序号变化触发快照)。
    fn apply_view(mut self: Pin<&mut Self>, v: &View, seq: i32) {
        self.as_mut().refresh_theme();
        if v.voice_visible && !*self.voice_visible() {
            self.as_mut().refresh_settings(); // 语音面板刚出现:读最新的大小和屏幕偏好
        }
        self.as_mut().set_preedit(QString::from(v.preedit.as_str()));
        self.as_mut().set_candidates(QString::from(v.candidates.as_str()));
        self.as_mut().set_highlight(v.highlight);
        self.as_mut().set_page_index(v.page_index);
        self.as_mut().set_page_count(v.page_count);
        self.as_mut().set_run_text(QString::from(v.run_text.as_str()));
        self.as_mut().set_picked(v.picked);
        self.as_mut().set_cand_sources(QString::from(v.cand_sources.as_str()));
        self.as_mut().set_pinyin_lanes(QString::from(v.pinyin_lanes.as_str()));
        self.as_mut().set_pinyin_preferred(v.pinyin_preferred);
        self.as_mut().set_segments(QString::from(v.segments.as_str()));
        self.as_mut().set_voice_phase(v.voice_phase);
        self.as_mut().set_voice_level(v.voice_level);
        self.as_mut().set_voice_draft(QString::from(v.voice_draft.as_str()));
        self.as_mut().set_voice_outcome(v.voice_outcome);
        self.as_mut().set_voice_final(QString::from(v.voice_final.as_str()));
        self.as_mut().set_voice_verify(QString::from(v.voice_verify.as_str()));
        self.as_mut().set_voice_lanes(QString::from(v.lanes.as_str()));
        self.as_mut().set_voice_choice(QString::from(v.choice.as_str()));
        self.as_mut().set_voice_record(QString::from(v.record.as_str()));
        self.as_mut().set_notice_text(QString::from(v.notice_text.as_str()));
        self.as_mut().set_exit_immediate(v.exit_immediate);
        self.as_mut().set_card_visible(v.card_visible);
        self.as_mut().set_voice_visible(v.voice_visible);
        self.as_mut().set_notice_visible(v.notice_visible);
        self.as_mut().set_scene_seq(seq);
    }

    /// 外观(配色、字体、动画速度)有变化时更新属性。文件按时间戳缓存,没变化就不重读。
    fn refresh_theme(mut self: Pin<&mut Self>) {
        // 和工具栏共用一个加载器,所以和自己上一次的结果比,而不是问加载器"变了没有"(它一次只告诉第一个来问的)。
        let json = theme::with_loader(|l| l.current());
        if String::from(self.theme()) != json {
            self.as_mut().set_theme(QString::from(json.as_str()));
        }
    }

    /// 系统候选窗的位置(来自 KWin 脚本,见 locator.rs)。卡片按它摆放,取代光标。
    fn apply_popup(mut self: Pin<&mut Self>, l: &Located) {
        self.as_mut().set_popup_x(l.x as f32);
        self.as_mut().set_popup_y(l.y as f32);
        self.as_mut().set_popup_w(l.w as f32);
        self.as_mut().set_popup_h(l.h as f32);
        self.as_mut().set_popup_output(QString::from(l.out.as_ref().map(|o| o.name.as_str()).unwrap_or("")));
        self.as_mut().set_popup_known(true);
    }

    pub fn place_window(&self, x: i32, y: i32) {
        overlay::move_to(x, y);
    }

    pub fn choice_pick(&self, index: i32) {
        let Ok(index) = u32::try_from(index) else { return };
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage {
                message: Some(helper_message::Message::ChoicePicked(ChoicePicked { scene_seq: PICK_SEQ.load(Ordering::SeqCst), index })),
            });
        }
    }

    pub fn lane_pick(&self, index: i32) {
        let Ok(index) = u32::try_from(index) else { return };
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage {
                message: Some(helper_message::Message::LanePicked(LanePicked { scene_seq: PICK_SEQ.load(Ordering::SeqCst), index })),
            });
        }
    }

    pub fn segment_pick(&self, index: i32) {
        let Ok(index) = u32::try_from(index) else { return };
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage {
                message: Some(helper_message::Message::SegmentPicked(SegmentPicked { scene_seq: PICK_SEQ.load(Ordering::SeqCst), index })),
            });
        }
    }

    pub fn candidate_pick(&self, index: i32) {
        let Ok(index_in_page) = u32::try_from(index) else { return };
        if let Some(outbox) = OUTBOX.get() {
            outbox.send(HelperMessage {
                message: Some(helper_message::Message::CandidatePicked(CandidatePicked {
                    scene_seq: PICK_SEQ.load(Ordering::SeqCst),
                    index_in_page,
                    snapshot: CARD_SNAPSHOT.load(Ordering::SeqCst),
                })),
            });
        }
    }

    pub fn choose_screen(&self, names: &QString) -> i32 {
        let names: Vec<String> = names.to_string().split(crate::view::CANDIDATE_SEPARATOR).map(str::to_owned).collect();
        let tokens = settings::parse_preference(&self.voice_screens().to_string());
        settings::choose_screen(&tokens, &names).map_or(-1, |i| i as i32)
    }

    pub fn print_screen(&self, number: i32, name: &QString, width: i32, height: i32, primary: bool) {
        println!("{}", settings::format_screen_row(number.max(0) as usize, &name.to_string(), width, height, primary));
    }

    /// 重读语音面板的设置(大小、位置、屏幕偏好)。语音面板每次出现时调用,所以改了设置下一次说话就生效。
    fn refresh_settings(mut self: Pin<&mut Self>) {
        let dir = settings::config_dir();
        let size = settings::voice_size(std::env::var("PINSHUO_VOICE_SIZE").ok().as_deref(), dir.as_deref());
        let screens = settings::voice_screens(std::env::var("PINSHUO_VOICE_SCREENS").ok().as_deref(), dir.as_deref());
        let position = settings::voice_position(std::env::var("PINSHUO_VOICE_POSITION").ok().as_deref(), dir.as_deref());
        if *self.voice_size() != size {
            self.as_mut().set_voice_size(size);
        }
        if *self.voice_position() != position {
            self.as_mut().set_voice_position(position);
        }
        if self.voice_screens().to_string() != screens {
            self.as_mut().set_voice_screens(QString::from(screens.as_str()));
        }
    }

    pub fn start(mut self: Pin<&mut Self>) {
        let config = CONFIG.get().expect("main 必须先写入配置");
        if config.list_screens {
            self.as_mut().set_list_screens(true);
            return; // QML 列完屏幕就退出;不起服务,不动窗口
        }
        self.as_mut().set_overlay_mode(config.overlay as i32);
        self.as_mut().refresh_settings();
        // 窗口对象此刻已经存在(QML 根对象的 Component.onCompleted),配置覆盖层属性。
        overlay::attach();
        self.as_mut().set_snapshot_delay(config.snapshot_delay_ms);
        if let Some(dir) = &config.snapshot_dir {
            self.as_mut().set_snapshot_dir(QString::from(dir.to_string_lossy().as_ref()));
        }
        let qt = self.qt_thread();
        let listen = config.listen.clone();
        let overlay_mode = config.overlay;
        let spawned = std::thread::Builder::new().name("ui-server".into()).spawn(move || run_server(qt, listen, overlay_mode));
        if let Err(e) = spawned {
            eprintln!("pinshuo-ui: 无法启动服务线程: {e}");
            std::process::exit(1);
        }
    }
}

/// 界面一侧:把调用排回 Qt 主线程。
struct QtSink {
    qt: Mutex<CxxQtThread<qobject::UiBridge>>,
    /// Wayland + KWin:卡片摆在系统候选窗的位置(没有时前端必须给光标,否则不发卡片)。
    locator: Option<Arc<locator::State>>,
    runtime: tokio::runtime::Handle,
    /// 最近一条 Placement 是否带了光标。有光标就用光标摆放,不等系统候选窗。
    caret_known: AtomicBool,
    /// 语音面板上一个状态 (phase, outcome),用来判断该不该响提示音。
    voice_state: Mutex<Option<(i32, i32)>>,
    sound: sound::Player,
}

/// 回话慢于此就记一行:前端等 SceneResult 只有 200 毫秒,超了它会把文字画进应用的预编辑(闪一下)。
const SLOW_REPLY: std::time::Duration = std::time::Duration::from_millis(100);

/// 记下慢回话的分段耗时:`queue` 是排到 Qt 主线程之前的等待(含等系统候选窗位置),`apply` 是 `apply_view` 本身。
/// 只记序号和毫秒数,不记文字。
fn log_slow_reply(seq: u64, received: std::time::Instant, started: std::time::Instant, applied: std::time::Instant) {
    let total = applied.saturating_duration_since(received);
    if total >= SLOW_REPLY {
        eprintln!(
            "pinshuo-ui: slow scene reply seq={seq} total={}ms queue={}ms apply={}ms",
            total.as_millis(),
            started.saturating_duration_since(received).as_millis(),
            applied.saturating_duration_since(started).as_millis(),
        );
    }
}

/// 等系统候选窗位置的时间。比前端等 Scene 结果的 200 毫秒短,留出回话的时间。
const LOCATE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(120);

impl Sink for QtSink {
    fn apply_scene(&self, scene: Scene, reply: Reply) {
        let mut view = View::from_scene(&scene);
        // 回话按前端发来的内容算(收起就是 HIDDEN),界面自己补的"完成"不影响它。
        let shown = if view.is_empty() { DisplayState::Hidden } else { DisplayState::Shown };
        let seq = (scene.seq & 0x7fff_ffff) as i32;
        if crate::view::voice_scene_takes_clicks(&scene) {
            PICK_SEQ.store(scene.seq, Ordering::SeqCst);
        }
        if let Some(card) = scene.card.as_ref().filter(|c| !c.segments.is_empty()) {
            PICK_SEQ.store(scene.seq, Ordering::SeqCst);
            CARD_SNAPSHOT.store(card.page.as_ref().map_or(0, |p| p.snapshot), Ordering::SeqCst);
        }
        // 提示音:录音开始、最终文字上屏各一声。播放从不阻塞,也不影响回话。
        {
            let mut prev = self.voice_state.lock().unwrap();
            // 前端在最终文字上屏时先发带草稿和最终文字的 ENDED/FINAL(界面做校验动画),再按 LINGER 收起。
            // 没发 ENDED/FINAL 就收起(聆听或识别中被 LINGER 收起,例如旧版前端):界面补上"完成",
            // 好播完成动画和提示音,并自己停留一会儿再收起。
            if view.voice_finished_by_hide(*prev) {
                view.mark_voice_done();
            }
            let next = view.voice_visible.then_some((view.voice_phase, view.voice_outcome));
            if let Some(kind) = sound::cue(*prev, next) {
                self.sound.play(kind);
            }
            *prev = next;
        }
        // 测试用:截图目录里同时写下界面拿到的状态(JSON),测试检查的是这份,不是猜 PNG。
        if let Some(dir) = CONFIG.get().and_then(|c| c.snapshot_dir.as_ref()) {
            let _ = std::fs::write(dir.join(format!("scene-{seq}.json")), view.state_json().to_string());
        }
        // 队列失败时闭包不会运行,所以 reply 放在共享槽里,谁先取到谁调用。
        let slot: Arc<Mutex<Option<Reply>>> = Arc::new(Mutex::new(Some(reply)));
        let qt = self.qt.lock().unwrap().clone();
        let fail = {
            let slot = slot.clone();
            move |why: DisplayFailure| {
                if let Some(reply) = slot.lock().unwrap().take() {
                    reply(DisplayState::Failed, why);
                }
            }
        };
        let received = std::time::Instant::now();
        let scene_seq = scene.seq;
        let apply = {
            let slot = slot.clone();
            let fail = fail.clone();
            move |located: Option<Located>| {
                let queued = qt.queue(move |mut obj| {
                    let started = std::time::Instant::now();
                    if let Some(l) = &located {
                        obj.as_mut().apply_popup(l);
                    }
                    obj.apply_view(&view, seq);
                    let applied = std::time::Instant::now();
                    if let Some(reply) = slot.lock().unwrap().take() {
                        reply(shown, DisplayFailure::Unspecified);
                    }
                    log_slow_reply(scene_seq, received, started, applied);
                });
                if queued.is_err() {
                    fail(DisplayFailure::RenderError);
                }
            }
        };

        // 卡片靠系统候选窗的位置显示(Wayland + KWin,前端没给光标)时,先等到位置再显示:
        // 卡片不会先出现在错的地方;等不到就失败,前端继续用系统候选窗(它从没被收起,也没被隐藏)。
        let state = match &self.locator {
            Some(state) if shown == DisplayState::Shown && scene.card.is_some() && !self.caret_known.load(Ordering::SeqCst) => state.clone(),
            Some(state) => {
                state.set_wanted(false); // 没有靠系统候选窗位置显示的卡片:脚本让系统候选窗恢复可见
                apply(None);
                return;
            }
            None => {
                apply(None);
                return;
            }
        };
        let wanted = state.clone();
        state.locate(&self.runtime, LOCATE_TIMEOUT, move |located| match located {
            Some(l) => {
                wanted.set_wanted(true);
                apply(Some(l));
            }
            None => {
                wanted.set_wanted(false);
                fail(DisplayFailure::CaretUnknown);
            }
        });
    }

    fn apply_appearance(&self, appearance: Appearance) {
        let scheme = ColorScheme::try_from(appearance.color_scheme).unwrap_or(ColorScheme::Unspecified) as i32;
        let fallback = appearance.fallback_position;
        theme::with_loader(|l| {
            l.set_overrides(theme::Overrides {
                scheme,
                font_family: appearance.font_family.clone().filter(|f| !f.is_empty()),
                font_pixel_size: appearance.font_pixel_size,
                reduce_motion: appearance.reduce_motion,
                accent_rgb: appearance.accent_rgb,
                ..Default::default()
            })
        });
        let _ = self.qt.lock().unwrap().queue(move |mut obj| {
            obj.as_mut().set_fallback_position(fallback);
            obj.as_mut().refresh_theme();
        });
    }

    fn apply_toolbar(&self, toolbar: pinshuo_proto::ui::Toolbar) {
        crate::toolbar::apply(toolbar);
    }

    fn open_settings(&self, request: pinshuo_proto::ui::OpenSettings) {
        crate::settings_panel::request_open(request.page);
    }

    fn apply_overview(&self, session: u64, overview: pinshuo_proto::ui::ServiceOverview) {
        crate::settings_panel::apply_overview(&overview); // 设置面板的识别引擎开关跟着 Gateway 的语音后端走
        crate::tray::apply(session, overview);
    }

    fn frontend_connected(&self, session: u64) {
        crate::tray::frontend_connected(session);
    }

    fn frontend_gone(&self, session: u64) {
        crate::tray::frontend_gone(session);
    }

    fn apply_placement(&self, placement: Placement) {
        // 只记下光标和屏幕名;摆在哪里由 QML 按内容大小和屏幕范围算(窗口位置随后经 placeWindow 交给平台薄壳)。
        let caret = placement.caret.unwrap_or_default();
        let known = placement.caret_known && placement.caret.is_some();
        self.caret_known.store(known, Ordering::SeqCst);
        let output = placement.output_name;
        let _ = self.qt.lock().unwrap().queue(move |mut obj| {
            // Windows 前端给的是屏幕物理像素,这里(Qt 线程)换成 Qt 的逻辑坐标;其他平台原样。
            let (x, y, w, h) = if known { crate::overlay::native_to_logical((caret.x, caret.y, caret.width, caret.height)) } else { (caret.x, caret.y, caret.width, caret.height) };
            obj.as_mut().set_caret_x(x);
            obj.as_mut().set_caret_y(y);
            obj.as_mut().set_caret_w(w);
            obj.as_mut().set_caret_h(h);
            obj.as_mut().set_output_name(QString::from(output.as_str()));
            obj.as_mut().set_caret_known(known);
        });
    }
}

/// Unix:绑定 socket(上一次异常退出留下的文件先清掉),只有当前用户能连。
#[cfg(unix)]
fn bind_incoming(listen: &std::path::Path) -> std::io::Result<tokio_stream::wrappers::UnixListenerStream> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::remove_file(listen);
    let listener = tokio::net::UnixListener::bind(listen)?;
    let _ = std::fs::set_permissions(listen, std::fs::Permissions::from_mode(0o600));
    Ok(tokio_stream::wrappers::UnixListenerStream::new(listener))
}

/// Windows:命名管道。同一个管道名同一时刻只允许一个辅助进程(`first_pipe_instance`):第二个起来就报错退出,
/// 不像 Unix 上那样接管 socket 文件。拒绝远程客户端;访问控制用默认的安全描述符(创建者、SYSTEM、管理员),只有当前用户的进程能写。
#[cfg(windows)]
fn bind_incoming(listen: &std::path::Path) -> std::io::Result<tokio_stream::wrappers::ReceiverStream<std::io::Result<pipe::PipeConn>>> {
    pipe::bind(listen.as_os_str().to_owned())
}

#[cfg(windows)]
mod pipe {
    use std::ffi::OsString;
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use tokio_stream::wrappers::ReceiverStream;

    /// tonic 要的连接类型:命名管道的一个已连上的实例。
    pub struct PipeConn(NamedPipeServer);

    impl AsyncRead for PipeConn {
        fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for PipeConn {
        fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            Pin::new(&mut self.0).poll_write(cx, buf)
        }
        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_flush(cx)
        }
        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    impl tonic::transport::server::Connected for PipeConn {
        type ConnectInfo = ();
        fn connect_info(&self) -> Self::ConnectInfo {}
    }

    fn create(name: &OsString, first: bool) -> io::Result<NamedPipeServer> {
        ServerOptions::new().first_pipe_instance(first).reject_remote_clients(true).create(name)
    }

    /// 创建第一个管道实例(已有同名管道就失败),并在后台接连接:每接上一个就立刻再创建下一个实例等下一位客户端。
    pub fn bind(name: OsString) -> io::Result<ReceiverStream<io::Result<PipeConn>>> {
        let mut server = create(&name, true)?;
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            loop {
                if let Err(e) = server.connect().await {
                    if tx.send(Err(e)).await.is_err() {
                        return;
                    }
                    continue;
                }
                let next = match create(&name, false) {
                    Ok(next) => next,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                };
                let connected = std::mem::replace(&mut server, next);
                if tx.send(Ok(PipeConn(connected))).await.is_err() {
                    return;
                }
            }
        });
        Ok(ReceiverStream::new(rx))
    }
}

fn run_server(qt: CxxQtThread<qobject::UiBridge>, listen: PathBuf, overlay_mode: overlay::Mode) {
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("pinshuo-ui: 无法创建 tokio 运行时: {e}");
            std::process::exit(1);
        }
    };
    runtime.block_on(async move {
        let incoming = match bind_incoming(&listen) {
            Ok(incoming) => incoming,
            Err(e) => {
                eprintln!("pinshuo-ui: 无法监听 {}: {e}", listen.display());
                std::process::exit(1);
            }
        };
        // 覆盖层和光标跟随由平台薄壳决定(cpp/overlay.cpp):拿到 layer-shell 或 X11 才为真,否则前端不会收起系统自带候选窗。
        // 窗口是点击穿透的,所以鼠标点选还不能用。
        let can_overlay = overlay_mode.can_overlay();
        // Wayland 上前端没有全局光标坐标:在 KDE(KWin)里,让 KWin 脚本报告系统候选窗的位置,卡片摆在那里(locator.rs)。
        // 只有 layer-shell 模式才试;失败(不是 KDE、没有 KWin、没有会话总线)就不声明这个能力,前端照旧用系统候选窗。
        let mut locator_conn = None;
        let locator_state = if overlay_mode == overlay::Mode::LayerShell {
            let state = locator::State::new();
            let qt_for_moves = qt.clone();
            state.on_moved(move |l| {
                let _ = qt_for_moves.queue(move |mut obj| obj.as_mut().apply_popup(&l));
            });
            match locator::start(state.clone()).await {
                Ok(conn) => {
                    eprintln!("pinshuo-ui: KWin 脚本已装载,卡片按系统候选窗的位置摆放");
                    locator_conn = Some(conn);
                    Some(state)
                }
                Err(e) => {
                    eprintln!("pinshuo-ui: 不用 KWin 脚本定位: {e}");
                    None
                }
            }
        } else {
            None
        };
        let features = HelperFeatures {
            overlay: can_overlay,
            caret_follow: can_overlay,
            // 选择卡可以用鼠标点选(窗口只在选择卡出现时接收鼠标);候选卡只在带分段条时能点(segment_pick)。
            mouse_pick: true,
            segment_pick: true,
            animation: true,
            locates_system_popup: locator_state.is_some(),
            toolbar: true,
            settings_panel: true,
            // 托盘开着就声明。桌面没有系统托盘时 Qt 什么也不画,但前端照发状态也无害。
            tray: crate::tray::enabled(),
        };
        let sink = QtSink {
            qt: Mutex::new(qt),
            locator: locator_state,
            runtime: tokio::runtime::Handle::current(),
            caret_known: AtomicBool::new(false),
            voice_state: Mutex::new(None),
            sound: sound::Player::from_env(),
        };
        let server = UiServer::new(Arc::new(sink), features, env!("CARGO_PKG_VERSION"));
        let _ = OUTBOX.set(server.outbox());
        eprintln!("pinshuo-ui: 监听 {}", listen.display());
        let served = tonic::transport::Server::builder().add_service(UiServiceServer::new(server)).serve_with_incoming(incoming).await;
        if let Some(conn) = &locator_conn {
            locator::stop(conn).await;
        }
        if let Err(e) = served {
            eprintln!("pinshuo-ui: 服务退出: {e}");
            std::process::exit(1);
        }
    });
}
