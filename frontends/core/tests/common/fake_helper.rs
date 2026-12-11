//! 测试用假界面辅助进程:一个 tonic `UiService` 服务端,监听 Unix socket,行为可调。对应 C++ 的 `frontends/common/tests/fake-helper.*`。
//!
//! 它和真辅助进程(`frontends/ui`)说同一份契约 `protocol/ui/ui.proto`,所以前端走的是真实的流、Hello 和 SceneResult。
//!
//! 可调:Hello 里的协议版本和各项能力;对每个带面板的 Scene 回 SHOWN、回 FAILED、或不回(用来测 200 毫秒规则);
//! 主动推 CancelRequested 和 ChoicePicked;从服务端关流。记录收到的 Hello 和 Scene(只记测试要看的字段)。
//!
//! 服务端跑在自己的 tokio 运行时里,测试本身是普通的 `#[test]`(前端核心的同步调用不能在运行时线程上调)。
//!
//! 这个文件被两处用 `#[path]` 引入:各个集成测试,以及 `src/bin/pinshuo-fake-ui-helper.rs`
//! (可执行版,用来测"前端拉起辅助进程"这一步)。所以它只用库的正常依赖,不用 dev 依赖。
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pinshuo_proto::client::PinyinLaneState;
use pinshuo_proto::ui::frontend_message::Message as FrontendBody;
use pinshuo_proto::ui::helper_message::Message as HelperBody;
use pinshuo_proto::ui::ui_service_server::{UiService, UiServiceServer};
use pinshuo_proto::ui::{
    CancelRequested, CandidatePicked, ChoicePicked, DisplayFailure, DisplayState, LanePicked, FrontendMessage, HelperFeatures, HelperHello,
    HelperMessage, SceneResult, SegmentPicked,
};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_stream::wrappers::{UnboundedReceiverStream, UnixListenerStream};
use tonic::{Request, Response, Status, Streaming};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 对带面板的 Scene 怎么回。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperReply {
    Shown,
    Failed,
    Silent,
}

/// 多引擎通道(`VoicePanel.lanes`)的一项。
#[derive(Debug, Clone, Default)]
pub struct SeenLane {
    pub engine_id: String,
    pub state: i32,
    pub text: String,
    pub level: f32,
}

/// 多引擎选择卡(`VoicePanel.choice`)。
#[derive(Debug, Clone, Default)]
pub struct SeenChoice {
    /// 每项的引擎,用 `+` 连接。
    pub engine_ids: Vec<String>,
    pub texts: Vec<String>,
    pub highlight: u32,
    pub countdown_ms: u32,
    pub countdown_total_ms: u32,
    pub auto_index: u32,
    pub differences: u32,
}

/// 选中率条的一项(`VoicePanel.record`)。
#[derive(Debug, Clone, Default)]
pub struct SeenRecord {
    pub engine_id: String,
    pub picks: u32,
    pub won: u32,
}

#[derive(Debug, Clone, Default)]
pub struct SeenScene {
    pub seq: u64,
    pub has_voice: bool,
    pub has_card: bool,
    pub lanes: Vec<SeenLane>,
    pub record: Vec<SeenRecord>,
    pub has_choice: bool,
    pub choice: SeenChoice,
    pub phase: i32,
    pub draft: String,
    pub level: f32,
    pub outcome: i32,
    pub final_text: String,
    pub exit: i32,
    // 候选卡片(has_card 时有效)。
    pub card_preedit: String,
    pub card_run: String,
    pub card_texts: Vec<String>,
    /// 每个候选的来源引擎,逗号连接。
    pub card_sources: Vec<String>,
    /// 每个拼音后端:"id" 在参与,"id!" 已退出。
    pub card_lanes: Vec<String>,
    pub card_preferred: i32,
    pub card_highlight: u32,
    /// 分段条(流式分段输入):每段 "文字" + 状态后缀:"?" 还在等结果,"*" 光标所在的段。
    pub card_segments: Vec<String>,
}

/// 收到的 Placement,以及它之前已经收到几个 Scene(用来检查"先位置后 Scene")。
#[derive(Debug, Clone, Default)]
pub struct SeenPlacement {
    pub known: bool,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub scenes_before: usize,
}

/// 收到的 ServiceOverview(托盘状态):gateway 的取值(`ui::GatewayLink`),以及能力、后端的数量和后端标识。
#[derive(Debug, Clone, Default)]
pub struct SeenOverview {
    pub gateway: i32,
    pub capabilities: usize,
    pub backend_ids: Vec<String>,
    pub detail: String,
}

/// 收到的 Toolbar。
#[derive(Debug, Clone, Default)]
pub struct SeenToolbar {
    pub active: bool,
    pub badge: String,
    pub busy_label: String,
}

#[derive(Default)]
struct Record {
    scenes: Vec<SeenScene>,
    placements: Vec<SeenPlacement>,
    toolbars: Vec<SeenToolbar>,
    opened_settings: Vec<String>,
    overviews: Vec<SeenOverview>,
    frontend_id: String,
}

/// 当前流的出口:推消息、让流结束。
struct StreamHandle {
    id: u64,
    out: mpsc::UnboundedSender<Result<HelperMessage, Status>>,
    cancel: Arc<Notify>,
}

/// 假辅助进程的共享状态。可调的开关是公开的原子量,测试里直接 `helper.tray.store(false, SeqCst)`。
pub struct State {
    /// Hello 里的协议版本(影响之后的新连接)。
    pub version: AtomicU32,
    pub overlay: AtomicBool,
    pub caret_follow: AtomicBool,
    /// Hello 里的 `locates_system_popup`(Wayland + KWin)。
    pub locates_popup: AtomicBool,
    /// Hello 里的 `toolbar`(能显示悬浮工具栏)。
    pub toolbar: AtomicBool,
    /// Hello 里的 `settings_panel`。
    pub settings_panel: AtomicBool,
    /// Hello 里的 `tray`(能在托盘显示服务状态)。
    pub tray: AtomicBool,
    /// Hello 里的 `segment_pick`(带分段条的候选卡能被鼠标点选)。
    pub segment_pick: AtomicBool,
    /// 为真时收到 Hello 不回 HelperHello(模拟卡住的辅助进程;前端等 1 秒后放弃)。
    pub no_hello: AtomicBool,
    reply: AtomicU8,
    record: Mutex<Record>,
    current: Mutex<Option<StreamHandle>>,
    next_stream: AtomicI32,
    streams: AtomicI32,
    hellos: AtomicI32,
}

impl State {
    fn new() -> Self {
        Self {
            version: AtomicU32::new(1),
            overlay: AtomicBool::new(true),
            caret_follow: AtomicBool::new(true),
            locates_popup: AtomicBool::new(false),
            toolbar: AtomicBool::new(true),
            settings_panel: AtomicBool::new(true),
            tray: AtomicBool::new(true),
            segment_pick: AtomicBool::new(true),
            no_hello: AtomicBool::new(false),
            reply: AtomicU8::new(0),
            record: Mutex::new(Record::default()),
            current: Mutex::new(None),
            next_stream: AtomicI32::new(1),
            streams: AtomicI32::new(0),
            hellos: AtomicI32::new(0),
        }
    }

    /// 对之后每个带面板的 Scene 的回法。
    pub fn set_reply(&self, reply: HelperReply) {
        self.reply.store(reply as u8, Ordering::SeqCst);
    }

    fn reply(&self) -> HelperReply {
        match self.reply.load(Ordering::SeqCst) {
            1 => HelperReply::Failed,
            2 => HelperReply::Silent,
            _ => HelperReply::Shown,
        }
    }

    /// 给当前流推一个 `CancelRequested`。返回是否有流可推。
    pub fn push_cancel(&self) -> bool {
        self.push(HelperBody::CancelRequested(CancelRequested {}))
    }

    /// 给当前流推一个 `LanePicked`(模拟识别中鼠标点了对比面板的第 `index` 路通道)。返回是否有流可推。
    pub fn push_lane_picked(&self, scene_seq: u64, index: u32) -> bool {
        self.push(HelperBody::LanePicked(LanePicked { scene_seq, index }))
    }

    /// 给当前流推一个 `ChoicePicked`(模拟鼠标点了选择卡的第 `index` 项)。`scene_seq` 是 Scene 的 seq。返回是否有流可推。
    pub fn push_choice_picked(&self, scene_seq: u64, index: u32) -> bool {
        self.push(HelperBody::ChoicePicked(ChoicePicked { scene_seq, index }))
    }

    /// 给当前流推一个 `SegmentPicked`(模拟鼠标点了分段条的第 `index` 段)。返回是否有流可推。
    pub fn push_segment_picked(&self, scene_seq: u64, index: u32) -> bool {
        self.push(HelperBody::SegmentPicked(SegmentPicked { scene_seq, index }))
    }

    /// 给当前流推一个 `CandidatePicked`(模拟鼠标点了候选页的一行)。返回是否有流可推。
    pub fn push_candidate_picked(&self, scene_seq: u64, index_in_page: u32, snapshot: u64) -> bool {
        self.push(HelperBody::CandidatePicked(CandidatePicked { scene_seq, index_in_page, snapshot }))
    }

    /// 给当前流推一个 `SceneResult`(`HelperReply::Silent` 时用来补一个迟到的回话)。返回是否有流可推。
    pub fn push_scene_result(&self, seq: u64, state: DisplayState, failure: DisplayFailure) -> bool {
        self.push(HelperBody::SceneResult(SceneResult { seq, state: state as i32, failure: failure as i32 }))
    }

    fn push(&self, body: HelperBody) -> bool {
        match lock(&self.current).as_ref() {
            Some(handle) => handle.out.send(Ok(HelperMessage { message: Some(body) })).is_ok(),
            None => false,
        }
    }

    /// 服务端关掉当前流(模拟辅助进程崩溃或退出)。
    pub fn drop_stream(&self) {
        if let Some(handle) = lock(&self.current).as_ref() {
            handle.cancel.notify_one();
        }
    }

    /// 到目前为止开过几条流(握手成功的)。
    pub fn streams(&self) -> i32 {
        self.streams.load(Ordering::SeqCst)
    }

    /// 收到过几个 `FrontendHello`。
    pub fn hello_count(&self) -> i32 {
        self.hellos.load(Ordering::SeqCst)
    }

    pub fn scenes(&self) -> Vec<SeenScene> {
        lock(&self.record).scenes.clone()
    }

    pub fn scene_count(&self) -> usize {
        lock(&self.record).scenes.len()
    }

    pub fn placements(&self) -> Vec<SeenPlacement> {
        lock(&self.record).placements.clone()
    }

    pub fn toolbars(&self) -> Vec<SeenToolbar> {
        lock(&self.record).toolbars.clone()
    }

    /// 收到的 `OpenSettings`,每条是它的 page。
    pub fn opened_settings(&self) -> Vec<String> {
        lock(&self.record).opened_settings.clone()
    }

    pub fn overviews(&self) -> Vec<SeenOverview> {
        lock(&self.record).overviews.clone()
    }

    pub fn last_frontend_id(&self) -> String {
        lock(&self.record).frontend_id.clone()
    }

    /// 记录里是否出现过 `needle`(隐私检查用:草稿、预编辑、累计行)。
    pub fn any_content_in(&self, needle: &str) -> bool {
        lock(&self.record)
            .scenes
            .iter()
            .any(|s| s.draft.contains(needle) || s.card_preedit.contains(needle) || s.card_run.contains(needle))
    }
}

fn seen_scene(scene: &pinshuo_proto::ui::Scene) -> SeenScene {
    let mut seen = SeenScene {
        seq: scene.seq,
        has_voice: scene.voice.is_some(),
        has_card: scene.card.is_some(),
        exit: scene.exit,
        ..Default::default()
    };
    if let Some(voice) = &scene.voice {
        seen.phase = voice.phase;
        seen.draft = voice.draft.clone();
        seen.level = voice.level;
        seen.outcome = voice.outcome;
        seen.final_text = voice.final_text.clone();
        seen.lanes = voice
            .lanes
            .iter()
            .map(|l| SeenLane { engine_id: l.engine_id.clone(), state: l.state, text: l.text.clone(), level: l.level })
            .collect();
        seen.record = voice
            .record
            .iter()
            .map(|r| SeenRecord { engine_id: r.engine_id.clone(), picks: r.picks, won: r.won })
            .collect();
        if let Some(choice) = &voice.choice {
            seen.has_choice = true;
            seen.choice = SeenChoice {
                engine_ids: choice.items.iter().map(|i| i.engine_ids.join("+")).collect(),
                texts: choice.items.iter().map(|i| i.text.clone()).collect(),
                highlight: choice.highlight,
                countdown_ms: choice.countdown_ms,
                countdown_total_ms: choice.countdown_total_ms,
                auto_index: choice.auto_index,
                differences: choice.differences,
            };
        }
    }
    if let Some(card) = &scene.card {
        seen.card_preedit = card.preedit.clone();
        seen.card_run = card.run_text.clone();
        seen.card_segments = card
            .segments
            .iter()
            .map(|s| format!("{}{}{}", s.text, if s.resolved { "" } else { "?" }, if s.focused { "*" } else { "" }))
            .collect();
        if let Some(page) = &card.page {
            seen.card_texts = page.texts.clone();
            seen.card_highlight = page.highlight_in_page;
            seen.card_sources = page.sources.iter().map(|s| s.engine_ids.join(",")).collect();
            seen.card_lanes = page
                .lanes
                .iter()
                .map(|l| format!("{}{}", l.engine_id, if l.state == PinyinLaneState::Active as i32 { "" } else { "!" }))
                .collect();
            seen.card_preferred = page.preferred;
        }
    }
    seen
}

struct Service(Arc<State>);

type OutStream = Pin<Box<UnboundedReceiverStream<Result<HelperMessage, Status>>>>;

#[tonic::async_trait]
impl UiService for Service {
    type SessionStream = OutStream;

    async fn session(&self, request: Request<Streaming<FrontendMessage>>) -> Result<Response<Self::SessionStream>, Status> {
        let state = self.0.clone();
        let mut inbound = request.into_inner();
        let (out, rx) = mpsc::unbounded_channel::<Result<HelperMessage, Status>>();
        tokio::spawn(async move {
            // 第一条必须是 Hello。
            let hello = match inbound.message().await {
                Ok(Some(FrontendMessage { message: Some(FrontendBody::Hello(hello)) })) => hello,
                _ => {
                    let _ = out.send(Err(Status::failed_precondition("hello first")));
                    return;
                }
            };
            let id = state.next_stream.fetch_add(1, Ordering::SeqCst) as u64;
            let cancel = Arc::new(Notify::new());
            state.streams.fetch_add(1, Ordering::SeqCst);
            state.hellos.fetch_add(1, Ordering::SeqCst);
            lock(&state.record).frontend_id = hello.frontend_id;
            *lock(&state.current) = Some(StreamHandle { id, out: out.clone(), cancel: cancel.clone() });
            if !state.no_hello.load(Ordering::SeqCst) {
                let _ = out.send(Ok(HelperMessage {
                message: Some(HelperBody::Hello(HelperHello {
                    protocol_version: state.version.load(Ordering::SeqCst),
                    helper_version: "fake".into(),
                    features: Some(HelperFeatures {
                        overlay: state.overlay.load(Ordering::SeqCst),
                        caret_follow: state.caret_follow.load(Ordering::SeqCst),
                        locates_system_popup: state.locates_popup.load(Ordering::SeqCst),
                        toolbar: state.toolbar.load(Ordering::SeqCst),
                        settings_panel: state.settings_panel.load(Ordering::SeqCst),
                        tray: state.tray.load(Ordering::SeqCst),
                        segment_pick: state.segment_pick.load(Ordering::SeqCst),
                        ..Default::default()
                    }),
                })),
            }));
            }
            // 版本不同时不主动关流:一个不管版本的辅助进程,前端必须自己关。
            loop {
                let message = tokio::select! {
                    message = inbound.message() => message,
                    _ = cancel.notified() => {
                        let _ = out.send(Err(Status::cancelled("fake helper dropped the stream")));
                        break;
                    }
                };
                let Ok(Some(message)) = message else { break };
                let Some(body) = message.message else { continue };
                match body {
                    FrontendBody::Placement(placement) => {
                        let mut record = lock(&state.record);
                        let caret = placement.caret.unwrap_or_default();
                        let scenes_before = record.scenes.len();
                        record.placements.push(SeenPlacement {
                            known: placement.caret_known,
                            x: caret.x,
                            y: caret.y,
                            width: caret.width,
                            height: caret.height,
                            scenes_before,
                        });
                    }
                    FrontendBody::Toolbar(toolbar) => {
                        lock(&state.record).toolbars.push(SeenToolbar {
                            active: toolbar.active,
                            badge: toolbar.badge,
                            busy_label: toolbar.busy_label,
                        });
                    }
                    FrontendBody::Overview(overview) => {
                        lock(&state.record).overviews.push(SeenOverview {
                            gateway: overview.gateway,
                            capabilities: overview.capabilities.len(),
                            backend_ids: overview.backends.iter().map(|b| b.backend_id.clone()).collect(),
                            detail: overview.detail,
                        });
                    }
                    FrontendBody::OpenSettings(open) => lock(&state.record).opened_settings.push(open.page),
                    FrontendBody::Scene(scene) => {
                        let seen = seen_scene(&scene);
                        let paneled = seen.has_voice || seen.has_card;
                        lock(&state.record).scenes.push(seen);
                        let mode = state.reply();
                        if mode == HelperReply::Silent && paneled {
                            continue;
                        }
                        let result = if !paneled {
                            SceneResult { seq: scene.seq, state: DisplayState::Hidden as i32, failure: 0 }
                        } else if mode == HelperReply::Failed {
                            SceneResult {
                                seq: scene.seq,
                                state: DisplayState::Failed as i32,
                                failure: DisplayFailure::NoOverlaySupport as i32,
                            }
                        } else {
                            SceneResult { seq: scene.seq, state: DisplayState::Shown as i32, failure: 0 }
                        };
                        if out.send(Ok(HelperMessage { message: Some(HelperBody::SceneResult(result)) })).is_err() {
                            break;
                        }
                    }
                    // Hello 重复、Appearance:假辅助进程不关心。
                    _ => {}
                }
            }
            let mut current = lock(&state.current);
            if current.as_ref().is_some_and(|h| h.id == id) {
                *current = None;
            }
        });
        Ok(Response::new(Box::pin(UnboundedReceiverStream::new(rx))))
    }
}

/// 一个正在监听的假辅助进程。销毁时关掉服务、删掉 socket 文件。
pub struct FakeHelper {
    state: Arc<State>,
    socket: PathBuf,
    shutdown: Option<oneshot::Sender<()>>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl std::ops::Deref for FakeHelper {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl FakeHelper {
    /// 监听 `socket_path`(绝对路径)。失败返回 `None`。路径上已有的旧 socket 文件会被换掉(与 gRPC 的 Unix 监听一致)。
    pub fn start(socket_path: &Path) -> Option<FakeHelper> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("fake-helper")
            .build()
            .ok()?;
        let _ = std::fs::remove_file(socket_path);
        let listener = {
            let _guard = runtime.enter();
            UnixListener::bind(socket_path).ok()?
        };
        let state = Arc::new(State::new());
        let (tx, rx) = oneshot::channel::<()>();
        let service = UiServiceServer::new(Service(state.clone()));
        runtime.spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(UnixListenerStream::new(listener), async {
                    let _ = rx.await;
                })
                .await;
        });
        Some(FakeHelper { state, socket: socket_path.to_path_buf(), shutdown: Some(tx), runtime: Some(runtime) })
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn state(&self) -> Arc<State> {
        self.state.clone()
    }
}

impl Drop for FakeHelper {
    fn drop(&mut self) {
        // 先结束所有流(模拟进程退出),否则优雅关闭会一直等它们。
        self.state.drop_stream();
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(runtime) = self.runtime.take() {
            // 有截止时间:不再等就直接丢掉运行时,连接随之断开。
            runtime.shutdown_timeout(Duration::from_millis(500));
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}
