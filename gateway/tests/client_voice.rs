//! Tests for voice sessions and merged commit (G3): `cargo test -p pinshuo-gateway --test client_voice`.
//!
//! Two kinds of backend, both real gRPC services:
//! - Fake backend (`pinshuo-backend-fake`). Most flows use it: press, release, draft, final result, no speech, cancel,
//!   backend disconnect and restart, merged commit with pinyin, engine ownership conflicts.
//! - Voice stub (`VoiceStub`). Records the count and order of each press, release, acknowledgement (SpeechAck) and cancel (SpeechCancel),
//!   can inject "temporary refusal" and "slow press", and can restart on the same port after a stop while keeping the engine ownership state. The fake backend cannot do these checks.
//!
//! The frontend is the real Gateway frontend service; the client connects over loopback TCP and goes through the full gRPC path.
//!
//! Every wait has an upper bound: `bounded` (a single RPC or connection), `wait_until` (polling), `collect_segment` and `wait_event`
//! (reads the event stream, with a deadline). On timeout the test fails with a clear message instead of hanging. Assertions use concrete values.
//!
//! Known differences from the source (declared in the code and README, pinned by the tests here too):
//! - Starting voice requires the event stream to be open (results are delivered only through SessionEvents). Without a stream, SpeechPress returns INVALID_REQUEST.
//! - Cancel succeeds when the local segment has already ended, even if the backend refuses the cancel (the failure is recorded as pending cancel and retried before the next call).
//! - When a release detects that the link has changed (silent restart), it returns CAPABILITY_UNAVAILABLE "voice session lost" (语音会话已丢失), and ENDED follows,
//!   without a separate speech_error (the RPC error has already told the client).
//! - If the session is lost while recognizing, the error message on the event stream may be "voice session lost" (语音会话已丢失) or "voice capability unavailable" (语音能力不可用): it depends on whether the recognition poll notices first,
//!   or the capability snapshot change is seen first by the event stream. Both error codes are CAPABILITY_UNAVAILABLE, and both segments end with ENDED.
//! - ENDED semantics (tuning 1): when the backend is reachable, the engine is already released when ENDED arrives. Every end path cancels once before ENDED;
//!   a normal end's cancel reply is "session does not exist". When the backend is really unavailable, ENDED is still sent, and the pending cancel is retried before the next call.
//!   These are pinned by `link_change_*`, `unreachable_backend_*`, `empty_poll_*`, `*_drop_*`, `pending_cancel_*` below.
//! - Tuning 2 additions: the three release failure paths (`release_transport_failure_*`, `release_engine_error_*`, `empty_release_reply_*`),
//!   polling failures during recognition (`poll_*`), a stale acknowledgement must not end a new segment (`stale_ack_*`), a cancel reply of "session does not exist" must not leave a pending-cancel mark
//!   (`unknown_session_*`), and the backend becoming unavailable during recognition (`backend_turning_unavailable_*`). Rebinding the same port retries AddrInUse only within the limit.
//! - Tuning 2, second round: when the engine reply has no speech, the cleanup cancels first (`no_speech_from_the_engine_*`), when the link changes during polling the cleanup cancels first
//!   (`link_change_while_polling_*`), and when the event stream closes during a press the segment is not kept and the engine is released (`event_stream_closed_during_press_*`).

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeError, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen, SpeechConfig,
};
#[allow(dead_code)]
mod common;
use common::GatedFinalizer;

use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, close_session_response, open_session_response, pinyin_key_response,
    pinyin_page_response, pinyin_reset_response, pinyin_select_response, session_event,
    speech_cancel_response, speech_press_response, speech_release_response, ClientErrorCode,
    CloseSessionRequest, GetCapabilitiesRequest, KeyEvent, OpenSessionRequest, PageDirection,
    PinyinKeyRequest, PinyinOutcome, PinyinPageRequest, PinyinResetRequest, PinyinResult,
    PinyinSelectRequest, SessionEventsRequest, SpeechCancelRequest, SpeechPhase,
    SpeechPressRequest, SpeechReleaseRequest,
};
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::{
    self as eng, speech_ack_response as eng_ack, speech_cancel_response as eng_cancel,
    speech_poll_response as eng_poll, speech_poll_result as eng_poll_result,
    speech_press_response as eng_press, speech_release_response as eng_release,
    ErrorCode, HealthReason, HealthState as EngHealthState,
};
use pinshuo_proto::Capability as EngineCapability;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Request, Response, Status, Streaming};

/// Upper bound for each wait.
const WAIT: Duration = Duration::from_secs(10);

/// Final text of the fake backend's default script. The drafts are its prefixes: draft 1 is "你", draft 2 is "你好", final is "你好世界".
const FINAL_TEXT: &str = "你好世界";
const DRAFT_1: &str = "你";
const DRAFT_2: &str = "你好";

const LOST_MESSAGE: &str = "Voice session was lost, please press and hold again";
const UNAVAILABLE_MESSAGE: &str = "speech capability unavailable, pinyin still works";
const TIMEOUT_MESSAGE: &str = "speech recognition timed out, no final result received";
const NEEDS_STREAM_MESSAGE: &str = "Voice needs the SessionEvents event stream to be opened first";
const SPEECH_NOT_ALLOWED_MESSAGE: &str = "voice is not supported in this input field";
const PINYIN_COMPOSING_MESSAGE: &str = "pinyin composition is not empty, cannot start speech; choose a candidate or reset first";
const BUSY_MESSAGE: &str = "engine is occupied by another session, please try again later";

fn letter(c: char) -> u32 {
    c.to_ascii_uppercase() as u32
}

type Client = ClientServiceClient<Channel>;

// ---------------------------------------------------------------------------
// Bounded waits
// ---------------------------------------------------------------------------

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("not completed within {WAIT:?}: {what}"))
}

/// Poll a condition until it is true, at most `WAIT`.
async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "condition not met within {WAIT:?}: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Poll the capability status until the condition is met, at most `WAIT`.
async fn wait_capability(
    client: &mut Client,
    capability: pb::Capability,
    ready: impl Fn(&pb::CapabilityStatus) -> bool,
) -> pb::CapabilityStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        let status = capability_status(client, capability).await;
        if ready(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "capability status condition not met within {WAIT:?}; last status {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// Startup: Gateway, frontend, fake backend, voice stub
// ---------------------------------------------------------------------------

/// Gateway config for tests. `speech_final_ms` is the upper bound for waiting for the final result after release (a short value in tests).
fn gateway_config(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
    speech_final_ms: u64,
) -> GatewayConfig {
    let mut text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\nspeech_final_timeout_ms = {speech_final_ms}\n"
    );
    for (id, address) in backends {
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"{address}\"\n\
             request_timeout_ms = {request_timeout_ms}\nconnect_timeout_ms = {request_timeout_ms}\n\
             health_interval_ms = {health_interval_ms}\nretry_initial_ms = 50\nretry_max_ms = 200\n"
        ));
    }
    GatewayConfig::from_toml_str(&text).expect("test config must be valid")
}

struct Frontend {
    server: FrontendServer,
    addr: SocketAddr,
}

/// Start the Gateway and the frontend service on loopback TCP.
async fn start_frontend(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
    speech_final_ms: u64,
) -> Frontend {
    start_frontend_with(backends, request_timeout_ms, health_interval_ms, speech_final_ms, None).await
}

/// Same as [`start_frontend`], with a slow step before every final text is pushed (decision 0066).
async fn start_frontend_with(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
    speech_final_ms: u64,
    finalizer: Option<Arc<dyn pinshuo_gateway::VoiceFinalizer>>,
) -> Frontend {
    let gateway = bounded(
        "Gateway start",
        Gateway::start(gateway_config(
            backends,
            request_timeout_ms,
            health_interval_ms,
            speech_final_ms,
        )),
    )
    .await
    .expect("Gateway must start");
    let listener = bounded(
        "bind frontend loopback port",
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))),
    )
    .await
    .expect("frontend must be able to bind a loopback port");
    let addr = listener.local_addr().expect("TCP listener has an address");
    Frontend {
        server: listener.serve_with(Arc::new(gateway), finalizer),
        addr,
    }
}

async fn shutdown_frontend(frontend: Frontend) {
    bounded("shut down frontend service", frontend.server.shutdown())
        .await
        .expect("frontend service must shut down cleanly");
}

async fn connect(addr: SocketAddr) -> Client {
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("endpoint address is valid");
    let channel = bounded("connect frontend", endpoint.connect())
        .await
        .expect("frontend must be connectable");
    ClientServiceClient::new(channel)
}

fn both() -> Vec<EngineCapability> {
    vec![EngineCapability::Pinyin, EngineCapability::Speech]
}

fn pinyin_only() -> Vec<EngineCapability> {
    vec![EngineCapability::Pinyin]
}

/// Voice script: final text FINAL_TEXT, other fields use defaults (1 pending poll, 2 drafts).
fn script() -> SpeechConfig {
    SpeechConfig {
        final_text: FINAL_TEXT.to_string(),
        ..SpeechConfig::default()
    }
}

/// No text after release, ever. Used for the recognizing state; the test ends it itself.
fn pending_forever() -> SpeechConfig {
    SpeechConfig {
        pending_polls: u32::MAX,
        ..script()
    }
}

/// Start the fake backend. When `port` is 0 the system assigns it; a given port is used for restarts.
async fn start_fake(
    port: u16,
    capabilities: Vec<EngineCapability>,
    speech: SpeechConfig,
    health: FakeHealth,
) -> FakeServer {
    let config = FakeConfig {
        capabilities,
        speech,
        health: HealthConfig {
            state: health,
            detail: "test-injected".to_string(),
        },
        faults: Faults::default(),
        ..FakeConfig::default()
    };
    // On a same-port restart, between the previous fake backend releasing the port and the rebind here, another connection in this process may take that port
    // (AddrInUse). Only this error is retried, and only within the `WAIT` limit; other errors and timeouts fail directly.
    let deadline = Instant::now() + WAIT;
    loop {
        let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], port)));
        match bounded("start fake backend", start_fake_server(listen, config.clone())).await {
            Ok(server) => return server,
            Err(FakeError::Io(error))
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("fake backend must start: {error:?}"),
        }
    }
}

fn port_of(server: &FakeServer) -> u16 {
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listener must return a tcp address");
    };
    addr.port()
}

async fn shutdown_fake(fake: FakeServer) {
    bounded("shut down fake backend", fake.shutdown())
        .await
        .expect("fake backend must shut down cleanly");
}

/// One fake backend plus one frontend; returns once the declared capabilities are available.
struct Rig {
    frontend: Frontend,
    client: Client,
    fake: Option<FakeServer>,
    port: u16,
    capabilities: Vec<EngineCapability>,
}

async fn rig_with(
    capabilities: Vec<EngineCapability>,
    speech: SpeechConfig,
    health: FakeHealth,
    health_ms: u64,
    speech_final_ms: u64,
) -> Rig {
    rig_finalizing(capabilities, speech, health, health_ms, speech_final_ms, None).await
}

async fn rig_finalizing(
    capabilities: Vec<EngineCapability>,
    speech: SpeechConfig,
    health: FakeHealth,
    health_ms: u64,
    speech_final_ms: u64,
    finalizer: Option<Arc<dyn pinshuo_gateway::VoiceFinalizer>>,
) -> Rig {
    let fake = start_fake(0, capabilities.clone(), speech, health).await;
    let port = port_of(&fake);
    let frontend = start_frontend_with(
        &[("fake", format!("tcp:127.0.0.1:{port}"))],
        300,
        health_ms,
        speech_final_ms,
        finalizer,
    )
    .await;
    let mut client = connect(frontend.addr).await;
    if capabilities.contains(&EngineCapability::Pinyin) {
        wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    }
    if capabilities.contains(&EngineCapability::Speech) {
        wait_capability(&mut client, pb::Capability::Speech, |s| s.usable).await;
    }
    Rig {
        frontend,
        client,
        fake: Some(fake),
        port,
        capabilities,
    }
}

async fn rig(speech: SpeechConfig, health_ms: u64, speech_final_ms: u64) -> Rig {
    rig_with(
        both(),
        speech,
        FakeHealth::Ready,
        health_ms,
        speech_final_ms,
    )
    .await
}

impl Rig {
    /// Stop the fake backend immediately, then restart it on the same port with the given script (engine state is fresh). The frontend makes no calls in the meantime.
    async fn restart_immediately(&mut self, speech: SpeechConfig) {
        let fake = self.fake.take().expect("fake backend is running");
        shutdown_fake(fake).await;
        self.fake = Some(
            start_fake(
                self.port,
                self.capabilities.clone(),
                speech,
                FakeHealth::Ready,
            )
            .await,
        );
    }

    async fn finish(mut self) {
        if let Some(fake) = self.fake.take() {
            shutdown_fake(fake).await;
        }
        shutdown_frontend(self.frontend).await;
    }
}

/// The voice stub service: can be stopped, and can also be restarted on the same port.
struct StubServer {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

async fn serve_voice(addr: SocketAddr, state: Arc<StubState>) -> StubServer {
    let listener = bind_listener(addr).await;
    let local = listener.local_addr().expect("voice stub has an address");
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        Server::builder()
            .add_service(EngineServiceServer::new(VoiceStub(state)))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = stopped.await;
            })
            .await
            .expect("voice stub service must be able to run");
    });
    StubServer {
        addr: local,
        stop: Some(stop),
        task,
    }
}

/// Bind the voice stub's listening port and hand it to the service. When the port is 0 the system assigns it; a given port is used for same-port restarts.
/// The same-port restart race is the same as for [`start_fake`], so AddrInUse is likewise retried only within the `WAIT` limit.
async fn bind_listener(addr: SocketAddr) -> TcpListener {
    let deadline = Instant::now() + WAIT;
    loop {
        match bounded("bind voice stub port", TcpListener::bind(addr)).await {
            Ok(listener) => return listener,
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("voice stub port must be bindable: {error}"),
        }
    }
}

async fn stop_stub(mut stub: StubServer) {
    if let Some(stop) = stub.stop.take() {
        let _ = stop.send(());
    }
    bounded("stop voice stub", stub.task)
        .await
        .expect("voice stub task must not panic");
}

// ---------------------------------------------------------------------------
// Client call helpers: business errors and transport errors are kept apart
// ---------------------------------------------------------------------------

async fn open(client: &mut Client, frontend_id: &str) -> String {
    let response = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: frontend_id.to_string(),
        }),
    )
    .await
    .expect("OpenSession transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        open_session_response::Outcome::Result(result) => result.session_id,
        open_session_response::Outcome::Error(error) => panic!("failed to open session: {error:?}"),
    }
}

async fn close(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "CloseSession",
        client.close_session(CloseSessionRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("CloseSession transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        close_session_response::Outcome::Result(()) => Ok(()),
        close_session_response::Outcome::Error(error) => Err(error),
    }
}

async fn key(
    client: &mut Client,
    session_id: &str,
    virtual_key: u32,
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinKey",
        client.pinyin_key(PinyinKeyRequest {
            session_id: session_id.to_string(),
            key: Some(KeyEvent {
                virtual_key,
                modifiers: None,
            }),
            ..Default::default()
        }),
    )
    .await
    .expect("PinyinKey transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        pinyin_key_response::Outcome::Result(result) => Ok(result),
        pinyin_key_response::Outcome::Error(error) => Err(error),
    }
}

async fn page(
    client: &mut Client,
    session_id: &str,
    direction: PageDirection,
) -> Result<pb::CandidatePage, pb::ClientError> {
    let response = bounded(
        "PinyinPage",
        client.pinyin_page(PinyinPageRequest {
            session_id: session_id.to_string(),
            direction: direction as i32,
        }),
    )
    .await
    .expect("PinyinPage transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        pinyin_page_response::Outcome::Page(page) => Ok(page),
        pinyin_page_response::Outcome::Error(error) => Err(error),
    }
}

async fn select(
    client: &mut Client,
    session_id: &str,
    index_in_page: u32,
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinSelect",
        client.pinyin_select(PinyinSelectRequest {
            session_id: session_id.to_string(),
            index_in_page,
            snapshot: 0,
        }),
    )
    .await
    .expect("PinyinSelect transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        pinyin_select_response::Outcome::Result(result) => Ok(result),
        pinyin_select_response::Outcome::Error(error) => Err(error),
    }
}

async fn reset(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "PinyinReset",
        client.pinyin_reset(PinyinResetRequest {
            session_id: session_id.to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("PinyinReset transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        pinyin_reset_response::Outcome::Result(()) => Ok(()),
        pinyin_reset_response::Outcome::Error(error) => Err(error),
    }
}

async fn press(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    press_in_field(client, session_id, pb::InputFieldKind::Unspecified).await
}

/// A press that reports the kind of the focused input field (decision 0037 addendum).
async fn press_in_field(
    client: &mut Client,
    session_id: &str,
    kind: pb::InputFieldKind,
) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechPress",
        client.speech_press(SpeechPressRequest { client_engines: Vec::new(),
            session_id: session_id.to_string(),
            speech_engines: Vec::new(),
            field_kind: kind as i32,
            translate: String::new(),
            continuous: false,
            client_audio: false,
        }),
    )
    .await
    .expect("SpeechPress transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        speech_press_response::Outcome::Result(()) => Ok(()),
        speech_press_response::Outcome::Error(error) => Err(error),
    }
}

async fn release(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechRelease",
        client.speech_release(SpeechReleaseRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("SpeechRelease transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        speech_release_response::Outcome::Result(()) => Ok(()),
        speech_release_response::Outcome::Error(error) => Err(error),
    }
}

async fn cancel(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechCancel",
        client.speech_cancel(SpeechCancelRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("SpeechCancel transport must succeed")
    .into_inner();
    match response.outcome.expect("outcome must be present") {
        speech_cancel_response::Outcome::Result(()) => Ok(()),
        speech_cancel_response::Outcome::Error(error) => Err(error),
    }
}

async fn capabilities(client: &mut Client) -> Vec<pb::CapabilityStatus> {
    bounded(
        "GetCapabilities",
        client.get_capabilities(GetCapabilitiesRequest {}),
    )
    .await
    .expect("GetCapabilities must succeed")
    .into_inner()
    .capabilities
}

async fn capability_status(
    client: &mut Client,
    capability: pb::Capability,
) -> pb::CapabilityStatus {
    capabilities(client)
        .await
        .into_iter()
        .find(|status| status.capability == capability as i32)
        .expect("status for this capability must be present")
}

fn code(error: &pb::ClientError) -> ClientErrorCode {
    ClientErrorCode::try_from(error.code).expect("error code must be recognizable")
}

fn assert_error(result: Result<impl std::fmt::Debug, pb::ClientError>, expected: ClientErrorCode) {
    match result {
        Err(error) => assert_eq!(code(&error), expected, "error: {error:?}"),
        Ok(value) => panic!("must return {expected:?}, but succeeded with {value:?}"),
    }
}

/// Check a voice call's business error: both the error code and the message are fixed.
fn assert_speech_error(
    result: Result<(), pb::ClientError>,
    expected: ClientErrorCode,
    message: &str,
) {
    match result {
        Err(error) => {
            assert_eq!(code(&error), expected, "error code; got {error:?}");
            assert_eq!(error.message, message, "error message");
        }
        Ok(()) => panic!("must return {expected:?}, but succeeded"),
    }
}

/// Press each letter in turn and return the last result.
async fn type_letters(client: &mut Client, session_id: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(
            key(client, session_id, letter(c))
                .await
                .expect("key press must succeed"),
        );
    }
    last.expect("at least one letter")
}

// ---------------------------------------------------------------------------
// Event stream
// ---------------------------------------------------------------------------

/// Reader side of the event stream. Each event's sequence number starts at 1 and is consecutive; [`next_event`] checks it.
struct EventStream {
    stream: Streaming<pb::SessionEvent>,
    last_seq: u64,
}

async fn subscribe(client: &mut Client, session_id: &str) -> EventStream {
    let stream = bounded(
        "SessionEvents",
        client.session_events(SessionEventsRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("SessionEvents must start")
    .into_inner();
    EventStream {
        stream,
        last_seq: 0,
    }
}

async fn next_event(events: &mut EventStream) -> pb::SessionEvent {
    let message = bounded("read event", events.stream.message())
        .await
        .expect("event stream must not fail")
        .expect("event stream must not end early");
    assert_eq!(
        message.seq,
        events.last_seq + 1,
        "event sequence numbers must start at 1 and be consecutive"
    );
    events.last_seq = message.seq;
    message
}

/// Simplified form of an event; keeps only what the tests need.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ev {
    Phase(SpeechPhase),
    Draft(String),
    Final(String),
    NoSpeech,
    /// Input level, as a percentage (rounded).
    Level(u32),
    /// Voice error: error code and message.
    Error(ClientErrorCode, String),
    Status,
}

fn seen(event: session_event::Event) -> Ev {
    match event {
        session_event::Event::Status(_) => Ev::Status,
        session_event::Event::SpeechPhase(phase) => {
            Ev::Phase(SpeechPhase::try_from(phase).expect("phase must be valid"))
        }
        session_event::Event::Draft(draft) => Ev::Draft(draft.text),
        session_event::Event::FinalResult(fin) => Ev::Final(fin.text),
        session_event::Event::NoSpeech(_) => Ev::NoSpeech,
        session_event::Event::SpeechError(error) => {
            // The error message is fixed text and contains no recognized text: checked for every voice error observed.
            assert!(
                !error.message.contains(FINAL_TEXT) && !error.message.contains(DRAFT_1),
                "error message must not contain recognized text: {}",
                error.message
            );
            Ev::Error(code(&error), error.message.clone())
        }
        session_event::Event::SpeechLevel(level) => Ev::Level((level.level * 100.0).round() as u32),
        // Multi-engine events only appear when speech_engines is configured; single-engine tests never see them.
        session_event::Event::SpeechLanes(_) | session_event::Event::SpeechChoice(_) => Ev::Status,
        // Continuous dictation has its own tests (client_audio).
        session_event::Event::Dictation(_) => Ev::Status,
    }
}

/// Read the next non-status event.
async fn next_speech_event(events: &mut EventStream) -> Ev {
    loop {
        let ev = seen(next_event(events).await.event.expect("event must have content"));
        if ev != Ev::Status {
            return ev;
        }
    }
}

/// Read voice events until the segment ends (ENDED) and return this segment's events. Capability status events are not counted. Has a deadline.
async fn collect_segment(events: &mut EventStream) -> Vec<Ev> {
    let deadline = Instant::now() + WAIT;
    let mut out = Vec::new();
    loop {
        assert!(
            Instant::now() < deadline,
            "voice segment not ended within {WAIT:?}, received {out:?}"
        );
        let ev = next_speech_event(events).await;
        let ended = ev == Ev::Phase(SpeechPhase::Ended);
        out.push(ev);
        if ended {
            return out;
        }
    }
}

/// Read events until one matching the condition appears, at most `WAIT`.
async fn wait_event(events: &mut EventStream, what: &str, ready: impl Fn(&Ev) -> bool) -> Ev {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "{what} not received within {WAIT:?}");
        let ev = next_speech_event(events).await;
        if ready(&ev) {
            return ev;
        }
    }
}

// ---------------------------------------------------------------------------
// Voice stub: records calls, can inject refusals and slowness; engine ownership state survives restarts
// ---------------------------------------------------------------------------

/// The stub's shared state. The test keeps one handle to inspect the records, and the same state can be used after a restart.
#[derive(Default)]
struct StubState {
    /// When true: voice calls return gRPC UNAVAILABLE (the backend temporarily refuses). Health checks are not affected.
    refuse: AtomicBool,
    /// When true: SpeechCancel records the call, then returns the business error ENGINE_UNAVAILABLE (the backend is still reachable; pinyin works as usual).
    cancel_engine_error: AtomicBool,
    /// Milliseconds each SpeechPress waits before processing.
    press_delay_ms: AtomicU64,
    /// When true: SpeechPoll keeps returning pending. Otherwise it returns the final text.
    pending_forever: AtomicBool,
    /// When true: SpeechPoll replies no speech and ends the session (the engine no longer holds it), matching the real engine's no_speech.
    no_speech: AtomicBool,
    /// When true: the SpeechPoll reply has no result (outcome is empty). Used to check the gateway's cleanup for an empty reply.
    poll_empty: AtomicBool,
    /// When true: the engine also declares and accepts pinyin. Used to check that the gateway does not hand pinyin keys to the engine during speech.
    pinyin: AtomicBool,
    /// Milliseconds each SpeechCancel waits before replying (should be below the frontend's request timeout).
    cancel_delay_ms: AtomicU64,
    /// SpeechCancel has replied.
    cancel_answered: AtomicBool,
    /// The next this-many SpeechCancel calls end with a transport failure (gRPC UNAVAILABLE); they are not recorded and engine state is unchanged.
    cancel_refuse_next: AtomicU64,
    /// When true: SpeechRelease ends with a transport failure (gRPC UNAVAILABLE); not recorded, engine state unchanged.
    release_transport_refuse: AtomicBool,
    /// When true: SpeechRelease records the call, then returns the business error ENGINE_UNAVAILABLE (backend reachable), engine state unchanged.
    release_engine_error: AtomicBool,
    /// When true: SpeechRelease records the call, then the reply has no result (outcome is empty).
    release_empty: AtomicBool,
    /// Milliseconds each SpeechAck waits after releasing the voice on the engine and before replying (used to keep the acknowledgement in flight).
    ack_delay_ms: AtomicU64,
    /// SpeechAck has replied.
    ack_answered: AtomicBool,
    /// When true: SpeechPoll ends with a transport failure (gRPC UNAVAILABLE); the call is not recorded.
    poll_transport_refuse: AtomicBool,
    /// When true: SpeechPoll records the call, then returns the business error ENGINE_UNAVAILABLE.
    poll_engine_error: AtomicBool,
    /// When true: SpeechPoll records the call, then the reply's result has no state (state is empty).
    poll_no_state: AtomicBool,
    /// When true: every poll result echoes an utterance_id that is not the press's (a late answer of an earlier recognition, decision 0070).
    poll_other_utterance: AtomicBool,
    /// The `utterance_id` of the last press, and every id seen on presses (for the test that checks a new id per press).
    utterances: Mutex<Vec<String>>,
    /// When true: GetHealth reports unavailable (backend still reachable).
    health_unavailable: AtomicBool,
    /// Which session currently holds the voice on the engine (the engine allows only one at a time).
    held_by: Mutex<Option<String>>,
    /// Calls recorded in order: operation name and session id. No text is recorded. Refused calls are not recorded.
    calls: Mutex<Vec<(&'static str, String)>>,
}

impl StubState {
    fn record(&self, op: &'static str, session_id: &str) {
        self.calls
            .lock()
            .expect("recording lock")
            .push((op, session_id.to_string()));
    }

    fn count(&self, op: &str) -> usize {
        self.calls
            .lock()
            .expect("recording lock")
            .iter()
            .filter(|(name, _)| *name == op)
            .count()
    }

    fn ops(&self) -> Vec<&'static str> {
        self.calls
            .lock()
            .expect("recording lock")
            .iter()
            .map(|(name, _)| *name)
            .collect()
    }

    fn held(&self) -> Option<String> {
        self.held_by.lock().expect("lock").clone()
    }
}

/// Voice stub. Implements only voice and health checks; pinyin methods return UNIMPLEMENTED (this stub declares only voice).
struct VoiceStub(Arc<StubState>);

fn stub_error(code: ErrorCode, message: &str) -> eng::EngineError {
    eng::EngineError {
        code: code as i32,
        message: message.to_string(),
    }
}

impl VoiceStub {
    fn capabilities(&self) -> Vec<EngineCapability> {
        let mut caps = vec![EngineCapability::Speech];
        if self.0.pinyin.load(Ordering::SeqCst) {
            caps.push(EngineCapability::Pinyin);
        }
        caps
    }

    fn refusing(&self) -> Result<(), Status> {
        if self.0.refuse.load(Ordering::SeqCst) {
            return Err(Status::unavailable("test-injected: backend rejected"));
        }
        Ok(())
    }
}

#[tonic::async_trait]
impl EngineService for VoiceStub {
    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, Status> {
        Err(Status::unimplemented("后端未声明读深能力"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, Status> {
        Err(Status::unimplemented("后端没有声明词表能力"))
    }

    async fn get_capabilities(
        &self,
        _request: Request<eng::GetCapabilitiesRequest>,
    ) -> Result<Response<eng::GetCapabilitiesResponse>, Status> {
        self.refusing()?;
        let mut declaration = eng::GetCapabilitiesResponse::new("stub")
            .with_feature(pinshuo_proto::feature::EXCLUSIVE);
        for capability in self.capabilities() {
            declaration = declaration.with_capability(capability);
        }
        Ok(Response::new(declaration))
    }

    async fn get_health(
        &self,
        _request: Request<eng::GetHealthRequest>,
    ) -> Result<Response<eng::GetHealthResponse>, Status> {
        self.refusing()?;
        let state = if self.0.health_unavailable.load(Ordering::SeqCst) {
            EngHealthState::Unavailable
        } else {
            EngHealthState::Ready
        };
        Ok(Response::new(eng::GetHealthResponse {
            state: state as i32,
            reason: HealthReason::None as i32,
            detail: String::new(),
            resources: None,
        }))
    }

    async fn pinyin_key(
        &self,
        request: Request<eng::PinyinKeyRequest>,
    ) -> Result<Response<eng::PinyinKeyResponse>, Status> {
        if !self.0.pinyin.load(Ordering::SeqCst) {
            return Err(Status::unimplemented("语音桩不实现拼音"));
        }
        self.0
            .record("pinyin_key", &request.into_inner().session_id);
        Ok(Response::new(eng::PinyinKeyResponse {
            outcome: Some(eng::pinyin_key_response::Outcome::Result(
                eng::PinyinResult {
                    code: eng::PinyinCode::Composing as i32,
                    commit_text: String::new(),
                    preedit: "n".to_string(),
                    cursor: 1,
                    candidates: None,
                },
            )),
        }))
    }

    async fn pinyin_select(
        &self,
        _request: Request<eng::PinyinSelectRequest>,
    ) -> Result<Response<eng::PinyinSelectResponse>, Status> {
        Err(Status::unimplemented("语音桩不实现拼音"))
    }

    async fn pinyin_reset(
        &self,
        _request: Request<eng::PinyinResetRequest>,
    ) -> Result<Response<eng::PinyinResetResponse>, Status> {
        Err(Status::unimplemented("语音桩不实现拼音"))
    }

    async fn speech_press(
        &self,
        request: Request<eng::SpeechPressRequest>,
    ) -> Result<Response<eng::SpeechPressResponse>, Status> {
        self.refusing()?;
        let request = request.into_inner();
        let session_id = request.session_id;
        self.0.utterances.lock().expect("lock").push(request.utterance_id);
        self.0.record("press", &session_id);
        // The engine accepts (or refuses) this press first, then waits press_delay_ms before replying: this simulates "the backend has taken effect, but the reply is slow".
        // A slow reply makes the Gateway time out and disconnect, and the in-flight handler is dropped with it, so the acceptance must happen before the wait.
        let outcome = {
            let mut held = self.0.held_by.lock().expect("lock");
            match held.as_deref() {
                None => {
                    *held = Some(session_id);
                    eng_press::Outcome::Result(())
                }
                Some(owner) if owner == session_id => eng_press::Outcome::Error(stub_error(
                    ErrorCode::SessionSpeechInProgress,
                    "同一会话的语音尚未结束",
                )),
                Some(_) => eng_press::Outcome::Error(stub_error(
                    ErrorCode::EngineHeldBySpeech,
                    "引擎正被语音会话占用",
                )),
            }
        };
        let delay = self.0.press_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        Ok(Response::new(eng::SpeechPressResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_release(
        &self,
        request: Request<eng::SpeechReleaseRequest>,
    ) -> Result<Response<eng::SpeechReleaseResponse>, Status> {
        self.refusing()?;
        if self.0.release_transport_refuse.load(Ordering::SeqCst) {
            return Err(Status::unavailable("test-injected: transport failure on release call"));
        }
        let session_id = request.into_inner().session_id;
        self.0.record("release", &session_id);
        if self.0.release_empty.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechReleaseResponse { outcome: None }));
        }
        let outcome = if self.0.release_engine_error.load(Ordering::SeqCst) {
            eng_release::Outcome::Error(stub_error(ErrorCode::EngineUnavailable, "引擎重启中"))
        } else if self.0.held().as_deref() == Some(session_id.as_str()) {
            eng_release::Outcome::Result(())
        } else {
            eng_release::Outcome::Error(stub_error(ErrorCode::UnknownSession, "语音会话不存在"))
        };
        Ok(Response::new(eng::SpeechReleaseResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_poll(
        &self,
        request: Request<eng::SpeechPollRequest>,
    ) -> Result<Response<eng::SpeechPollResponse>, Status> {
        self.refusing()?;
        if self.0.poll_transport_refuse.load(Ordering::SeqCst) {
            return Err(Status::unavailable("test-injected: transport failure on poll call"));
        }
        let session_id = request.into_inner().session_id;
        self.0.record("poll", &session_id);
        if self.0.poll_empty.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechPollResponse { outcome: None }));
        }
        if self.0.poll_engine_error.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechPollResponse {
                outcome: Some(eng_poll::Outcome::Error(stub_error(
                    ErrorCode::EngineUnavailable,
                    "引擎重启中",
                ))),
            }));
        }
        if self.0.poll_no_state.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechPollResponse {
                outcome: Some(eng_poll::Outcome::Result(eng::SpeechPollResult {
                    state: None,
                    ..Default::default()
                })),
            }));
        }
        let echoed = if self.0.poll_other_utterance.load(Ordering::SeqCst) {
            "another-recognition".to_string()
        } else {
            self.0.utterances.lock().expect("lock").last().cloned().unwrap_or_default()
        };
        let outcome = if self.0.held().as_deref() != Some(session_id.as_str()) {
            eng_poll::Outcome::Error(stub_error(ErrorCode::UnknownSession, "语音会话不存在"))
        } else if self.0.pending_forever.load(Ordering::SeqCst) {
            eng_poll::Outcome::Result(eng::SpeechPollResult {
                state: Some(eng_poll_result::State::Pending(eng::SpeechPending {})),
                utterance_id: echoed,
            })
        } else if self.0.no_speech.load(Ordering::SeqCst) {
            // The engine decides there is no speech and ends the session: afterwards the session no longer holds the voice on the engine.
            *self.0.held_by.lock().expect("lock") = None;
            eng_poll::Outcome::Result(eng::SpeechPollResult {
                state: Some(eng_poll_result::State::NoSpeech(eng::SpeechNoSpeech {})),
                utterance_id: echoed,
            })
        } else {
            eng_poll::Outcome::Result(eng::SpeechPollResult {
                state: Some(eng_poll_result::State::FinalResult(eng::SpeechFinal {
                    text: FINAL_TEXT.to_string(),
                })),
                utterance_id: echoed,
            })
        };
        Ok(Response::new(eng::SpeechPollResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_ack(
        &self,
        request: Request<eng::SpeechAckRequest>,
    ) -> Result<Response<eng::SpeechAckResponse>, Status> {
        self.refusing()?;
        let session_id = request.into_inner().session_id;
        self.0.record("ack", &session_id);
        let outcome = {
            let mut held = self.0.held_by.lock().expect("lock");
            if held.as_deref() == Some(session_id.as_str()) {
                *held = None;
                eng_ack::Outcome::Result(())
            } else {
                eng_ack::Outcome::Error(stub_error(ErrorCode::UnknownSession, "语音会话不存在"))
            }
        };
        // Reply slowly only after the engine has released this session: used to keep the acknowledgement in flight.
        let delay = self.0.ack_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        self.0.ack_answered.store(true, Ordering::SeqCst);
        Ok(Response::new(eng::SpeechAckResponse {
            outcome: Some(outcome),
        }))
    }

    type SpeechAudioStream = pinshuo_proto::NoSpeechAudio;

    async fn speech_audio(
        &self,
        _: tonic::Request<tonic::Streaming<pinshuo_proto::engine::SpeechAudioIn>>,
    ) -> Result<tonic::Response<Self::SpeechAudioStream>, tonic::Status> {
        pinshuo_proto::speech_audio_unimplemented()
    }

    async fn speech_level(
        &self,
        _request: Request<eng::SpeechLevelRequest>,
    ) -> Result<Response<eng::SpeechLevelResponse>, Status> {
        Err(Status::unimplemented("测试桩不提供输入电平"))
    }

    async fn speech_cancel(
        &self,
        request: Request<eng::SpeechCancelRequest>,
    ) -> Result<Response<eng::SpeechCancelResponse>, Status> {
        self.refusing()?;
        if self
            .0
            .cancel_refuse_next
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(Status::unavailable("test-injected: transport failure on cancel call"));
        }
        let session_id = request.into_inner().session_id;
        self.0.record("cancel", &session_id);
        if self.0.cancel_engine_error.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechCancelResponse {
                outcome: Some(eng_cancel::Outcome::Error(stub_error(
                    ErrorCode::EngineUnavailable,
                    "引擎重启中",
                ))),
            }));
        }
        let outcome = {
            let mut held = self.0.held_by.lock().expect("lock");
            if held.as_deref() == Some(session_id.as_str()) {
                *held = None;
                eng_cancel::Outcome::Result(())
            } else {
                eng_cancel::Outcome::Error(stub_error(ErrorCode::UnknownSession, "语音会话不存在"))
            }
        };
        let delay = self.0.cancel_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        self.0.cancel_answered.store(true, Ordering::SeqCst);
        Ok(Response::new(eng::SpeechCancelResponse {
            outcome: Some(outcome),
        }))
    }
}

/// One voice stub plus one frontend (declares only voice capability); returns once voice is available.
struct StubRig {
    frontend: Frontend,
    client: Client,
    stub: Option<StubServer>,
    state: Arc<StubState>,
    addr: SocketAddr,
}

async fn stub_rig(health_ms: u64, speech_final_ms: u64) -> StubRig {
    stub_rig_with(Arc::new(StubState::default()), health_ms, speech_final_ms).await
}

async fn stub_rig_with(state: Arc<StubState>, health_ms: u64, speech_final_ms: u64) -> StubRig {
    stub_rig_request(state, 300, health_ms, speech_final_ms).await
}

/// Same as [`stub_rig_with`], but the frontend's request timeout to the backend can be set. Use it when more headroom than the cancel delay is needed.
async fn stub_rig_request(
    state: Arc<StubState>,
    request_ms: u64,
    health_ms: u64,
    speech_final_ms: u64,
) -> StubRig {
    let stub = serve_voice(SocketAddr::from(([127, 0, 0, 1], 0)), state.clone()).await;
    let addr = stub.addr;
    let frontend = start_frontend(
        &[("stub", format!("tcp:{addr}"))],
        request_ms,
        health_ms,
        speech_final_ms,
    )
    .await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Speech, |s| s.usable).await;
    if state.pinyin.load(Ordering::SeqCst) {
        wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    }
    StubRig {
        frontend,
        client,
        stub: Some(stub),
        state,
        addr,
    }
}

impl StubRig {
    /// Stop the voice stub (the backend is really unavailable); engine state is kept in `state`.
    async fn stop(&mut self) {
        let stub = self.stub.take().expect("voice stub is running");
        stop_stub(stub).await;
    }

    /// Start the voice stub on the same port with the same state.
    async fn start(&mut self) {
        self.stub = Some(serve_voice(self.addr, self.state.clone()).await);
    }

    /// Stop the voice stub, then restart it on the same port with the same state: the engine still remembers the original session's ownership.
    async fn restart_keeping_state(&mut self) {
        self.stop().await;
        self.start().await;
    }

    /// Stop the voice stub, then restart it on the same port with fresh engine state: the stub really lost the session.
    async fn restart_losing_state(&mut self) {
        self.stop().await;
        self.state = Arc::new(StubState::default());
        self.start().await;
    }

    async fn finish(mut self) {
        if let Some(stub) = self.stub.take() {
            stop_stub(stub).await;
        }
        shutdown_frontend(self.frontend).await;
    }
}

// ===========================================================================
// Fake backend: full flows, merged commit, engine ownership conflicts, capability unavailable and degraded, silent restart
// ===========================================================================

/// Press, release, draft, final result, end: event order is exact; afterwards another session can press, showing the engine was released.
#[tokio::test]
async fn full_flow_emits_the_ordered_events_and_frees_the_engine() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Draft(DRAFT_1.to_string()),
            Ev::Draft(DRAFT_2.to_string()),
            Ev::Final(FINAL_TEXT.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "event order for one voice segment"
    );

    // Engine released: another session can press now.
    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("engine must be released after the segment ends; another session can press");
    cancel(&mut rig.client, &b).await.expect("cleanup");
    rig.finish().await;
}

/// After a voice segment completes, the Gateway records "press to release" and "release to final text", and reports the voice real-time factor via the backend status in the capability query (decision 0034).
/// Statistics are published only every 5 seconds, so wait at most one window.
#[tokio::test]
async fn a_finished_segment_shows_up_as_speech_traffic_in_the_backend_status() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    tokio::time::sleep(Duration::from_millis(200)).await;
    release(&mut rig.client, &a).await.expect("release should succeed");
    let _ = collect_segment(&mut events).await;

    let deadline = Instant::now() + WAIT;
    let traffic = loop {
        let backends = bounded(
            "GetCapabilities",
            rig.client.get_capabilities(GetCapabilitiesRequest {}),
        )
        .await
        .expect("GetCapabilities must succeed")
        .into_inner()
        .backends;
        // A publish in the middle may not include this segment yet; wait until the voice segment count is 1.
        if let Some(traffic) = backends.iter().filter_map(|b| b.traffic.clone()).find(|t| t.speech_segments == 1) {
            break traffic;
        }
        assert!(Instant::now() < deadline, "backend status did not include voice statistics within {WAIT:?}; last status {backends:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(traffic.has_realtime_factor, "200 ms between press and release, so audio duration is greater than 0");
    // The fake backend returns the final result immediately: the wait is much shorter than the audio duration.
    assert!(traffic.realtime_factor_milli < 1000, "real-time factor {}‰", traffic.realtime_factor_milli);
    assert!(traffic.final_wait_p50_ms < 5_000);
    assert!(traffic.has_per_key == false, "this segment has only voice calls, no pinyin keys");
    rig.finish().await;
}

/// Input level: if the backend declares it, levels are pushed to the frontend during recording (quantized, only changes pushed), and not after release;
/// the rest of the event order is the same as without levels.
#[tokio::test]
async fn level_events_flow_while_listening_and_stop_at_release() {
    let mut rig = rig(
        SpeechConfig {
            level: true,
            ..script()
        },
        50,
        10_000,
    )
    .await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    // The fake backend cycles 0.2, 0.4, 0.6, 0.8 by call count; wait until at least the first three are seen.
    let mut levels = Vec::new();
    while levels.len() < 3 {
        match next_speech_event(&mut events).await {
            Ev::Level(percent) => levels.push(percent),
            Ev::Phase(SpeechPhase::Listening) => {}
            other => panic!("only phase and level events should occur while recording, got {other:?}"),
        }
    }
    assert_eq!(levels, vec![20, 40, 60], "levels are pushed one by one in the order the backend gives");

    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    // After release (entering recognition) there are no more level events; levels already queued before may still arrive first.
    let recognizing = segment
        .iter()
        .position(|ev| *ev == Ev::Phase(SpeechPhase::Recognizing))
        .expect("must enter the recognition phase");
    assert!(
        segment[recognizing..]
            .iter()
            .all(|ev| !matches!(ev, Ev::Level(_))),
        "no more level events during recognition: {segment:?}"
    );
    assert!(
        segment.contains(&Ev::Final(FINAL_TEXT.to_string())),
        "the voice itself is unaffected: {segment:?}"
    );
    rig.finish().await;
}

/// No speech: pushes no_speech then ENDED, no draft or final result; the engine has ended the session, and another session can press.
#[tokio::test]
async fn no_speech_ends_without_a_final_result() {
    let mut rig = rig(
        SpeechConfig {
            no_speech: true,
            ..script()
        },
        50,
        10_000,
    )
    .await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::NoSpeech,
            Ev::Phase(SpeechPhase::Ended),
        ],
        "no speech: no draft or final result"
    );

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("engine must be released after no-speech ends");
    cancel(&mut rig.client, &b).await.expect("cleanup");
    rig.finish().await;
}

/// Merged commit: when the pinyin composition is non-empty, pressing voice returns PINYIN_COMPOSING and the composition is kept; after selecting a candidate the composition is committed as "你".
#[tokio::test]
async fn pinyin_composition_blocks_press_and_is_kept() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    let composing = type_letters(&mut rig.client, &a, "ni").await;
    assert_eq!(composing.code, PinyinOutcome::Composing as i32);
    assert_eq!(composing.preedit, "ni");

    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::PinyinComposing,
        PINYIN_COMPOSING_MESSAGE,
    );

    // The composition was not discarded: select the first candidate, the whole segment is committed as "你".
    let committed = select(&mut rig.client, &a, 0).await.expect("select should succeed");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert_eq!(committed.commit_text, "你", "composition should be kept until selection");
    assert!(!committed.composition_lost, "composition was not lost");

    // Composition is empty, voice can start.
    press(&mut rig.client, &a)
        .await
        .expect("press should be possible once the composition is empty");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Decision 0037 addendum: voice is refused in a password or other sensitive input field. The refusal comes before anything starts:
/// the segment never begins (no phase events), the engine is not held, and the same session can press at once in an ordinary field.
/// Every other kind, including "unknown", behaves as before.
#[tokio::test]
async fn press_in_a_sensitive_field_is_refused_and_starts_nothing() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    assert_speech_error(
        press_in_field(&mut rig.client, &a, pb::InputFieldKind::Sensitive).await,
        ClientErrorCode::SpeechNotAllowed,
        SPEECH_NOT_ALLOWED_MESSAGE,
    );
    // Nothing started, so there is nothing to release or cancel.
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::NotInSpeech,
        "no speech in progress",
    );

    // The same session can speak in an ordinary field, whatever its kind.
    for kind in [
        pb::InputFieldKind::Unspecified,
        pb::InputFieldKind::Normal,
        pb::InputFieldKind::Url,
        pb::InputFieldKind::Email,
        pb::InputFieldKind::Number,
        pb::InputFieldKind::Terminal,
    ] {
        press_in_field(&mut rig.client, &a, kind)
            .await
            .unwrap_or_else(|e| panic!("press in a {kind:?} field must succeed: {e:?}"));
        cancel(&mut rig.client, &a).await.expect("cleanup");
        // The first segment after the refusal holds nothing left over from it.
        let segment: Vec<Ev> = collect_segment(&mut events).await.into_iter().filter(|e| !matches!(e, Ev::Level(_))).collect();
        assert_eq!(
            segment,
            vec![Ev::Phase(SpeechPhase::Listening), Ev::Phase(SpeechPhase::Ended)],
            "a {kind:?} field: one clean segment, none from the refused press"
        );
    }
    rig.finish().await;
}

/// While a voice segment is in progress: pinyin keys, paging and selection return SPEECH_IN_PROGRESS; reset is allowed and does not end the voice.
/// Pinyin resumes after the segment ends.
#[tokio::test]
async fn speech_in_progress_blocks_pinyin_keys_pages_and_selects_but_not_reset() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    assert_error(
        key(&mut rig.client, &a, letter('n')).await,
        ClientErrorCode::SpeechInProgress,
    );
    assert_error(
        page(&mut rig.client, &a, PageDirection::Next).await,
        ClientErrorCode::SpeechInProgress,
    );
    assert_error(
        select(&mut rig.client, &a, 0).await,
        ClientErrorCode::SpeechInProgress,
    );
    // Reset is allowed: it clears the pinyin composition (empty here), the voice segment is unaffected.
    reset(&mut rig.client, &a).await.expect("reset during voice should succeed");

    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert!(
        segment.contains(&Ev::Final(FINAL_TEXT.to_string())),
        "reset must not interrupt the voice: {segment:?}"
    );

    let after = key(&mut rig.client, &a, letter('n'))
        .await
        .expect("pinyin must resume after the segment ends");
    assert_eq!(after.code, PinyinOutcome::Composing as i32);
    rig.finish().await;
}

/// Pinyin and voice alternate within one session: after a candidate is committed, press voice; after the segment ends, input pinyin again.
#[tokio::test]
async fn pinyin_and_speech_alternate_within_one_session() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    type_letters(&mut rig.client, &a, "ni").await;
    let committed = select(&mut rig.client, &a, 0).await.expect("select should succeed");
    assert_eq!(committed.commit_text, "你");

    press(&mut rig.client, &a).await.expect("press after the composition is empty");
    release(&mut rig.client, &a).await.expect("release");
    let segment = collect_segment(&mut events).await;
    assert!(segment.contains(&Ev::Final(FINAL_TEXT.to_string())));

    let again = key(&mut rig.client, &a, letter('h'))
        .await
        .expect("pinyin input must be possible again after the segment ends");
    assert_eq!(again.code, PinyinOutcome::Composing as i32);
    assert_eq!(again.preedit, "h");
    rig.finish().await;
}

/// Two sessions contend for the engine. Part one: while A speaks, B's pinyin and voice both return ENGINE_BUSY, and A's final result is unaffected.
/// Part two: while B holds a pinyin composition, A's press returns ENGINE_BUSY, and B's composition stays intact and usable.
#[tokio::test]
async fn two_sessions_contend_for_the_engine_without_touching_each_other() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let b = open(&mut rig.client, "test-frontend").await;
    let mut events_a = subscribe(&mut rig.client, &a).await;
    let _events_b = subscribe(&mut rig.client, &b).await;

    // Part one: B contends while A speaks.
    press(&mut rig.client, &a).await.expect("A press");
    assert_error(
        key(&mut rig.client, &b, letter('n')).await,
        ClientErrorCode::EngineBusy,
    );
    assert_speech_error(
        press(&mut rig.client, &b).await,
        ClientErrorCode::EngineBusy,
        BUSY_MESSAGE,
    );
    // B's failure left nothing for B to clean up: cancelling B succeeds.
    cancel(&mut rig.client, &b).await.expect("B cancel should succeed");
    release(&mut rig.client, &a)
        .await
        .expect("A release should be unaffected");
    let segment = collect_segment(&mut events_a).await;
    assert!(
        segment.contains(&Ev::Final(FINAL_TEXT.to_string())),
        "A's final result must not be broken by B's contention: {segment:?}"
    );

    // Part two: while B holds a pinyin composition, A's press is refused; B's composition stays intact.
    type_letters(&mut rig.client, &b, "ni").await;
    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::EngineBusy,
        BUSY_MESSAGE,
    );
    let committed = select(&mut rig.client, &b, 0).await.expect("B select should succeed");
    assert_eq!(committed.commit_text, "你", "B's composition should stay intact");
    assert!(!committed.composition_lost, "B's composition was not discarded");

    // After B commits, the engine is released and A can speak.
    press(&mut rig.client, &a)
        .await
        .expect("A can press after B commits");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// No voice backend (declares only pinyin): press returns CAPABILITY_UNAVAILABLE, pinyin works as usual.
#[tokio::test]
async fn without_a_speech_backend_speech_is_unavailable_and_pinyin_still_works() {
    let mut rig = rig_with(pinyin_only(), script(), FakeHealth::Ready, 50, 10_000).await;
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| !s.usable).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    );
    let composing = key(&mut rig.client, &a, letter('n'))
        .await
        .expect("pinyin works as usual when voice is unavailable");
    assert_eq!(composing.code, PinyinOutcome::Composing as i32);
    rig.finish().await;
}

/// Degraded voice backend (DEGRADED but still usable): the full flow still succeeds.
#[tokio::test]
async fn degraded_speech_backend_still_serves_a_full_flow() {
    let mut rig = rig_with(both(), script(), FakeHealth::Degraded, 50, 10_000).await;
    let status = wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    assert_eq!(
        status.state,
        pb::ServiceState::Degraded as i32,
        "voice should be reported as degraded"
    );

    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a).await.expect("press is possible while degraded");
    release(&mut rig.client, &a).await.expect("release is possible while degraded");
    let segment = collect_segment(&mut events).await;
    assert!(segment.contains(&Ev::Final(FINAL_TEXT.to_string())));
    rig.finish().await;
}

/// Silent restart while listening: the frontend makes no calls; the event stream itself reports "voice session lost" (语音会话已丢失) and sends ENDED.
/// Voice becomes usable again afterwards.
#[tokio::test]
async fn silent_restart_while_listening_is_announced_on_the_stream_without_a_call() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    wait_event(&mut events, "LISTENING phase", |ev| {
        *ev == Ev::Phase(SpeechPhase::Listening)
    })
    .await;

    rig.restart_immediately(script()).await;
    // The frontend makes no calls, only waits for events: the voice segment is lost, then ENDED.
    let lost = wait_event(&mut events, "voice loss error", |ev| {
        matches!(ev, Ev::Error(..))
    })
    .await;
    assert_eq!(
        lost,
        Ev::Error(
            ClientErrorCode::CapabilityUnavailable,
            LOST_MESSAGE.to_string()
        ),
        "a loss while listening should report that the voice session was lost"
    );
    wait_event(&mut events, "ENDED", |ev| {
        *ev == Ev::Phase(SpeechPhase::Ended)
    })
    .await;

    // After the backend returns, voice can start again.
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after recovery");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Silent restart while recognizing: the event stream reports the loss and sends ENDED. The loss is noticed by the recognition poll or by a capability snapshot change,
/// both return CAPABILITY_UNAVAILABLE; this pins the error code, the two possible messages, and that the segment ends with ENDED.
#[tokio::test]
async fn silent_restart_while_recognizing_ends_the_segment_with_an_unavailable_error() {
    let mut rig = rig(pending_forever(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    wait_event(&mut events, "RECOGNIZING phase", |ev| {
        *ev == Ev::Phase(SpeechPhase::Recognizing)
    })
    .await;

    rig.restart_immediately(pending_forever()).await;
    let error = wait_event(&mut events, "voice error", |ev| {
        matches!(ev, Ev::Error(..))
    })
    .await;
    let Ev::Error(error_code, message) = error else {
        panic!("the previous step already matched Error; this is unreachable");
    };
    assert_eq!(error_code, ClientErrorCode::CapabilityUnavailable);
    assert!(
        message == LOST_MESSAGE || message == UNAVAILABLE_MESSAGE,
        "the message for a loss during recognition should be lost or unavailable, got {message:?}"
    );
    wait_event(&mut events, "ENDED", |ev| {
        *ev == Ev::Phase(SpeechPhase::Ended)
    })
    .await;
    rig.finish().await;
}

/// Requests that cannot start: without an event stream, press returns INVALID_REQUEST; when idle, release returns NOT_IN_SPEECH.
#[tokio::test]
async fn press_without_an_event_stream_and_release_while_idle_are_rejected() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;

    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::InvalidRequest,
        NEEDS_STREAM_MESSAGE,
    );
    assert_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::NotInSpeech,
    );

    // After opening the event stream, press can start; the earlier refusal left no state.
    let _events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a).await.expect("press is possible after opening the stream");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// The event stream closes after the engine has accepted the press but the reply is still delayed: when the press returns there is no receiver. The segment must not remain on the session,
/// the cancel reached the engine and was answered before the refusal, and the engine no longer holds the session; after reopening the stream, press can start.
#[tokio::test]
async fn event_stream_closed_during_press_releases_the_engine_before_rejecting() {
    let state = Arc::new(StubState::default());
    state.press_delay_ms.store(2_000, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 4_000, 10_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let events = subscribe(&mut rig.client, &a).await;

    let mut other = rig.client.clone();
    let session = a.clone();
    let pressing = tokio::spawn(async move { press(&mut other, &session).await });
    wait_until("engine has accepted the press", || rig.state.count("press") == 1).await;
    drop(events);

    let result = bounded("press returns", async {
        pressing.await.expect("press task")
    })
    .await;
    assert_speech_error(
        result,
        ClientErrorCode::InvalidRequest,
        NEEDS_STREAM_MESSAGE,
    );
    assert_eq!(rig.state.count("cancel"), 1, "cancel reached the engine before the refusal");
    assert_eq!(rig.state.held(), None, "engine no longer holds the session after the refusal");

    let _events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a)
        .await
        .expect("press is possible after reopening the stream");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Pinyin keys during voice are refused at the gateway and the engine is not asked: even if the engine declares and accepts pinyin,
/// the gateway still returns SPEECH_IN_PROGRESS under the merged-commit rules, and pinyin_key never reaches the stub.
#[tokio::test]
async fn pinyin_key_during_speech_is_rejected_before_the_engine_is_asked() {
    let state = Arc::new(StubState::default());
    state.pinyin.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_with(state, 1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    assert_error(
        key(&mut rig.client, &a, letter('n')).await,
        ClientErrorCode::SpeechInProgress,
    );
    assert_eq!(
        rig.state.count("pinyin_key"),
        0,
        "pinyin keys during voice must not be sent to the engine"
    );
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

// ===========================================================================
// Voice stub: call records for acknowledge, cancel, timeout, refusal, close and silent restart
// ===========================================================================

/// Silent restart after release (the engine still remembers the ownership): release probes first, finds the link changed, and returns "voice session lost" (语音会话已丢失),
/// and does not send the release to the new link. Without this check, the restarted engine would still accept the release and the test would fail.
#[tokio::test]
async fn release_after_a_silent_restart_reports_speech_lost() {
    let mut rig = stub_rig(3_000_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    assert_eq!(rig.state.held().as_deref(), Some(a.as_str()));

    // The frontend makes no call; the voice stub restarts silently and engine state is kept.
    rig.restart_keeping_state().await;
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        LOST_MESSAGE,
    );
    assert_eq!(
        rig.state.count("release"),
        0,
        "release must not be sent to a new connection when the link has changed"
    );
    // Link changed on release: the segment still ends (ENDED), and the cleanup cancel reaches the engine over the new link and releases the session.
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "link changed on release; the segment ends with ENDED"
    );
    assert_eq!(rig.state.count("cancel"), 1, "cleanup cancel reached the restarted voice stub");
    assert_eq!(rig.state.held(), None, "the engine no longer holds the session when ENDED arrives");
    rig.finish().await;
}

/// Recognition timeout: no final result after release, so a speech_error (timeout) is sent, then ENDED;
/// the cancel reaches the engine before ENDED (the segment cleans up the backend first, then sends ENDED).
#[tokio::test]
async fn final_timeout_emits_speech_error_then_ended_after_cancel_reached_the_engine() {
    // Request timeout is 2000 ms and the cancel reply delay is 300 ms: 1700 ms of headroom, so under load it cannot time out and take another path.
    // If the cleanup sent ENDED without waiting for the cancel reply, the cancel_answered check below would fail.
    let mut rig = stub_rig_request(Arc::new(StubState::default()), 2_000, 1_000, 300).await;
    rig.state.pending_forever.store(true, Ordering::SeqCst);
    rig.state.cancel_delay_ms.store(300, Ordering::SeqCst);
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Error(
                ClientErrorCode::CapabilityUnavailable,
                TIMEOUT_MESSAGE.to_string()
            ),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "event order for the timeout"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "the cancel had already reached the engine when ENDED arrived");
    assert_eq!(rig.state.held(), None, "engine released");

    // After the engine is released, pressing again can start.
    press(&mut rig.client, &a).await.expect("engine released after timeout");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Final result: sent only once; the acknowledgement (SpeechAck) reaches the engine before ENDED, then the engine releases, and no cancel is sent.
#[tokio::test]
async fn final_result_is_acked_before_ended_and_frees_the_engine() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Final(FINAL_TEXT.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "event order for the final result"
    );
    assert_eq!(rig.state.count("ack"), 1, "final result is acknowledged only once");
    // All end paths go through the same cleanup and cancel once before ENDED. The acknowledgement already released the engine, so the cancel reply is "session does not exist",
    // treated as released. The last call must be this cancel (arriving before ENDED).
    assert_eq!(
        rig.state.ops().last(),
        Some(&"cancel"),
        "the last call before ENDED is the cleanup cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "a normal end also cancels only once");
    assert_eq!(rig.state.held(), None, "engine released after ack");

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("another session can press after ack");
    cancel(&mut rig.client, &b).await.expect("cleanup");
    rig.finish().await;
}

/// Cancel is idempotent: the first cancel ends the segment and releases the engine; later cancels succeed directly and are no longer sent to the engine.
#[tokio::test]
async fn cancel_is_idempotent_and_frees_the_engine() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    cancel(&mut rig.client, &a).await.expect("first cancel should succeed");
    cancel(&mut rig.client, &a)
        .await
        .expect("second cancel should succeed (idempotent)");
    assert_eq!(rig.state.count("cancel"), 1, "cancel only sent to the engine once");
    assert_eq!(rig.state.held(), None, "engine released after cancel");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "cancel ends the segment; no draft or final result is sent"
    );

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("another session can press after cancel");
    cancel(&mut rig.client, &b).await.expect("cleanup");
    rig.finish().await;
}

/// Closing the session releases the voice: the cancel reaches the engine on close, and another session can then press.
#[tokio::test]
async fn close_session_releases_speech_on_the_engine() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    close(&mut rig.client, &a).await.expect("close should succeed");
    let state = rig.state.clone();
    wait_until("cancel reached the engine on close", move || {
        state.count("cancel") == 1
    })
    .await;
    assert_eq!(rig.state.held(), None, "engine released after close");

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("another session can press after close");
    cancel(&mut rig.client, &b).await.expect("cleanup");
    rig.finish().await;
}

/// Slow press timeout: press returns CAPABILITY_UNAVAILABLE; but the engine has already accepted this press and holds the session.
/// Before the next press, the pending cancel is retried first, then the press succeeds. The call order must be press, cancel, press.
#[tokio::test]
async fn slow_press_times_out_and_the_cancel_is_sent_before_the_next_press() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    rig.state.press_delay_ms.store(1_000, Ordering::SeqCst);
    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    );

    // The engine accepted the press that timed out (only the reply was slow): it now holds A.
    let state = rig.state.clone();
    wait_until("delayed press completes on the engine", move || {
        state.held().is_some()
    })
    .await;
    rig.state.press_delay_ms.store(0, Ordering::SeqCst);
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;

    press(&mut rig.client, &a)
        .await
        .expect("the next press must first retry the cancel, then succeed");
    // If a cancel reply is not trusted because the link changed in the meantime, the gateway cancels again (see release_on_engine), so multiple cancels are allowed.
    // Requirement: after the first press there are only cancels, at least one, and only then the last press.
    let ops = rig.state.ops();
    assert!(
        ops.len() >= 3
            && ops[0] == "press"
            && ops[ops.len() - 1] == "press"
            && ops[1..ops.len() - 1].iter().all(|op| *op == "cancel"),
        "pending cancel must reach the engine before the next press; actual calls {ops:?}"
    );
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Backend temporarily refuses cancel: the cancel still succeeds (the segment has ended), and the pending cancel is kept; after the backend recovers, the cancel is retried before the next press.
#[tokio::test]
async fn refused_cancel_still_succeeds_and_is_retried_before_the_next_press() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.state.refuse.store(true, Ordering::SeqCst);
    cancel(&mut rig.client, &a)
        .await
        .expect("cancel still succeeds when the backend refuses (the local segment has ended)");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "cancel ends the segment"
    );

    rig.state.refuse.store(false, Ordering::SeqCst);
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("after the backend recovers, the next press must first retry the cancel, then succeed");
    assert_eq!(
        rig.state.ops(),
        vec!["press", "cancel", "press"],
        "the refused cancel is retried before the next press"
    );
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

// ===========================================================================
// Cleanup (G3 tuning 1): the engine is released before ENDED. Link change, empty reply, frontend disconnect, backend unavailable
// ===========================================================================

/// Message for an empty poll reply (matches the fixed text in speech.rs).
const EMPTY_REPLY_MESSAGE: &str = "backend returned no result";

/// Silent restart, engine keeps the session: a loss while listening is found by the event stream's link check. The cleanup cancel reaches the engine and is answered before ENDED,
/// so the engine no longer holds the session when ENDED arrives, and the cancel happens exactly once. The cancel reply is slower than the frontend's usual timing, so ENDED must wait for it.
#[tokio::test]
async fn link_change_with_retained_engine_state_releases_before_ended() {
    let state = Arc::new(StubState::default());
    state.cancel_delay_ms.store(300, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 2_000, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.restart_keeping_state().await;
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.first(), Some(&Ev::Phase(SpeechPhase::Listening)));
    assert!(
        segment.contains(&Ev::Error(
            ClientErrorCode::CapabilityUnavailable,
            LOST_MESSAGE.to_string()
        )),
        "connection change should report the voice session as lost, got {segment:?}"
    );
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "cancel happens exactly once when ENDED arrives");
    assert_eq!(rig.state.held(), None, "the engine no longer holds the session when ENDED arrives");

    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after cleanup");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// The event pump finds the link changed and ends the voice segment (the pump's sync_link path): the cancel reply is delayed 300 ms, and ENDED must wait for it.
/// The recognition poll is pending, so the segment is not ended by the poll first; the ender is the pump or a poll link failure, and both must cancel before sending ENDED.
#[tokio::test]
async fn link_change_while_polling_releases_before_ended() {
    let state = Arc::new(StubState::default());
    state.cancel_delay_ms.store(300, Ordering::SeqCst);
    state.pending_forever.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 2_000, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Listening)
    );
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Recognizing)
    );
    rig.restart_keeping_state().await;
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert!(
        matches!(
            segment.get(segment.len() - 2),
            Some(Ev::Error(ClientErrorCode::CapabilityUnavailable, message))
                if message == LOST_MESSAGE || message == UNAVAILABLE_MESSAGE
        ),
        "connection change should end with a voice capability error, got {segment:?}"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "cancel happens exactly once when ENDED arrives");
    assert_eq!(rig.state.held(), None, "the engine no longer holds the session when ENDED arrives");

    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after cleanup");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// No speech (stub): the poll replies no_speech and ends the session. The frontend receives no_speech first, then ENDED; the cleanup has already cancelled once before ENDED
/// (the engine replies session does not exist, treated as released), after which press is possible again. The cancel reply is delayed 300 ms, and ENDED must wait for it.
#[tokio::test]
async fn no_speech_from_the_engine_cancels_before_ended() {
    let state = Arc::new(StubState::default());
    state.no_speech.store(true, Ordering::SeqCst);
    state.cancel_delay_ms.store(300, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 2_000, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::NoSpeech,
            Ev::Phase(SpeechPhase::Ended),
        ],
        "no speech: no draft or final result"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "cancel happens exactly once when no-speech ends");
    assert_eq!(rig.state.held(), None, "engine has ended the session");

    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after no-speech ends");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Silent restart, the stub really lost the session (the new engine does not hold it): ENDED still arrives in order; the cleanup cancel reaches the new engine,
/// replies session does not exist, treated as released, after which press is possible again.
#[tokio::test]
async fn link_change_with_lost_engine_state_still_ends_and_is_released() {
    let mut rig = stub_rig(50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.restart_losing_state().await;
    let segment = collect_segment(&mut events).await;
    assert!(
        segment.contains(&Ev::Error(
            ClientErrorCode::CapabilityUnavailable,
            LOST_MESSAGE.to_string()
        )),
        "connection change should report the voice session as lost, got {segment:?}"
    );
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert_eq!(rig.state.count("cancel"), 1, "cleanup cancel reached the new engine");
    assert_eq!(rig.state.held(), None, "new engine does not hold the session");

    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after cleanup");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Backend really unavailable (engine state kept, cancel cannot reach the engine): ENDED is still sent, so the frontend is not stuck in the voice state;
/// afterwards the backend recovers, and the cancel is retried before the next voice call, and only then does press succeed.
/// This is a declared choice: when the backend is unavailable, ENDED may come before the engine is released.
#[tokio::test]
async fn unreachable_backend_still_ends_and_the_cancel_is_sent_before_the_next_call() {
    let mut rig = stub_rig(50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.stop().await;
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment.last(),
        Some(&Ev::Phase(SpeechPhase::Ended)),
        "ENDED is still sent when the backend is unavailable"
    );
    assert_eq!(rig.state.count("cancel"), 0, "when the backend is unavailable the cancel cannot reach the engine");
    assert!(
        rig.state.held().is_some(),
        "engine still holds the session: ENDED comes before release here, and the pending cancel is kept until the next call"
    );

    rig.start().await;
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("the next press must first retry the cancel, then succeed");
    assert_eq!(
        rig.state.ops(),
        vec!["press", "cancel", "press"],
        "pending cancel must reach the engine before the next press"
    );
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Empty poll reply (the backend reply has no result): the segment ends with "backend returned no result" (后端没有返回结果), and the cleanup cancel reaches the engine before ENDED;
/// afterwards the engine is released and the same session can press again.
#[tokio::test]
async fn empty_poll_reply_ends_the_segment_after_the_cancel_reached_the_engine() {
    let mut rig = stub_rig(1_000, 10_000).await;
    rig.state.poll_empty.store(true, Ordering::SeqCst);
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Error(ClientErrorCode::Internal, EMPTY_REPLY_MESSAGE.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "event order for an empty reply"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "the cancel had already reached the engine when ENDED arrived");
    assert_eq!(rig.state.held(), None, "engine released");

    rig.state.poll_empty.store(false, Ordering::SeqCst);
    press(&mut rig.client, &a)
        .await
        .expect("engine released after empty reply; press is possible again");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Frontend connection drops (not CloseSession): the voice is released on the engine (the cancel reaches the engine), and another frontend can then press.
#[tokio::test]
async fn frontend_connection_drop_releases_speech() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let mut victim = connect(rig.frontend.addr).await;
    let a = open(&mut victim, "victim-frontend").await;
    let events = subscribe(&mut victim, &a).await;
    press(&mut victim, &a).await.expect("press should succeed");
    assert_eq!(
        rig.state.held().as_deref(),
        Some(a.as_str()),
        "engine holds the session after press"
    );

    // Drop the whole connection, without CloseSession.
    drop(events);
    drop(victim);
    let state = rig.state.clone();
    wait_until("voice released on the engine after the frontend connection drops", move || {
        state.held().is_none() && state.count("cancel") == 1
    })
    .await;

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("another session can press after disconnect");
    cancel(&mut rig.client, &b).await.expect("cleanup");
    rig.finish().await;
}

/// The frontend closes the event stream (connection and session still exist): the voice segment with no receiver ends and is cancelled, and the engine is released.
/// Press is not possible before the event stream is reopened; it is possible after.
#[tokio::test]
async fn event_stream_drop_while_listening_releases_speech() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a).await.expect("press should succeed");
    assert_eq!(rig.state.held().as_deref(), Some(a.as_str()));

    drop(events);
    let state = rig.state.clone();
    wait_until("voice released on the engine after the event stream drops", move || {
        state.held().is_none() && state.count("cancel") == 1
    })
    .await;
    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::InvalidRequest,
        NEEDS_STREAM_MESSAGE,
    );

    let _again = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a)
        .await
        .expect("press is possible after reopening the event stream");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// A pending cancel left while the backend is unavailable is retried before a pinyin call (no need to wait for the next voice call).
#[tokio::test]
async fn pending_cancel_is_settled_before_a_pinyin_call() {
    let state = Arc::new(StubState::default());
    state.pinyin.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_with(state, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.stop().await;
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));

    rig.start().await;
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    wait_capability(&mut rig.client, pb::Capability::Pinyin, |s| s.usable).await;
    // The stub's pinyin reply has only pre-edit and no candidates, so the gateway rejects it as an incomplete reply. Only the call order matters here:
    // before the pinyin key reaches the engine, the pending cancel must already have arrived.
    let _ = key(&mut rig.client, &a, letter('n')).await;
    // The retry is best effort (it does not wait for the backend to reconnect): if the cancel reached the engine before the pinyin call, it must come before the pinyin key;
    // otherwise the pending cancel is kept and retried by the next voice call. In both cases the cancel must neither be lost nor duplicated.
    let ops = rig.state.ops();
    if ops.contains(&"cancel") {
        assert_eq!(
            ops,
            vec!["press", "cancel", "pinyin_key"],
            "voice cancel was already retried before the pinyin call"
        );
    } else {
        assert_eq!(
            ops,
            vec!["press", "pinyin_key"],
            "pending cancel is kept until the next voice call"
        );
        cancel(&mut rig.client, &a)
            .await
            .expect("the next voice call retries the pending cancel");
        assert!(rig.state.count("cancel") >= 1, "pending cancel eventually reaches the engine");
        assert_eq!(rig.state.held(), None, "engine released");
    }
    rig.finish().await;
}

/// The engine still refuses cancel during a pinyin call (which first retries the cancel via `settle`): the retry fails, the pending cancel must be kept,
/// and the next press (after the engine recovers) retries the cancel first and only then succeeds. Only the pinyin path's retry could wrongly clear the failure.
/// Here the engine's business error is used rather than a transport refusal: a transport refusal would make the whole backend unavailable, and the pinyin call would never reach the retry.
#[tokio::test]
async fn refused_settle_keeps_the_pending_cancel_for_the_next_press() {
    let state = Arc::new(StubState::default());
    state.pinyin.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_with(state, 1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.state.cancel_engine_error.store(true, Ordering::SeqCst);
    cancel(&mut rig.client, &a)
        .await
        .expect("cancel still succeeds when the engine refuses (the local segment has ended)");
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));

    // The engine still refuses: the pinyin key first retries the cancel, which fails; the key's own result does not matter here, only the call order does.
    let _ = key(&mut rig.client, &a, letter('n')).await;
    rig.state.cancel_engine_error.store(false, Ordering::SeqCst);
    press(&mut rig.client, &a)
        .await
        .expect("the next press must first retry the cancel, then succeed");
    assert_eq!(
        rig.state.ops(),
        vec!["press", "cancel", "cancel", "pinyin_key", "cancel", "press"],
        "after the pinyin call's retry fails, the pending cancel is kept until it reaches the engine successfully before the next press"
    );
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// The cleanup cancel is sent just as the backend disconnects: the backend returns after 300 ms, and the cancel must wait for it (limit BACKEND_WAIT = 1 second),
/// and release the engine before ENDED. An implementation that does not wait gives up at the moment of disconnect, and the cancel never reaches the engine.
#[tokio::test]
async fn release_waits_for_a_backend_that_comes_back_within_the_bound() {
    let mut rig = stub_rig(50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    let addr = rig.addr;
    let state = rig.state.clone();
    rig.stop().await;
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| !s.usable).await;
    // The backend returns only 100 ms after the disconnect: the cleanup cancel should wait during this time (within the wait limit, so it does not fail for returning late).
    let restart = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        serve_voice(addr, state).await
    });
    let segment = collect_segment(&mut events).await;
    rig.stub = Some(
        bounded("restart voice stub", restart)
            .await
            .expect("restart task must not panic"),
    );
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert_eq!(
        rig.state.count("cancel"),
        1,
        "cancel reaches the engine only after the backend returns"
    );
    assert_eq!(rig.state.held(), None, "engine released when ENDED arrives");

    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after release");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// The connection has dropped but the gateway has not noticed yet (the health check interval is long): the frontend's cancel first gets the old handle, and the call fails with a transport failure.
/// The cleanup release must be retried within the wait limit, and once the backend returns the cancel is delivered to the engine; it must not give up just because the first attempt failed.
#[tokio::test]
async fn release_retries_a_cancel_that_hit_a_dropped_link() {
    let state = Arc::new(StubState::default());
    let mut rig = stub_rig_request(state, 300, 10_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    let addr = rig.addr;
    let state = rig.state.clone();
    rig.stop().await;
    // The stub returns immediately on the same port, but the first cancel call is injected as a transport failure (not recorded, engine state unchanged),
    // and the retry reaches the new stub that is already listening. It does not depend on a fixed wait time, so under load it cannot exceed the wait limit by returning late.
    rig.state.cancel_refuse_next.store(1, Ordering::SeqCst);
    rig.stub = Some(serve_voice(addr, state).await);
    cancel(&mut rig.client, &a)
        .await
        .expect("cancel succeeds (the local segment has ended)");
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert_eq!(
        rig.state.count("cancel"),
        1,
        "cancel is retried within the wait limit and reaches the engine"
    );
    assert_eq!(rig.state.held(), None, "engine released");
    rig.finish().await;
}

// ===========================================================================
// Cleanup (G3 tuning 2): the end paths for release failures, stale acknowledgements, cancel replies of "session does not exist"
// ===========================================================================

/// No voice event should occur within `window` (capability status events are not counted, but are still consumed in order). Used to assert that "stale events do nothing".
async fn assert_no_speech_event_within(events: &mut EventStream, window: Duration) {
    let deadline = Instant::now() + window;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        match tokio::time::timeout(left, events.stream.message()).await {
            Err(_) => return,
            Ok(message) => {
                let message = message
                    .expect("event stream must not fail")
                    .expect("event stream must not end early");
                events.last_seq = message.seq;
                let ev = seen(message.event.expect("event must have content"));
                assert_eq!(ev, Ev::Status, "a stale event must not produce a voice event, got {ev:?}");
            }
        }
    }
}

/// Transport failure of the RPC on release (the call got no reply, the engine may have received it): the segment still ends, and the RPC reports voice unavailable.
/// The end path must cancel on the engine before ENDED; when ENDED arrives the engine no longer holds the session.
#[tokio::test]
async fn release_transport_failure_cancels_the_engine_before_ended() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.state
        .release_transport_refuse
        .store(true, Ordering::SeqCst);
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    );
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "a segment whose release failed ends with ENDED (the RPC has already reported the error)"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "cleanup cancel happens exactly once");
    assert_eq!(rig.state.held(), None, "the engine no longer holds the session when ENDED arrives");

    rig.state
        .release_transport_refuse
        .store(false, Ordering::SeqCst);
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after cleanup");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Business error from the engine on release (backend reachable): the segment ends as voice unavailable, and the cleanup cancel reaches the engine before ENDED and releases the session.
#[tokio::test]
async fn release_engine_error_cancels_the_engine_before_ended() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.state.release_engine_error.store(true, Ordering::SeqCst);
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    );
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "segment with an engine error ends with ENDED"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "cleanup cancel happens exactly once");
    assert_eq!(rig.state.held(), None, "the engine no longer holds the session when ENDED arrives");

    rig.state
        .release_engine_error
        .store(false, Ordering::SeqCst);
    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after cleanup");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Empty reply on release (no outcome): the segment ends with "backend returned no result" (后端没有返回结果), and the cleanup cancel reaches the engine before ENDED.
#[tokio::test]
async fn empty_release_reply_cancels_the_engine_before_ended() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    rig.state.release_empty.store(true, Ordering::SeqCst);
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::Internal,
        EMPTY_REPLY_MESSAGE,
    );
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "release with an empty reply ends with ENDED"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "cleanup cancel happens exactly once");
    assert_eq!(rig.state.held(), None, "the engine no longer holds the session when ENDED arrives");

    rig.state.release_empty.store(false, Ordering::SeqCst);
    press(&mut rig.client, &a)
        .await
        .expect("press is possible again after cleanup");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// The final result has been sent and the acknowledgement is still in flight when cancel ends the first segment; the second segment starts afterwards. When the stale acknowledgement reply arrives, it must not end the second segment:
/// a segment's end applies only to its own number (`is_current`). Segment two must still be releasable and end normally.
#[tokio::test]
async fn stale_ack_cannot_end_a_newer_segment() {
    let state = Arc::new(StubState::default());
    state.ack_delay_ms.store(300, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 2_000, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press of segment one should succeed");
    release(&mut rig.client, &a)
        .await
        .expect("release of segment one should succeed");
    // Final result sent, acknowledgement in flight (the engine released the session, but the reply is delayed).
    let state = rig.state.clone();
    wait_until("segment one's acknowledgement is in flight", move || state.count("ack") == 1).await;
    cancel(&mut rig.client, &a).await.expect("cancel of segment one should succeed");
    let first = collect_segment(&mut events).await;
    assert_eq!(
        first,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Final(FINAL_TEXT.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "cancel ends segment one; the acknowledgement is still in flight"
    );

    press(&mut rig.client, &a)
        .await
        .expect("press of segment two should succeed: segment one has ended");
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Listening),
        "segment two starts"
    );
    let state = rig.state.clone();
    wait_until("the stale acknowledgement has been answered", move || {
        state.ack_answered.load(Ordering::SeqCst)
    })
    .await;
    assert_no_speech_event_within(&mut events, Duration::from_millis(300)).await;

    release(&mut rig.client, &a)
        .await
        .expect("release of segment two should succeed: a stale acknowledgement must not end it");
    let second = collect_segment(&mut events).await;
    assert_eq!(
        second,
        vec![
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Final(FINAL_TEXT.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "segment two ends normally"
    );
    assert_eq!(rig.state.held(), None, "engine released after segment two ends");
    rig.finish().await;
}

/// A cancel reply of "session does not exist" (UNKNOWN_SESSION) counts as cancelled, not refused: after a normal end no pending-cancel mark is kept,
/// no extra cancel is sent before the next press, and the press itself succeeds.
#[tokio::test]
async fn unknown_session_answer_to_the_cancel_leaves_no_pending_cancel() {
    // Health check period is kept long: with a short period, a failed health probe would change the link generation and make the cancel reply untrusted, which is another path.
    let mut rig = stub_rig(10_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert_eq!(rig.state.count("cancel"), 1, "cleanup cancel happens exactly once on a normal end");
    assert_eq!(rig.state.held(), None, "engine released after ack");

    press(&mut rig.client, &a).await.expect("next press should succeed");
    assert_eq!(
        rig.state.count("cancel"),
        1,
        "UNKNOWN_SESSION must not leave a pending-cancel mark; no extra cancel is sent before the press"
    );
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

/// Cleanup for a poll failure during recognition (transport failure, engine error, reply with no result): the segment ends with the given error,
/// the cleanup cancel reaches the engine before ENDED and releases the session. `configure` sets the stub's injection points.
async fn recognition_failure_ends_after_cancel(
    configure: fn(&StubState),
    code: ClientErrorCode,
    message: &str,
) {
    let state = Arc::new(StubState::default());
    configure(&state);
    let mut rig = stub_rig_with(state, 1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a)
        .await
        .expect("release should succeed: the failure happens during recognition");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Error(code, message.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "a failure during recognition ends with an error and ENDED"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED may only be sent after the engine has answered the cancel"
    );
    assert_eq!(rig.state.count("cancel"), 1, "cleanup cancel happens exactly once");
    assert_eq!(rig.state.held(), None, "the engine no longer holds the session when ENDED arrives");
    rig.finish().await;
}

/// Poll transport failure during recognition: the segment ends as voice unavailable, and the cancel reaches the engine before ENDED.
#[tokio::test]
async fn poll_transport_failure_cancels_the_engine_before_ended() {
    recognition_failure_ends_after_cancel(
        |s| s.poll_transport_refuse.store(true, Ordering::SeqCst),
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    )
    .await;
}

/// Engine error from the poll during recognition: the segment ends as voice unavailable, and the cancel reaches the engine before ENDED.
#[tokio::test]
async fn poll_engine_error_cancels_the_engine_before_ended() {
    recognition_failure_ends_after_cancel(
        |s| s.poll_engine_error.store(true, Ordering::SeqCst),
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    )
    .await;
}

/// Decision 0070: the engine answers with the id of another recognition (a late result of an earlier one). The Gateway does not use it: the segment ends as lost, the cancel
/// reaches the engine before ENDED, and the person can press again. No final result is pushed.
#[tokio::test]
async fn a_result_of_another_recognition_is_dropped_and_the_engine_cancelled() {
    recognition_failure_ends_after_cancel(
        |s| s.poll_other_utterance.store(true, Ordering::SeqCst),
        ClientErrorCode::CapabilityUnavailable,
        LOST_MESSAGE,
    )
    .await;
}

/// Decision 0070: every press carries a GUID, a new one each time, and an echo of the right id is used as before.
#[tokio::test]
async fn every_press_carries_a_new_utterance_id_and_the_echo_is_accepted() {
    let state = Arc::new(StubState::default());
    let mut rig = stub_rig_with(state.clone(), 1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;
    for _ in 0..2 {
        press(&mut rig.client, &a).await.expect("press should succeed");
        release(&mut rig.client, &a).await.expect("release should succeed");
        loop {
            match next_speech_event(&mut events).await {
                Ev::Phase(SpeechPhase::Ended) => break,
                Ev::Final(text) => assert_eq!(text, FINAL_TEXT),
                _ => {}
            }
        }
    }
    let ids = state.utterances.lock().expect("lock").clone();
    assert_eq!(ids.len(), 2, "two presses reached the engine");
    for id in &ids {
        assert_eq!(id.len(), 36, "a GUID: {id}");
        assert_eq!(id.matches('-').count(), 4);
        assert_eq!(&id[14..15], "4", "version 4");
    }
    assert_ne!(ids[0], ids[1], "each press has its own id");
    rig.finish().await;
}

/// The poll reply during recognition has no state: the segment ends with "backend returned no result" (后端没有返回结果), and the cancel reaches the engine before ENDED.
#[tokio::test]
async fn poll_without_a_state_cancels_the_engine_before_ended() {
    recognition_failure_ends_after_cancel(
        |s| s.poll_no_state.store(true, Ordering::SeqCst),
        ClientErrorCode::Internal,
        EMPTY_REPLY_MESSAGE,
    )
    .await;
}

/// Backend becomes unavailable during recognition (health check reports unavailable, link still up): the recognition poll finds voice capability unavailable, and the segment ends with
/// "voice capability unavailable" (语音能力不可用). When the backend is unavailable the cancel cannot reach the engine, the engine still holds the session, and the pending cancel is retried after the backend recovers, before the next press.
#[tokio::test]
async fn backend_turning_unavailable_while_recognizing_ends_the_segment() {
    let state = Arc::new(StubState::default());
    state.pending_forever.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_with(state, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("press should succeed");
    release(&mut rig.client, &a).await.expect("release should succeed");
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Listening)
    );
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Recognizing)
    );

    rig.state.health_unavailable.store(true, Ordering::SeqCst);
    let segment = collect_segment(&mut events).await;
    // The message depends on whether the recognition poll notices first or the capability snapshot change is seen first by the event stream (see the module notes): both are CAPABILITY_UNAVAILABLE.
    assert_eq!(segment.len(), 2, "ENDED must follow the error directly, got {segment:?}");
    match &segment[0] {
        Ev::Error(ClientErrorCode::CapabilityUnavailable, message)
            if message == UNAVAILABLE_MESSAGE || message == LOST_MESSAGE => {}
        other => panic!("capability became unavailable during recognition: expected a voice capability unavailable error, got {other:?}"),
    }
    assert_eq!(segment[1], Ev::Phase(SpeechPhase::Ended));
    assert_eq!(rig.state.count("cancel"), 0, "when the backend is unavailable the cancel cannot reach the engine");
    assert!(rig.state.held().is_some(), "engine still holds the session; the pending cancel is kept for later");

    rig.state.health_unavailable.store(false, Ordering::SeqCst);
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("after the backend recovers, the next press must first retry the cancel, then succeed");
    assert_eq!(rig.state.count("cancel"), 1, "pending cancel is retried before the next press");
    cancel(&mut rig.client, &a).await.expect("cleanup");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// The slow step before a final text is pushed (decision 0066, plan step 1): it runs off the session lock.
//
// With a gated finalizer standing in for a model, the tests check that the session is still served while the finalizer is stuck, that the text is committed after it, and that a cancel,
// a closed session or a lost event stream during the wait ends the utterance without a stale `SpeechFinal`. The lifecycle outcome of each way out (`Cancelled`, `Lost`) is not visible
// at the Gateway's edge; those moves are the ones the lifecycle table already has for a segment that has not reached `Finalizing`, and a rejected move is a `debug_assert` in these builds.
// The multi-engine sites are tested in `client_multi_speech`.
// ---------------------------------------------------------------------------

async fn gated_rig(gate: &Arc<GatedFinalizer>) -> Rig {
    let hook: Arc<dyn pinshuo_gateway::VoiceFinalizer> = gate.clone();
    rig_finalizing(both(), script(), FakeHealth::Ready, 50, 10_000, Some(hook)).await
}

async fn wait_gate_entered(gate: &GatedFinalizer) {
    let gate_ref = gate;
    let deadline = Instant::now() + WAIT;
    while gate_ref.entered() < 1 {
        assert!(Instant::now() < deadline, "the finalizer was not called within {WAIT:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Reads events for `span` and returns them; fails on a `SpeechFinal`.
async fn assert_no_final_within(events: &mut EventStream, span: Duration, label: &str) -> Vec<Ev> {
    let until = Instant::now() + span;
    let mut read = Vec::new();
    while let Ok(message) = tokio::time::timeout(until.saturating_duration_since(Instant::now()), events.stream.message()).await {
        let Some(message) = message.expect("event stream must not fail") else { break };
        events.last_seq = message.seq;
        let ev = seen(message.event.expect("event must have content"));
        assert!(!matches!(ev, Ev::Final(_)), "{label}: a stale SpeechFinal was pushed");
        read.push(ev);
    }
    read
}

#[tokio::test]
async fn the_single_engine_final_waits_for_the_finalizer_off_the_lock() {
    let gate = GatedFinalizer::shut();
    let mut rig = gated_rig(&gate).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a).await.expect("press");
    release(&mut rig.client, &a).await.expect("release");
    wait_gate_entered(&gate).await;

    // The finalizer is stuck inside its call. These requests take the session lock; they are answered, so it is free.
    let asked = Instant::now();
    let again = press(&mut rig.client, &a).await;
    let released = release(&mut rig.client, &a).await;
    let typed = key(&mut rig.client, &a, letter('n')).await;
    assert!(
        asked.elapsed() < Duration::from_secs(2) && gate.left() == 0,
        "the session lock was held while the finalizer ran: the requests waited {:?}",
        asked.elapsed()
    );
    assert_error(again, ClientErrorCode::SpeechInProgress);
    assert_error(released, ClientErrorCode::NotInSpeech);
    assert_error(typed, ClientErrorCode::SpeechInProgress);

    gate.open();
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Draft(DRAFT_1.to_string()),
            Ev::Draft(DRAFT_2.to_string()),
            Ev::Final(format!("{FINAL_TEXT}{}", GatedFinalizer::SUFFIX)),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "the text is committed after the finalizer, once"
    );
    // The engine is released after the push (the ack), so another session can press.
    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b).await.expect("the engine must be free after the segment");
    cancel(&mut rig.client, &b).await.expect("cleanup");
    rig.finish().await;
}

#[tokio::test]
async fn a_cancel_a_close_or_a_lost_stream_during_the_single_engine_wait_pushes_nothing() {
    for exit in ["cancel", "close", "drop stream"] {
        let gate = GatedFinalizer::shut();
        let mut rig = gated_rig(&gate).await;
        let a = open(&mut rig.client, "test-frontend").await;
        let events = subscribe(&mut rig.client, &a).await;
        press(&mut rig.client, &a).await.expect("press");
        release(&mut rig.client, &a).await.expect("release");
        wait_gate_entered(&gate).await;
        let mut watching = None;
        match exit {
            "cancel" => {
                cancel(&mut rig.client, &a).await.expect("cancel during the wait");
                watching = Some(events);
            }
            "close" => {
                close(&mut rig.client, &a).await.expect("close during the wait");
                drop(events);
            }
            _ => drop(events),
        }
        // Wait until the engine is free again: the segment is over.
        let deadline = Instant::now() + WAIT;
        loop {
            let b = open(&mut rig.client, "test-frontend").await;
            let _b_events = subscribe(&mut rig.client, &b).await;
            if press(&mut rig.client, &b).await.is_ok() {
                cancel(&mut rig.client, &b).await.expect("cleanup");
                break;
            }
            assert!(Instant::now() < deadline, "{exit}: the engine was not freed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        gate.open();
        let deadline = Instant::now() + WAIT;
        while gate.left() < 1 {
            assert!(Instant::now() < deadline, "{exit}: the finalizer did not return");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // A cancel ends the segment on the stream it was on; the others have no stream to read, so a new one only watches what comes next.
        let mut events = match watching.take() {
            Some(events) => events,
            None if exit == "close" => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                rig.finish().await;
                continue;
            }
            None => subscribe(&mut rig.client, &a).await,
        };
        let read = assert_no_final_within(&mut events, Duration::from_millis(400), exit).await;
        if exit == "cancel" {
            assert!(read.contains(&Ev::Phase(SpeechPhase::Ended)), "cancel ends the segment: {read:?}");
        }
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_finalizer_that_panics_leaves_the_single_engine_text_unchanged() {
    let gate = GatedFinalizer::panicking();
    let hook: Arc<dyn pinshuo_gateway::VoiceFinalizer> = gate.clone();
    let mut rig = rig_finalizing(both(), script(), FakeHealth::Ready, 50, 10_000, Some(hook)).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a).await.expect("press");
    release(&mut rig.client, &a).await.expect("release");
    let segment = collect_segment(&mut events).await;
    assert!(segment.contains(&Ev::Final(FINAL_TEXT.to_string())), "failure is acceptable: the source text is committed, got {segment:?}");
    rig.finish().await;
}
