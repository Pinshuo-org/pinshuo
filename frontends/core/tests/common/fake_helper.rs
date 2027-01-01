//! Fake UI helper process for tests: a tonic `UiService` server listening on a Unix socket, with adjustable behavior. Corresponds to C++ `frontends/common/tests/fake-helper.*`.
//!
//! It speaks the same contract, `protocol/ui/ui.proto`, as the real helper process (`frontends/ui`), so the frontend goes through the real stream, Hello and SceneResult.
//!
//! Adjustable: the protocol version and capabilities in Hello; for each Scene with a panel it replies SHOWN, replies FAILED, or does not reply (used to test the 200 ms rule);
//! it actively pushes CancelRequested and ChoicePicked, and closes the stream from the server side. Records the Hello and Scene it receives (only the fields the tests check).
//!
//! The server runs in its own tokio runtime, and the test itself is an ordinary `#[test]` (the frontend core's synchronous calls cannot be made on a runtime thread).
//!
//! This file is included in two places with `#[path]`: each integration test, and `src/bin/pinshuo-fake-ui-helper.rs`
//! (the executable version, used to test the step where the frontend launches the helper process). So it uses only the library's normal dependencies, not dev-dependencies.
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
    CancelRequested, CandidatePicked, ChoiceComposed, ChoicePicked, DisplayFailure, DisplayState, LanePicked, FrontendMessage, HelperFeatures, HelperHello,
    HelperMessage, SceneResult,
};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_stream::wrappers::{UnboundedReceiverStream, UnixListenerStream};
use tonic::{Request, Response, Status, Streaming};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How to reply to a Scene with a panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperReply {
    Shown,
    Failed,
    Silent,
}

/// One entry of the multi-engine lanes (`VoicePanel.lanes`).
#[derive(Debug, Clone, Default)]
pub struct SeenLane {
    pub engine_id: String,
    pub state: i32,
    pub text: String,
    pub level: f32,
}

/// Multi-engine choice card (`VoicePanel.choice`).
#[derive(Debug, Clone, Default)]
pub struct SeenChoice {
    /// Engines of each item, joined with `+`.
    pub engine_ids: Vec<String>,
    pub texts: Vec<String>,
    pub highlight: u32,
    pub countdown_ms: u32,
    pub countdown_total_ms: u32,
    pub auto_index: u32,
    pub differences: u32,
    pub fork_key: (u32, i32),
    pub fork_column: u32,
}

/// One item of the selection rate bar (`VoicePanel.record`).
#[derive(Debug, Clone, Default)]
pub struct SeenRecord {
    pub engine_id: String,
    pub places: u32,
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
    // Candidate card (valid when has_card).
    pub card_preedit: String,
    pub card_run: String,
    pub card_texts: Vec<String>,
    /// Source engine of each candidate, joined with commas.
    pub card_sources: Vec<String>,
    /// Each pinyin backend: "id" means it takes part, "id!" means it has exited.
    pub card_lanes: Vec<String>,
    pub card_preferred: i32,
    pub card_highlight: u32,
}

/// The Placement received, and how many Scenes had been received before it (used to check "position before Scene").
#[derive(Debug, Clone, Default)]
pub struct SeenPlacement {
    pub known: bool,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub scenes_before: usize,
}

/// The ServiceOverview (tray status) received: the gateway value (`ui::GatewayLink`), plus the number of capabilities and backends and the backend identifiers.
#[derive(Debug, Clone, Default)]
pub struct SeenOverview {
    pub gateway: i32,
    pub capabilities: usize,
    pub backend_ids: Vec<String>,
    pub detail: String,
}

/// The Toolbar received.
#[derive(Debug, Clone, Default)]
pub struct SeenToolbar {
    pub active: bool,
    pub badge: String,
    pub busy_label: String,
    pub input_mode: i32,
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

/// Output of the current stream: pushes messages and ends the stream.
struct StreamHandle {
    id: u64,
    out: mpsc::UnboundedSender<Result<HelperMessage, Status>>,
    cancel: Arc<Notify>,
}

/// Shared state of the fake helper process. The adjustable switches are public atomics; tests set them directly, e.g. `helper.tray.store(false, SeqCst)`.
pub struct State {
    /// Protocol version in Hello (affects later new connections).
    pub version: AtomicU32,
    pub overlay: AtomicBool,
    pub caret_follow: AtomicBool,
    /// `locates_system_popup` in Hello (Wayland + KWin).
    pub locates_popup: AtomicBool,
    /// `toolbar` in Hello (can show the floating toolbar).
    pub toolbar: AtomicBool,
    /// `settings_panel` in Hello.
    pub settings_panel: AtomicBool,
    /// `tray` in Hello (can show service status in the tray).
    pub tray: AtomicBool,
    /// When true, a Hello received gets no HelperHello back (simulates a stuck helper process; the frontend gives up after 1 second).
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
            no_hello: AtomicBool::new(false),
            reply: AtomicU8::new(0),
            record: Mutex::new(Record::default()),
            current: Mutex::new(None),
            next_stream: AtomicI32::new(1),
            streams: AtomicI32::new(0),
            hellos: AtomicI32::new(0),
        }
    }

    /// How to reply to each later Scene with a panel.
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

    /// Pushes a `CancelRequested` on the current stream. Returns whether there is a stream to push to.
    pub fn push_cancel(&self) -> bool {
        self.push(HelperBody::CancelRequested(CancelRequested {}))
    }

    /// Pushes a `LanePicked` on the current stream (simulates a mouse click on lane `index` of the comparison panel during recognition). Returns whether there is a stream to push to.
    pub fn push_lane_picked(&self, scene_seq: u64, index: u32) -> bool {
        self.push(HelperBody::LanePicked(LanePicked { scene_seq, index }))
    }

    /// Pushes a `ChoicePicked` on the current stream (simulates a mouse click on item `index` of the choice card). `scene_seq` is the Scene seq. Returns whether there is a stream to push to.
    pub fn push_choice_picked(&self, scene_seq: u64, index: u32) -> bool {
        self.push(HelperBody::ChoicePicked(ChoicePicked { scene_seq, index, text: String::new(), suffix: None, translate: None, forks: Vec::new() }))
    }

    /// A click on "commit" with a sentence put together from several items.
    pub fn push_choice_picked_text(&self, scene_seq: u64, index: u32, text: &str) -> bool {
        self.push(HelperBody::ChoicePicked(ChoicePicked { scene_seq, index, text: text.to_string(), suffix: None, translate: None, forks: Vec::new() }))
    }

    /// A sentence being put together, not yet confirmed.
    /// Pushes any message, for the fields the shorthands leave out.
    #[allow(dead_code)]
    pub fn push_message(&self, message: HelperBody) -> bool {
        self.push(message)
    }

    pub fn push_choice_composed(&self, scene_seq: u64, text: &str) -> bool {
        self.push(HelperBody::ChoiceComposed(ChoiceComposed { scene_seq, text: text.to_string(), suffix: None, translate: None, forks: Vec::new() }))
    }

    /// Pushes a `CandidatePicked` on the current stream (simulates a mouse click on a row of the candidate page). Returns whether there is a stream to push to.
    pub fn push_candidate_picked(&self, scene_seq: u64, index_in_page: u32, snapshot: u64) -> bool {
        self.push(HelperBody::CandidatePicked(CandidatePicked { scene_seq, index_in_page, snapshot }))
    }

    /// Pushes a `SceneResult` on the current stream (used with `HelperReply::Silent` to send a late reply). Returns whether there is a stream to push to.
    pub fn push_scene_result(&self, seq: u64, state: DisplayState, failure: DisplayFailure) -> bool {
        self.push(HelperBody::SceneResult(SceneResult { seq, state: state as i32, failure: failure as i32 }))
    }

    fn push(&self, body: HelperBody) -> bool {
        match lock(&self.current).as_ref() {
            Some(handle) => handle.out.send(Ok(HelperMessage { message: Some(body) })).is_ok(),
            None => false,
        }
    }

    /// Server closes the current stream (simulates the helper process crashing or exiting).
    pub fn drop_stream(&self) {
        if let Some(handle) = lock(&self.current).as_ref() {
            handle.cancel.notify_one();
        }
    }

    /// Number of streams opened so far (that completed the handshake).
    pub fn streams(&self) -> i32 {
        self.streams.load(Ordering::SeqCst)
    }

    /// Number of `FrontendHello` messages received.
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

    /// `OpenSettings` received; each entry is its page.
    pub fn opened_settings(&self) -> Vec<String> {
        lock(&self.record).opened_settings.clone()
    }

    pub fn overviews(&self) -> Vec<SeenOverview> {
        lock(&self.record).overviews.clone()
    }

    pub fn last_frontend_id(&self) -> String {
        lock(&self.record).frontend_id.clone()
    }

    /// Whether `needle` appeared in the record (privacy check: drafts, preedit, cumulative lines).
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
            .map(|r| SeenRecord { engine_id: r.engine_id.clone(), places: r.places, won: r.won })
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
                fork_key: (choice.fork_key_seq, choice.fork_key),
                fork_column: choice.fork_column,
            };
        }
    }
    if let Some(card) = &scene.card {
        seen.card_preedit = card.preedit.clone();
        seen.card_run = card.run_text.clone();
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
            // The first message must be Hello.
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
                        ..Default::default()
                    }),
                })),
            }));
            }
            // When versions differ, do not close the stream proactively: a helper that ignores the version must be closed by the frontend itself.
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
                            input_mode: toolbar.input_mode,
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
                    // Repeated Hello and Appearance: the fake helper process does not care.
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

/// A listening fake helper process. On drop, it shuts down the service and deletes the socket file.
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
    /// Listens on `socket_path` (absolute path). Returns `None` on failure. An old socket file already at the path is replaced (consistent with gRPC Unix listening).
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
        // End all streams first (simulates process exit), otherwise graceful shutdown waits for them.
        self.state.drop_stream();
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(runtime) = self.runtime.take() {
            // Has a deadline: when waiting stops, drop the runtime directly; the connection is cut with it.
            runtime.shutdown_timeout(Duration::from_millis(500));
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}
