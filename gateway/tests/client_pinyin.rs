//! Tests for the frontend gRPC service (ClientService): `cargo test -p pinshuo-gateway --test client_pinyin`.
//!
//! The backend is an in-process real gRPC fake backend (pinshuo-backend-fake); the frontend is the real Gateway frontend service,
//! clients connect over loopback TCP or a Unix socket and take the full gRPC path. Binary-level tests use
//! `CARGO_BIN_EXE_pinshuo-gateway` to start the real executable.
//!
//! Every wait has an upper bound (`WAIT`, or `bounded`, `wait_capability`, `wait_exit`); a timeout fails instead of hanging.
//! Assertions check concrete values.

use std::future::Future;
use std::net::{SocketAddr, TcpListener as StdListener};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeError, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen,
};
use pinshuo_gateway::{
    FrontendError, FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress,
};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, close_session_response, open_session_response, pinyin_key_response,
    pinyin_page_response, pinyin_reset_response, pinyin_select_response, session_event,
    speech_cancel_response, speech_press_response, speech_release_response, ClientErrorCode,
    CloseSessionRequest, GetCapabilitiesRequest, KeyEvent, Modifiers, OpenSessionRequest,
    PageDirection, PinyinEventsRequest, PinyinKeyRequest, PinyinOutcome, PinyinPageRequest,
    PinyinResetRequest, PinyinResult, PinyinSelectRequest, SessionEventsRequest, SpeechCancelRequest,
    SpeechPressRequest, SpeechReleaseRequest,
};
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::{
    pinyin_key_response as eng_key_response, pinyin_reset_response as eng_reset_response,
    pinyin_select_response as eng_select_response, CandidateList,
    GetCapabilitiesRequest as EngGetCapabilities,
    GetCapabilitiesResponse as EngGetCapabilitiesResponse, GetHealthRequest as EngGetHealth,
    GetHealthResponse as EngGetHealthResponse, HealthReason, HealthState as EngHealthState,
    PinyinCode, PinyinKeyRequest as EngKeyRequest, PinyinKeyResponse as EngKeyResponse,
    PinyinResetRequest as EngResetRequest, PinyinResetResponse as EngResetResponse,
    PinyinResult as EngPinyinResult, PinyinSelectRequest as EngSelectRequest,
    PinyinSelectResponse as EngSelectResponse, SpeechAckRequest, SpeechAckResponse,
    SpeechCancelRequest as EngSpeechCancel, SpeechCancelResponse as EngSpeechCancelResponse,
    SpeechPollRequest, SpeechPollResponse, SpeechPressRequest as EngSpeechPress,
    SpeechPressResponse as EngSpeechPressResponse, SpeechReleaseRequest as EngSpeechRelease,
    SpeechReleaseResponse as EngSpeechReleaseResponse,
};
use pinshuo_proto::Capability as EngineCapability;
#[allow(dead_code)]
mod common;
use common::reserve_port;

use tokio::net::{TcpListener, UnixStream};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;
use tonic::transport::{Channel, Endpoint};
use tonic::Request;
use tonic::Response;
use tonic::Streaming;
use tower::service_fn;

/// Upper bound for each wait.
const WAIT: Duration = Duration::from_secs(10);

const VK_BACK: u32 = 0x08;
const VK_ESC: u32 = 0x1B;
const VK_PRIOR: u32 = 0x21;
const VK_SPACE: u32 = 0x20;
const VK_NEXT: u32 = 0x22;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;

fn letter(c: char) -> u32 {
    c.to_ascii_uppercase() as u32
}

fn digit(n: u32) -> u32 {
    0x30 + n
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

/// Polls capability status until the condition is met, at most `WAIT`.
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
            "capability status not met within {WAIT:?}; last status {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// Configuration, backend and frontend startup
// ---------------------------------------------------------------------------

/// Test Gateway config. The health-check interval is given by the caller (50 ms for quick observation, 1000 ms is the production default).
fn gateway_config(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
) -> GatewayConfig {
    let mut text = String::from("[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n");
    for (id, address) in backends {
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"{address}\"\n\
             request_timeout_ms = {request_timeout_ms}\nconnect_timeout_ms = {request_timeout_ms}\n\
             health_interval_ms = {health_interval_ms}\nretry_initial_ms = 50\nretry_max_ms = 200\n"
        ));
    }
    GatewayConfig::from_toml_str(&text).expect("test config should be valid")
}

struct Frontend {
    server: FrontendServer,
    addr: SocketAddr,
}

/// Starts the Gateway and the frontend service on loopback TCP.
async fn start_frontend(backends: &[(&str, String)]) -> Frontend {
    start_frontend_timed(backends, 300).await
}

async fn start_frontend_timed(backends: &[(&str, String)], request_timeout_ms: u64) -> Frontend {
    start_frontend_with_health(backends, request_timeout_ms, 50).await
}

/// Starts the frontend service; the health-check interval is given by the caller.
async fn start_frontend_with_health(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
) -> Frontend {
    let gateway = bounded(
        "Gateway start",
        Gateway::start(gateway_config(
            backends,
            request_timeout_ms,
            health_interval_ms,
        )),
    )
    .await
    .expect("Gateway should start");
    let listener =
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
            .await
            .expect("frontend should be able to bind a loopback port");
    let addr = listener.local_addr().expect("TCP listener has an address");
    Frontend {
        server: listener.serve(Arc::new(gateway)),
        addr,
    }
}

/// Shuts down the frontend service, at most `WAIT`.
async fn shutdown_frontend(frontend: Frontend) {
    bounded("shut down frontend service", frontend.server.shutdown())
        .await
        .expect("frontend service should shut down cleanly");
}

async fn connect(addr: SocketAddr) -> Client {
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("endpoint address is valid");
    let channel = bounded("connect to frontend", endpoint.connect())
        .await
        .expect("frontend should be reachable");
    ClientServiceClient::new(channel)
}

/// Fake backend: declares the given capabilities, optional fault injection. Returns the address for Gateway registration.
async fn start_fake(
    capabilities: &[EngineCapability],
    faults: Faults,
    health: FakeHealth,
) -> (FakeServer, String) {
    let config = FakeConfig {
        capabilities: capabilities.to_vec(),
        health: HealthConfig {
            state: health,
            detail: "test-injected".to_string(),
        },
        faults,
        ..FakeConfig::default()
    };
    let server = bounded(
        "start fake backend",
        start_fake_listen(
            FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
            config,
        ),
    )
    .await;
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listener should return a tcp address");
    };
    (server, format!("tcp:127.0.0.1:{}", addr.port()))
}

async fn start_fake_listen(listen: FakeListen, config: FakeConfig) -> FakeServer {
    start_fake_server(listen, config)
        .await
        .expect("fake backend should start")
}

/// Starts a fake backend on a Unix socket path (the path must be absolute and must not exist). Returns the address for Gateway registration.
async fn start_fake_unix(path: &Path, capabilities: &[EngineCapability]) -> FakeServer {
    let config = FakeConfig {
        capabilities: capabilities.to_vec(),
        ..FakeConfig::default()
    };
    bounded(
        "start Unix fake backend",
        start_fake_listen(FakeListen::Unix(path.to_path_buf()), config),
    )
    .await
}

async fn start_fake_on(port: u16, capabilities: &[EngineCapability]) -> FakeServer {
    let config = FakeConfig {
        capabilities: capabilities.to_vec(),
        ..FakeConfig::default()
    };
    // Same-port restart: between the previous fake backend releasing the port and rebinding here, the port may not be reclaimed yet (AddrInUse).
    // Only this one error is retried, within the `WAIT` bound; other errors and timeouts fail immediately.
    let deadline = Instant::now() + WAIT;
    loop {
        let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], port)));
        match bounded("restart fake backend", start_fake_server(listen, config.clone())).await {
            Ok(server) => return server,
            Err(FakeError::Io(error))
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("fake backend should be able to restart: {error:?}"),
        }
    }
}

async fn shutdown_fake(fake: FakeServer) {
    bounded("shut down fake backend", fake.shutdown())
        .await
        .expect("fake backend should shut down cleanly");
}

fn both() -> [EngineCapability; 2] {
    [EngineCapability::Pinyin, EngineCapability::Speech]
}

/// A backend address with nobody listening. The Gateway registers it without failing to start; its capability status is unreachable.
fn dead_backend() -> String {
    // Not released after reserving: the port is bound but not listening, so connections are refused; other tests cannot get it either. Released when the test process ends.
    let reserved = reserve_port();
    let address = format!("tcp:127.0.0.1:{}", reserved.port());
    std::mem::forget(reserved);
    address
}

/// Allocates a loopback port that currently has no listener.
fn free_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .expect("allocate port")
        .local_addr()
        .expect("port address")
        .port()
}

// ---------------------------------------------------------------------------
// Client call helpers: keep business errors and transport errors apart
// ---------------------------------------------------------------------------

async fn open(client: &mut Client, frontend_id: &str) -> String {
    let response = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: frontend_id.to_string(),
        }),
    )
    .await
    .expect("OpenSession transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        open_session_response::Outcome::Result(result) => {
            assert_eq!(result.protocol_version, 1);
            result.session_id
        }
        open_session_response::Outcome::Error(error) => panic!("failed to open session: {error:?}"),
    }
}

async fn open_outcome(client: &mut Client, frontend_id: &str) -> Result<String, pb::ClientError> {
    let response = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: frontend_id.to_string(),
        }),
    )
    .await
    .expect("OpenSession transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        open_session_response::Outcome::Result(result) => Ok(result.session_id),
        open_session_response::Outcome::Error(error) => Err(error),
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
    .expect("CloseSession transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        close_session_response::Outcome::Result(()) => Ok(()),
        close_session_response::Outcome::Error(error) => Err(error),
    }
}

async fn key(
    client: &mut Client,
    session_id: &str,
    virtual_key: u32,
) -> Result<PinyinResult, pb::ClientError> {
    key_event(
        client,
        session_id,
        Some(KeyEvent {
            virtual_key,
            modifiers: None,
        }),
    )
    .await
}

async fn key_event(
    client: &mut Client,
    session_id: &str,
    key: Option<KeyEvent>,
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinKey",
        client.pinyin_key(PinyinKeyRequest {
            session_id: session_id.to_string(),
            key,
            ..Default::default()
        }),
    )
    .await
    .expect("PinyinKey transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        pinyin_key_response::Outcome::Result(result) => Ok(result),
        pinyin_key_response::Outcome::Error(error) => Err(error),
    }
}

async fn shifted_key(
    client: &mut Client,
    session_id: &str,
    virtual_key: u32,
) -> Result<PinyinResult, pb::ClientError> {
    key_event(
        client,
        session_id,
        Some(KeyEvent {
            virtual_key,
            modifiers: Some(Modifiers {
                shift: true,
                ..Modifiers::default()
            }),
        }),
    )
    .await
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
    .expect("PinyinPage transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        pinyin_page_response::Outcome::Page(page) => Ok(page),
        pinyin_page_response::Outcome::Error(error) => Err(error),
    }
}

async fn select(
    client: &mut Client,
    session_id: &str,
    index_in_page: u32,
    snapshot: u64,
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinSelect",
        client.pinyin_select(PinyinSelectRequest {
            session_id: session_id.to_string(),
            index_in_page,
            snapshot,
        }),
    )
    .await
    .expect("PinyinSelect transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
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
    .expect("PinyinReset transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        pinyin_reset_response::Outcome::Result(()) => Ok(()),
        pinyin_reset_response::Outcome::Error(error) => Err(error),
    }
}

async fn capabilities(client: &mut Client) -> Vec<pb::CapabilityStatus> {
    bounded(
        "GetCapabilities",
        client.get_capabilities(GetCapabilitiesRequest {}),
    )
    .await
    .expect("GetCapabilities should succeed")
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
        .expect("status for this capability should be present")
}

fn code(error: &pb::ClientError) -> ClientErrorCode {
    ClientErrorCode::try_from(error.code).expect("error code should be recognized")
}

fn assert_error(result: Result<impl std::fmt::Debug, pb::ClientError>, expected: ClientErrorCode) {
    match result {
        Err(error) => assert_eq!(code(&error), expected, "error: {error:?}"),
        Ok(value) => panic!("expected {expected:?}, but succeeded: {value:?}"),
    }
}

/// Feeds the key sequence into the session one key at a time; each key must succeed. Returns the last result.
async fn type_keys(client: &mut Client, session_id: &str, keys: &[u32]) -> PinyinResult {
    let mut last = None;
    for &vk in keys {
        last = Some(key(client, session_id, vk).await.expect("key press should succeed"));
    }
    last.expect("at least one key press")
}

fn texts(page: &pb::CandidatePage) -> Vec<&str> {
    page.texts.iter().map(String::as_str).collect()
}

fn compose(keys: &str) -> Vec<u32> {
    keys.chars().map(letter).collect()
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

#[tokio::test]
async fn capabilities_report_both_usable_when_both_backends_are_ready() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;

    let status = wait_capability(&mut client, pb::Capability::Speech, |s| s.usable).await;
    assert_eq!(status.state, pb::ServiceState::Available as i32);
    let pinyin = capability_status(&mut client, pb::Capability::Pinyin).await;
    assert_eq!(pinyin.state, pb::ServiceState::Available as i32);
    assert!(pinyin.usable);
    assert_eq!(capabilities(&mut client).await.len(), 2);

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn pinyin_only_backend_reports_speech_not_configured() {
    let (fake, address) = start_fake(
        &[EngineCapability::Pinyin],
        Faults::default(),
        FakeHealth::Ready,
    )
    .await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;

    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let speech = capability_status(&mut client, pb::Capability::Speech).await;
    assert_eq!(speech.state, pb::ServiceState::Unavailable as i32);
    assert_eq!(speech.reason, pb::StatusReason::NotConfigured as i32);
    assert!(!speech.usable);

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// Pinyin: composition, paging, selection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pinyin_composes_pages_and_moves_highlight_across_pages() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    // "ni" has 14 candidates: 5 per page, 3 pages.
    let first = type_keys(&mut client, &session, &compose("ni")).await;
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    assert_eq!(first.preedit, "ni");
    assert_eq!(first.cursor, 2);
    let p = first.page.expect("composition should carry a candidate page");
    assert_eq!(p.page_index, 0);
    assert_eq!(p.page_count, 3);
    assert_eq!(p.page_size, 5);
    assert_eq!(p.total, 14);
    assert_eq!(texts(&p), ["你", "尼", "泥", "呢", "拟"]);
    assert_eq!(p.highlight_in_page, 0);

    // PgDn to the second page; the highlight lands on the first item of the second page.
    let second = key(&mut client, &session, VK_NEXT).await.expect("PgDn");
    let p = second.page.expect("candidate page");
    assert_eq!(p.page_index, 1);
    assert_eq!(texts(&p), ["逆", "倪", "腻", "匿", "溺"]);
    assert_eq!(p.highlight_in_page, 0);

    // PgDn again to the last page (4 candidates); another PgDn changes nothing.
    key(&mut client, &session, VK_NEXT).await.expect("PgDn");
    let last = key(&mut client, &session, VK_NEXT)
        .await
        .expect("after PgDn to the last page");
    let p = last.page.expect("candidate page");
    assert_eq!(p.page_index, 2);
    assert_eq!(texts(&p), ["妮", "昵", "霓", "怩"]);
    assert_eq!(p.highlight_in_page, 0);

    // PgUp up one page: first item of the second page (global index 5).
    let up_page = key(&mut client, &session, VK_PRIOR).await.expect("PgUp");
    let p = up_page.page.expect("candidate page");
    assert_eq!(p.page_index, 1);
    assert_eq!(p.highlight_in_page, 0);

    // PinyinPage previous page: first item of the first page (global index 0). Paging up again while already on the first page changes nothing.
    let back = page(&mut client, &session, PageDirection::Previous)
        .await
        .expect("PinyinPage previous page");
    assert_eq!(back.page_index, 0);
    assert_eq!(back.highlight_in_page, 0);
    let still_first = page(&mut client, &session, PageDirection::Previous)
        .await
        .expect("already on the first page; paging up again changes nothing");
    assert_eq!(still_first.page_index, 0);

    // Down five times to the first item of the second page (index 5), then one Up past the page top, landing on the last item of the first page (index 4).
    for _ in 0..5 {
        key(&mut client, &session, VK_DOWN).await.expect("Down");
    }
    let crossed = key(&mut client, &session, VK_UP)
        .await
        .expect("Up past the page top");
    let p = crossed.page.expect("candidate page");
    assert_eq!(p.page_index, 0);
    assert_eq!(p.highlight_in_page, 4);

    // Down two more: second item of the second page (index 6, "倪").
    key(&mut client, &session, VK_DOWN).await.expect("Down");
    let down = key(&mut client, &session, VK_DOWN).await.expect("Down");
    let p = down.page.expect("candidate page");
    assert_eq!(p.page_index, 1);
    assert_eq!(p.highlight_in_page, 1);

    // Space commits the highlighted item.
    let committed = key(&mut client, &session, VK_SPACE).await.expect("space");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert_eq!(committed.commit_text, "倪");
    assert_eq!(committed.preedit, "");
    assert!(committed.page.is_none());

    // Composition has ended; the candidate snapshot is stale.
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn digit_selects_row_on_page_and_empty_row_is_swallowed() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    // "shi" has 14 candidates; the third page has only 4, so row 5 is empty.
    type_keys(&mut client, &session, &compose("shi")).await;
    key(&mut client, &session, VK_NEXT).await.expect("PgDn");
    let third = key(&mut client, &session, VK_NEXT).await.expect("PgDn");
    assert_eq!(third.page.as_ref().expect("candidate page").page_index, 2);

    // Digits 0 and 6 to 9 are not handed to the engine; they go back to the app: composition unchanged.
    let unhandled = key(&mut client, &session, digit(0)).await.expect("digit 0");
    assert_eq!(unhandled.code, PinyinOutcome::Unhandled as i32);
    assert_eq!(unhandled.preedit, "shi");
    let unhandled = key(&mut client, &session, digit(7)).await.expect("digit 7");
    assert_eq!(unhandled.code, PinyinOutcome::Unhandled as i32);

    // Digit 5 lands on an empty row of the third page: swallowed, composition and page unchanged.
    let swallowed = key(&mut client, &session, digit(5)).await.expect("digit 5");
    assert_eq!(swallowed.code, PinyinOutcome::Composing as i32);
    assert_eq!(swallowed.preedit, "shi");
    let p = swallowed.page.expect("candidate page");
    assert_eq!(p.page_index, 2);
    assert_eq!(p.total, 14);

    // Digit 2 selects the second row of the third page: the third page is 势、释、使、施, so it is "释".
    let selected = key(&mut client, &session, digit(2)).await.expect("digit 2");
    assert_eq!(selected.code, PinyinOutcome::Committed as i32);
    assert_eq!(selected.commit_text, "释");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn shifted_keys_are_unhandled_and_leave_composition_alone() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    // With no composition, Shift+letter does not start one.
    let idle = shifted_key(&mut client, &session, letter('n'))
        .await
        .expect("Shift+N");
    assert_eq!(idle.code, PinyinOutcome::Unhandled as i32);
    assert_eq!(idle.preedit, "");

    type_keys(&mut client, &session, &compose("ni")).await;
    let ctrl = key_event(
        &mut client,
        &session,
        Some(KeyEvent {
            virtual_key: letter('h'),
            modifiers: Some(Modifiers {
                control: true,
                ..Modifiers::default()
            }),
        }),
    )
    .await
    .expect("Ctrl+H");
    assert_eq!(ctrl.code, PinyinOutcome::Unhandled as i32);
    assert_eq!(ctrl.preedit, "ni");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn partial_commit_leaves_remaining_pinyin_in_preedit() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    // "nihao": the whole-string candidates 你好、尼豪 come first; then the 14 candidates for the prefix "ni". The third item (index 2) is "你".
    let composing = type_keys(&mut client, &session, &compose("nihao")).await;
    assert_eq!(composing.preedit, "nihao");
    assert_eq!(composing.page.as_ref().expect("candidate page").total, 16);
    assert_eq!(
        texts(composing.page.as_ref().expect("candidate page"))[..2],
        ["你好", "尼豪"]
    );

    let partial = select(&mut client, &session, 2, 0).await.expect("select third item");
    assert_eq!(partial.code, PinyinOutcome::Committed as i32);
    assert_eq!(partial.commit_text, "你");
    assert_eq!(partial.preedit, "hao", "only ni was consumed; hao remains in the preedit");
    let p = partial.page.expect("remaining pinyin regenerates candidates");
    assert_eq!(p.total, 10);
    assert_eq!(p.texts.first().map(String::as_str), Some("好"));

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn backspace_and_escape_edit_and_cancel_the_composition() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    type_keys(&mut client, &session, &compose("ni")).await;
    let back = key(&mut client, &session, VK_BACK).await.expect("backspace");
    assert_eq!(back.code, PinyinOutcome::Composing as i32);
    assert_eq!(back.preedit, "n");

    let cancelled = key(&mut client, &session, VK_ESC).await.expect("Esc");
    assert_eq!(cancelled.code, PinyinOutcome::Cancelled as i32);
    assert_eq!(cancelled.preedit, "");
    assert!(cancelled.page.is_none());
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn select_checks_snapshot_and_page_bounds_and_reset_clears_composition() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    let composing = type_keys(&mut client, &session, &compose("ni")).await;
    let snapshot = composing.page.as_ref().expect("candidate page").snapshot;

    // Snapshot does not match the current one: stale.
    assert_error(
        select(&mut client, &session, 0, snapshot + 1000).await,
        ClientErrorCode::StaleCandidates,
    );
    // In-page index exceeds the 5 per page: invalid candidate.
    assert_error(
        select(&mut client, &session, 5, 0).await,
        ClientErrorCode::InvalidCandidate,
    );
    // Correct snapshot, choose the 5th item on the page (index 4), "拟".
    let chosen = select(&mut client, &session, 4, snapshot)
        .await
        .expect("select fifth item");
    assert_eq!(chosen.code, PinyinOutcome::Committed as i32);
    assert_eq!(chosen.commit_text, "拟");

    // Reset: composition cleared; later selections and paging are stale.
    type_keys(&mut client, &session, &compose("ni")).await;
    reset(&mut client, &session).await.expect("reset");
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let restarted = key(&mut client, &session, letter('n'))
        .await
        .expect("recompose after reset");
    assert_eq!(restarted.code, PinyinOutcome::Composing as i32);
    assert_eq!(restarted.preedit, "n");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// Request errors and unknown sessions
// ---------------------------------------------------------------------------

#[tokio::test]
async fn invalid_requests_and_unknown_sessions_return_client_errors() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    assert_error(
        open_outcome(&mut client, "").await,
        ClientErrorCode::InvalidRequest,
    );
    assert_error(
        open_outcome(&mut client, &"x".repeat(65)).await,
        ClientErrorCode::InvalidRequest,
    );

    let session = open(&mut client, "test-frontend").await;
    assert_error(
        key(&mut client, "", letter('n')).await,
        ClientErrorCode::InvalidRequest,
    );
    assert_error(
        key_event(&mut client, &session, None).await,
        ClientErrorCode::InvalidRequest,
    );
    assert_error(
        key(&mut client, &session, 0).await,
        ClientErrorCode::InvalidRequest,
    );
    assert_error(
        key(&mut client, &session, 255).await,
        ClientErrorCode::InvalidRequest,
    );

    // With a composition, an unspecified paging direction is a request error.
    type_keys(&mut client, &session, &compose("ni")).await;
    assert_error(
        page(&mut client, &session, PageDirection::Unspecified).await,
        ClientErrorCode::InvalidRequest,
    );
    reset(&mut client, &session).await.expect("reset");

    let unknown = "0123456789abcdef0123456789abcdef";
    assert_error(
        key(&mut client, unknown, letter('n')).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        page(&mut client, unknown, PageDirection::Next).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        select(&mut client, unknown, 0, 0).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        reset(&mut client, unknown).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        close(&mut client, unknown).await,
        ClientErrorCode::UnknownSession,
    );

    // Closing again after close, and key presses after close, are unknown session.
    close(&mut client, &session).await.expect("first close");
    assert_error(
        close(&mut client, &session).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        key(&mut client, &session, letter('n')).await,
        ClientErrorCode::UnknownSession,
    );

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// Session isolation, close and disconnect
// ---------------------------------------------------------------------------

#[tokio::test]
async fn second_session_is_busy_while_first_composes_and_proceeds_after_close() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let a = open(&mut client, "frontend-a").await;
    let b = open(&mut client, "frontend-b").await;
    assert_ne!(a, b, "session ids should differ");

    type_keys(&mut client, &a, &compose("ni")).await;
    // B's letter keys need the engine, but the engine is held by A.
    assert_error(
        key(&mut client, &b, letter('h')).await,
        ClientErrorCode::EngineBusy,
    );
    // A's composition is unaffected.
    let still = page(&mut client, &a, PageDirection::Next)
        .await
        .expect("A paging");
    assert_eq!(still.page_index, 1);

    // After A ends its composition, B can start.
    key(&mut client, &a, VK_ESC).await.expect("A cancel");
    let b_now = key(&mut client, &b, letter('h')).await.expect("B start composing");
    assert_eq!(b_now.code, PinyinOutcome::Composing as i32);
    assert_eq!(b_now.preedit, "h");

    close(&mut client, &a).await.expect("close A");
    close(&mut client, &b).await.expect("close B");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn close_session_releases_the_engine_for_other_sessions() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let a = open(&mut client, "frontend-a").await;
    let b = open(&mut client, "frontend-b").await;
    type_keys(&mut client, &a, &compose("ni")).await;
    assert_error(
        key(&mut client, &b, letter('n')).await,
        ClientErrorCode::EngineBusy,
    );

    // Closing A releases its composition on the engine; B can use the engine immediately.
    close(&mut client, &a).await.expect("close A");
    let b_now = key(&mut client, &b, letter('n')).await.expect("B use the engine");
    assert_eq!(b_now.code, PinyinOutcome::Composing as i32);

    close(&mut client, &b).await.expect("close B");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn dropping_the_frontend_connection_releases_its_sessions() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut observer = connect(frontend.addr).await;
    wait_capability(&mut observer, pb::Capability::Pinyin, |s| s.usable).await;

    // The first connection opens a session and holds the engine, then disconnects (without closing the session).
    {
        let mut owner = connect(frontend.addr).await;
        let session = open(&mut owner, "owner").await;
        type_keys(&mut owner, &session, &compose("ni")).await;
        let probe = open(&mut observer, "probe").await;
        assert_error(
            key(&mut observer, &probe, letter('n')).await,
            ClientErrorCode::EngineBusy,
        );
    }

    // After the connection drops, the session is released and the engine is usable. The wait is bounded.
    let deadline = Instant::now() + WAIT;
    loop {
        let probe = open(&mut observer, "probe").await;
        match key(&mut observer, &probe, letter('n')).await {
            Ok(result) => {
                assert_eq!(result.code, PinyinOutcome::Composing as i32);
                break;
            }
            Err(error) => {
                assert_eq!(
                    code(&error),
                    ClientErrorCode::EngineBusy,
                    "only temporary busy is allowed: {error:?}"
                );
            }
        }
        assert!(Instant::now() < deadline, "engine not released within {WAIT:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn shutdown_releases_sessions_and_ends_their_event_streams() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address.clone())]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "frontend-a").await;
    type_keys(&mut client, &session, &compose("ni")).await;
    let mut events = subscribe(&mut client, &session).await;
    // Read the two status events sent when the stream opens first.
    next_event(&mut events).await;
    next_event(&mut events).await;

    shutdown_frontend(frontend).await;
    // After close the event stream ends: no more messages.
    assert!(
        next_message(&mut events).await.is_none(),
        "event stream should end after close"
    );

    // The engine has been reset: a new frontend connected to the same fake backend can compose directly.
    let second = start_frontend(&[("fake", address)]).await;
    let mut client2 = connect(second.addr).await;
    wait_capability(&mut client2, pb::Capability::Pinyin, |s| s.usable).await;
    let session2 = open(&mut client2, "frontend-b").await;
    let fresh = key(&mut client2, &session2, letter('n'))
        .await
        .expect("engine should have been released");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);

    shutdown_frontend(second).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// Capability unavailable, degradation and timeouts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unavailable_backend_is_reported_and_keys_are_rejected() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Unavailable).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;

    let status = wait_capability(&mut client, pb::Capability::Pinyin, |s| {
        s.state == pb::ServiceState::Unavailable as i32
    })
    .await;
    assert!(!status.usable);
    assert_eq!(status.reason, pb::StatusReason::Failed as i32);

    let session = open(&mut client, "test-frontend").await;
    assert_error(
        key(&mut client, &session, letter('n')).await,
        ClientErrorCode::CapabilityUnavailable,
    );

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn degraded_backend_stays_usable() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Degraded).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;

    let status = wait_capability(&mut client, pb::Capability::Pinyin, |s| {
        s.state == pb::ServiceState::Degraded as i32
    })
    .await;
    assert!(status.usable, "still usable while degraded");
    assert_eq!(status.reason, pb::StatusReason::SlowResponse as i32);

    let session = open(&mut client, "test-frontend").await;
    let result = key(&mut client, &session, letter('n'))
        .await
        .expect("can still compose while degraded");
    assert_eq!(result.code, PinyinOutcome::Composing as i32);

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn slow_backend_times_out_and_keys_are_rejected() {
    // Each RPC of the fake backend waits 1 second and the request timeout is 200 ms: the health check times out, pinyin is unavailable.
    let faults = Faults {
        delay: Duration::from_secs(1),
        ..Faults::default()
    };
    let (fake, address) = start_fake(&both(), faults, FakeHealth::Ready).await;
    let frontend = start_frontend_timed(&[("fake", address)], 200).await;
    let mut client = connect(frontend.addr).await;

    let status = wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    assert_eq!(status.state, pb::ServiceState::Unavailable as i32);

    let session = open(&mut client, "test-frontend").await;
    assert_error(
        key(&mut client, &session, letter('n')).await,
        ClientErrorCode::CapabilityUnavailable,
    );

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn backend_restart_mid_composition_drops_it_and_recovers() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = address
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .expect("fake backend port");
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;
    next_event(&mut events).await;
    next_event(&mut events).await;
    type_keys(&mut client, &session, &compose("ni")).await;

    // Backend stopped: the event stream pushes pinyin unavailable; the composition fails on the next call and is discarded.
    shutdown_fake(fake).await;
    let unusable = wait_event_status(&mut events, pb::Capability::Pinyin, |s| !s.usable).await;
    assert_eq!(unusable.state, pb::ServiceState::Unavailable as i32);

    // The composition was already discarded when unavailability was observed (without waiting for the frontend's next call), so paging sees no candidates.
    // This used to assert CAPABILITY_UNAVAILABLE, the behaviour of lazy discard; it was replaced by the G2 fix.
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    // Subsequent paging is also stale candidates, not a continuation of the old composition.
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );

    // Backend restarted on the same port: capability recovers, and the session can compose again (the engine is reset first).
    let restarted = start_fake_on(port, &both()).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("compose after recovery");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(fresh.preedit, "n");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

// ---------------------------------------------------------------------------
// Interruption and reconnection: composition discard and notification (G2 fixes lazy discard)
// ---------------------------------------------------------------------------

fn port_of(address: &str) -> u16 {
    address
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .expect("fake backend port")
}

/// Reader side of the pinyin event stream (PinyinEvents), separate from the speech SessionEvents. Each event's sequence number must start at 1 and increase by one.
struct PinyinStream {
    stream: Streaming<pb::PinyinEvent>,
    last_seq: u64,
}

async fn subscribe_pinyin(client: &mut Client, session_id: &str) -> PinyinStream {
    let stream = bounded(
        "PinyinEvents",
        client.pinyin_events(PinyinEventsRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("PinyinEvents should start")
    .into_inner();
    PinyinStream {
        stream,
        last_seq: 0,
    }
}

async fn next_pinyin_event(events: &mut PinyinStream) -> pb::PinyinEvent {
    let event = bounded("read pinyin event", events.stream.message())
        .await
        .expect("pinyin event stream should not fail")
        .expect("pinyin event stream should not end early");
    assert_eq!(event.seq, events.last_seq + 1, "event sequence numbers must start at 1 and be consecutive");
    events.last_seq = event.seq;
    event
}

/// Waits for a pinyin composition-discard event and returns the error it carries. Other pinyin events received meanwhile (candidate updates) are skipped. At most `WAIT`.
async fn wait_composition_lost(events: &mut PinyinStream) -> pb::ClientError {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "no pinyin composition-discard event received within {WAIT:?}");
        if let Some(pb::pinyin_event::Event::CompositionLost(error)) = next_pinyin_event(events).await.event {
            return error;
        }
    }
}

/// The backend stops; after the Gateway observes unavailability, it restarts on the same port before the frontend's next call and recovers.
/// The frontend makes no calls in the meantime. Returns the new fake backend.
async fn restart_unseen_by_frontend(
    client: &mut Client,
    fake: FakeServer,
    port: u16,
) -> FakeServer {
    shutdown_fake(fake).await;
    wait_capability(client, pb::Capability::Pinyin, |s| !s.usable).await;
    let restarted = start_fake_on(port, &both()).await;
    wait_capability(client, pb::Capability::Pinyin, |s| s.usable).await;
    restarted
}

#[tokio::test]
async fn backend_down_drops_composition_and_event_stream_tells_the_frontend() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;
    next_event(&mut events).await;
    next_event(&mut events).await;
    let mut pinyin = subscribe_pinyin(&mut client, &session).await;
    type_keys(&mut client, &session, &compose("ni")).await;

    // Backend stopped: the composition is discarded once unavailability is observed, and the frontend is told via the pinyin event stream, without waiting for the frontend's next call.
    shutdown_fake(fake).await;
    wait_event_status(&mut events, pb::Capability::Pinyin, |s| !s.usable).await;
    let error = wait_composition_lost(&mut pinyin).await;
    assert_eq!(code(&error), ClientErrorCode::CapabilityUnavailable);

    // During the outage: keys do not produce a new (ghost) composition; paging returns stale candidates.
    assert_error(
        key(&mut client, &session, letter('a')).await,
        ClientErrorCode::CapabilityUnavailable,
    );
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );

    // Backend recovered: the session starts from an empty composition; the event already told the frontend, so key results do not repeat it.
    let restarted = start_fake_on(port, &both()).await;
    wait_event_status(&mut events, pb::Capability::Pinyin, |s| s.usable).await;
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("compose after recovery");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(fresh.preedit, "n");
    assert!(
        !fresh.composition_lost,
        "event already delivered; the key result should not report composition loss again"
    );

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

#[tokio::test]
async fn backend_restart_before_next_call_drops_composition_and_reports_it_once() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // The frontend does not subscribe to the event stream: composition loss can only be learned from the next key result.
    let session = open(&mut client, "test-frontend").await;
    type_keys(&mut client, &session, &compose("ni")).await;

    let restarted = restart_unseen_by_frontend(&mut client, fake, port).await;

    // First call after reconnecting: the connection has changed generation, the old composition is discarded, and paging does not continue on the old composition.
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    // Composition loss is reported once with the next key result: space does not commit the old composition and hands the key back to the app as unhandled.
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("space should succeed");
    assert_eq!(space.code, PinyinOutcome::Unhandled as i32);
    assert!(space.composition_lost, "composition loss should be reported with the next key result");
    assert_eq!(space.preedit, "");
    assert!(space.page.is_none());
    // Reported only once: later results no longer carry it, and the session can keep being used.
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("compose after recovery");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(fresh.preedit, "n");
    assert!(!fresh.composition_lost, "composition loss is reported only once");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

#[tokio::test]
async fn frontend_reset_consumes_the_lost_notice() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    type_keys(&mut client, &session, &compose("ni")).await;
    let restarted = restart_unseen_by_frontend(&mut client, fake, port).await;

    // The frontend reset explicitly: it has already cleared the preedit, so later results must not report composition loss.
    reset(&mut client, &session).await.expect("reset");
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("space should succeed");
    assert_eq!(space.code, PinyinOutcome::Unhandled as i32);
    assert!(!space.composition_lost, "composition loss should not be reported after reset");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

// ---------------------------------------------------------------------------
// Silent restart: the backend restarts between two frontend calls and the Gateway observes no disconnect (third G2 fix)
// ---------------------------------------------------------------------------

/// The backend stops and restarts on the same port immediately. No waiting for the Gateway to observe a disconnect in between: the restart is faster than the health-check period.
async fn restart_immediately(fake: FakeServer, port: u16) -> FakeServer {
    shutdown_fake(fake).await;
    start_fake_on(port, &both()).await
}

/// Composition "ni"; then the backend restarts between two frontend calls. The frontend makes no calls in the meantime.
/// Returns the frontend, client, session and the restarted fake backend.
async fn compose_then_restart_silently(health_ms: u64) -> (Frontend, Client, String, FakeServer) {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend_with_health(&[("fake", address)], 300, health_ms).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;
    type_keys(&mut client, &session, &compose("ni")).await;
    let restarted = restart_immediately(fake, port).await;
    // The backend is back online. If the Gateway observed unavailability during the restart gap, wait for it to recover; if not, this is satisfied immediately.
    // Later key results are decided only by the composition-discard rules, no longer affected by the transient unavailability during the restart gap.
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    (frontend, client, session, restarted)
}

/// The first call after a silent restart is paging: it does not continue on the old composition; composition loss is reported with the next key result.
async fn silent_restart_then_page(health_ms: u64) {
    let (frontend, mut client, session, restarted) = compose_then_restart_silently(health_ms).await;
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("space should succeed");
    assert_eq!(
        space.code,
        PinyinOutcome::Unhandled as i32,
        "old composition must not be committed"
    );
    assert!(space.composition_lost, "composition loss should be reported to the frontend");
    assert_eq!(space.preedit, "");
    assert!(space.page.is_none());
    // The session can keep being used; composition loss is reported only once.
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("compose after recovery");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(fresh.preedit, "n");
    assert!(!fresh.composition_lost, "composition loss is reported only once");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

/// The first call after a silent restart is space: the old composition is not committed; the key is handed back to the app as unhandled, and composition loss is reported.
async fn silent_restart_then_space(health_ms: u64) {
    let (frontend, mut client, session, restarted) = compose_then_restart_silently(health_ms).await;
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("space should succeed");
    assert_eq!(
        space.code,
        PinyinOutcome::Unhandled as i32,
        "old composition must not be committed"
    );
    assert!(space.composition_lost, "composition loss should be reported to the frontend");
    assert_eq!(space.preedit, "");
    assert!(space.page.is_none());
    // Subsequent paging has no candidates, not the old composition's candidates.
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("compose after recovery");
    assert_eq!(fresh.preedit, "n");
    assert!(!fresh.composition_lost, "composition loss is reported only once");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

/// The first call after a silent restart is a letter: the old composition "ni" is not extended (the preedit holds only the new letter); composition loss is reported with this result.
async fn silent_restart_then_letter(health_ms: u64) {
    let (frontend, mut client, session, restarted) = compose_then_restart_silently(health_ms).await;
    let fresh = key(&mut client, &session, letter('a'))
        .await
        .expect("letter should succeed");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(
        fresh.preedit, "a",
        "old composition ni must not be extended or silently replaced by a new composition"
    );
    assert!(fresh.composition_lost, "composition loss should be reported with this key result");
    let next = key(&mut client, &session, letter('i'))
        .await
        .expect("continue composing");
    assert_eq!(next.preedit, "ai");
    assert!(!next.composition_lost, "composition loss is reported only once");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

#[tokio::test]
async fn silent_restart_page_drops_composition_at_50ms() {
    silent_restart_then_page(50).await;
}

#[tokio::test]
async fn silent_restart_space_drops_composition_at_50ms() {
    silent_restart_then_space(50).await;
}

#[tokio::test]
async fn silent_restart_letter_drops_composition_at_50ms() {
    silent_restart_then_letter(50).await;
}

#[tokio::test]
async fn silent_restart_page_drops_composition_at_1000ms() {
    silent_restart_then_page(1000).await;
}

#[tokio::test]
async fn silent_restart_space_drops_composition_at_1000ms() {
    silent_restart_then_space(1000).await;
}

#[tokio::test]
async fn silent_restart_letter_drops_composition_at_1000ms() {
    silent_restart_then_letter(1000).await;
}

/// Silent backend restart on a Unix socket: likewise discards the composition and notifies the frontend (the connector counts Unix addresses the same way).
#[tokio::test]
async fn silent_restart_over_unix_socket_drops_composition() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("backend.sock");
    let fake = start_fake_unix(&path, &both()).await;
    let frontend = start_frontend(&[("fake", format!("unix:{}", path.display()))]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    type_keys(&mut client, &session, &compose("ni")).await;
    shutdown_fake(fake).await;
    let restarted = start_fake_unix(&path, &both()).await;

    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("space should succeed");
    assert_eq!(
        space.code,
        PinyinOutcome::Unhandled as i32,
        "old composition must not be committed"
    );
    assert!(space.composition_lost, "composition loss should be reported to the frontend");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

/// A frontend that subscribes to the event stream and makes no calls still learns of it: after a silent backend restart, the next health check rebuilds the connection over the current channel,
/// the connection counter changes, and the pinyin event stream pushes `composition_lost`. The wait is bounded.
#[tokio::test]
async fn silent_restart_is_announced_on_the_event_stream_without_a_call() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend_with_health(&[("fake", address)], 300, 50).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut pinyin = subscribe_pinyin(&mut client, &session).await;
    type_keys(&mut client, &session, &compose("ni")).await;

    let restarted = restart_immediately(fake, port).await;
    // The frontend makes no calls; it only waits for the event.
    let error = wait_composition_lost(&mut pinyin).await;
    assert_eq!(code(&error), ClientErrorCode::CapabilityUnavailable);

    // The event has already notified. After pinyin capability recovers, press keys: later key results do not repeat the composition-loss notice.
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("compose after recovery");
    assert_eq!(fresh.preedit, "n");
    assert!(
        !fresh.composition_lost,
        "event already delivered; the key result should not report composition loss again"
    );

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

/// The pinyin event stream is separate from the speech SessionEvents: only the pinyin stream is opened, with no speech stream, and composition-discard events are still delivered.
#[tokio::test]
async fn pinyin_event_stream_alone_carries_composition_lost() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut pinyin = subscribe_pinyin(&mut client, &session).await;
    type_keys(&mut client, &session, &compose("ni")).await;

    shutdown_fake(fake).await;
    let event = next_pinyin_event(&mut pinyin).await;
    assert_eq!(event.seq, 1);
    let Some(pb::pinyin_event::Event::CompositionLost(error)) = event.event else {
        panic!("expected composition discard: {event:?}");
    };
    assert_eq!(code(&error), ClientErrorCode::CapabilityUnavailable);

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
}

#[tokio::test]
async fn pinyin_event_stream_for_an_unknown_session_reports_it_and_ends() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    let mut stream = bounded(
        "PinyinEvents",
        client.pinyin_events(PinyinEventsRequest {
            session_id: "no-such-session".to_string(),
        }),
    )
    .await
    .expect("stream should start")
    .into_inner();
    let event = bounded("read", stream.message())
        .await
        .expect("should not fail")
        .expect("should have one error event");
    let Some(pb::pinyin_event::Event::Error(error)) = event.event else {
        panic!("expected error: {event:?}");
    };
    assert_eq!(code(&error), ClientErrorCode::UnknownSession);
    assert!(bounded("read", stream.message()).await.expect("should not fail").is_none());
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// Normal use does not discard by mistake: consecutive keys and paging across several health-check periods
// ---------------------------------------------------------------------------

/// No event may be received within `window`. The window is bounded; any cached event inside the window is also detected.
async fn assert_no_events(events: &mut EventStream, window: Duration) {
    match tokio::time::timeout(window, events.stream.message()).await {
        Err(_) => {}
        Ok(Ok(Some(event))) => panic!("in normal use the event stream should have no events, got seq={}", event.seq),
        Ok(Ok(None)) => panic!("the event stream should not end in normal use"),
        Ok(Err(status)) => panic!("event stream should not fail: {status}"),
    }
}

/// Normal consecutive keys and paging, with several health-check periods in between: the composition is always kept, no loss is reported, and the event stream stays quiet.
async fn normal_use_keeps_composition(health_ms: u64) {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend_with_health(&[("fake", address)], 300, health_ms).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;
    next_event(&mut events).await;
    next_event(&mut events).await;

    let first = type_keys(&mut client, &session, &compose("ni")).await;
    assert_eq!(first.preedit, "ni");
    assert!(!first.composition_lost);
    let total = first.page.as_ref().expect("has candidates").total;

    // Pause for more than one health-check period between steps, so the health-check loop also runs.
    let rounds = if health_ms >= 1000 { 2 } else { 8 };
    let pause = Duration::from_millis(health_ms + 30);
    for round in 0..rounds {
        tokio::time::sleep(pause).await;
        let candidates = page(&mut client, &session, PageDirection::Next)
            .await
            .unwrap_or_else(|e| panic!("page flip round {round} should succeed: {e:?}"));
        assert_eq!(candidates.total, total, "paging does not change the composition");
        let moved = key(&mut client, &session, VK_DOWN)
            .await
            .expect("move down should succeed");
        assert_eq!(moved.code, PinyinOutcome::Composing as i32);
        assert_eq!(moved.preedit, "ni", "composition is still ni");
        assert!(!moved.composition_lost, "normal use does not report composition loss");
    }

    tokio::time::sleep(pause).await;
    let committed = key(&mut client, &session, VK_SPACE)
        .await
        .expect("space should succeed");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert!(!committed.composition_lost);
    assert_no_events(&mut events, Duration::from_millis(100)).await;

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn normal_typing_and_paging_keeps_composition_at_50ms() {
    normal_use_keeps_composition(50).await;
}

#[tokio::test]
async fn normal_typing_and_paging_keeps_composition_at_1000ms() {
    normal_use_keeps_composition(1000).await;
}

// ---------------------------------------------------------------------------
// Speech RPC: not implemented in G2
// ---------------------------------------------------------------------------

/// Speech RPC has been implemented since G3 (full tests are in `client_voice.rs`). The G2 UNIMPLEMENTED stub has been replaced:
/// here we check real behaviour: an unknown session and an empty session id return business errors (ClientError), not gRPC status.
#[tokio::test]
async fn speech_rpcs_reject_unknown_sessions_with_client_errors() {
    let frontend = start_frontend(&[("dead", dead_backend())]).await;
    let mut client = connect(frontend.addr).await;

    let press = bounded(
        "SpeechPress",
        client.speech_press(SpeechPressRequest { client_engines: Vec::new(),
            session_id: "x".into(),
            speech_engines: Vec::new(),
            field_kind: 0,
            translate: String::new(),
            continuous: false,
            client_audio: false,
        }),
    )
    .await
    .expect("speech RPC no longer returns a gRPC error")
    .into_inner();
    match press.outcome.expect("outcome should be present") {
        speech_press_response::Outcome::Error(error) => {
            assert_eq!(code(&error), ClientErrorCode::UnknownSession)
        }
        speech_press_response::Outcome::Result(()) => panic!("unknown session should not start speech"),
    }
    let release = bounded(
        "SpeechRelease",
        client.speech_release(SpeechReleaseRequest {
            session_id: "x".into(),
        }),
    )
    .await
    .expect("speech RPC no longer returns a gRPC error")
    .into_inner();
    match release.outcome.expect("outcome should be present") {
        speech_release_response::Outcome::Error(error) => {
            assert_eq!(code(&error), ClientErrorCode::UnknownSession)
        }
        speech_release_response::Outcome::Result(()) => panic!("unknown session should not release speech"),
    }
    let cancel = bounded(
        "SpeechCancel",
        client.speech_cancel(SpeechCancelRequest {
            session_id: "x".into(),
        }),
    )
    .await
    .expect("speech RPC no longer returns a gRPC error")
    .into_inner();
    match cancel.outcome.expect("outcome should be present") {
        speech_cancel_response::Outcome::Error(error) => {
            assert_eq!(code(&error), ClientErrorCode::UnknownSession)
        }
        speech_cancel_response::Outcome::Result(()) => panic!("cancel of an unknown session should not succeed"),
    }
    let empty = bounded(
        "SpeechPress empty session",
        client.speech_press(SpeechPressRequest { client_engines: Vec::new(),
            session_id: String::new(),
            speech_engines: Vec::new(),
            field_kind: 0,
            translate: String::new(),
            continuous: false,
            client_audio: false,
        }),
    )
    .await
    .expect("speech RPC no longer returns a gRPC error")
    .into_inner();
    match empty.outcome.expect("outcome should be present") {
        speech_press_response::Outcome::Error(error) => {
            assert_eq!(code(&error), ClientErrorCode::InvalidRequest)
        }
        speech_press_response::Outcome::Result(()) => panic!("empty session id should not start speech"),
    }

    shutdown_frontend(frontend).await;
}

// ---------------------------------------------------------------------------
// SessionEvents
// ---------------------------------------------------------------------------

/// Reader side of the event stream. Each event's sequence number must start at 1 and increase by one; checked by [`next_message`].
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
    .expect("SessionEvents should start")
    .into_inner();
    EventStream {
        stream,
        last_seq: 0,
    }
}

async fn next_message(events: &mut EventStream) -> Option<pb::SessionEvent> {
    let message = bounded("read event", events.stream.message())
        .await
        .expect("event stream should not fail");
    if let Some(event) = &message {
        assert_eq!(
            event.seq,
            events.last_seq + 1,
            "event sequence numbers must start at 1 and be consecutive"
        );
        events.last_seq = event.seq;
    }
    message
}

async fn next_event(events: &mut EventStream) -> pb::SessionEvent {
    next_message(events).await.expect("event stream should not end early")
}

/// Reads events until one capability's status meets the condition, and returns that status. Sequence continuity is checked by [`next_message`].
async fn wait_event_status(
    events: &mut EventStream,
    capability: pb::Capability,
    ready: impl Fn(&pb::CapabilityStatus) -> bool,
) -> pb::CapabilityStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(
            Instant::now() < deadline,
            "no status event meeting the condition received within {WAIT:?}"
        );
        let event = next_event(events).await;
        if let Some(session_event::Event::Status(status)) = &event.event {
            if status.capability == capability as i32 && ready(status) {
                return status.clone();
            }
        }
    }
}

#[tokio::test]
async fn session_events_push_initial_statuses_then_changes_with_contiguous_seq() {
    // The fake backend disconnects after 1.5 seconds: both capabilities then become unavailable, and the event stream should push the change.
    let faults = Faults {
        disconnect_after: Some(Duration::from_millis(1500)),
        ..Faults::default()
    };
    let (fake, address) = start_fake(&both(), faults, FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;

    // Full push when the stream opens: one entry each for pinyin and speech; seq starts at 1.
    let first = next_event(&mut events).await;
    let second = next_event(&mut events).await;
    assert_eq!(first.seq, 1);
    assert_eq!(second.seq, 2);
    let mut seen = Vec::new();
    for event in [&first, &second] {
        match &event.event {
            Some(session_event::Event::Status(status)) => seen.push(status.capability),
            other => panic!("status should be pushed when the stream opens, got {other:?}"),
        }
    }
    seen.sort_unstable();
    assert_eq!(
        seen,
        vec![pb::Capability::Pinyin as i32, pb::Capability::Speech as i32]
    );

    // Afterwards only changes are pushed: after the disconnect pinyin becomes unavailable, and sequence numbers keep increasing consecutively.
    let pinyin = wait_event_status(&mut events, pb::Capability::Pinyin, |s| !s.usable).await;
    assert_eq!(pinyin.state, pb::ServiceState::Unavailable as i32);

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn session_events_for_unknown_session_is_one_error_then_end() {
    let frontend = start_frontend(&[("dead", dead_backend())]).await;
    let mut client = connect(frontend.addr).await;

    let mut events = subscribe(&mut client, "0123456789abcdef0123456789abcdef").await;
    let only = next_event(&mut events).await;
    assert_eq!(only.seq, 1);
    match only.event {
        Some(session_event::Event::SpeechError(error)) => {
            assert_eq!(code(&error), ClientErrorCode::UnknownSession);
        }
        other => panic!("should push speech_error for UNKNOWN_SESSION, got {other:?}"),
    }
    assert!(
        next_message(&mut events).await.is_none(),
        "event stream should end afterwards"
    );

    shutdown_frontend(frontend).await;
}

#[tokio::test]
async fn session_events_end_when_the_session_is_closed() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;
    next_event(&mut events).await;
    next_event(&mut events).await;

    close(&mut client, &session).await.expect("close session");
    assert!(
        next_message(&mut events).await.is_none(),
        "event stream should end after the session is closed"
    );

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// Transport: Unix socket and listen errors
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unix_socket_is_owner_only_and_serves_requests() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("gateway.sock");
    let listener = FrontendListener::bind(&ListenAddress::Unix(path.clone()))
        .await
        .expect("bind Unix socket");
    assert_eq!(listener.socket_path(), Some(path.as_path()));

    let gateway = bounded(
        "Gateway start",
        Gateway::start(gateway_config(&[("dead", dead_backend())], 300, 50)),
    )
    .await
    .expect("Gateway should start");
    let server = listener.serve(Arc::new(gateway));

    let mode = std::fs::metadata(&path)
        .expect("socket file")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "socket should be accessible only to this user");

    let connect_path = path.clone();
    let channel = bounded(
        "connect to Unix socket",
        Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(
            move |_: tonic::codegen::http::Uri| {
                let connect_path = connect_path.clone();
                async move { UnixStream::connect(connect_path).await.map(TokioIo::new) }
            },
        )),
    )
    .await
    .expect("should be able to connect via the Unix socket");
    let mut client = ClientServiceClient::new(channel);

    let response = bounded(
        "GetCapabilities",
        client.get_capabilities(GetCapabilitiesRequest {}),
    )
    .await
    .expect("GetCapabilities should succeed")
    .into_inner();
    assert_eq!(response.protocol_version, 1);
    assert_eq!(response.capabilities.len(), 2, "one entry per capability");
    assert!(
        response.capabilities.iter().all(|s| !s.usable),
        "both unavailable when no backend is registered"
    );

    bounded("shutdown", server.shutdown())
        .await
        .expect("shutdown should succeed");
    assert!(!path.exists(), "socket file should be removed after shutdown");
}

#[tokio::test]
async fn listen_errors_are_reported_without_changing_the_address() {
    // Port already occupied.
    let occupied = TcpListener::bind("127.0.0.1:0").await.expect("occupy port");
    let taken = occupied.local_addr().expect("address");
    let err = FrontendListener::bind(&ListenAddress::Tcp(taken))
        .await
        .err()
        .expect("binding an occupied port should fail");
    assert!(
        matches!(err, FrontendError::AddressInUse { .. }),
        "got {err:?}"
    );

    // Unix socket path already exists: not overwritten, and not deleted.
    let dir = tempfile::tempdir().expect("temp dir");
    let existing = dir.path().join("exists.sock");
    std::fs::write(&existing, b"keep").expect("placeholder file");
    let err = FrontendListener::bind(&ListenAddress::Unix(existing.clone()))
        .await
        .err()
        .expect("binding an existing file should fail");
    assert!(
        matches!(err, FrontendError::SocketPathExists { .. }),
        "got {err:?}"
    );
    assert_eq!(std::fs::read(&existing).expect("original file still exists"), b"keep");

    // A socket somebody listens on is left alone; once nobody does (the process was killed before deleting it), it is replaced.
    let socket = dir.path().join("left.sock");
    let live = std::os::unix::net::UnixListener::bind(&socket).expect("live socket");
    let err = FrontendListener::bind(&ListenAddress::Unix(socket.clone()))
        .await
        .err()
        .expect("binding a live socket should fail");
    assert!(
        matches!(err, FrontendError::SocketPathExists { .. }),
        "got {err:?}"
    );
    drop(live);
    assert!(socket.exists(), "dropping a std listener leaves the file behind");
    FrontendListener::bind(&ListenAddress::Unix(socket))
        .await
        .expect("a leftover socket is replaced");

    // Parent directory does not exist.
    let missing = dir.path().join("no-such-dir").join("gw.sock");
    let err = FrontendListener::bind(&ListenAddress::Unix(missing))
        .await
        .err()
        .expect("binding with a missing parent directory should fail");
    assert!(
        matches!(err, FrontendError::SocketParentMissing { .. }),
        "got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Binary: the real executable
// ---------------------------------------------------------------------------

fn write_config(dir: &Path, listen: &str) -> PathBuf {
    let path = dir.join("gateway.toml");
    let dead = dead_backend();
    let text = format!(
        "[gateway]\nlisten = \"{listen}\"\nlexicon_path = \"off\"\n\n[[backend]]\nid = \"dead\"\naddress = \"{dead}\"\n"
    );
    std::fs::write(&path, text).expect("write config");
    path
}

/// Guard for a child process: when it leaves scope, kills it if it is still running, and reaps it.
/// The failure path (panic, assertion failure) also does not leave a hung Gateway process behind.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        // SIGKILL already sent; only reap it. Reaping is bounded, so it will not hang here.
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if !matches!(self.0.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl std::ops::Deref for ChildGuard {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

fn spawn_gateway(config: &Path) -> ChildGuard {
    ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_pinshuo-gateway"))
            .arg("--config")
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start pinshuo-gateway"),
    )
}

/// Same as `spawn_gateway`, but the child process ignores SIGINT from the start, matching the disposition inherited from background jobs (`cmd &`).
/// The Gateway must take over Ctrl-C after the socket appears and before any SIGINT, otherwise the signal is silently dropped and the process does not exit.
fn spawn_gateway_inheriting_ignored_sigint(config: &Path) -> ChildGuard {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(env!("CARGO_BIN_EXE_pinshuo-gateway"));
    command
        .arg("--config")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: pre_exec only calls signal(2) between fork and exec, and it is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            if libc::signal(libc::SIGINT, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    ChildGuard(command.spawn().expect("start pinshuo-gateway"))
}

/// Waits for the child process to exit, at most `WAIT`. On timeout, kills it and fails.
fn wait_exit(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(status) = child.try_wait().expect("query child process status") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("child process did not exit within {WAIT:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn binary_exits_zero_on_sigint_and_removes_its_socket() {
    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("gw.sock");
    let config = write_config(dir.path(), &format!("unix:{}", socket.display()));
    let mut child = spawn_gateway_inheriting_ignored_sigint(&config);

    // Wait for the socket to appear, meaning the frontend is listening.
    let deadline = Instant::now() + WAIT;
    while !socket.exists() {
        if let Some(status) = child.try_wait().expect("query child process status") {
            panic!("child process exited early: {status}");
        }
        assert!(Instant::now() < deadline, "socket did not appear within {WAIT:?}");
        std::thread::sleep(Duration::from_millis(20));
    }

    // SIGINT is equivalent to Ctrl-C: exits normally and deletes the socket file.
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0, "send SIGINT");
    let status = wait_exit(&mut child);
    assert_eq!(status.code(), Some(0), "exit code should be 0 after Ctrl-C");
    assert!(!socket.exists(), "socket file should be removed after exit");
}

#[test]
fn binary_exits_one_when_the_listen_address_is_occupied() {
    let occupied = StdListener::bind("127.0.0.1:0").expect("occupy port");
    let port = occupied.local_addr().expect("address").port();
    let dir = tempfile::tempdir().expect("temp dir");
    let config = write_config(dir.path(), &format!("tcp:127.0.0.1:{port}"));

    let mut child = spawn_gateway(&config);
    let status = wait_exit(&mut child);
    assert_eq!(status.code(), Some(1), "exit code should be 1 when listening fails");
    drop(occupied);
}

#[test]
fn binary_exits_two_on_a_non_loopback_listen_address() {
    let dir = tempfile::tempdir().expect("temp dir");
    let config = write_config(dir.path(), &format!("tcp:0.0.0.0:{}", free_port()));

    let mut child = spawn_gateway(&config);
    let status = wait_exit(&mut child);
    assert_eq!(
        status.code(),
        Some(2),
        "non-loopback address should be rejected at config time, exit code 2"
    );
}

// ---------------------------------------------------------------------------
// Stub engine: implements only pinyin, used by the needs_reset and orphans tests
// ---------------------------------------------------------------------------

/// Declares only pinyin. A key press always returns "composing" ("n"); each reset call records the session id.
/// `key_fail_next` makes the next key press return UNAVAILABLE; `reset_fail` makes reset return UNAVAILABLE.
#[derive(Default)]
struct PinyinStub {
    key_fail_next: AtomicBool,
    /// Non-empty: the next key press returns this engine business error code (EngineError, not a gRPC transport error), and the connection is unchanged. Applies once only.
    key_error_next: Mutex<Option<i32>>,
    /// True: the key press blocks after recording, until `key_release` is notified (or the `WAIT` timeout expires).
    key_gate: AtomicBool,
    /// Notifies the test when a key press enters the block.
    key_entered: tokio::sync::Notify,
    /// Releases a blocked key press.
    key_release: tokio::sync::Notify,
    /// True: the select blocks after recording, until `select_release` is notified (or the `WAIT` timeout expires).
    select_gate: AtomicBool,
    /// Notifies the test when a select enters the block.
    select_entered: tokio::sync::Notify,
    /// Releases a blocked select.
    select_release: tokio::sync::Notify,
    reset_fail: AtomicBool,
    resets: Mutex<Vec<String>>,
    /// True: reset returns business error ENGINE_UNAVAILABLE (not a transport error), and the session becomes an orphan.
    reset_refuse: AtomicBool,
    /// True: the health check returns UNAVAILABLE, so the Gateway observes a disconnect and reconnects.
    health_fail: AtomicBool,
    /// True: the health check reports UNAVAILABLE status (the connection stays up; not a transport error).
    health_unavailable: AtomicBool,
    /// True: reset blocks after recording, until `reset_release` is notified (or the `WAIT` timeout expires).
    reset_gate: AtomicBool,
    /// Notifies the test when reset enters the block.
    reset_entered: tokio::sync::Notify,
    /// Releases a blocked reset.
    reset_release: tokio::sync::Notify,
}

#[tonic::async_trait]
impl EngineService for PinyinStub {
    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("backend does not declare the deep-read capability"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("backend does not declare the vocabulary capability"))
    }

    async fn get_capabilities(
        &self,
        _request: Request<EngGetCapabilities>,
    ) -> Result<Response<EngGetCapabilitiesResponse>, tonic::Status> {
        Ok(Response::new(
            EngGetCapabilitiesResponse::new("stub")
                .with_capability(EngineCapability::Pinyin)
                .with_feature(pinshuo_proto::feature::EXCLUSIVE),
        ))
    }

    async fn get_health(
        &self,
        _request: Request<EngGetHealth>,
    ) -> Result<Response<EngGetHealthResponse>, tonic::Status> {
        if self.health_fail.load(Ordering::SeqCst) {
            return Err(tonic::Status::unavailable("test-injected: health check failed"));
        }
        if self.health_unavailable.load(Ordering::SeqCst) {
            return Ok(Response::new(EngGetHealthResponse {
                state: EngHealthState::Unavailable as i32,
                reason: HealthReason::Failed as i32,
                detail: "test-injected: health unavailable".to_string(),
                resources: None,
            }));
        }
        Ok(Response::new(EngGetHealthResponse {
            state: EngHealthState::Ready as i32,
            reason: HealthReason::None as i32,
            detail: String::new(),
            resources: None,
        }))
    }

    async fn pinyin_key(
        &self,
        _request: Request<EngKeyRequest>,
    ) -> Result<Response<EngKeyResponse>, tonic::Status> {
        if self.key_gate.load(Ordering::SeqCst) {
            self.key_entered.notify_one();
            if tokio::time::timeout(WAIT, self.key_release.notified())
                .await
                .is_err()
            {
                return Err(tonic::Status::unavailable("test-injected: key release timed out"));
            }
        }
        if self.key_fail_next.swap(false, Ordering::SeqCst) {
            return Err(tonic::Status::unavailable("test-injected: key failed"));
        }
        let injected = self.key_error_next.lock().expect("stub error lock").take();
        if let Some(code) = injected {
            return Ok(Response::new(EngKeyResponse {
                outcome: Some(eng_key_response::Outcome::Error(
                    pinshuo_proto::engine::EngineError {
                        code,
                        message: "test-injected: business error".to_string(),
                    },
                )),
            }));
        }
        let result = EngPinyinResult {
            code: PinyinCode::Composing as i32,
            commit_text: String::new(),
            preedit: "n".to_string(),
            cursor: 1,
            candidates: Some(CandidateList {
                snapshot: 1,
                texts: vec!["你".to_string()],
                page_size: 5,
                consumed_lens: Vec::new(),
            }),
        };
        Ok(Response::new(EngKeyResponse {
            outcome: Some(eng_key_response::Outcome::Result(result)),
        }))
    }

    async fn pinyin_select(
        &self,
        _request: Request<EngSelectRequest>,
    ) -> Result<Response<EngSelectResponse>, tonic::Status> {
        if self.select_gate.load(Ordering::SeqCst) {
            self.select_entered.notify_one();
            if tokio::time::timeout(WAIT, self.select_release.notified())
                .await
                .is_err()
            {
                return Err(tonic::Status::unavailable("test-injected: candidate release timed out"));
            }
        }
        let result = EngPinyinResult {
            code: PinyinCode::Committed as i32,
            commit_text: "你".to_string(),
            preedit: String::new(),
            cursor: 0,
            candidates: None,
        };
        Ok(Response::new(EngSelectResponse {
            outcome: Some(eng_select_response::Outcome::Result(result)),
        }))
    }

    async fn pinyin_reset(
        &self,
        request: Request<EngResetRequest>,
    ) -> Result<Response<EngResetResponse>, tonic::Status> {
        // Record first, then decide success or failure: the test can count every attempt.
        self.resets
            .lock()
            .expect("stub record lock")
            .push(request.into_inner().session_id);
        if self.reset_gate.load(Ordering::SeqCst) {
            self.reset_entered.notify_one();
            if tokio::time::timeout(WAIT, self.reset_release.notified())
                .await
                .is_err()
            {
                return Err(tonic::Status::unavailable("test-injected: release timed out"));
            }
        }
        if self.reset_refuse.load(Ordering::SeqCst) {
            return Ok(Response::new(EngResetResponse {
                outcome: Some(eng_reset_response::Outcome::Error(
                    pinshuo_proto::engine::EngineError {
                        code: pinshuo_proto::engine::ErrorCode::EngineUnavailable as i32,
                        message: "test-injected: reset rejected".to_string(),
                    },
                )),
            }));
        }
        if self.reset_fail.load(Ordering::SeqCst) {
            return Err(tonic::Status::unavailable("test-injected: reset failed"));
        }
        Ok(Response::new(EngResetResponse {
            outcome: Some(eng_reset_response::Outcome::Result(())),
        }))
    }

    async fn speech_press(
        &self,
        _request: Request<EngSpeechPress>,
    ) -> Result<Response<EngSpeechPressResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("stub does not implement speech"))
    }

    async fn speech_release(
        &self,
        _request: Request<EngSpeechRelease>,
    ) -> Result<Response<EngSpeechReleaseResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("stub does not implement speech"))
    }

    async fn speech_poll(
        &self,
        _request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("stub does not implement speech"))
    }

    async fn speech_ack(
        &self,
        _request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("stub does not implement speech"))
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
    ) -> Result<Response<pinshuo_proto::engine::SpeechLevelResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("test stub does not provide input level"))
    }

    async fn speech_cancel(
        &self,
        _request: Request<EngSpeechCancel>,
    ) -> Result<Response<EngSpeechCancelResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("stub does not implement speech"))
    }
}

#[tokio::test]
async fn needs_reset_after_a_failed_call_resets_the_engine_before_next_use() {
    let stub = Arc::new(PinyinStub::default());
    let address = serve_stub_shared(stub.clone()).await;
    let frontend = start_frontend(&[("stub", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let first = key(&mut client, &session, letter('n'))
        .await
        .expect("composition started");
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    assert!(
        stub.resets.lock().expect("record").is_empty(),
        "normal path does not call reset"
    );

    // Key failure: the composition is discarded, and the backend may still hold it, so reset first afterwards.
    stub.key_fail_next.store(true, Ordering::SeqCst);
    assert_error(
        key(&mut client, &session, letter('i')).await,
        ClientErrorCode::CapabilityUnavailable,
    );
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    assert!(
        stub.resets.lock().expect("record").is_empty(),
        "the failure itself does not call reset"
    );
    // A transport failure makes the Gateway mark the backend unavailable until health checks recover: wait for that before continuing.
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // Next key press: reset this session first, then compose.
    let again = key(&mut client, &session, letter('i'))
        .await
        .expect("compose after recovery");
    assert_eq!(again.code, PinyinOutcome::Composing as i32);
    let resets = stub.resets.lock().expect("record").clone();
    assert_eq!(resets.len(), 1, "exactly one reset: {resets:?}");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
}

#[tokio::test]
async fn failed_reset_on_release_is_retried_before_the_next_engine_call() {
    let stub = Arc::new(PinyinStub::default());
    let address = serve_stub_shared(stub.clone()).await;
    let frontend = start_frontend(&[("stub", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // Session A is composing; reset fails on close: A is recorded in orphans, and close still succeeds.
    let a = open(&mut client, "frontend-a").await;
    key(&mut client, &a, letter('n')).await.expect("A compose");
    stub.reset_fail.store(true, Ordering::SeqCst);
    close(&mut client, &a)
        .await
        .expect("close A should succeed even if reset fails");
    assert_eq!(
        stub.resets.lock().expect("record").clone(),
        vec![a.clone()],
        "attempted once on close"
    );

    // Reset recovers normally. Wait for the backend to become available again (the failed reset made it temporarily unavailable), then open B.
    // Before B's first engine call, orphan A is retried.
    stub.reset_fail.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let b = open(&mut client, "frontend-b").await;
    let first = key(&mut client, &b, letter('n')).await.expect("B compose");
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    assert_eq!(
        stub.resets.lock().expect("record").clone(),
        vec![a.clone(), a.clone()],
        "A's reset was retried once before B's engine call"
    );

    // No new orphan: later calls no longer reset.
    key(&mut client, &b, letter('i')).await.expect("B continue composing");
    assert_eq!(stub.resets.lock().expect("record").len(), 2);

    close(&mut client, &b).await.expect("close B");
    shutdown_frontend(frontend).await;
}

/// During orphan retry the connection changes generation: the session's composition belongs to the old connection, and while the retry waits the connection has changed generation,
/// so later calls must discard the composition and not continue on the old one (prepare compares the connection again after obtaining the handle).
#[tokio::test]
async fn link_change_during_orphan_retry_drops_composition_before_use() {
    let stub = Arc::new(PinyinStub::default());
    let address = serve_stub_shared(stub.clone()).await;
    let frontend = start_frontend(&[("stub", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // Session C composes (its first engine call will first retry A's reset).
    let a = open(&mut client, "frontend-a").await;
    key(&mut client, &a, letter('n')).await.expect("A compose");
    // reset is rejected with a business error (not a gRPC transport error), so the backend does not disconnect.
    stub.reset_refuse.store(true, Ordering::SeqCst);
    close(&mut client, &a).await.expect("close A");
    stub.reset_refuse.store(false, Ordering::SeqCst);
    let c = open(&mut client, "frontend-c").await;
    key(&mut client, &c, letter('n')).await.expect("C compose");

    // Session D composes, then closes; reset fails: D becomes an orphan, left for C's next call to retry.
    let d = open(&mut client, "frontend-d").await;
    key(&mut client, &d, letter('n')).await.expect("D compose");
    stub.reset_refuse.store(true, Ordering::SeqCst);
    close(&mut client, &d).await.expect("close D");
    stub.reset_refuse.store(false, Ordering::SeqCst);

    // C's paging enters orphan retry, in which the reset is blocked.
    stub.reset_gate.store(true, Ordering::SeqCst);
    let mut other = client.clone();
    let c_for_page = c.clone();
    let pending =
        tokio::spawn(async move { page(&mut other, &c_for_page, PageDirection::Next).await });
    bounded("reset retry started", stub.reset_entered.notified()).await;

    // Disconnect and reconnect during the block: the connection changes generation, and C's composition no longer belongs to the current connection.
    stub.health_fail.store(true, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    stub.health_fail.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // Release reset: paging finds the composition lost after obtaining the new connection's handle, and returns CAPABILITY_UNAVAILABLE.
    stub.reset_gate.store(false, Ordering::SeqCst);
    stub.reset_release.notify_one();
    let result = bounded("C paging", pending)
        .await
        .expect("paging task should not panic");
    assert_error(result, ClientErrorCode::CapabilityUnavailable);

    // Composition loss is reported with the next key result; space hands the key back to the app as unhandled.
    let space = key(&mut client, &c, VK_SPACE).await.expect("space should succeed");
    assert_eq!(space.code, PinyinOutcome::Unhandled as i32);
    assert!(space.composition_lost, "composition loss should be reported with the next key result");

    close(&mut client, &c).await.expect("close C");
    shutdown_frontend(frontend).await;
}

/// A session on the stub engine with composition started ("n"). Returns the stub, frontend, client and session id.
async fn stub_with_composition() -> (Arc<PinyinStub>, Frontend, Client, String) {
    let stub = Arc::new(PinyinStub::default());
    let address = serve_stub_shared(stub.clone()).await;
    let frontend = start_frontend(&[("stub", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;
    let first = key(&mut client, &session, letter('n'))
        .await
        .expect("composition started");
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    (stub, frontend, client, session)
}

/// The stub engine returns business error `engine_code` mid-composition (the connection is unchanged).
/// Expected: this call returns `expected`; the composition is discarded (a page query gets stale candidates); the engine session is reset first;
/// the next key result reports composition loss; the session can keep being used.
async fn engine_business_error_drops_composition(
    engine_code: pinshuo_proto::engine::ErrorCode,
    expected: ClientErrorCode,
) {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.key_error_next
        .lock()
        .expect("error switch")
        .replace(engine_code as i32);
    assert_error(key(&mut client, &session, letter('i')).await, expected);
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let fresh = key(&mut client, &session, letter('o'))
        .await
        .expect("session can keep being used");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert!(fresh.composition_lost, "composition loss should be reported with the next key result");
    assert_eq!(
        stub.resets.lock().expect("record").clone(),
        vec![session.clone()],
        "the engine session is reset once first after discarding"
    );

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
}

/// Business error STALE_SNAPSHOT (the engine says the composition has ended or the snapshot is stale) is an invalidating failure: the composition must be discarded.
/// This is exactly the behaviour that mutation M07 (not discarding the composition after a failure) must be caught for.
#[tokio::test]
async fn engine_stale_snapshot_business_error_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::StaleSnapshot,
        ClientErrorCode::StaleCandidates,
    )
    .await;
}

/// Invalidating: the INVALID_CANDIDATE key result.
#[tokio::test]
async fn engine_invalid_candidate_business_error_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::InvalidCandidate,
        ClientErrorCode::InvalidCandidate,
    )
    .await;
}

/// Invalidating: ENGINE_UNAVAILABLE business error (the engine itself reports unavailable); to the frontend this is capability unavailable.
#[tokio::test]
async fn engine_unavailable_business_error_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::EngineUnavailable,
        ClientErrorCode::CapabilityUnavailable,
    )
    .await;
}

/// Invalidating: SESSION_SPEECH_IN_PROGRESS (the same session still has speech).
#[tokio::test]
async fn engine_session_speech_in_progress_business_error_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::SessionSpeechInProgress,
        ClientErrorCode::SpeechInProgress,
    )
    .await;
}

/// Invalidating: ENGINE_HELD_BY_SPEECH on this session's own composition means the composition is also untrustworthy, so it must be discarded.
#[tokio::test]
async fn engine_held_by_speech_business_error_drops_own_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::EngineHeldBySpeech,
        ClientErrorCode::EngineBusy,
    )
    .await;
}

/// Invalidating: unspecified or unexplained business errors are treated as internal errors, which likewise discard the composition.
#[tokio::test]
async fn engine_unspecified_business_error_is_internal_and_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::Unspecified,
        ClientErrorCode::Internal,
    )
    .await;
}

/// Not invalidating: INVALID_REQUEST says the request parameters are wrong, not that the composition is untrustworthy. The composition is kept, the page still works,
/// no reset, no loss reported. This is the non-invalidating branch of `session::fail`; if it were made invalidating, this test fails.
#[tokio::test]
async fn engine_invalid_request_business_error_keeps_the_composition() {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.key_error_next
        .lock()
        .expect("error switch")
        .replace(pinshuo_proto::engine::ErrorCode::InvalidRequest as i32);
    assert_error(
        key(&mut client, &session, letter('i')).await,
        ClientErrorCode::InvalidRequest,
    );

    let candidates = page(&mut client, &session, PageDirection::Next)
        .await
        .expect("composition still present; paging should succeed");
    assert_eq!(texts(&candidates), vec!["你"]);
    let next = key(&mut client, &session, letter('i'))
        .await
        .expect("composition can still continue");
    assert_eq!(next.code, PinyinOutcome::Composing as i32);
    assert!(!next.composition_lost, "an invalid argument does not report composition loss");
    assert!(
        stub.resets.lock().expect("record").is_empty(),
        "an invalid argument needs no reset"
    );

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
}

/// Engine busy (EngineBusy) belongs only to the session that made the request: another session's composition is unaffected,
/// and the rejected session has no composition, so it receives no false composition-loss notice. Real fake backend, engine exclusive.
#[tokio::test]
async fn engine_busy_from_another_session_leaves_this_composition_alone() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let a = open(&mut client, "frontend-a").await;
    type_keys(&mut client, &a, &compose("ni")).await;
    let b = open(&mut client, "frontend-b").await;
    assert_error(
        key(&mut client, &b, letter('n')).await,
        ClientErrorCode::EngineBusy,
    );

    // A's composition is intact: paging has candidates, keys keep composing, and no loss is reported.
    let candidates = page(&mut client, &a, PageDirection::Next)
        .await
        .expect("A's composition is still present");
    assert!(candidates.total > 0);
    let moved = key(&mut client, &a, VK_DOWN).await.expect("A continue composing");
    assert_eq!(moved.code, PinyinOutcome::Composing as i32);
    assert_eq!(moved.preedit, "ni");
    assert!(!moved.composition_lost, "another session being busy must not report A's composition loss");

    // After A closes, B can compose, and B received no false composition-loss notice.
    close(&mut client, &a).await.expect("close A");
    let b_first = key(&mut client, &b, letter('n'))
        .await
        .expect("B composes after the engine is idle");
    assert_eq!(b_first.code, PinyinOutcome::Composing as i32);
    assert_eq!(b_first.preedit, "n");
    assert!(!b_first.composition_lost, "B's composition was not discarded, so nothing must be reported");

    close(&mut client, &b).await.expect("close B");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

/// The backend reports unavailable (health status UNAVAILABLE, connection not dropped), then recovers on the same connection. The engine may already have
/// lost the composition during the unavailable period, so after recovery the composition must be discarded and reported, not continued on the recovered backend.
/// If changed to watch only the connection counter and not record unavailability, this test fails.
#[tokio::test]
async fn health_unavailable_then_recovery_on_the_same_connection_drops_composition() {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.health_unavailable.store(true, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    stub.health_unavailable.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let fresh = key(&mut client, &session, letter('o'))
        .await
        .expect("session can keep being used");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert!(fresh.composition_lost, "composition loss should be reported with the next key result");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
}

/// A key press while the engine is processing: pinyin becomes unavailable (observed by the health check). When the reply arrives, the connection the composition belongs to is no longer current:
/// the reply is not recorded into the composition, this call returns CAPABILITY_UNAVAILABLE, and the composition is discarded and reported with the next result.
/// If the comparison after the reply is removed, this key press would succeed and be recorded into the composition, and the test fails.
#[tokio::test]
async fn key_in_flight_when_backend_turns_unavailable_is_not_recorded() {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.key_gate.store(true, Ordering::SeqCst);
    let mut other = client.clone();
    let other_session = session.clone();
    let pending = tokio::spawn(async move { key(&mut other, &other_session, letter('i')).await });
    bounded("key press entered the engine", stub.key_entered.notified()).await;

    stub.health_fail.store(true, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    stub.key_gate.store(false, Ordering::SeqCst);
    stub.key_release.notify_one();
    let result = bounded("in-flight key press", pending)
        .await
        .expect("key task should not panic");
    assert_error(result, ClientErrorCode::CapabilityUnavailable);

    stub.health_fail.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let fresh = key(&mut client, &session, letter('o'))
        .await
        .expect("session can keep being used");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert!(fresh.composition_lost, "composition loss should be reported with the next key result");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
}

/// A select while the engine is processing: pinyin becomes unavailable (observed by the health check). When the reply arrives, the connection the composition belongs to is no longer current:
/// the select is not recorded into the composition, this call returns CAPABILITY_UNAVAILABLE, and the composition is discarded and reported with the next key result.
/// If the comparison after the select reply is removed, this select would succeed and the test fails.
#[tokio::test]
async fn select_in_flight_when_backend_turns_unavailable_is_not_recorded() {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.select_gate.store(true, Ordering::SeqCst);
    let mut other = client.clone();
    let other_session = session.clone();
    let pending = tokio::spawn(async move { select(&mut other, &other_session, 0, 0).await });
    bounded("select entered the engine", stub.select_entered.notified()).await;

    stub.health_fail.store(true, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    stub.select_gate.store(false, Ordering::SeqCst);
    stub.select_release.notify_one();
    let result = bounded("in-flight select", pending)
        .await
        .expect("select task should not panic");
    assert_error(result, ClientErrorCode::CapabilityUnavailable);

    stub.health_fail.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let fresh = key(&mut client, &session, letter('o'))
        .await
        .expect("session can keep being used");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert!(fresh.composition_lost, "composition loss should be reported with the next key result");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
}

/// Runs the stub engine on any port of loopback TCP; the test keeps the handle to inspect reset records. The service ends with the test process.
async fn serve_stub_shared(stub: Arc<PinyinStub>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub port");
    let port = listener.local_addr().expect("stub port address").port();
    tokio::spawn(async move {
        let _ = Server::builder()
            .add_service(EngineServiceServer::new(SharedStub(stub)))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });
    format!("tcp:127.0.0.1:{port}")
}

/// Lets `Arc<PinyinStub>` also serve as a service implementation.
struct SharedStub(Arc<PinyinStub>);

#[tonic::async_trait]
impl EngineService for SharedStub {
    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("backend does not declare the deep-read capability"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("backend does not declare the vocabulary capability"))
    }

    async fn get_capabilities(
        &self,
        request: Request<EngGetCapabilities>,
    ) -> Result<Response<EngGetCapabilitiesResponse>, tonic::Status> {
        self.0.get_capabilities(request).await
    }
    async fn get_health(
        &self,
        request: Request<EngGetHealth>,
    ) -> Result<Response<EngGetHealthResponse>, tonic::Status> {
        self.0.get_health(request).await
    }
    async fn pinyin_key(
        &self,
        request: Request<EngKeyRequest>,
    ) -> Result<Response<EngKeyResponse>, tonic::Status> {
        self.0.pinyin_key(request).await
    }
    async fn pinyin_select(
        &self,
        request: Request<EngSelectRequest>,
    ) -> Result<Response<EngSelectResponse>, tonic::Status> {
        self.0.pinyin_select(request).await
    }
    async fn pinyin_reset(
        &self,
        request: Request<EngResetRequest>,
    ) -> Result<Response<EngResetResponse>, tonic::Status> {
        self.0.pinyin_reset(request).await
    }
    async fn speech_press(
        &self,
        request: Request<EngSpeechPress>,
    ) -> Result<Response<EngSpeechPressResponse>, tonic::Status> {
        self.0.speech_press(request).await
    }
    async fn speech_release(
        &self,
        request: Request<EngSpeechRelease>,
    ) -> Result<Response<EngSpeechReleaseResponse>, tonic::Status> {
        self.0.speech_release(request).await
    }
    async fn speech_poll(
        &self,
        request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, tonic::Status> {
        self.0.speech_poll(request).await
    }
    async fn speech_ack(
        &self,
        request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, tonic::Status> {
        self.0.speech_ack(request).await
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
    ) -> Result<Response<pinshuo_proto::engine::SpeechLevelResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("test stub does not provide input level"))
    }

    async fn speech_cancel(
        &self,
        request: Request<EngSpeechCancel>,
    ) -> Result<Response<EngSpeechCancelResponse>, tonic::Status> {
        self.0.speech_cancel(request).await
    }
}

// ---------------------------------------------------------------------------
// Long input, rollback, random key sequences (test requirements beyond the decisions; see the G series in docs/testing/pinyin-input-requirements.md)
// ---------------------------------------------------------------------------

/// Asserts that a key result is still composing; the preedit and cursor are `preedit`.
fn assert_composing(r: &PinyinResult, preedit: &str, what: &str) {
    assert_eq!(r.code, PinyinOutcome::Composing as i32, "{what}: should be composing");
    assert_eq!(r.preedit, preedit, "{what}: preedit");
    assert_eq!(r.cursor as usize, preedit.len(), "{what}: cursor at end");
}

/// G1: very long input through the Gateway loses or truncates no letter; Esc discards the whole composition; backspacing one at a time ends the composition exactly when the last letter is deleted,
/// and later backspaces are handed back to the app (a long composition must not make it swallow or miss a backspace).
#[tokio::test]
async fn long_input_keeps_every_letter_and_backspaces_to_empty_exactly() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    for n in [1usize, 2, 63, 64, 65, 200, 1000] {
        let started = Instant::now();
        let letters: String = "nihaoshizz".chars().cycle().take(n).collect();

        let last = type_keys(&mut client, &session, &compose(&letters)).await;
        assert_composing(&last, &letters, &format!("{n} letters"));

        // Press one more letter and backspace once: the length returns to n and the preedit is unchanged.
        let more = key(&mut client, &session, letter('q')).await.expect("one more letter");
        assert_composing(&more, &format!("{letters}q"), &format!("{n}+1"));
        let back = key(&mut client, &session, VK_BACK).await.expect("backspace once");
        assert_composing(&back, &letters, &format!("{n}+1-1"));

        // Esc discards the whole composition.
        let esc = key(&mut client, &session, VK_ESC).await.expect("Esc");
        assert_eq!(esc.code, PinyinOutcome::Cancelled as i32, "{n}:Esc");
        assert_eq!(esc.preedit, "");
        assert!(esc.page.is_none());
        let after_esc = key(&mut client, &session, VK_ESC).await.expect("second Esc");
        assert_eq!(after_esc.code, PinyinOutcome::Unhandled as i32, "{n}: Esc without a composition is handed back to the app");

        // Retype, then backspace one at a time: one letter fewer each step; the last one is CANCELLED, and one more backspace is UNHANDLED.
        type_keys(&mut client, &session, &compose(&letters)).await;
        for left in (1..n).rev() {
            let r = key(&mut client, &session, VK_BACK).await.expect("backspace");
            assert_composing(&r, &letters[..left], &format!("{n} backspaced to {left}"));
        }
        let emptied = key(&mut client, &session, VK_BACK).await.expect("delete the last one");
        assert_eq!(emptied.code, PinyinOutcome::Cancelled as i32, "{n}: the backspace that empties the composition ends it");
        let extra = key(&mut client, &session, VK_BACK).await.expect("one extra backspace");
        assert_eq!(extra.code, PinyinOutcome::Unhandled as i32, "{n}: composition is empty, so backspace is handed back to the app");
        // The average time per key must not jump as the composition grows. If the backend's TCP server does not disable Nagle, every key gets an extra 20+ ms after several hundred letters
        // (the whole 1000-letter test takes over 60 s); with it disabled it is about 1.5 ms. The threshold leaves 8x headroom.
        let keys = (3 * n + 4) as u32;
        let per_key = started.elapsed() / keys;
        assert!(per_key < Duration::from_millis(12), "{n} letters: average per key {per_key:?}, too slow");
    }

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

/// G2 rollback: backspace and retype restore the page, candidates, total and highlight to what they were before the backspace (only the snapshot number is new);
/// after paging, rollback returns to the first page (consistent with fresh input); reset plus replay is consistent with a fresh session.
#[tokio::test]
async fn rolling_back_by_backspace_or_reset_gives_the_same_page_as_typing_fresh() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    fn shape(r: &PinyinResult) -> (String, Vec<String>, u32, u32, u32, u32) {
        let p = r.page.as_ref().expect("candidate page");
        (r.preedit.clone(), p.texts.clone(), p.page_index, p.page_count, p.total, p.highlight_in_page)
    }

    for target in ["ni", "nihao", "shi", "zhongguo", "shurufa", "nihaobucuo"] {
        let fresh = type_keys(&mut client, &session, &compose(target)).await;
        let fresh_shape = shape(&fresh);
        let fresh_snapshot = fresh.page.as_ref().unwrap().snapshot;

        // Backspace 1 to 3 letters (not to empty), then retype.
        for k in 1..=3.min(target.len() - 1) {
            for _ in 0..k {
                key(&mut client, &session, VK_BACK).await.expect("backspace");
            }
            let mut last = None;
            for c in target[target.len() - k..].chars() {
                last = Some(key(&mut client, &session, letter(c)).await.expect("retype"));
            }
            let again = last.unwrap();
            assert_eq!(shape(&again), fresh_shape, "{target}: backspace {k} and retype; the page must match fresh input");
            assert!(again.page.as_ref().unwrap().snapshot > fresh_snapshot, "{target}: the snapshot number must change");
        }

        // Page to the last page, then roll back: back to the first page.
        for _ in 0..4 {
            key(&mut client, &session, VK_NEXT).await.expect("PgDn");
        }
        key(&mut client, &session, VK_BACK).await.expect("backspace");
        let tail = target.chars().last().unwrap();
        let again = key(&mut client, &session, letter(tail)).await.expect("retype");
        assert_eq!(shape(&again), fresh_shape, "{target}: after paging, rollback returns to the first page");

        // Reset plus replay.
        let stale = again.page.as_ref().unwrap().snapshot;
        reset(&mut client, &session).await.expect("reset");
        assert_error(select(&mut client, &session, 0, stale).await, ClientErrorCode::StaleCandidates);
        let unhandled = key(&mut client, &session, VK_BACK).await.expect("backspace after reset");
        assert_eq!(unhandled.code, PinyinOutcome::Unhandled as i32, "{target}: no composition to backspace after reset");
        let replayed = type_keys(&mut client, &session, &compose(target)).await;
        assert_eq!(shape(&replayed), fresh_shape, "{target}: reset plus replay matches fresh input");

        key(&mut client, &session, VK_ESC).await.expect("wrap-up");
    }

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

/// G3 random key sequence comparison: letters, backspace, Esc, paging, digit selection and reset, compared against a reference model written with the fake backend's public vocabulary.
/// The model's state is only "remaining pinyin" and "current page number". Preedit, candidate page and committed text must match at every step.
#[tokio::test]
async fn random_key_sequences_agree_with_the_reference_model() {
    use pinshuo_backend_fake::lexicon::candidates_for;

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            (x.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64) as usize
        }
    }

    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    const WORDS: [&str; 6] = ["nihao", "shi", "zhongguo", "tianqi", "bucuo", "shurufa"];
    const PAGE: usize = 5;
    // Coverage count: prevents the sequence from drifting into "none of the spelled pinyin is in the vocabulary", which would make the page comparison idle.
    let (mut pages_compared, mut flips, mut commits, mut partials, mut backspaced_pages) = (0usize, 0usize, 0usize, 0usize, 0usize);

    for seed in 1..=80u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut rest = String::new();
        let mut page_index = 0usize;
        let mut trail: Vec<String> = Vec::new();
        // Type one word at a time: stick to a word and type its letters in order (occasionally with a random extra letter), switching word only when the composition is empty.
        let mut word = WORDS[rng.below(WORDS.len())];

        macro_rules! fail {
            ($($arg:tt)*) => {{
                panic!("seed {seed}: {}\nmodel: remaining {rest:?}, page {page_index}\nops: {}", format!($($arg)*), trail.join(" "))
            }};
        }

        for _ in 0..80 {
            let cands = candidates_for(&rest);
            let pages = cands.len().div_ceil(PAGE);
            let roll = rng.below(100);
            let result: PinyinResult;
            match roll {
                0..=49 => {
                    if rest.is_empty() {
                        word = WORDS[rng.below(WORDS.len())];
                    }
                    let c = if rng.below(12) == 0 {
                        (b'a' + rng.below(26) as u8) as char
                    } else {
                        word.chars().nth(rest.len() % word.len()).unwrap()
                    };
                    trail.push(format!("letter {c}"));
                    result = key(&mut client, &session, letter(c)).await.expect("letter");
                    rest.push(c);
                    page_index = 0;
                }
                50..=61 => {
                    trail.push("backspace".into());
                    result = key(&mut client, &session, VK_BACK).await.expect("backspace");
                    if rest.is_empty() {
                        if result.code != PinyinOutcome::Unhandled as i32 {
                            fail!("backspace without a composition should be handed back to the app");
                        }
                        continue;
                    }
                    rest.pop();
                    page_index = 0;
                    if !candidates_for(&rest).is_empty() {
                        backspaced_pages += 1;
                    }
                    if rest.is_empty() {
                        if result.code != PinyinOutcome::Cancelled as i32 || result.page.is_some() {
                            fail!("emptying should give CANCELLED with no candidate page: {result:?}");
                        }
                        continue;
                    }
                }
                62..=67 => {
                    trail.push("Esc".into());
                    result = key(&mut client, &session, VK_ESC).await.expect("Esc");
                    let want = if rest.is_empty() { PinyinOutcome::Unhandled } else { PinyinOutcome::Cancelled };
                    if result.code != want as i32 {
                        fail!("Esc should be {want:?}, got {}", result.code);
                    }
                    rest.clear();
                    page_index = 0;
                    continue;
                }
                68..=75 => {
                    if cands.is_empty() {
                        continue;
                    }
                    let down = rng.below(2) == 0;
                    flips += 1;
                    trail.push(if down { "PgDn".into() } else { "PgUp".into() });
                    result = key(&mut client, &session, if down { VK_NEXT } else { VK_PRIOR }).await.expect("paging");
                    page_index = if down { (page_index + 1).min(pages - 1) } else { page_index.saturating_sub(1) };
                }
                76..=92 => {
                    let d = 1 + rng.below(5);
                    trail.push(format!("digit {d}"));
                    result = key(&mut client, &session, digit(d as u32)).await.expect("digit");
                    if rest.is_empty() {
                        if result.code != PinyinOutcome::Unhandled as i32 {
                            fail!("a digit without a composition should be handed back to the app");
                        }
                        continue;
                    }
                    let index = page_index * PAGE + d - 1;
                    if index >= cands.len() {
                        if result.code != PinyinOutcome::Composing as i32 {
                            fail!("a digit on an empty row should be swallowed; the composition is unchanged");
                        }
                    } else {
                        let chosen = &cands[index];
                        if result.code != PinyinOutcome::Committed as i32 || result.commit_text != chosen.text {
                            fail!("selecting item {index} should commit {:?}, got {} {:?}", chosen.text, result.code, result.commit_text);
                        }
                        commits += 1;
                        if chosen.consumed < rest.len() {
                            partials += 1;
                        }
                        rest = rest[chosen.consumed..].to_string();
                        page_index = 0;
                        if rest.is_empty() {
                            if !result.preedit.is_empty() || result.page.is_some() {
                                fail!("after the last segment the composition ends, with empty preedit and candidate page: {result:?}");
                            }
                            continue;
                        }
                    }
                }
                _ => {
                    trail.push("reset".into());
                    reset(&mut client, &session).await.expect("reset");
                    rest.clear();
                    page_index = 0;
                    continue;
                }
            }
            // Still composing: preedit and candidate page match the model.
            let cands = candidates_for(&rest);
            if result.preedit != rest {
                fail!("preedit {:?} does not match the model", result.preedit);
            }
            match result.page.as_ref() {
                None if cands.is_empty() => {}
                // With no candidates the Gateway gives an empty page with total 0; it may also give no page: both count as correct.
                Some(p) if cands.is_empty() && p.total == 0 && p.texts.is_empty() => {}
                Some(p) if !cands.is_empty() => {
                    let want: Vec<&str> = cands.iter().skip(page_index * PAGE).take(PAGE).map(|c| c.text.as_str()).collect();
                    pages_compared += 1;
                    if texts(p) != want || p.total as usize != cands.len() || p.page_index as usize != page_index {
                        fail!("candidate page {:?} does not match the model {want:?} (total {}, page {page_index})", texts(p), cands.len());
                    }
                }
                other => fail!("candidate page {other:?} does not match the model ({} candidates)", cands.len()),
            }
        }
        // Wrap-up: leaving the composition would hold the backend, and the next seed must start empty.
        key(&mut client, &session, VK_ESC).await.expect("wrap-up Esc");
    }
    eprintln!("G3 coverage: compared candidate pages {pages_compared} times, paging {flips} times, committed {commits} times (partial selects {partials}), candidates still present after backspace {backspaced_pages} times");
    assert!(pages_compared >= 400, "compared {pages_compared} candidate pages: sequences too skewed, comparison is idle");
    assert!(flips >= 30 && commits >= 40 && partials >= 8 && backspaced_pages >= 40, "insufficient coverage: paging {flips}, commits {commits}, partial selects {partials}, backspaces {backspaced_pages}");

    close(&mut client, &session).await.expect("close session");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}
