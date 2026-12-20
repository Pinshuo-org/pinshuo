//! Tests for Gateway backend registration, capability discovery, health and degradation: `cargo test -p pinshuo-gateway --test backends`.
//!
//! The backends are real in-process gRPC services. Most use the pinshuo-backend-fake library API; protocol version mismatches and
//! slow-call scenarios use the minimal stubs in this file (implementing the same EngineService), because the fake backend cannot change its protocol version.
//! Every wait has an upper bound (see `wait_for`, `wait_until`, `shutdown_fake`, `start_gateway_timed`),
//! assertions state concrete values, so any deviation fails.

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;
use common::reserve_port;

use pinshuo_backend_fake::{
    start as start_fake, FakeConfig, FakeError, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen,
};
use pinshuo_gateway::{
    BackendAddress, BackendHandle, CallError, Capability, CapabilityStatus, ConfigError, Gateway,
    GatewayConfig, GatewayError, Hosting, ListenAddress, Location, ServiceState, Snapshot, StatusReason,
    DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_HEALTH_INTERVAL_MS, DEFAULT_REQUEST_TIMEOUT_MS,
    DEFAULT_RETRY_INITIAL_MS, DEFAULT_RETRY_MAX_MS,
};
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::pinyin_key_response;
use pinshuo_proto::engine::{
    GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse, HealthReason, HealthState, KeyEvent, PinyinCode,
    PinyinKeyRequest, PinyinKeyResponse, PinyinResetRequest, PinyinResetResponse,
    PinyinSelectRequest, PinyinSelectResponse, SpeechAckRequest, SpeechAckResponse,
    SpeechCancelRequest, SpeechCancelResponse, SpeechPollRequest, SpeechPollResponse,
    SpeechPressRequest, SpeechPressResponse, SpeechReleaseRequest, SpeechReleaseResponse,
};
use pinshuo_proto::{Capability as EngineCapability, ENGINE_PROTOCOL_MAJOR};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Semaphore};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;
use tonic::{Request, Response, Status};

/// Upper bound for each wait. Exceeding it fails; it never waits forever.
const WAIT: Duration = Duration::from_secs(10);

/// Single request timeout (milliseconds). The fake backend's delay must be clearly larger than this to trigger a timeout.
const REQUEST_TIMEOUT_MS: u64 = 300;

/// Tuning parameters for tests: health check interval and reconnect wait.
#[derive(Clone, Copy)]
struct Timing {
    health_interval_ms: u64,
    retry_initial_ms: u64,
    /// Request timeout (milliseconds), also used as the connect timeout.
    request_timeout_ms: u64,
}

const FAST: Timing = Timing {
    health_interval_ms: 50,
    retry_initial_ms: 50,
    request_timeout_ms: REQUEST_TIMEOUT_MS,
};

// ---------------------------------------------------------------------------
// Config and startup helpers
// ---------------------------------------------------------------------------

fn config_text(backends: &[(&str, String)], timing: Timing) -> String {
    let mut text = String::from("[gateway]\nlisten = \"unix:/run/pinshuo-test/gateway.sock\"\nvocabulary_dir = \"off\"\n");
    for (id, address) in backends {
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"{address}\"\n\
             request_timeout_ms = {}\nconnect_timeout_ms = {}\n\
             health_interval_ms = {}\nretry_initial_ms = {}\nretry_max_ms = {}\n",
            timing.request_timeout_ms,
            timing.request_timeout_ms,
            timing.health_interval_ms,
            timing.retry_initial_ms,
            timing.retry_initial_ms.max(200),
        ));
    }
    text
}

fn gateway_config(backends: &[(&str, String)], timing: Timing) -> GatewayConfig {
    GatewayConfig::from_toml_str(&config_text(backends, timing)).expect("test config should be valid")
}

async fn start_gateway(backends: &[(&str, String)]) -> Gateway {
    start_gateway_timed(backends, FAST).await
}

async fn start_gateway_timed(backends: &[(&str, String)], timing: Timing) -> Gateway {
    // Startup waits for each backend's first attempt to finish; a bound is set here too, so a timeout fails directly.
    tokio::time::timeout(WAIT, Gateway::start(gateway_config(backends, timing)))
        .await
        .unwrap_or_else(|_| panic!("Gateway startup did not complete within {WAIT:?}"))
        .expect("Gateway should start")
}

fn tcp_addr(port: u16) -> String {
    format!("tcp:127.0.0.1:{port}")
}

/// Waits until the snapshot meets the condition, at most `WAIT`. On timeout it fails at once and prints the last status.
async fn wait_for(gateway: &Gateway, what: &str, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let mut updates = gateway.subscribe();
    let deadline = Instant::now() + WAIT;
    loop {
        let current = updates.borrow_and_update().clone();
        if ready(&current) {
            return current;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, updates.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => panic!("status channel closed, wait failed: {what}"),
            Err(_) => panic!("not met within {WAIT:?}: {what}; last status {current:?}"),
        }
    }
}

/// Same as [`call_bounded`], and tells the traffic statistics how many units this call carries (a pinyin keystroke is 1).
async fn call_bounded_units<T, F>(handle: &BackendHandle, units: u32, request: F) -> Result<T, CallError>
where
    F: Future<Output = Result<T, Status>>,
{
    tokio::time::timeout(WAIT, handle.call_units(units, request))
        .await
        .unwrap_or_else(|_| panic!("call did not return within {WAIT:?}: the request timeout may have failed"))
}

/// Calls the backend through the handle; the whole process takes at most `WAIT`. The call already has a request timeout; this adds a test-side bound on top,
/// so that even if the timeout mechanism fails, the test fails instead of hanging.
async fn call_bounded<T, F>(handle: &BackendHandle, request: F) -> Result<T, CallError>
where
    F: Future<Output = Result<T, Status>>,
{
    tokio::time::timeout(WAIT, handle.call(request))
        .await
        .unwrap_or_else(|_| panic!("call did not return within {WAIT:?}: the request timeout may have failed"))
}

fn status_of(snapshot: &Snapshot, capability: Capability) -> &CapabilityStatus {
    snapshot.capability(capability).expect("snapshot should include every capability")
}

fn key_request(virtual_key: u32) -> PinyinKeyRequest {
    PinyinKeyRequest {
        session_id: "gateway-test".to_string(),
        key: Some(KeyEvent {
            virtual_key,
            modifiers: None,
        }),
        candidate_page_size: 0,
        more_keys: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Fake backend helpers
// ---------------------------------------------------------------------------

/// Shuts down the fake backend and waits for its task to finish, at most `WAIT`. A timeout or a shutdown error fails at once and says which backend it was.
async fn shutdown_fake(fake: FakeServer, what: &str) {
    match tokio::time::timeout(WAIT, fake.shutdown()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => panic!("failed to shut down {what}: {error:?}"),
        Err(_) => panic!("{what} did not shut down within {WAIT:?}: the fake backend task did not finish"),
    }
}

/// Starts a fake backend, at most `WAIT`. Binding the port should complete at once; this only guarantees it never waits forever.
async fn start_fake_bounded(listen: FakeListen, config: FakeConfig) -> FakeServer {
    tokio::time::timeout(WAIT, start_fake(listen, config))
        .await
        .unwrap_or_else(|_| panic!("fake backend did not start within {WAIT:?}"))
        .expect("start fake backend")
}

fn fake_config(capabilities: &[EngineCapability], health: FakeHealth) -> FakeConfig {
    FakeConfig {
        capabilities: capabilities.to_vec(),
        health: HealthConfig {
            state: health,
            detail: "test-injected".to_string(),
        },
        ..FakeConfig::default()
    }
}

fn slow_fake_config(capabilities: &[EngineCapability], delay: Duration) -> FakeConfig {
    FakeConfig {
        faults: Faults {
            delay,
            ..Faults::default()
        },
        ..fake_config(capabilities, FakeHealth::Ready)
    }
}

/// Starts a fake backend on the given loopback TCP port.
///
/// Only for restarts on the same port: after the previous fake backend releases the port, it is rebound here. Between the release and the rebind, another connection or service in the same test process
/// may happen to take the port, and the bind then returns `AddrInUse`. This transient conflict is retried up to the `WAIT` limit,
/// retrying only this one error; other errors and timeouts fail at once. The first start does not go through here: the port is assigned by the system (see `start_fake_any_port`).
async fn start_fake_tcp(port: u16, config: FakeConfig) -> FakeServer {
    let deadline = Instant::now() + WAIT;
    loop {
        let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], port)));
        let started = tokio::time::timeout(WAIT, start_fake(listen, config.clone()))
            .await
            .unwrap_or_else(|_| panic!("fake backend did not start within {WAIT:?}"));
        match started {
            Ok(server) => return server,
            Err(FakeError::Io(error))
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("failed to start fake backend: {error:?}"),
        }
    }
}

/// Starts a fake backend on any loopback TCP port, returning the service and its port. The system assigns the port; it is not taken first and bound afterwards.
async fn start_fake_any_port(config: FakeConfig) -> (FakeServer, u16) {
    let server = start_fake_bounded(
        FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        config,
    )
    .await;
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listener should return a tcp address");
    };
    (server, addr.port())
}

/// Starts a fake backend on any loopback TCP port, returning its address (for the Gateway to register).
async fn start_fake_any(config: FakeConfig) -> (FakeServer, String) {
    let server = start_fake_bounded(
        FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        config,
    )
    .await;
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listener should return a tcp address");
    };
    (server, tcp_addr(addr.port()))
}

// ---------------------------------------------------------------------------
// Minimal stub: used when the protocol version or response time must go beyond what the fake backend can do
// ---------------------------------------------------------------------------

/// Lets the test control the stub's health responses at run time, and counts the capability discovery and health check calls it receives.
///
/// The fake backend's health is fixed at startup and cannot change at run time, so this stub is used to switch health.
/// It produces no call failures: it only changes the GetHealth return value; the transport is always up.
#[derive(Clone)]
struct StubControl {
    health: Arc<Mutex<GetHealthResponse>>,
    capability_calls: Arc<AtomicU64>,
    health_calls: Arc<AtomicU64>,
    /// When true, the next health check is held before the gate until the test releases it. Applies to the next check only.
    hold_next: Arc<AtomicBool>,
    /// A health check is already held before the gate.
    held: Arc<AtomicBool>,
    /// Gate: without a permit, a health check held before the gate does not return.
    gate: Arc<Semaphore>,
    /// When true, the next health check returns UNAVAILABLE. Applies to the next check only.
    fail_next: Arc<AtomicBool>,
}

impl StubControl {
    /// Initially ready.
    fn ready() -> Self {
        Self {
            health: Arc::new(Mutex::new(health_response(
                HealthState::Ready,
                HealthReason::None,
                "",
            ))),
            capability_calls: Arc::new(AtomicU64::new(0)),
            health_calls: Arc::new(AtomicU64::new(0)),
            hold_next: Arc::new(AtomicBool::new(false)),
            held: Arc::new(AtomicBool::new(false)),
            gate: Arc::new(Semaphore::new(0)),
            fail_next: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Every later health check returns this status.
    fn set_health(&self, state: HealthState, reason: HealthReason, detail: &str) {
        *self.health.lock().expect("stub health state lock") = health_response(state, reason, detail);
    }

    /// The next health check is held before the gate until `release_held_health`.
    fn hold_next_health(&self) {
        self.hold_next.store(true, Ordering::SeqCst);
    }

    /// A health check is already held before the gate.
    fn held_health(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// Releases the health check held before the gate.
    fn release_held_health(&self) {
        self.gate.add_permits(1);
    }

    /// The next health check returns UNAVAILABLE (once only).
    fn fail_next_health(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }

    fn capability_calls(&self) -> u64 {
        self.capability_calls.load(Ordering::SeqCst)
    }

    fn health_calls(&self) -> u64 {
        self.health_calls.load(Ordering::SeqCst)
    }
}

fn health_response(state: HealthState, reason: HealthReason, detail: &str) -> GetHealthResponse {
    GetHealthResponse {
        state: state as i32,
        reason: reason as i32,
        detail: detail.to_string(),
        resources: None,
    }
}

/// Only implements capability discovery, health checks and pinyin keystrokes. Other RPCs return UNIMPLEMENTED.
struct StubEngine {
    /// Protocol major version in the declaration.
    protocol_version: u32,
    capabilities: Vec<EngineCapability>,
    /// Extra annotations written into the declaration (key, value): features the test does not recognize, revision numbers and vendor extensions.
    extra_annotations: Vec<(&'static str, &'static str)>,
    pinyin_delay: Duration,
    control: StubControl,
}

/// A stub that declares pinyin, has the correct protocol version, and is ready.
fn stub_with(control: StubControl) -> StubEngine {
    StubEngine {
        protocol_version: ENGINE_PROTOCOL_MAJOR,
        capabilities: vec![EngineCapability::Pinyin],
        extra_annotations: Vec::new(),
        pinyin_delay: Duration::ZERO,
        control,
    }
}

#[tonic::async_trait]
impl EngineService for StubEngine {
    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, Status> {
        Err(Status::unimplemented("backend did not declare the deep-read capability"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, Status> {
        Err(Status::unimplemented("backend did not declare the vocabulary capability"))
    }

    async fn get_capabilities(
        &self,
        _request: Request<GetCapabilitiesRequest>,
    ) -> Result<Response<GetCapabilitiesResponse>, Status> {
        self.control.capability_calls.fetch_add(1, Ordering::SeqCst);
        let mut declaration = GetCapabilitiesResponse::new("stub")
            .with_feature(pinshuo_proto::feature::EXCLUSIVE);
        declaration.protocol.as_mut().expect("new() carries a protocol version").major = self.protocol_version;
        for capability in &self.capabilities {
            declaration = declaration.with_capability(*capability);
        }
        for (key, value) in &self.extra_annotations {
            declaration = declaration.with_annotation(key, *value);
        }
        Ok(Response::new(declaration))
    }

    async fn get_health(
        &self,
        _request: Request<GetHealthRequest>,
    ) -> Result<Response<GetHealthResponse>, Status> {
        self.control.health_calls.fetch_add(1, Ordering::SeqCst);
        if self.control.hold_next.swap(false, Ordering::SeqCst) {
            self.control.held.store(true, Ordering::SeqCst);
            // Released by the test; each permit is used once.
            let permit = self.control.gate.acquire().await.expect("gate should not be closed");
            permit.forget();
        }
        if self.control.fail_next.swap(false, Ordering::SeqCst) {
            return Err(Status::unavailable("test-injected: health check failed"));
        }
        let current = self.control.health.lock().expect("stub health state lock").clone();
        Ok(Response::new(current))
    }

    async fn pinyin_key(
        &self,
        _request: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        tokio::time::sleep(self.pinyin_delay).await;
        Ok(Response::new(PinyinKeyResponse { outcome: None }))
    }

    async fn pinyin_select(
        &self,
        _request: Request<PinyinSelectRequest>,
    ) -> Result<Response<PinyinSelectResponse>, Status> {
        Err(Status::unimplemented("stub only implements pinyin keystrokes"))
    }

    async fn pinyin_reset(
        &self,
        _request: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        Err(Status::unimplemented("stub only implements pinyin keystrokes"))
    }

    async fn speech_press(
        &self,
        _request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        Err(Status::unimplemented("stub only implements pinyin keystrokes"))
    }

    async fn speech_release(
        &self,
        _request: Request<SpeechReleaseRequest>,
    ) -> Result<Response<SpeechReleaseResponse>, Status> {
        Err(Status::unimplemented("stub only implements pinyin keystrokes"))
    }

    async fn speech_poll(
        &self,
        _request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, Status> {
        Err(Status::unimplemented("stub only implements pinyin keystrokes"))
    }

    async fn speech_ack(
        &self,
        _request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, Status> {
        Err(Status::unimplemented("stub only implements pinyin keystrokes"))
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
        _request: Request<pinshuo_proto::engine::SpeechLevelRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SpeechLevelResponse>, Status> {
        Err(Status::unimplemented("the test stub does not provide input level"))
    }

    async fn speech_cancel(
        &self,
        _request: Request<SpeechCancelRequest>,
    ) -> Result<Response<SpeechCancelResponse>, Status> {
        Err(Status::unimplemented("stub only implements pinyin keystrokes"))
    }
}

/// Starts a stub on any loopback TCP port, returning its address.
async fn serve_stub(stub: StubEngine) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub port");
    let port = listener.local_addr().expect("stub port address").port();
    tokio::spawn(async move {
        let incoming = TcpListenerStream::new(listener);
        let _ = Server::builder()
            .add_service(EngineServiceServer::new(stub))
            .serve_with_incoming(incoming)
            .await;
    });
    tcp_addr(port)
}

/// A stub service that can be shut down and restarted on the same port.
struct RunningStub {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl RunningStub {
    /// Requests shutdown and waits for it to finish (bounded). After shutdown the port can be reused.
    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("stub service should shut down within the bound")
            .expect("stub service task should not panic");
    }
}

/// Starts a stub on any loopback TCP port, returning the run handle and the port. The listener is handed straight to the service, so the port is never released and rebound.
async fn serve_stub_any(stub: StubEngine) -> (RunningStub, u16) {
    let listener = tokio::time::timeout(WAIT, TcpListener::bind("127.0.0.1:0"))
        .await
        .unwrap_or_else(|_| panic!("stub port could not be bound within {WAIT:?}"))
        .expect("bind stub port");
    let port = listener.local_addr().expect("stub port address").port();
    (spawn_stub(listener, stub), port)
}

/// Starts a stub on the given loopback TCP port (restart on the same port). Between the previous stub releasing the port and the rebind here, another connection in the same process
/// may happen to take the port (AddrInUse): only this one error is retried, up to the `WAIT` limit; other errors and timeouts fail at once.
async fn serve_stub_on(port: u16, stub: StubEngine) -> RunningStub {
    let deadline = Instant::now() + WAIT;
    let listener = loop {
        let bound = tokio::time::timeout(WAIT, TcpListener::bind(("127.0.0.1", port)))
            .await
            .unwrap_or_else(|_| panic!("stub port could not be bound within {WAIT:?}"));
        match bound {
            Ok(listener) => break listener,
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("failed to bind stub port: {error}"),
        }
    };
    spawn_stub(listener, stub)
}

/// Hands the bound listener to the stub service and returns the run handle.
fn spawn_stub(listener: TcpListener, stub: StubEngine) -> RunningStub {
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let incoming = TcpListenerStream::new(listener);
        let _ = Server::builder()
            .add_service(EngineServiceServer::new(stub))
            .serve_with_incoming_shutdown(incoming, async {
                let _ = stopped.await;
            })
            .await;
    });
    RunningStub {
        stop: Some(stop),
        task,
    }
}

// ---------------------------------------------------------------------------
// Config parsing
// ---------------------------------------------------------------------------

#[test]
fn example_config_parses_and_lists_every_tuning_key() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/gateway.example.toml");
    let text = std::fs::read_to_string(&path).expect("deploy/gateway.example.toml should exist");
    let config = GatewayConfig::load(&path).expect("example config should parse and pass validation");

    assert_eq!(
        config.gateway.listen,
        ListenAddress::Unix("/run/pinshuo/gateway.sock".into())
    );
    assert_eq!(config.backend.len(), 1);
    let backend = &config.backend[0];
    assert_eq!(backend.id, "doubao");
    assert_eq!(
        backend.address,
        BackendAddress::Tcp {
            host: "pinshuo-backend-doubao".to_string(),
            port: 50051,
        }
    );
    // The tuning values written in the example are the defaults in the code.
    assert_eq!(backend.request_timeout_ms, DEFAULT_REQUEST_TIMEOUT_MS);
    assert_eq!(backend.connect_timeout_ms, DEFAULT_CONNECT_TIMEOUT_MS);
    assert_eq!(backend.health_interval_ms, DEFAULT_HEALTH_INTERVAL_MS);
    assert_eq!(backend.retry_initial_ms, DEFAULT_RETRY_INITIAL_MS);
    assert_eq!(backend.retry_max_ms, DEFAULT_RETRY_MAX_MS);

    // Every tuning item must appear uncommented in the example, for easy viewing and editing.
    for key in [
        "request_timeout_ms",
        "connect_timeout_ms",
        "health_interval_ms",
        "retry_initial_ms",
        "retry_max_ms",
    ] {
        let prefix = format!("{key} = ");
        assert!(
            text.lines()
                .any(|line| line.trim_start().starts_with(&prefix)),
            "example config is missing the uncommented {key}"
        );
    }
}

#[test]
fn the_compose_config_declares_every_backend_as_a_local_container() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/gateway.toml");
    let config = GatewayConfig::load(&path).expect("deploy/gateway.toml should parse and pass validation");
    assert!(!config.backend.is_empty());
    for backend in &config.backend {
        assert_eq!(backend.hosting(), Hosting::Container, "backend {} should declare container", backend.id);
        assert_eq!(backend.location(), Location::Local, "backend {} unix address should be inferred as local", backend.id);
    }
}

#[test]
fn the_windows_config_keeps_the_lexicon_in_its_own_volume() {
    // deploy/windows/compose.yaml mounts the named volume `lexicon` at /var/lib/pinshuo/lexicon; the lexicon file must be inside it,
    // or it lands in the container's writable layer and is lost when the container is recreated (decision 0061 item 8).
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/windows/gateway.toml");
    let config = GatewayConfig::load(&path).expect("deploy/windows/gateway.toml should parse and pass validation");
    assert!(config.gateway.lexicon, "the Windows config should leave the personal lexicon on (the default)");
    let lexicon_path = config.gateway.lexicon_path.as_deref().expect("deploy/windows/gateway.toml should set lexicon_path");
    assert!(
        lexicon_path.starts_with("/var/lib/pinshuo/lexicon/"),
        "lexicon_path {lexicon_path} should be inside the lexicon volume mount /var/lib/pinshuo/lexicon"
    );
}

#[test]
fn defaults_apply_when_tuning_keys_are_omitted() {
    let text = "[gateway]\nlisten = \"unix:/run/pinshuo/gateway.sock\"\n\
                [[backend]]\nid = \"fake\"\naddress = \"tcp:127.0.0.1:50051\"\n";
    let config = GatewayConfig::from_toml_str(text).expect("a config with only required fields should pass");
    let backend = &config.backend[0];
    assert_eq!(backend.request_timeout_ms, 500);
    assert_eq!(backend.connect_timeout_ms, 1000);
    assert_eq!(backend.health_interval_ms, 1000);
    assert_eq!(backend.retry_initial_ms, 200);
    assert_eq!(backend.retry_max_ms, 5000);
    assert_eq!(
        config.gateway.listen,
        ListenAddress::Unix("/run/pinshuo/gateway.sock".into())
    );
}

#[test]
fn hosting_and_location_are_declared_or_inferred_from_the_address() {
    let gw = "[gateway]\nlisten = \"unix:/run/pinshuo-test/gateway.sock\"\n";
    let load = |backend: &str| {
        GatewayConfig::from_toml_str(&format!("{gw}[[backend]]\nid = \"a\"\n{backend}"))
            .expect("config should be valid")
            .backend
            .remove(0)
    };
    // Nothing written: hosting mode unknown; unix socket inferred as local.
    let bare = load("address = \"unix:/run/pinshuo/a.sock\"\n");
    assert_eq!((bare.hosting(), bare.location()), (Hosting::Unknown, Location::Local));
    // Loopback tcp and localhost are inferred as local.
    assert_eq!(load("address = \"tcp:127.0.0.1:1\"\n").location(), Location::Local);
    assert_eq!(load("address = \"tcp:[::1]:1\"\n").location(), Location::Local);
    assert_eq!(load("address = \"tcp:localhost:1\"\n").location(), Location::Local);
    // Container service names and LAN addresses: not guessed.
    assert_eq!(load("address = \"tcp:pinshuo-backend-doubao:50051\"\n").location(), Location::Unknown);
    assert_eq!(load("address = \"tcp:192.168.1.5:50051\"\n").location(), Location::Unknown);
    // Declarations take precedence over inference.
    let declared = load("address = \"tcp:pinshuo-backend-doubao:50051\"\nhosting = \"container\"\nlocation = \"local\"\n");
    assert_eq!((declared.hosting(), declared.location()), (Hosting::Container, Location::Local));
    let remote = load("address = \"tcp:asr.example.com:50051\"\nhosting = \"process\"\nlocation = \"remote\"\n");
    assert_eq!((remote.hosting(), remote.location()), (Hosting::Process, Location::Remote));

    // Invalid forms all report explicit errors.
    for (backend, expected) in [
        ("address = \"tcp:h:1\"\nhosting = \"vm\"\n", "vm"),
        ("address = \"tcp:h:1\"\nhosting = \"unknown\"\n", "unknown"),
        ("address = \"tcp:h:1\"\nlocation = \"cloud\"\n", "cloud"),
        ("address = \"unix:/run/pinshuo/a.sock\"\nlocation = \"remote\"\n", "backend[0].location"),
        ("address = \"tcp:127.0.0.1:1\"\nlocation = \"remote\"\n", "backend[0].location"),
    ] {
        let text = format!("{gw}[[backend]]\nid = \"a\"\n{backend}");
        match GatewayConfig::from_toml_str(&text) {
            Ok(_) => panic!("should have failed (expected to contain {expected:?}):\n{text}"),
            Err(err) => assert!(err.to_string().contains(expected), "error message should contain {expected:?}, actual: {err}"),
        }
    }
}

#[test]
fn invalid_configs_fail_with_explicit_errors() {
    let gw = "[gateway]\nlisten = \"unix:/run/pinshuo-test/gateway.sock\"\n";
    let backend = "[[backend]]\nid = \"a\"\naddress = \"tcp:127.0.0.1:50051\"\n";
    let cases: Vec<(String, &str)> = vec![
        // missing [gateway] table
        (backend.to_string(), "gateway"),
        // missing listen
        ("[gateway]\n".to_string(), "listen"),
        // listen address: unix must be an absolute path
        (
            format!("[gateway]\nlisten = \"unix:run/gw.sock\"\n{backend}"),
            "absolute path",
        ),
        // listen address: loopback only
        (
            format!("[gateway]\nlisten = \"tcp:0.0.0.0:50050\"\n{backend}"),
            "loopback",
        ),
        // listen address: unrecognized form
        (
            format!("[gateway]\nlisten = \"http://127.0.0.1:50050\"\n{backend}"),
            "invalid listen address",
        ),
        // backend address: unrecognized transport
        (
            format!("{gw}[[backend]]\nid = \"a\"\naddress = \"udp:127.0.0.1:1\"\n"),
            "invalid backend address",
        ),
        // backend address: tcp missing port
        (
            format!("{gw}[[backend]]\nid = \"a\"\naddress = \"tcp:localhost\"\n"),
            "invalid backend address",
        ),
        // backend address: port 0
        (
            format!("{gw}[[backend]]\nid = \"a\"\naddress = \"tcp:127.0.0.1:0\"\n"),
            "backend port must not be 0",
        ),
        // backend missing address
        (format!("{gw}[[backend]]\nid = \"a\"\n"), "address"),
        // duplicate backend id
        (format!("{gw}{backend}{backend}"), "duplicate backend id"),
        // empty backend id
        (
            format!("{gw}[[backend]]\nid = \"\"\naddress = \"tcp:127.0.0.1:50051\"\n"),
            "backend[0].id",
        ),
        // backend id contains a space
        (
            format!("{gw}[[backend]]\nid = \"a b\"\naddress = \"tcp:127.0.0.1:50051\"\n"),
            "backend[0].id",
        ),
        // no backends
        (gw.to_string(), "at least one backend must be registered"),
        // timeout is 0
        (
            format!("{gw}{backend}request_timeout_ms = 0\n"),
            "request_timeout_ms",
        ),
        // over the limit
        (
            format!("{gw}{backend}health_interval_ms = 3600001\n"),
            "health_interval_ms",
        ),
        // a misspelled field name is not ignored
        (
            format!("{gw}{backend}requst_timeout_ms = 100\n"),
            "requst_timeout_ms",
        ),
        // retry minimum greater than maximum
        (
            format!("{gw}{backend}retry_initial_ms = 500\nretry_max_ms = 100\n"),
            "retry_initial_ms",
        ),
    ];

    for (text, expected) in &cases {
        match GatewayConfig::from_toml_str(text) {
            Ok(_) => panic!("should have failed (expected to contain {expected:?}), but the config passed validation:\n{text}"),
            Err(err) => assert!(
                err.to_string().contains(expected),
                "error message should contain {expected:?}, actual: {err}\nconfig:\n{text}"
            ),
        }
    }
}

#[test]
fn missing_config_file_is_a_read_error() {
    match GatewayConfig::load(Path::new("/nonexistent-pinshuo-test/gateway.toml")) {
        Ok(_) => panic!("a missing config file should not pass"),
        Err(err) => assert!(
            matches!(err, ConfigError::Read { .. }),
            "should be a read error, actual: {err}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Capability discovery and routing
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_backend_declaring_two_capabilities_routes_both() {
    let (_fake, address) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", address)]).await;

    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.state, ServiceState::Available, "{capability}");
        assert_eq!(status.reason, StatusReason::None, "{capability}");
        assert_eq!(status.route.as_deref(), Some("doubao"), "{capability}");
        assert!(status.usable(), "{capability}");
    }

    let backend = snapshot.backend("doubao").expect("registry should contain doubao");
    assert!(backend.connected);
    assert_eq!(backend.engine_id.as_deref(), Some("fake"));
    assert_eq!(backend.protocol_version, Some(ENGINE_PROTOCOL_MAJOR));
    assert_eq!(
        backend.capabilities,
        vec![Capability::Pinyin, Capability::Speech]
    );
    // The declaration is kept in the registry for G2 and G3 to use.
    assert_eq!(backend.engine_exclusive, Some(true));

    for capability in [Capability::Pinyin, Capability::Speech] {
        let handle = gateway
            .backend_for(capability)
            .unwrap_or_else(|e| panic!("{capability} should get a handle: {e}"));
        assert_eq!(handle.id(), "doubao");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_backends_each_declaring_one_capability_route_separately() {
    let (_pinyin, pinyin_address) =
        start_fake_any(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    let (_speech, speech_address) =
        start_fake_any(fake_config(&[EngineCapability::Speech], FakeHealth::Ready)).await;
    let gateway = start_gateway(&[
        ("pinyin-engine", pinyin_address),
        ("speech-engine", speech_address),
    ])
    .await;

    let snapshot = gateway.snapshot();
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    let speech = status_of(&snapshot, Capability::Speech);
    assert_eq!(pinyin.state, ServiceState::Available);
    assert_eq!(pinyin.route.as_deref(), Some("pinyin-engine"));
    assert_eq!(speech.state, ServiceState::Available);
    assert_eq!(speech.route.as_deref(), Some("speech-engine"));

    // The handle really points to the matching backend: send one pinyin keystroke through it and get the reply from composition.
    let handle = gateway.backend_for(Capability::Pinyin).expect("pinyin should be available");
    assert_eq!(handle.id(), "pinyin-engine");
    let mut client = handle.client();
    let reply = call_bounded(&handle, client.pinyin_key(key_request(0x4E)))
        .await
        .expect("pinyin keystroke should return")
        .into_inner();
    match reply.outcome {
        Some(pinyin_key_response::Outcome::Result(result)) => {
            assert_eq!(result.code, PinyinCode::Composing as i32);
        }
        other => panic!("pinyin keystroke should return a result, actual: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_rejects_two_backends_declaring_the_same_capability() {
    let (_first, first) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    let (_second, second) =
        start_fake_any(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;

    // Startup waits for each backend's first attempt to finish; a test-side bound is set here, so a hanging startup fails instead of waiting forever.
    let started = tokio::time::timeout(
        WAIT,
        Gateway::start(gateway_config(&[("alpha", first), ("beta", second)], FAST)),
    )
    .await
    .unwrap_or_else(|_| panic!("Gateway startup did not complete within {WAIT:?} (scenario: two backends declare the same capability)"));
    match started {
        Ok(_) => panic!("both backends declare pinyin; startup should report a conflict and must not silently pick one"),
        Err(GatewayError::Conflict {
            capability,
            backends,
        }) => {
            assert_eq!(capability, Capability::Pinyin);
            assert!(
                backends.contains("alpha") && backends.contains("beta"),
                "the conflict message should list both backends: {backends}"
            );
        }
        Err(other) => panic!("should be a conflict error, actual: {other}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backend_declaring_a_newer_protocol_is_unavailable_with_reason() {
    let address = serve_stub(StubEngine {
        protocol_version: ENGINE_PROTOCOL_MAJOR + 1,
        capabilities: vec![EngineCapability::Pinyin],
        extra_annotations: Vec::new(),
        pinyin_delay: Duration::ZERO,
        control: StubControl::ready(),
    })
    .await;
    // Incompatibility does not block startup: the backend is only marked unavailable, with the reason stated.
    let gateway = start_gateway(&[("future", address)]).await;

    let snapshot = gateway.snapshot();
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::ProtocolMismatch);
    assert!(
        pinyin.detail.contains("major version 2"),
        "the reason should state the backend's protocol major version: {}",
        pinyin.detail
    );
    assert_eq!(pinyin.route, None);

    let backend = snapshot.backend("future").expect("registry should contain future");
    assert!(!backend.connected);
    assert_eq!(backend.protocol_version, Some(ENGINE_PROTOCOL_MAJOR + 1));
    assert!(matches!(
        gateway.backend_for(Capability::Pinyin),
        Err(GatewayError::Unavailable { .. })
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_features_revisions_and_vendor_annotations_are_ignored() {
    let address = serve_stub(StubEngine {
        extra_annotations: vec![
            // features not registered under the project's reserved domain, known features with an unrecognized revision number, vendor extensions, and keys without a prefix.
            ("feature.pinshuo.dev/telepathy", "1"),
            ("feature.pinshuo.dev/candidate-depth", "99"),
            ("vendor.example.com/tuning", "fast"),
            ("no-prefix", "x"),
        ],
        ..stub_with(StubControl::ready())
    })
    .await;
    let gateway = start_gateway(&[("lenient", address)]).await;

    let snapshot = gateway.snapshot();
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Available, "{}", pinyin.detail);
    assert!(gateway.backend_for(Capability::Pinyin).is_ok());

    let backend = snapshot.backend("lenient").expect("registry should contain lenient");
    assert!(backend.connected);
    assert_eq!(backend.protocol_version, Some(ENGINE_PROTOCOL_MAJOR));
    assert_eq!(backend.capabilities, vec![Capability::Pinyin]);
    // The declaration is kept verbatim in the registry, including keys the Gateway does not recognize, for troubleshooting.
    assert_eq!(backend.annotations.get("vendor.example.com/tuning").map(String::as_str), Some("fast"));
    assert_eq!(backend.annotations.get("feature.pinshuo.dev/candidate-depth").map(String::as_str), Some("99"));
    assert!(backend.annotations.contains_key("no-prefix"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_registry_keeps_the_declared_version_labels_and_features() {
    let (_fake, address) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", address)]).await;

    let snapshot = gateway.snapshot();
    let backend = snapshot.backend("doubao").expect("registry should contain doubao");
    assert!(backend.engine_version.as_deref().is_some_and(|v| !v.is_empty()), "the backend's version should be recorded");
    assert_eq!(backend.protocol_minor, Some(pinshuo_proto::ENGINE_PROTOCOL_MINOR));
    assert_eq!(backend.labels.get("pinshuo.dev/kind").map(String::as_str), Some("fake"));
    assert_eq!(backend.annotations.get("feature.pinshuo.dev/pinyin").map(String::as_str), Some("1"));
    assert_eq!(backend.annotations.get("feature.pinshuo.dev/exclusive").map(String::as_str), Some("1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resource_usage_reaches_the_client_status_only_when_declared() {
    const MIB: u64 = 1024 * 1024;
    let declared = FakeConfig {
        resource_usage: Some(pinshuo_backend_fake::FakeResources {
            memory_bytes: 64 * MIB + 12_345,
            memory_limit_bytes: 512 * MIB,
            pids: 4,
            disk_bytes: 8 * MIB,
        }),
        ..fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)
    };
    let (_with, with_address) = start_fake_any(declared).await;
    let (_without, without_address) =
        start_fake_any(fake_config(&[EngineCapability::Speech], FakeHealth::Ready)).await;
    let gateway = start_gateway(&[("with", with_address), ("without", without_address)]).await;

    // Readings only appear after the first health check (every 50 milliseconds); memory is rounded to 1 MiB, and CPU needs a window, so it is not required yet.
    let snapshot = wait_for(&gateway, "backends declaring resource-usage include resource usage", |snapshot| {
        snapshot.backend("with").is_some_and(|b| b.resources.is_some())
    })
    .await;
    let resources = snapshot.backend("with").unwrap().resources.clone().unwrap();
    assert_eq!(resources.memory_bytes, Some(64 * MIB), "memory rounded to MiB");
    assert_eq!(resources.memory_limit_bytes, 512 * MIB);
    assert_eq!(resources.pids, 4);
    assert_eq!(resources.disk_bytes, Some(8 * MIB));
    assert_eq!(resources.cpu_percent, None, "just connected, no window yet to compute CPU");

    let proto = snapshot.backend("with").unwrap().to_client_proto();
    let sent = proto.resources.expect("client protocol carries resources");
    assert!(sent.has_memory && sent.has_disk && !sent.has_cpu);
    assert_eq!((sent.memory_bytes, sent.disk_bytes), (64 * MIB, 8 * MIB));

    // Backends that declare no features carry none, even if the health check has fields, which are ignored.
    let without = snapshot.backend("without").unwrap();
    assert!(without.resources.is_none());
    assert!(without.to_client_proto().resources.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_traffic_is_measured_by_the_gateway_and_reaches_the_client_status() {
    let (_fake, address) =
        start_fake_any(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    let (_idle, idle_address) =
        start_fake_any(fake_config(&[EngineCapability::Speech], FakeHealth::Ready)).await;
    let gateway = start_gateway(&[("busy", address), ("idle", idle_address)]).await;

    // No statistics before any call: do not report 0, do not reserve a slot.
    let snapshot = gateway.snapshot();
    assert!(snapshot.backend("busy").unwrap().traffic.is_none());

    let handle = gateway.backend_for(Capability::Pinyin).expect("pinyin should be available");
    for _ in 0..6 {
        let mut client = handle.client();
        call_bounded_units(&handle, 1, client.pinyin_key(key_request(0x4E)))
            .await
            .expect("pinyin keystroke should return");
    }

    // Statistics are published only every 5 seconds; wait for the publication that carries all 6 calls (a mid-way publication may be partial). The backend declares no features: the data is measured by the Gateway itself.
    let snapshot = wait_for(&gateway, "backends with calls include call statistics", |snapshot| {
        snapshot.backend("busy").is_some_and(|b| b.traffic.as_ref().is_some_and(|t| t.total == 6))
    })
    .await;
    let traffic = snapshot.backend("busy").unwrap().traffic.clone().unwrap();
    assert_eq!((traffic.requests, traffic.errors, traffic.timeouts, traffic.abandoned), (6, 0, 0, 0));
    assert_eq!(traffic.total, 6);
    assert_eq!(traffic.in_flight, 0);
    assert!(traffic.rate_tenths > 0, "6 calls should yield a throughput greater than 0");
    assert!(traffic.latency_ms.is_some_and(|(p50, p95)| p50 <= p95));
    assert!(traffic.per_key_micros.is_some(), "pinyin keystrokes sent via call_units should yield a per-key time");
    assert_eq!(traffic.speech_segments, 0);

    let sent = snapshot.backend("busy").unwrap().to_client_proto().traffic.expect("client protocol carries traffic");
    assert_eq!((sent.requests, sent.total_requests), (6, 6));
    assert!(sent.has_latency && sent.latency_p50_ms <= sent.latency_p95_ms);

    // Backends never called are not included.
    let idle = snapshot.backend("idle").unwrap();
    assert!(idle.traffic.is_none() && idle.to_client_proto().traffic.is_none());
}

// ---------------------------------------------------------------------------
// Health and degradation
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_health_is_reflected_in_both_capabilities() {
    let (_fake, address) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Unavailable,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", address)]).await;

    let snapshot = wait_for(
        &gateway,
        "both capabilities unavailable when health is unavailable",
        |s| {
            s.capabilities
                .iter()
                .all(|c| c.state == ServiceState::Unavailable)
        },
    )
    .await;
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.reason, StatusReason::Failed, "{capability}");
        assert!(
            status.detail.contains("test-injected"),
            "{capability}:{}",
            status.detail
        );
        assert!(!status.usable());
    }
    // The transport is up; the engine just reports unavailable: no handle can be obtained.
    assert!(snapshot.backend("doubao").expect("has doubao").connected);
    assert!(matches!(
        gateway.backend_for(Capability::Speech),
        Err(GatewayError::Unavailable { .. })
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn degraded_health_keeps_the_capability_usable() {
    let (_fake, address) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin],
        FakeHealth::Degraded,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", address)]).await;

    let snapshot = wait_for(&gateway, "pinyin degraded", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Degraded
    })
    .await;
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.reason, StatusReason::SlowResponse);
    assert!(pinyin.usable(), "degraded but still usable");
    assert!(gateway.backend_for(Capability::Pinyin).is_ok());
}

// ---------------------------------------------------------------------------
// Timeouts
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_with_a_slow_backend_times_out_and_still_starts() {
    let (_slow, address) = start_fake_any(slow_fake_config(
        &[EngineCapability::Pinyin],
        Duration::from_millis(1500),
    ))
    .await;

    let started = Instant::now();
    let gateway = start_gateway(&[("slow", address)]).await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "startup must not wait forever because a backend is slow: took {:?}",
        started.elapsed()
    );

    let snapshot = gateway.snapshot();
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::Timeout);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_backend_after_restart_times_out_mid_session() {
    let (fast, port) =
        start_fake_any_port(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    let gateway = start_gateway(&[("doubao", tcp_addr(port))]).await;
    wait_for(&gateway, "first usable", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;

    shutdown_fake(fast, "fast fake backend").await;
    // The same port is switched to a backend whose responses exceed the timeout: every later request times out and must not wait forever.
    let slow = start_fake_tcp(
        port,
        slow_fake_config(&[EngineCapability::Pinyin], Duration::from_millis(1500)),
    )
    .await;

    let snapshot = wait_for(&gateway, "slow backend causes timeout", |s| {
        status_of(s, Capability::Pinyin).reason == StatusReason::Timeout
    })
    .await;
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
    shutdown_fake(slow, "slow fake backend").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_out_call_marks_the_capability_unavailable() {
    let address = serve_stub(StubEngine {
        protocol_version: ENGINE_PROTOCOL_MAJOR,
        capabilities: vec![EngineCapability::Pinyin],
        extra_annotations: Vec::new(),
        pinyin_delay: Duration::from_secs(2),
        control: StubControl::ready(),
    })
    .await;
    // Reconnect wait is set long enough: after a call times out, the capability should stay unavailable rather than reconnecting straight back to usable.
    let gateway = start_gateway_timed(
        &[("stub", address)],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 1500,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );

    let handle = gateway.backend_for(Capability::Pinyin).expect("pinyin should be available");
    let mut client = handle.client();
    let started = Instant::now();
    let result = call_bounded(&handle, client.pinyin_key(key_request(0x4E))).await;
    assert!(
        matches!(result, Err(CallError::Timeout { .. })),
        "slow call should time out, actual: {result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "timeout should return near the configured limit, not wait for the backend's 2 seconds: took {:?}",
        started.elapsed()
    );

    let pinyin = gateway.capability(Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::Timeout);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
}

// ---------------------------------------------------------------------------
// Fault injection and disconnection
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failure_after_n_calls_marks_unavailable_and_stays_up() {
    // The count covers all RPCs: the 1st GetCapabilities, the 2nd GetHealth at startup and the 3rd periodic check succeed,
    // every call after that returns UNAVAILABLE. The health check interval is set long so the first observation after startup is normal.
    let config = FakeConfig {
        faults: Faults {
            fail_after_calls: Some(3),
            ..Faults::default()
        },
        ..fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        )
    };
    let (_fake, address) = start_fake_any(config).await;
    let gateway = start_gateway_timed(
        &[("flaky", address)],
        Timing {
            health_interval_ms: 300,
            retry_initial_ms: 50,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available,
        "first 3 calls succeed, should be usable after startup"
    );

    let snapshot = wait_for(&gateway, "unavailable after the 4th call fails", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Unavailable)
    })
    .await;
    for capability in [Capability::Pinyin, Capability::Speech] {
        assert_eq!(
            status_of(&snapshot, capability).reason,
            StatusReason::Unreachable,
            "{capability}"
        );
    }
    // Later reconnects all fail; the status stays unavailable and the Gateway does not crash.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Unavailable
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_marks_unavailable_and_recovers_when_backend_returns() {
    let (first, port) = start_fake_any_port(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", tcp_addr(port))]).await;
    wait_for(&gateway, "first usable", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;

    shutdown_fake(first, "fake backend (simulated disconnect)").await;
    let down = wait_for(&gateway, "both capabilities unavailable after disconnect", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Unavailable)
    })
    .await;
    for capability in [Capability::Pinyin, Capability::Speech] {
        assert_eq!(
            status_of(&down, capability).reason,
            StatusReason::Unreachable,
            "{capability}"
        );
    }
    assert!(!down.backend("doubao").expect("has doubao").connected);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());

    // Backend returns to the same address: the Gateway reconnects automatically, rediscovers capabilities, and is usable again.
    let second = start_fake_tcp(
        port,
        fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        ),
    )
    .await;
    let back = wait_for(&gateway, "both capabilities usable after backend recovers", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;
    assert_eq!(
        status_of(&back, Capability::Pinyin).route.as_deref(),
        Some("doubao")
    );

    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("pinyin should get a handle after recovery");
    let mut client = handle.client();
    let reply = call_bounded(&handle, client.pinyin_key(key_request(0x4E)))
        .await
        .expect("call after recovery should succeed")
        .into_inner();
    assert!(reply.outcome.is_some(), "should get a pinyin reply after recovery");
    shutdown_fake(second, "fake backend after recovery").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backend_absent_at_startup_still_starts_and_recovers() {
    // At startup nobody listens on this port: the port is only reserved (bound, not listening), so connections are refused.
    let reserved = reserve_port();
    let port = reserved.port();
    let gateway = start_gateway(&[("late", tcp_addr(port))]).await;

    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.state, ServiceState::Unavailable, "{capability}");
        assert_eq!(status.reason, StatusReason::Unreachable, "{capability}");
        assert!(!status.usable());
    }
    assert!(!snapshot.backend("late").expect("has late").connected);

    // Recovers automatically once the backend comes online.
    let port = reserved.release();
    let fake = start_fake_tcp(
        port,
        fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        ),
    )
    .await;
    wait_for(&gateway, "both capabilities usable once the backend is online", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;
    assert!(gateway.backend_for(Capability::Speech).is_ok());
    shutdown_fake(fake, "fake backend").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conflict_appearing_at_runtime_blocks_both_backends() {
    let (_alpha, alpha) =
        start_fake_any(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    // beta is offline at startup (port only reserved, not listening), so there is no conflict and alpha routes normally.
    let beta_reserved = reserve_port();
    let beta_port = beta_reserved.port();
    let gateway = start_gateway(&[("alpha", alpha), ("beta", tcp_addr(beta_port))]).await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin)
            .route
            .as_deref(),
        Some("alpha")
    );

    // beta also declares pinyin once online: neither routes; nothing is silently chosen.
    let beta_port = beta_reserved.release();
    let beta = start_fake_tcp(
        beta_port,
        fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready),
    )
    .await;
    let snapshot = wait_for(&gateway, "pinyin conflict appears at runtime", |s| {
        status_of(s, Capability::Pinyin).reason == StatusReason::Conflict
    })
    .await;
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.route, None);
    assert!(pinyin.detail.contains("alpha") && pinyin.detail.contains("beta"));
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
    shutdown_fake(beta, "beta").await;
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unix_socket_backend_is_discovered() {
    let dir = tempfile::tempdir().expect("create temp directory");
    let socket = dir.path().join("fake.sock");
    let server = start_fake_bounded(
        FakeListen::Unix(socket.clone()),
        fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        ),
    )
    .await;

    let gateway = start_gateway(&[("sensevoice", format!("unix:{}", socket.display()))]).await;
    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.state, ServiceState::Available, "{capability}");
        assert_eq!(status.route.as_deref(), Some("sensevoice"), "{capability}");
    }
    shutdown_fake(server, "unix socket fake backend").await;
}

// ---------------------------------------------------------------------------
// Runtime health changes, transport errors during calls, and the connection generation of handles
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_health_changes_move_the_capability_state_with_reasons() {
    // Health state switches at runtime: the periodic check should change the capability status, with its reason, within the bound; no call failure is produced.
    let control = StubControl::ready();
    let address = serve_stub(stub_with(control.clone())).await;
    let gateway = start_gateway(&[("stub", address)]).await;
    wait_for(&gateway, "initially usable", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;

    control.set_health(
        HealthState::Degraded,
        HealthReason::SlowResponse,
        "test-injected: degraded",
    );
    let degraded = wait_for(&gateway, "degraded after periodic check", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Degraded
    })
    .await;
    let pinyin = status_of(&degraded, Capability::Pinyin);
    assert_eq!(pinyin.reason, StatusReason::SlowResponse);
    assert!(pinyin.detail.contains("test-injected: degraded"), "{}", pinyin.detail);
    assert!(pinyin.usable(), "degraded but still usable");
    assert!(gateway.backend_for(Capability::Pinyin).is_ok());

    control.set_health(
        HealthState::Unavailable,
        HealthReason::Failed,
        "test-injected: unavailable",
    );
    let down = wait_for(&gateway, "unavailable after periodic check", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Unavailable
    })
    .await;
    let pinyin = status_of(&down, Capability::Pinyin);
    assert_eq!(pinyin.reason, StatusReason::Failed);
    assert!(
        pinyin.detail.contains("test-injected: unavailable"),
        "{}",
        pinyin.detail
    );
    assert!(!pinyin.usable());
    assert!(
        down.backend("stub").expect("has stub").connected,
        "a health change is not a disconnect: the transport is still up"
    );
    assert!(gateway.backend_for(Capability::Pinyin).is_err());

    control.set_health(HealthState::Ready, HealthReason::None, "");
    let back = wait_for(&gateway, "usable again after switching back to ready", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;
    assert_eq!(
        status_of(&back, Capability::Pinyin).reason,
        StatusReason::None
    );
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("pinyin should get a handle after recovery");
    let mut client = handle.client();
    call_bounded(&handle, client.pinyin_key(key_request(0x4E)))
        .await
        .expect("call after recovery should succeed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_error_on_a_call_marks_unreachable_at_once() {
    let (fake, port) =
        start_fake_any_port(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    // The periodic check interval is set to 60 seconds: status changes can only come from the handle call itself, not be found first by the periodic check.
    let gateway = start_gateway_timed(
        &[("doubao", tcp_addr(port))],
        Timing {
            health_interval_ms: 60_000,
            retry_initial_ms: 50,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );

    let handle = gateway.backend_for(Capability::Pinyin).expect("pinyin should be available");
    let mut client = handle.client();
    shutdown_fake(fake, "fake backend (disconnected before the handle call)").await;

    let result = call_bounded(&handle, client.pinyin_key(key_request(0x4E))).await;
    assert!(
        matches!(
            result,
            Err(CallError::Status { ref backend, code: tonic::Code::Unavailable }) if backend == "doubao"
        ),
        "transport error should return Status(UNAVAILABLE), actual: {result:?}"
    );

    // The capability is already unavailable when the call returns, the reason being unreachable; no need to wait for the periodic check.
    let pinyin = gateway.capability(Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::Unreachable);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_handle_failure_does_not_touch_the_reconnected_backend() {
    let (first, port) = start_fake_any_port(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    // Reconnect wait is set to 1 second: after the old handle creates a failure, if the new connection were wrongly marked, the status would stay unavailable and the assertion catches it.
    let gateway = start_gateway_timed(
        &[("doubao", tcp_addr(port))],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 1000,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    wait_for(&gateway, "all usable at first", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;
    // Handle created on the first-generation connection.
    let stale = gateway
        .backend_for(Capability::Pinyin)
        .expect("pinyin should get a first-generation handle");

    shutdown_fake(first, "first-generation fake backend").await;
    wait_for(&gateway, "all unavailable after disconnect", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Unavailable)
    })
    .await;
    let second = start_fake_tcp(
        port,
        fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        ),
    )
    .await;
    wait_for(&gateway, "all usable after reconnect (second-generation connection)", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;

    // The old handle creates one transport failure on the second-generation connection. It belongs only to the first generation and must not mark the second generation unavailable.
    let result = call_bounded(&stale, async {
        Err::<(), Status>(Status::unavailable("test-injected: old handle transport failure"))
    })
    .await;
    assert!(
        matches!(result, Err(CallError::Status { .. })),
        "old handle's call should return an error, actual: {result:?}"
    );

    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.state, ServiceState::Available, "{capability}");
        assert_eq!(status.reason, StatusReason::None, "{capability}");
        assert_eq!(status.route.as_deref(), Some("doubao"), "{capability}");
    }
    assert!(snapshot.backend("doubao").expect("has doubao").connected);

    // After a short wait (longer than several health check intervals), the new connection is still usable and the new handle can be called normally.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("new connection should get a handle");
    let mut client = handle.client();
    call_bounded(&handle, client.pinyin_key(key_request(0x4E)))
        .await
        .expect("call on new connection should succeed");
    shutdown_fake(second, "second-generation fake backend").await;
}

/// Asynchronously waits for the condition to hold, at most `WAIT`.
async fn wait_until(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "not met within {WAIT:?}: {what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failure_reported_during_an_inflight_health_check_leaves_no_wake_behind() {
    // A health check is in progress; the old handle reports one transport failure; this health check then fails and the monitor loop exits.
    // The wake-up signal left by this path must not make the next connection's health check exit at once, or there would be one extra reconnect.
    //
    // Timing does not rely on sleeping: the health check in progress is held before the test-controlled gate and released by the test. The request timeout is set to 5 seconds,
    // far larger than the time taken by the steps in between, so the gate does not end early due to a timeout.
    let control = StubControl::ready();
    let (first, port) = serve_stub_any(stub_with(control.clone())).await;
    let gateway = start_gateway_timed(
        &[("stub", tcp_addr(port))],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 200,
            request_timeout_ms: 5000,
        },
    )
    .await;
    wait_for(&gateway, "first usable", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("pinyin should get a handle");

    // The next health check is held before the gate. Only after it actually reaches the gate is the transport failure reported from the handle.
    control.hold_next_health();
    wait_until("health check is held before the gate", || control.held_health()).await;
    let result = call_bounded(&handle, async {
        Err::<(), Status>(Status::unavailable("test-injected: handle during health check"))
    })
    .await;
    assert!(
        matches!(result, Err(CallError::Status { .. })),
        "handle call should return an error, actual: {result:?}"
    );
    let pinyin = gateway.capability(Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::Unreachable);

    // Released: the health check in progress returns failure, the monitor loop exits, then reconnects (second-generation connection).
    control.fail_next_health();
    control.release_held_health();
    wait_until("second-generation connection has discovered capabilities", || {
        control.capability_calls() >= 2
    })
    .await;
    wait_for(&gateway, "usable after reconnect", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;

    // The second-generation connection's health checks should keep going. If a leftover wake-up makes it reconnect again, the capability discovery count will exceed 2.
    let health_before = control.health_calls();
    wait_until("second-generation health checks keep running", || {
        control.health_calls() >= health_before + 3
    })
    .await;
    assert_eq!(
        control.capability_calls(),
        2,
        "a leftover wake-up should not make the new connection reconnect again"
    );
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );
    first.stop().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_failure_during_an_outage_does_not_disturb_the_next_connection() {
    // During the disconnect, the old handle reports a failure again. This failure should not leave a wake-up signal on the next connection,
    // otherwise the new connection's health check would exit at once and reconnect again.
    let first_control = StubControl::ready();
    let (first, port) = serve_stub_any(stub_with(first_control)).await;
    let gateway = start_gateway_timed(
        &[("stub", tcp_addr(port))],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 200,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    wait_for(&gateway, "first usable", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("pinyin should get a handle");

    first.stop().await;
    wait_for(&gateway, "unreachable after disconnect", |s| {
        status_of(s, Capability::Pinyin).reason == StatusReason::Unreachable
    })
    .await;
    let _ = call_bounded(&handle, async {
        Err::<(), Status>(Status::unavailable("test-injected: old handle during disconnect"))
    })
    .await;

    let second_control = StubControl::ready();
    let second = serve_stub_on(port, stub_with(second_control.clone())).await;
    wait_for(&gateway, "usable once the backend is online", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;

    // Longer than several reconnect waits (200 milliseconds). With a leftover wake-up, the same connection would be discovered twice only.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        second_control.capability_calls(),
        1,
        "the same connection should not be rediscovered because of a leftover wake-up"
    );
    assert!(
        second_control.health_calls() >= 3,
        "health checks should keep running; actual {} times",
        second_control.health_calls()
    );
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );
    second.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnected_handle_timeout_keeps_the_unreachable_reason() {
    // After the disconnect, the old handle's call times out: the timeout must not rewrite the disconnect reason from "unreachable" to "timeout".
    let (fake, port) =
        start_fake_any_port(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    // Reconnect wait is set to 1 second: no fast reconnect during the disconnect; the status stays on the reason recorded at disconnect.
    let gateway = start_gateway_timed(
        &[("doubao", tcp_addr(port))],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 1000,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    wait_for(&gateway, "first usable", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("pinyin should get a handle");

    shutdown_fake(fake, "fake backend (simulated disconnect)").await;
    wait_for(&gateway, "unreachable after disconnect", |s| {
        status_of(s, Capability::Pinyin).reason == StatusReason::Unreachable
    })
    .await;

    // The old handle's request never returns; it only times out.
    let result = call_bounded(&handle, std::future::pending::<Result<(), Status>>()).await;
    assert!(
        matches!(result, Err(CallError::Timeout { .. })),
        "old handle's request should time out, actual: {result:?}"
    );
    let pinyin = gateway.capability(Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(
        pinyin.reason,
        StatusReason::Unreachable,
        "a timeout during disconnect must not rewrite the disconnect reason"
    );
}

#[test]
fn voice_postprocess_is_off_by_default_and_its_filler_rule_too() {
    // ADR 0060: the master switch is off, so the committed text is unchanged; spacing and numbers are on once the master is on; the filler rule stays off until asked for (owner decision, 2026-12-19).
    let text = "[gateway]\nlisten = \"unix:/run/pinshuo/gateway.sock\"\n\
                [[backend]]\nid = \"fake\"\naddress = \"tcp:127.0.0.1:50051\"\n";
    let config = GatewayConfig::from_toml_str(text).expect("a config without the post-processing keys should pass");
    assert!(!config.gateway.voice_postprocess);
    assert!(config.gateway.voice_postprocess_spacing);
    assert!(config.gateway.voice_postprocess_numbers);
    assert!(!config.gateway.voice_postprocess_fillers);
}

#[test]
fn voice_postprocess_sub_switches_can_be_turned_off_one_by_one() {
    let text = "[gateway]\nlisten = \"unix:/run/pinshuo/gateway.sock\"\n\
                voice_postprocess = true\nvoice_postprocess_numbers = false\n\
                [[backend]]\nid = \"fake\"\naddress = \"tcp:127.0.0.1:50051\"\n";
    let config = GatewayConfig::from_toml_str(text).expect("the post-processing keys should parse");
    assert!(config.gateway.voice_postprocess);
    assert!(config.gateway.voice_postprocess_spacing);
    assert!(!config.gateway.voice_postprocess_numbers);
    assert!(!config.gateway.voice_postprocess_fillers);
}
