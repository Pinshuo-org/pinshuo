//! Tests for backend status and status watching (`GetCapabilities.backends`, `WatchStatus`): `cargo test -p pinshuo-gateway --test client_status`.
//!
//! The backends are real in-process gRPC fake backends (pinshuo-backend-fake); the frontend is the real Gateway frontend service; the client goes over loopback TCP.
//! `WatchStatus` needs no session: no case opens one. Every wait has an upper bound (`WAIT`); a timeout fails the test.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_backend_fake::{start as start_fake_server, FakeConfig, FakeServer, ListenAddr as FakeListen};
use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{self as pb, GetCapabilitiesRequest, WatchStatusRequest};
use pinshuo_proto::Capability as EngineCapability;
use tonic::transport::{Channel, Endpoint};
use tonic::Streaming;

const WAIT: Duration = Duration::from_secs(10);

type Client = ClientServiceClient<Channel>;

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("not completed within {WAIT:?}: {what}"))
}

async fn start_fake(engine_id: &str, capabilities: &[EngineCapability]) -> (FakeServer, String) {
    let config = FakeConfig {
        engine_id: engine_id.to_string(),
        capabilities: capabilities.to_vec(),
        ..FakeConfig::default()
    };
    let server = bounded(
        "start fake backend",
        start_fake_server(FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))), config),
    )
    .await
    .expect("fake backend should start");
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listener should return a tcp address");
    };
    (server, format!("tcp:127.0.0.1:{}", addr.port()))
}

struct Frontend {
    server: FrontendServer,
    addr: SocketAddr,
}

async fn start_frontend(backends: &[(&str, String)]) -> Frontend {
    let declared: Vec<(&str, String, &str)> = backends.iter().map(|(id, address)| (*id, address.clone(), "")).collect();
    start_frontend_declared(&declared).await
}

/// The third item is the TOML lines appended to the end of that backend's config (for example the hosting and location declarations).
async fn start_frontend_declared(backends: &[(&str, String, &str)]) -> Frontend {
    start_frontend_with(backends, "").await
}

/// `gateway_extra` is TOML lines added to the `[gateway]` section (for example `settings_dir`).
async fn start_frontend_with(backends: &[(&str, String, &str)], gateway_extra: &str) -> Frontend {
    let mut text = format!("[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n{gateway_extra}\n");
    for (id, address, extra) in backends {
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"{address}\"\n\
             request_timeout_ms = 300\nconnect_timeout_ms = 300\n\
             health_interval_ms = 50\nretry_initial_ms = 50\nretry_max_ms = 200\n{extra}\n"
        ));
    }
    let config = GatewayConfig::from_toml_str(&text).expect("test config should be valid");
    let gateway = bounded("Gateway start", Gateway::start(config)).await.expect("Gateway should start");
    let listener = FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
        .await
        .expect("frontend should be able to bind a loopback port");
    let addr = listener.local_addr().expect("TCP listener has an address");
    Frontend { server: listener.serve(Arc::new(gateway)), addr }
}

async fn connect(addr: SocketAddr) -> Client {
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("endpoint address is valid");
    let channel = bounded("connect to frontend", endpoint.connect()).await.expect("frontend should be connectable");
    ClientServiceClient::new(channel)
}

fn backend<'a>(backends: &'a [pb::BackendStatus], id: &str) -> &'a pb::BackendStatus {
    backends
        .iter()
        .find(|b| b.backend_id == id)
        .unwrap_or_else(|| panic!("no backend {id} in the status: {backends:?}"))
}

async fn next_overview(stream: &mut Streaming<pb::StatusOverview>) -> pb::StatusOverview {
    bounded("wait for StatusOverview", stream.message())
        .await
        .expect("stream should not error")
        .expect("stream should not have ended")
}

/// Reads until a status meets the condition (intermediate states being merged or passing through transitions do not affect the outcome), at most `WAIT`.
async fn overview_until(
    stream: &mut Streaming<pb::StatusOverview>,
    ready: impl Fn(&pb::StatusOverview) -> bool,
) -> pb::StatusOverview {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let overview = next_overview(stream).await;
        if ready(&overview) {
            return overview;
        }
        assert!(tokio::time::Instant::now() < deadline, "status did not meet the condition within {WAIT:?}; last status {overview:?}");
    }
}

#[tokio::test]
async fn backends_report_the_declared_hosting_and_location() {
    let (a, a_addr) = start_fake("fake-a", &[EngineCapability::Pinyin]).await;
    let (b, b_addr) = start_fake("fake-b", &[EngineCapability::Speech]).await;
    let frontend = start_frontend_declared(&[
        // Declares container and local.
        ("boxed", a_addr, "hosting = \"container\"\nlocation = \"local\"\n"),
        // Declares nothing: hosting mode unknown; the loopback address is inferred as local.
        ("bare", b_addr, ""),
    ])
    .await;
    let mut client = connect(frontend.addr).await;

    let response = bounded("GetCapabilities", client.get_capabilities(GetCapabilitiesRequest {}))
        .await
        .expect("GetCapabilities should succeed")
        .into_inner();
    let boxed = backend(&response.backends, "boxed");
    assert_eq!(boxed.hosting, pb::HostingMode::Container as i32);
    assert_eq!(boxed.location, pb::HostLocation::Local as i32);
    let bare = backend(&response.backends, "bare");
    assert_eq!(bare.hosting, pb::HostingMode::Unspecified as i32, "do not guess when nothing is declared");
    assert_eq!(bare.location, pb::HostLocation::Local as i32, "a loopback address is always on this machine");

    // The full status pushed by WatchStatus carries the same information.
    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {}))
        .await
        .expect("WatchStatus should succeed")
        .into_inner();
    let overview = next_overview(&mut stream).await;
    assert_eq!(backend(&overview.backends, "boxed").hosting, pb::HostingMode::Container as i32);
    assert_eq!(backend(&overview.backends, "bare").hosting, pb::HostingMode::Unspecified as i32);
    drop((a, b));
}

#[tokio::test]
async fn a_process_backend_with_a_declared_remote_location_is_reported_as_such() {
    // Remote backend: it is registered as usual even if unreachable, and its location and hosting mode come from the declaration (a loopback address may not be declared remote, so an unresolvable host name is used).
    let addr = "tcp:asr.invalid:50051".to_string();
    let frontend = start_frontend_declared(&[("proc", addr, "hosting = \"process\"\nlocation = \"remote\"\n")]).await;
    let mut client = connect(frontend.addr).await;
    let response = bounded("GetCapabilities", client.get_capabilities(GetCapabilitiesRequest {}))
        .await
        .expect("GetCapabilities should succeed")
        .into_inner();
    let proc = backend(&response.backends, "proc");
    assert_eq!(proc.hosting, pb::HostingMode::Process as i32);
    assert_eq!(proc.location, pb::HostLocation::Remote as i32);
    assert!(!proc.connected);
}

#[tokio::test]
async fn get_capabilities_lists_every_registered_backend() {
    let (pinyin, pinyin_addr) = start_fake("fake-pinyin", &[EngineCapability::Pinyin]).await;
    let (speech, speech_addr) = start_fake("fake-speech", &[EngineCapability::Speech]).await;
    let frontend = start_frontend(&[("alpha", pinyin_addr), ("beta", speech_addr)]).await;
    let mut client = connect(frontend.addr).await;

    let response = bounded("GetCapabilities", client.get_capabilities(GetCapabilitiesRequest {}))
        .await
        .expect("GetCapabilities should succeed")
        .into_inner();
    assert_eq!(response.capabilities.len(), 2);
    assert_eq!(response.backends.len(), 2);
    let alpha = backend(&response.backends, "alpha");
    assert!(alpha.connected);
    assert_eq!(alpha.engine_id, "fake-pinyin");
    assert_eq!(alpha.capabilities, vec![pb::Capability::Pinyin as i32]);
    assert_eq!(alpha.state, pb::ServiceState::Available as i32);
    let beta = backend(&response.backends, "beta");
    assert!(beta.connected);
    assert_eq!(beta.capabilities, vec![pb::Capability::Speech as i32]);

    bounded("shut down frontend", frontend.server.shutdown()).await.expect("frontend should be able to shut down");
    bounded("shut down fake backend", pinyin.shutdown()).await.expect("fake backend should be able to shut down");
    bounded("shut down fake backend", speech.shutdown()).await.expect("fake backend should be able to shut down");
}

#[tokio::test]
async fn watch_status_needs_no_session_and_follows_a_backend_going_down() {
    let (pinyin, pinyin_addr) = start_fake("fake-pinyin", &[EngineCapability::Pinyin]).await;
    let (speech, speech_addr) = start_fake("fake-speech", &[EngineCapability::Speech]).await;
    let frontend = start_frontend(&[("alpha", pinyin_addr), ("beta", speech_addr)]).await;
    let mut client = connect(frontend.addr).await;

    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {}))
        .await
        .expect("WatchStatus needs no session")
        .into_inner();
    // Opening the stream first pushes one full status: two capabilities, two backends, all usable.
    let first = overview_until(&mut stream, |o| o.backends.iter().all(|b| b.connected) && o.backends.len() == 2).await;
    assert_eq!(first.protocol_version, pinshuo_proto::CLIENT_PROTOCOL_VERSION);
    assert_eq!(first.capabilities.len(), 2);
    assert!(first.capabilities.iter().all(|c| c.usable));

    // Speech backend stopped: speech capability unavailable, beta shows disconnected, alpha unaffected.
    bounded("shut down fake backend", speech.shutdown()).await.expect("fake backend should be able to shut down");
    let down = overview_until(&mut stream, |o| o.backends.iter().any(|b| b.backend_id == "beta" && !b.connected)).await;
    let beta = backend(&down.backends, "beta");
    assert_eq!(beta.state, pb::ServiceState::Unavailable as i32);
    assert!(backend(&down.backends, "alpha").connected);
    let speech_status = down
        .capabilities
        .iter()
        .find(|c| c.capability == pb::Capability::Speech as i32)
        .expect("status has the speech capability");
    assert!(!speech_status.usable, "speech capability should be unusable after the speech backend stops: {speech_status:?}");
    let pinyin_status = down
        .capabilities
        .iter()
        .find(|c| c.capability == pb::Capability::Pinyin as i32)
        .expect("status has the pinyin capability");
    assert!(pinyin_status.usable);

    bounded("shut down frontend", frontend.server.shutdown()).await.expect("frontend should be able to shut down");
    bounded("shut down fake backend", pinyin.shutdown()).await.expect("fake backend should be able to shut down");
}

/// When the Gateway is offline, the stream itself is the signal: after the frontend service shuts down, an open stream must end or error, not hang.
#[tokio::test]
async fn watch_status_ends_when_the_gateway_goes_away() {
    let (fake, addr) = start_fake("fake", &[EngineCapability::Pinyin, EngineCapability::Speech]).await;
    let frontend = start_frontend(&[("only", addr)]).await;
    let mut client = connect(frontend.addr).await;
    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {}))
        .await
        .expect("WatchStatus should succeed")
        .into_inner();
    next_overview(&mut stream).await;

    bounded("shut down frontend", frontend.server.shutdown()).await.expect("frontend should be able to shut down");
    let ended = bounded("stream should end", async {
        loop {
            match stream.message().await {
                Ok(Some(_)) => continue, // status queued before shutdown
                Ok(None) | Err(_) => return,
            }
        }
    })
    .await;
    let _ = ended;
    bounded("shut down fake backend", fake.shutdown()).await.expect("fake backend should be able to shut down");
}

mod export_status {
    use super::*;
    use hyper_util::rt::TokioIo;
    use pinshuo_proto::ingest::export_service_client::ExportServiceClient;
    use pinshuo_proto::ingest::PullRequest;
    use tokio::net::UnixStream;
    use tower::service_fn;

    async fn start_with_export(dir: &std::path::Path, backend_address: &str) -> Frontend {
        let text = format!(
            "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n\
             export_listen = \"unix:{}\"\nexport_buffer_events = 100\n\n\
             [[backend]]\nid = \"a\"\naddress = \"{backend_address}\"\nrequest_timeout_ms = 300\nconnect_timeout_ms = 300\n\
             health_interval_ms = 50\nretry_initial_ms = 50\nretry_max_ms = 200\n",
            dir.join("export.sock").display()
        );
        let config = GatewayConfig::from_toml_str(&text).expect("test config should be valid");
        let export = config.gateway.export_listen.clone().expect("config has export_listen");
        let gateway = bounded("Gateway start", Gateway::start(config)).await.expect("Gateway should start");
        let listener = FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
            .await
            .expect("frontend should be able to bind a loopback port");
        let listener = listener.with_export(&export).await.expect("export listener should be able to bind");
        let addr = listener.local_addr().expect("TCP listener has an address");
        Frontend { server: listener.serve(Arc::new(gateway)), addr }
    }

    #[tokio::test]
    async fn without_export_the_status_has_no_export_section() {
        let (_fake, address) = start_fake("fake-a", &[EngineCapability::Pinyin]).await;
        let frontend = start_frontend(&[("a", address)]).await;
        let mut client = connect(frontend.addr).await;
        let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {})).await.unwrap().into_inner();
        assert_eq!(next_overview(&mut stream).await.export, None, "no export unless enabled, as with the older Gateway");
    }

    #[tokio::test]
    async fn export_occupancy_is_in_the_status_and_follows_the_collector() {
        let dir = tempfile::tempdir().unwrap();
        let (_fake, address) = start_fake("fake-a", &[EngineCapability::Pinyin]).await;
        let frontend = start_with_export(dir.path(), &address).await;
        let mut client = connect(frontend.addr).await;
        let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {})).await.unwrap().into_inner();

        let first = next_overview(&mut stream).await.export.expect("export is included when enabled");
        assert_eq!((first.buffered_events, first.capacity_events, first.total_events), (0, 100, 0));
        assert_eq!(first.capacity_bytes, 16 << 20, "byte limit takes the default value");
        assert!(!first.collector_seen && !first.collector_active);

        // The collection service pulls once: the status becomes"online"。
        let path = dir.path().join("export.sock");
        let channel = bounded(
            "connect to export service",
            Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(move |_: tonic::codegen::http::Uri| {
                let path = path.clone();
                async move { UnixStream::connect(path).await.map(TokioIo::new) }
            })),
        )
        .await
        .expect("should be able to connect to the export service");
        let mut export = ExportServiceClient::new(channel);
        bounded("Pull", export.pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 10, wait_ms: 0 }))
            .await
            .expect("Pull should succeed");

        let seen = overview_until(&mut stream, |o| o.export.as_ref().is_some_and(|e| e.collector_active)).await;
        assert!(seen.export.unwrap().collector_seen);
    }
}

// ---------------------------------------------------------------------------
// Outcome statistics (decision 0064 step 8): the frontend reports Settled and Undone, a tap counts them, the status carries the totals.
// ---------------------------------------------------------------------------

async fn open_session(client: &mut Client) -> String {
    let response = bounded("OpenSession", client.open_session(pb::OpenSessionRequest { frontend_id: "test".into() }))
        .await
        .expect("OpenSession transport must succeed")
        .into_inner();
    match response.outcome.expect("outcome must be present") {
        pb::open_session_response::Outcome::Result(result) => result.session_id,
        pb::open_session_response::Outcome::Error(error) => panic!("failed to open session: {error:?}"),
    }
}

async fn report(client: &mut Client, session_id: &str, kind: pb::SpeechOutcomeKind) -> pb::SpeechOutcomeResponse {
    bounded("SpeechOutcome", client.speech_outcome(pb::SpeechOutcomeRequest { session_id: session_id.into(), kind: kind as i32, decision_seq: 0 }))
        .await
        .expect("SpeechOutcome transport must succeed")
        .into_inner()
}

fn totals(o: &pb::StatusOverview) -> Option<(u64, u64, bool)> {
    o.lifecycle_hooks.as_ref().map(|h| (h.voice_settled_total, h.voice_undone_total, h.outcome_stats_enabled))
}

#[tokio::test]
async fn reported_outcomes_are_counted_and_the_totals_reach_the_status() {
    let (backend, backend_addr) = start_fake("fake-pinyin", &[EngineCapability::Pinyin]).await;
    let frontend = start_frontend(&[("alpha", backend_addr)]).await;
    let mut client = connect(frontend.addr).await;
    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {})).await.unwrap().into_inner();
    let first = next_overview(&mut stream).await;
    assert_eq!(totals(&first), Some((0, 0, true)), "on by default, nothing counted yet");

    let session = open_session(&mut client).await;
    for kind in [pb::SpeechOutcomeKind::Settled, pb::SpeechOutcomeKind::Settled, pb::SpeechOutcomeKind::Undone] {
        let reply = report(&mut client, &session, kind).await;
        assert!(matches!(reply.outcome, Some(pb::speech_outcome_response::Outcome::Result(()))), "{reply:?}");
    }
    // Unspecified counts nothing and is not an error.
    let reply = report(&mut client, &session, pb::SpeechOutcomeKind::Unspecified).await;
    assert!(matches!(reply.outcome, Some(pb::speech_outcome_response::Outcome::Result(()))));

    let counted = overview_until(&mut stream, |o| totals(o) == Some((2, 1, true))).await;
    assert_eq!(totals(&counted), Some((2, 1, true)));

    // The report is a count: a session that is already closed (focus left, the report raced the close) is still counted.
    let reply = report(&mut client, "closed-session", pb::SpeechOutcomeKind::Undone).await;
    assert!(matches!(reply.outcome, Some(pb::speech_outcome_response::Outcome::Result(()))));
    let counted = overview_until(&mut stream, |o| totals(o) == Some((2, 2, true))).await;
    assert_eq!(totals(&counted), Some((2, 2, true)));
    bounded("shut down frontend", frontend.server.shutdown()).await.expect("frontend should be able to shut down");
    bounded("shut down fake backend", backend.shutdown()).await.expect("fake backend should be able to shut down");
}

fn pinyin_totals(o: &pb::StatusOverview) -> Option<(u64, u64)> {
    o.lifecycle_hooks.as_ref().map(|h| (h.pinyin_settled_total, h.pinyin_undone_total))
}

/// Backspace right after a pinyin commit: the frontend sends `PinyinReset` with the undo flag, which is how the Gateway learns a pinyin commit was `Undone` (decision 0071).
async fn pinyin_retract(client: &mut Client, session_id: &str) {
    bounded("PinyinReset", client.pinyin_reset(pb::PinyinResetRequest { session_id: session_id.into(), retract_last_commit: true }))
        .await
        .expect("PinyinReset transport must succeed");
}

#[tokio::test]
async fn pinyin_outcomes_are_counted_apart_from_voice_and_reach_the_status() {
    let (backend, backend_addr) = start_fake("fake-pinyin", &[EngineCapability::Pinyin]).await;
    let frontend = start_frontend(&[("alpha", backend_addr)]).await;
    let mut client = connect(frontend.addr).await;
    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {})).await.unwrap().into_inner();
    let first = next_overview(&mut stream).await;
    assert_eq!((totals(&first), pinyin_totals(&first)), (Some((0, 0, true)), Some((0, 0))));

    let session = open_session(&mut client).await;
    // Settled is the frontend's report; Undone is the retract flag the Gateway already got.
    for _ in 0..2 {
        let reply = report(&mut client, &session, pb::SpeechOutcomeKind::PinyinSettled).await;
        assert!(matches!(reply.outcome, Some(pb::speech_outcome_response::Outcome::Result(()))), "{reply:?}");
    }
    pinyin_retract(&mut client, &session).await;
    report(&mut client, &session, pb::SpeechOutcomeKind::Settled).await; // a voice outcome, to show the two do not mix

    let counted = overview_until(&mut stream, |o| pinyin_totals(o) == Some((2, 1)) && totals(o) == Some((1, 0, true))).await;
    assert_eq!((pinyin_totals(&counted), totals(&counted)), (Some((2, 1)), Some((1, 0, true))));
    bounded("shut down frontend", frontend.server.shutdown()).await.expect("frontend should be able to shut down");
    bounded("shut down fake backend", backend.shutdown()).await.expect("fake backend should be able to shut down");
}

#[tokio::test]
async fn the_override_file_that_turns_voice_counters_off_turns_the_pinyin_ones_off_too() {
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("settings_dir = {:?}", dir.path().to_str().unwrap());
    std::fs::write(dir.path().join("tap-outcome-stats"), "off\n").unwrap();
    let (backend, backend_addr) = start_fake("fake-pinyin", &[EngineCapability::Pinyin]).await;
    let frontend = start_frontend_with(&[("alpha", backend_addr, "")], &extra).await;
    let mut client = connect(frontend.addr).await;
    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {})).await.unwrap().into_inner();
    let first = overview_until(&mut stream, |o| totals(o).is_some()).await;
    assert_eq!(totals(&first), Some((0, 0, false)));

    let session = open_session(&mut client).await;
    report(&mut client, &session, pb::SpeechOutcomeKind::PinyinSettled).await;
    pinyin_retract(&mut client, &session).await;
    std::fs::write(dir.path().join("tap-outcome-stats"), "on\n").unwrap();
    let on = overview_until(&mut stream, |o| totals(o).is_some_and(|t| t.2)).await;
    assert_eq!(pinyin_totals(&on), Some((0, 0)), "what arrived while it was off was not counted");
    report(&mut client, &session, pb::SpeechOutcomeKind::PinyinSettled).await;
    let counted = overview_until(&mut stream, |o| pinyin_totals(o) == Some((1, 0))).await;
    assert_eq!(pinyin_totals(&counted), Some((1, 0)));
    bounded("shut down frontend", frontend.server.shutdown()).await.expect("frontend should be able to shut down");
    bounded("shut down fake backend", backend.shutdown()).await.expect("fake backend should be able to shut down");
}

#[tokio::test]
async fn the_override_file_turns_the_outcome_counters_off_and_back_on() {
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("settings_dir = {:?}", dir.path().to_str().unwrap());
    std::fs::write(dir.path().join("tap-outcome-stats"), "off\n").unwrap();
    let (backend, backend_addr) = start_fake("fake-pinyin", &[EngineCapability::Pinyin]).await;
    let frontend = start_frontend_with(&[("alpha", backend_addr, "")], &extra).await;
    let mut client = connect(frontend.addr).await;
    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {})).await.unwrap().into_inner();
    let first = overview_until(&mut stream, |o| totals(o).is_some()).await;
    assert_eq!(totals(&first), Some((0, 0, false)), "the file says off");

    let session = open_session(&mut client).await;
    report(&mut client, &session, pb::SpeechOutcomeKind::Undone).await;
    std::fs::write(dir.path().join("tap-outcome-stats"), "on\n").unwrap();
    let on = overview_until(&mut stream, |o| totals(o).is_some_and(|t| t.2)).await;
    assert_eq!(totals(&on), Some((0, 0, true)), "what arrived while it was off was not counted");

    report(&mut client, &session, pb::SpeechOutcomeKind::Undone).await;
    let counted = overview_until(&mut stream, |o| totals(o) == Some((0, 1, true))).await;
    assert_eq!(totals(&counted), Some((0, 1, true)));
    bounded("shut down frontend", frontend.server.shutdown()).await.expect("frontend should be able to shut down");
    bounded("shut down fake backend", backend.shutdown()).await.expect("fake backend should be able to shut down");
}
