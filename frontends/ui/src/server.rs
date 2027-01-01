//! Server side of the interface protocol (`pinshuo.ui.v1`). Does not depend on Qt: the UI is plugged in through `Sink`, which tests can replace with a fake.
//!
//! Rules are in `protocol/ui/ui.proto`:
//! - The first message must be FrontendHello; on a different major version, reply with its own HelperHello and then end the stream.
//! - Each Scene gets one SceneResult. Scenes not greater than the processed seq are not applied again,
//!   but still get a result carrying that seq and the current display state, so the frontend's 200 ms rule does not miss.

use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pinshuo_proto::ui::ui_service_server::UiService;
use pinshuo_proto::ui::{
    frontend_message, helper_message, Appearance, DisplayFailure, DisplayState, FrontendMessage, HelperFeatures,
    HelperHello, HelperMessage, OpenSettings, Placement, Scene, SceneResult, ServiceOverview, Toolbar,
};
use pinshuo_proto::UI_PROTOCOL_VERSION;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::{Request, Response, Status, Streaming};

/// Called once after a Scene is applied, to report the display result.
pub type Reply = Box<dyn FnOnce(DisplayState, DisplayFailure) + Send>;
static NEXT_FRONTEND_SESSION: AtomicU64 = AtomicU64::new(1);

/// The UI side. The implementer is responsible for passing calls over to the UI thread.
pub trait Sink: Send + Sync + 'static {
    /// Applies a Scene, calling `reply` after it is applied (or fails). Must not drop `reply`.
    fn apply_scene(&self, scene: Scene, reply: Reply);
    fn apply_appearance(&self, appearance: Appearance);
    fn apply_placement(&self, placement: Placement);
    /// Floating toolbar state. Called once with the default value (inactive) when the stream ends, so the toolbar collapses with the frontend. Sends no reply.
    fn apply_toolbar(&self, _toolbar: Toolbar) {}
    /// Requests opening the settings panel.
    fn open_settings(&self, _request: OpenSettings) {}
    /// Tray service state (the frontend gets it from the Gateway's WatchStatus). Sends no reply.
    fn apply_overview(&self, _session: u64, _overview: ServiceOverview) {}
    /// Frontend session started (after Hello passes): the tray has no state to show yet.
    fn frontend_connected(&self, _session: u64) {}
    /// Frontend session ended: removes that session's tray state.
    fn frontend_gone(&self, _session: u64) {}
}

/// Outlet for events the helper process sends to the frontend (mouse picks, etc.). The UI thread sends through it without waiting or blocking;
/// only valid while the session stream is alive; sending returns false after the stream ends.
#[derive(Default)]
pub struct Outbox {
    tx: Mutex<Option<mpsc::Sender<Result<HelperMessage, Status>>>>,
}

impl Outbox {
    /// Sends one; if there is no session or the channel is full, drops it and returns false (a click in the UI is not worth blocking rendering).
    pub fn send(&self, message: HelperMessage) -> bool {
        match self.tx.lock().unwrap().as_ref() {
            Some(tx) => tx.try_send(Ok(message)).is_ok(),
            None => false,
        }
    }

    fn attach(&self, tx: mpsc::Sender<Result<HelperMessage, Status>>) {
        *self.tx.lock().unwrap() = Some(tx);
    }

    fn detach(&self) {
        *self.tx.lock().unwrap() = None;
    }
}

pub struct UiServer<S: Sink> {
    sink: Arc<S>,
    features: HelperFeatures,
    version: String,
    outbox: Arc<Outbox>,
}

impl<S: Sink> UiServer<S> {
    pub fn new(sink: Arc<S>, features: HelperFeatures, version: impl Into<String>) -> Self {
        Self { sink, features, version: version.into(), outbox: Arc::new(Outbox::default()) }
    }

    /// Send outlet, kept by the UI side (the UI's mouse events go back to the frontend through it).
    pub fn outbox(&self) -> Arc<Outbox> {
        self.outbox.clone()
    }

    fn hello(&self) -> HelperMessage {
        HelperMessage {
            message: Some(helper_message::Message::Hello(HelperHello {
                protocol_version: UI_PROTOCOL_VERSION,
                helper_version: self.version.clone(),
                features: Some(self.features.clone()),
            })),
        }
    }
}

fn result_message(seq: u64, state: DisplayState, failure: DisplayFailure) -> HelperMessage {
    HelperMessage {
        message: Some(helper_message::Message::SceneResult(SceneResult { seq, state: state as i32, failure: failure as i32 })),
    }
}

#[tonic::async_trait]
impl<S: Sink> UiService for UiServer<S> {
    type SessionStream = ReceiverStream<Result<HelperMessage, Status>>;

    async fn session(&self, request: Request<Streaming<FrontendMessage>>) -> Result<Response<Self::SessionStream>, Status> {
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel::<Result<HelperMessage, Status>>(64);

        // Returns the response stream right away; the Hello validation goes into a background task: the client often gets the response before sending its first message,
        // so waiting for Hello here would make both sides wait on each other.
        let sink = self.sink.clone();
        let outbox = self.outbox.clone();
        let hello_message = self.hello();
        tokio::spawn(async move {
            // The first message must be Hello, otherwise end the stream with failed_precondition.
            let hello = match inbound.next().await {
                Some(Ok(FrontendMessage { message: Some(frontend_message::Message::Hello(hello)) })) => hello,
                Some(Err(_)) => return,
                _ => {
                    let _ = tx.send(Err(Status::failed_precondition("first message must be FrontendHello"))).await;
                    return;
                }
            };
            if tx.send(Ok(hello_message)).await.is_err() {
                return;
            }
            if hello.protocol_version != UI_PROTOCOL_VERSION {
                // Different version: after replying with our own version, end the stream (tx is dropped when the task ends), and the frontend falls back to the system candidate window.
                return;
            }
            outbox.attach(tx.clone());
            let session = NEXT_FRONTEND_SESSION.fetch_add(1, Ordering::Relaxed);
            sink.frontend_connected(session);
            let mut last_seq: u64 = 0;
            // Current display state, for stale Scenes to reply with.
            let state = Arc::new(AtomicI32::new(DisplayState::Hidden as i32));
            while let Some(Ok(msg)) = inbound.next().await {
                match msg.message {
                    Some(frontend_message::Message::Scene(scene)) => {
                        let seq = scene.seq;
                        if seq <= last_seq {
                            let current = DisplayState::try_from(state.load(Ordering::SeqCst)).unwrap_or(DisplayState::Hidden);
                            let _ = tx.send(Ok(result_message(seq, current, DisplayFailure::Unspecified))).await;
                            continue;
                        }
                        last_seq = seq;
                        let tx = tx.clone();
                        let state = state.clone();
                        sink.apply_scene(
                            scene,
                            Box::new(move |shown, failure| {
                                state.store(shown as i32, Ordering::SeqCst);
                                // Channel full or frontend gone: drop the result, do not block the UI thread.
                                let _ = tx.try_send(Ok(result_message(seq, shown, failure)));
                            }),
                        );
                    }
                    Some(frontend_message::Message::Appearance(a)) => sink.apply_appearance(a),
                    Some(frontend_message::Message::Placement(p)) => sink.apply_placement(p),
                    Some(frontend_message::Message::Toolbar(t)) => sink.apply_toolbar(t),
                    Some(frontend_message::Message::OpenSettings(o)) => sink.open_settings(o),
                    Some(frontend_message::Message::Overview(o)) => sink.apply_overview(session, o),
                    // Duplicate Hello or empty message: ignore.
                    Some(frontend_message::Message::Hello(_)) | None => {}
                }
            }
            outbox.detach();
            // Frontend closed the stream or disconnected: collapse the UI to avoid leaving orphaned cards.
            let hide = Scene { exit: pinshuo_proto::ui::ExitStyle::Immediate as i32, ..Scene::default() };
            sink.apply_scene(hide, Box::new(|_, _| {}));
            sink.apply_toolbar(Toolbar::default());
            sink.frontend_gone(session);
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use pinshuo_proto::ui::ui_service_client::UiServiceClient;
    use pinshuo_proto::ui::ui_service_server::UiServiceServer;
    use pinshuo_proto::ui::{CandidateCard, FrontendHello, Platform};
    use tokio::net::TcpListener;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::transport::Server;

    /// Fake UI: records received Scene sequence numbers; replies SHOWN if there is a panel, HIDDEN otherwise.
    #[derive(Default)]
    struct FakeSink {
        applied: Mutex<Vec<u64>>,
        appearances: Mutex<u32>,
    }

    impl Sink for FakeSink {
        fn apply_scene(&self, scene: Scene, reply: Reply) {
            self.applied.lock().unwrap().push(scene.seq);
            let shown = scene.card.is_some() || scene.voice.is_some() || scene.notice.is_some();
            reply(if shown { DisplayState::Shown } else { DisplayState::Hidden }, DisplayFailure::Unspecified);
        }
        fn apply_appearance(&self, _: Appearance) {
            *self.appearances.lock().unwrap() += 1;
        }
        fn apply_placement(&self, _: Placement) {}
    }

    async fn start(sink: Arc<FakeSink>) -> UiServiceClient<tonic::transport::Channel> {
        start_with_outbox(sink).await.0
    }

    /// Same as `start`, but also returns the UI side's send outlet (simulates the UI's mouse picks).
    async fn start_with_outbox(sink: Arc<FakeSink>) -> (UiServiceClient<tonic::transport::Channel>, Arc<Outbox>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = UiServer::new(sink, HelperFeatures { animation: true, ..Default::default() }, "test");
        let outbox = server.outbox();
        tokio::spawn(async move {
            Server::builder().add_service(UiServiceServer::new(server)).serve_with_incoming(TcpListenerStream::new(listener)).await.unwrap();
        });
        (UiServiceClient::connect(format!("http://{addr}")).await.unwrap(), outbox)
    }

    fn hello(version: u32) -> FrontendMessage {
        FrontendMessage {
            message: Some(frontend_message::Message::Hello(FrontendHello {
                protocol_version: version,
                frontend_id: "test".into(),
                platform: Platform::LinuxWayland as i32,
            })),
        }
    }

    fn scene(seq: u64, with_card: bool) -> FrontendMessage {
        let card = with_card.then(|| CandidateCard { preedit: "ni".into(), ..Default::default() });
        FrontendMessage { message: Some(frontend_message::Message::Scene(Scene { seq, card, ..Default::default() })) }
    }

    async fn next_result(inbound: &mut Streaming<HelperMessage>) -> SceneResult {
        match inbound.next().await.unwrap().unwrap().message {
            Some(helper_message::Message::SceneResult(r)) => r,
            other => panic!("expected SceneResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn hello_scene_and_hide_get_results() {
        let sink = Arc::new(FakeSink::default());
        let mut client = start(sink.clone()).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();

        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        let Some(helper_message::Message::Hello(h)) = inbound.next().await.unwrap().unwrap().message else { panic!("expected HelperHello") };
        assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION);
        assert!(h.features.unwrap().animation);

        tx.send(scene(1, true)).await.unwrap();
        let r = next_result(&mut inbound).await;
        assert_eq!((r.seq, r.state), (1, DisplayState::Shown as i32));

        tx.send(scene(2, false)).await.unwrap();
        let r = next_result(&mut inbound).await;
        assert_eq!((r.seq, r.state), (2, DisplayState::Hidden as i32));
        assert_eq!(*sink.applied.lock().unwrap(), vec![1, 2]);
    }

    #[tokio::test]
    async fn stale_scene_is_not_applied_but_still_answered_with_current_state() {
        let sink = Arc::new(FakeSink::default());
        let mut client = start(sink.clone()).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        inbound.next().await.unwrap().unwrap();

        tx.send(scene(5, true)).await.unwrap();
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        // Smaller and duplicate seqs are both stale: not applied, but replied to with the current state (SHOWN).
        for stale in [3, 5] {
            tx.send(scene(stale, false)).await.unwrap();
            let r = next_result(&mut inbound).await;
            assert_eq!((r.seq, r.state), (stale, DisplayState::Shown as i32));
        }
        assert_eq!(*sink.applied.lock().unwrap(), vec![5]);
    }

    #[tokio::test]
    async fn version_mismatch_answers_with_own_version_then_ends_the_stream() {
        let mut client = start(Arc::new(FakeSink::default())).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION + 1)).await.unwrap();
        let Some(helper_message::Message::Hello(h)) = inbound.next().await.unwrap().unwrap().message else { panic!("expected HelperHello") };
        assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION);
        assert!(inbound.next().await.is_none(), "versions differ, the stream should end");
    }

    #[tokio::test]
    async fn first_message_must_be_hello() {
        let mut client = start(Arc::new(FakeSink::default())).await;
        let (tx, rx) = mpsc::channel(8);
        tx.send(scene(1, true)).await.unwrap();
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        let err = inbound.next().await.unwrap().err().expect("a missing Hello should be rejected");
        assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    }

    #[tokio::test]
    async fn closing_the_stream_hides_the_ui() {
        let sink = Arc::new(FakeSink::default());
        let mut client = start(sink.clone()).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        inbound.next().await.unwrap().unwrap();
        tx.send(scene(1, true)).await.unwrap();
        next_result(&mut inbound).await;
        drop(tx);
        // After the stream closes, the UI receives a Scene without a panel (seq 0, emitted by the helper process itself).
        for _ in 0..50 {
            if sink.applied.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(*sink.applied.lock().unwrap(), vec![1, 0]);
    }

    #[tokio::test]
    async fn appearance_is_forwarded() {
        let sink = Arc::new(FakeSink::default());
        let mut client = start(sink.clone()).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        inbound.next().await.unwrap().unwrap();
        tx.send(FrontendMessage { message: Some(frontend_message::Message::Appearance(Appearance { reduce_motion: Some(true), ..Default::default() })) })
            .await
            .unwrap();
        for _ in 0..50 {
            if *sink.appearances.lock().unwrap() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(*sink.appearances.lock().unwrap(), 1);
    }

    /// A choice card in the UI had an item picked: only sent to the frontend while the session stream is alive; sending fails after the stream ends.
    #[tokio::test]
    async fn a_choice_pick_reaches_the_open_session_only() {
        let sink = Arc::new(FakeSink::default());
        let (mut client, outbox) = start_with_outbox(sink).await;
        let pick = |seq: u64, index: u32| HelperMessage {
            message: Some(helper_message::Message::ChoicePicked(pinshuo_proto::ui::ChoicePicked { scene_seq: seq, index, text: String::new(), suffix: None, translate: None, forks: Vec::new() })),
        };
        assert!(!outbox.send(pick(1, 0)), "cannot send without a session");

        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        inbound.next().await.unwrap().unwrap();

        assert!(outbox.send(pick(7, 2)));
        match inbound.next().await.unwrap().unwrap().message {
            Some(helper_message::Message::ChoicePicked(p)) => assert_eq!((p.scene_seq, p.index), (7, 2)),
            other => panic!("expected ChoicePicked, got {other:?}"),
        }

        // After the frontend closes the stream, the session ends and the outlet is removed; later clicks cannot be sent.
        drop(tx);
        drop(inbound);
        for _ in 0..100 {
            if !outbox.send(pick(8, 0)) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("outlet still usable after the session ended");
    }
}
