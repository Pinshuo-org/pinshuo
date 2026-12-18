//! Tests for automatic registration (`gateway.discover`, decision 0029) and periodic rescans (decision 0035): `cargo test -p pinshuo-gateway --test discovery`.
//!
//! The backends are real in-process gRPC services (fake backends), all listening on `<id>.sock` in the same temporary directory; the Gateway is only told about that directory.
//! Covers: registering after the startup scan, building the list by declared priority, skipping sockets that do not answer, hand-written `[[backend]]` entries and hand-written lists taking precedence,
//! config validation, backends that appear after startup being registered by the periodic rescan, sockets disappearing and coming back, and no scanning when the interval is 0.
//! Every wait has an upper bound.

use std::future::Future;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

use pinshuo_backend_fake::{start as start_fake_server, FakeConfig, FakeServer, ListenAddr as FakeListen};
use pinshuo_gateway::{Capability, ConfigError, Gateway, GatewayConfig, GatewayError, ServiceState};
use pinshuo_proto::Capability as Declared;

const WAIT: Duration = Duration::from_secs(10);
/// The periodic rescan interval (100 milliseconds in the tests). Probe timeout 400 milliseconds.
const SCAN_INTERVAL_MS: u64 = 100;

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("not completed within {WAIT:?}: {what}"))
}

/// Waits until the condition holds, at most `WAIT`.
async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let poll = async {
        while !ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    bounded(what, poll).await;
}

/// Lets the periodic rescan run a few rounds (100 milliseconds between rounds, probe timeout 400 milliseconds).
async fn let_scans_run() {
    tokio::time::sleep(Duration::from_millis(900)).await;
}

/// Starts a fake backend in the directory, with the socket named `<id>.sock`.
async fn fake(dir: &Path, id: &str, capabilities: &[Declared], priorities: &[(Declared, u32)]) -> FakeServer {
    let config = FakeConfig {
        engine_id: id.to_string(),
        capabilities: capabilities.to_vec(),
        priorities: priorities.to_vec(),
        ..FakeConfig::default()
    };
    let listen = FakeListen::Unix(dir.join(format!("{id}.sock")));
    bounded("start fake backend", start_fake_server(listen, config))
        .await
        .expect("fake backend should start")
}

fn config_with_interval(dir: &Path, interval_ms: u64, extra_gateway: &str, backends: &str) -> GatewayConfig {
    // The listen address is in another directory; the Gateway does not bind it itself, it is only used here to pass config validation.
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = {:?}\ndiscover_timeout_ms = 400\ndiscover_interval_ms = {interval_ms}\n{extra_gateway}\n{backends}",
        dir.display().to_string()
    );
    GatewayConfig::from_toml_str(&text).expect("test config should be valid")
}

/// Scans once at startup, then never again (interval 0).
fn config(dir: &Path, extra_gateway: &str, backends: &str) -> GatewayConfig {
    config_with_interval(dir, 0, extra_gateway, backends)
}

/// Scans once at startup, then rescans every 100 milliseconds.
fn rescanning(dir: &Path, extra_gateway: &str, backends: &str) -> GatewayConfig {
    config_with_interval(dir, SCAN_INTERVAL_MS, extra_gateway, backends)
}

async fn start(config: GatewayConfig) -> Gateway {
    bounded("start Gateway", Gateway::start(config))
        .await
        .expect("Gateway should start")
}

fn ids(gateway: &Gateway) -> Vec<String> {
    let mut ids: Vec<String> = gateway.config().backend.iter().map(|b| b.id.clone()).collect();
    ids.sort();
    ids
}

fn available(gateway: &Gateway, id: &str) -> bool {
    gateway
        .snapshot()
        .backend(id)
        .is_some_and(|backend| backend.state == ServiceState::Available)
}

#[tokio::test]
async fn registers_every_answering_socket_and_orders_the_lists_by_declared_priority() {
    let dir = tempfile::tempdir().unwrap();
    let both = [Declared::Pinyin, Declared::Speech];
    // Pinyin: beta(5) < alpha(unset, 100) < gamma(200); speech: gamma(1) < alpha(unset, 100); beta declares no speech.
    let _alpha = fake(dir.path(), "alpha", &both, &[]).await;
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[(Declared::Pinyin, 5)]).await;
    let _gamma = fake(
        dir.path(),
        "gamma",
        &both,
        &[(Declared::Pinyin, 200), (Declared::Speech, 1)],
    )
    .await;

    let gateway = start(config(dir.path(), "", "")).await;

    assert_eq!(ids(&gateway), ["alpha", "beta", "gamma"]);
    // The list is not written in the config; it is derived from the registry.
    assert!(gateway.config().gateway.pinyin_engines.is_empty());
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["beta", "alpha", "gamma"]);
    assert_eq!(gateway.engine_list(Capability::Speech), ["gamma", "alpha"]);
    assert!(gateway.multi_pinyin() && gateway.multi_speech());
    let report = gateway.discovery();
    assert_eq!(report.registered, ["alpha", "beta", "gamma"]);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    // The report records the list derived at startup.
    assert_eq!(report.pinyin_engines.as_deref(), Some(&["beta", "alpha", "gamma"].map(String::from)[..]));

    // Capability status: both capabilities have several backends and no single route, but both are usable.
    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = snapshot.capability(capability).expect("snapshot should include every capability");
        assert_eq!(status.state, ServiceState::Available, "{capability}: {status:?}");
        assert_eq!(status.route, None, "{capability}");
    }
}

#[tokio::test]
async fn a_socket_nobody_answers_on_is_skipped_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let _live = fake(dir.path(), "live", &[Declared::Pinyin], &[]).await;
    // The socket file is still there but the listening process is gone: the connection is refused.
    drop(UnixListener::bind(dir.path().join("dead.sock")).unwrap());
    // Someone is listening but never handles connections: the connection can be made, but reading the declaration times out.
    let _silent = UnixListener::bind(dir.path().join("silent.sock")).unwrap();

    let gateway = start(config(dir.path(), "", "")).await;

    assert_eq!(ids(&gateway), ["live"]);
    let skipped: Vec<&str> = gateway.discovery().skipped.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(skipped, ["dead", "silent"]);
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["live"]);
    assert!(gateway.engine_list(Capability::Speech).is_empty());
}

#[tokio::test]
async fn a_hand_written_backend_wins_over_the_socket_with_the_same_id() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;

    let backends = format!(
        "[[backend]]\nid = \"alpha\"\naddress = \"unix:{}\"\nhosting = \"container\"\nrequest_timeout_ms = 1234\n",
        dir.path().join("alpha.sock").display()
    );
    let gateway = start(config(dir.path(), "", &backends)).await;

    assert_eq!(ids(&gateway), ["alpha", "beta"]);
    let alpha = gateway.config().backend.iter().find(|b| b.id == "alpha").unwrap();
    assert_eq!(alpha.request_timeout_ms, 1234, "hand-written tuning values should be kept");
    assert_eq!(gateway.discovery().registered, ["beta"], "alpha is hand-written, so it is not a new registration");
    // Hand-written backends also take part in the automatically generated list.
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha", "beta"]);
}

#[tokio::test]
async fn a_hand_written_engine_list_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let both = [Declared::Pinyin, Declared::Speech];
    let _alpha = fake(dir.path(), "alpha", &both, &[]).await;
    let _beta = fake(dir.path(), "beta", &both, &[(Declared::Pinyin, 1)]).await;

    let gateway = start(config(dir.path(), "pinyin_engines = [\"alpha\"]", "")).await;

    assert_eq!(gateway.config().gateway.pinyin_engines, ["alpha"], "a written list takes precedence");
    assert_eq!(gateway.discovery().pinyin_engines, None);
    assert_eq!(gateway.engine_list(Capability::Speech), ["alpha", "beta"], "the one not written is generated as usual");
    // Only one pinyin backend: routed to it, not multi-backend.
    let status = gateway.capability(Capability::Pinyin);
    assert_eq!(status.route.as_deref(), Some("alpha"));
    assert!(!gateway.multi_pinyin());
}

#[tokio::test]
async fn a_hand_written_list_may_name_a_discovered_backend() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    // alpha is not yet registered when the config is parsed; references are checked after automatic registration, so writing it this way is valid.
    let gateway = start(config(dir.path(), "pinyin_engines = [\"alpha\"]", "")).await;
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha"]);
}

#[tokio::test]
async fn naming_a_backend_that_is_not_there_fails_after_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let result = bounded(
        "start Gateway",
        Gateway::start(config(dir.path(), "pinyin_engines = [\"zzz\"]", "")),
    )
    .await;
    let Err(GatewayError::Config(error)) = result else {
        panic!("should fail because it references a backend that does not exist");
    };
    assert!(error.to_string().contains("gateway.pinyin_engines"), "{error}");
}

#[tokio::test]
async fn an_empty_directory_without_backends_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = bounded("start Gateway", Gateway::start(config(dir.path(), "", ""))).await;
    let Err(GatewayError::Config(error)) = result else {
        panic!("should report a config error when there are no backends");
    };
    assert!(error.to_string().contains("gateway.discover"), "{error}");
}

#[tokio::test]
async fn two_pinyin_declarers_with_discover_and_no_list_start_without_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;

    // With no list written, two pinyin backends do not conflict: the list is derived from them and startup succeeds.
    let gateway = start(config(dir.path(), "", "")).await;

    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha", "beta"]);
    assert!(gateway.multi_pinyin());
}

#[test]
fn config_validation_around_discover() {
    // With automatic registration on, no [[backend]] needs to be written; with it off, they are still required.
    let on = "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = \"/run/pinshuo\"\n";
    let config = GatewayConfig::from_toml_str(on).expect("automatic registration on allows no [[backend]]");
    assert!(config.backend.is_empty());
    let off = "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\n";
    assert!(matches!(GatewayConfig::from_toml_str(off), Err(ConfigError::NoBackends)));

    let relative = "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = \"run/pinshuo\"\n";
    let error = GatewayConfig::from_toml_str(relative).unwrap_err();
    assert!(error.to_string().contains("gateway.discover"), "{error}");

    let zero = format!("{on}discover_timeout_ms = 0\n");
    let error = GatewayConfig::from_toml_str(&zero).unwrap_err();
    assert!(error.to_string().contains("discover_timeout_ms"), "{error}");

    // Scan interval: unset means 5000 milliseconds; 0 turns off periodic rescans; more than one hour is rejected.
    let config = GatewayConfig::from_toml_str(on).unwrap();
    assert_eq!(config.gateway.discover_interval_ms, 5000);
    let off_interval = format!("{on}discover_interval_ms = 0\n");
    assert_eq!(GatewayConfig::from_toml_str(&off_interval).unwrap().gateway.discover_interval_ms, 0);
    let normal = format!("{on}discover_interval_ms = 100\n");
    assert_eq!(GatewayConfig::from_toml_str(&normal).unwrap().gateway.discover_interval_ms, 100);
    let too_long = format!("{on}discover_interval_ms = 3600001\n");
    let error = GatewayConfig::from_toml_str(&too_long).unwrap_err();
    assert!(error.to_string().contains("discover_interval_ms"), "{error}");
}

#[tokio::test]
async fn a_late_backend_joins_the_list_in_the_same_order_as_an_all_online_start() {
    let pinyin = [Declared::Pinyin];
    // Reference: three backends start online together.
    let reference = tempfile::tempdir().unwrap();
    let _r1 = fake(reference.path(), "alpha", &pinyin, &[]).await;
    let _r2 = fake(reference.path(), "beta", &pinyin, &[(Declared::Pinyin, 5)]).await;
    let _r3 = fake(reference.path(), "gamma", &pinyin, &[(Declared::Pinyin, 200)]).await;
    let all_online = start(config(reference.path(), "", "")).await.engine_list(Capability::Pinyin);
    assert_eq!(all_online, ["beta", "alpha", "gamma"]);

    // The same backends: alpha comes online first, gamma appears before beta (arrival order and priority order both differ).
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &pinyin, &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha"]);

    let _gamma = fake(dir.path(), "gamma", &pinyin, &[(Declared::Pinyin, 200)]).await;
    until("gamma enters the list", || gateway.engine_list(Capability::Pinyin) == ["alpha", "gamma"]).await;
    let _beta = fake(dir.path(), "beta", &pinyin, &[(Declared::Pinyin, 5)]).await;
    until("the list matches the one when all start online", || gateway.engine_list(Capability::Pinyin) == all_online).await;
}

#[tokio::test]
async fn a_late_speech_socket_is_probed_and_registered() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;
    assert!(gateway.engine_list(Capability::Speech).is_empty());

    let _late = fake(dir.path(), "late", &[Declared::Speech], &[]).await;

    until("late is registered", || gateway.registered_ids() == ["alpha", "late"]).await;
    until("speech list contains late", || gateway.engine_list(Capability::Speech) == ["late"]).await;
    // The startup report only records that moment: late appeared afterwards and is not in it.
    assert_eq!(gateway.discovery().registered, ["alpha"]);
}

#[tokio::test]
async fn repeated_scans_and_a_restarted_backend_leave_one_slot_per_id() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;

    let beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    until("beta registered and online", || gateway.registered_ids() == ["alpha", "beta"] && available(&gateway, "beta")).await;

    // After several scan rounds, each id still has only one slot.
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "beta"]);

    // beta restarts: its socket disappears and comes back. A restart does not open a new slot.
    beta.shutdown().await.unwrap();
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    until("beta back online", || available(&gateway, "beta")).await;
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "beta"]);
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha", "beta"]);
}

#[tokio::test]
async fn a_socket_that_never_answers_is_retried_and_registered_once_it_answers() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;

    // late has a socket and someone listening but never handling connections: the probe times out and later scans try again.
    let silent = UnixListener::bind(dir.path().join("late.sock")).unwrap();
    // stale is a regular file, not a socket: it never becomes a slot.
    std::fs::write(dir.path().join("stale.sock"), b"").unwrap();
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha"], "sockets that do not answer and regular files are never registered");

    // It answers now: swap in a real fake backend; the socket path is the same (a fake backend clears the old socket file when it starts).
    drop(silent);
    let _late = fake(dir.path(), "late", &[Declared::Pinyin], &[]).await;
    until("late registered after answering", || gateway.registered_ids() == ["alpha", "late"]).await;
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "late"], "regular file stale never becomes a slot");
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha", "late"]);
}

#[tokio::test]
async fn a_removed_socket_keeps_its_slot_and_recovers_when_the_socket_returns() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;
    let beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    until("beta registered and online", || gateway.registered_ids() == ["alpha", "beta"] && available(&gateway, "beta")).await;

    // beta's socket file is deleted (this also happens when the process exits).
    beta.shutdown().await.unwrap();
    assert!(!dir.path().join("beta.sock").exists());
    until("beta shown as unavailable", || !available(&gateway, "beta")).await;
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "beta"], "socket is gone, slot kept");

    // Socket is back: the same slot is restored, not registered again.
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    until("beta available again", || available(&gateway, "beta")).await;
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "beta"]);
}

#[tokio::test]
async fn a_hand_written_backend_with_the_same_id_is_never_replaced_by_a_scan() {
    let dir = tempfile::tempdir().unwrap();
    // The hand-written alpha points at alpha.sock, which nobody is listening on yet, so at startup it is the only backend.
    let backends = format!(
        "[[backend]]\nid = \"alpha\"\naddress = \"unix:{}\"\nhosting = \"container\"\nrequest_timeout_ms = 1234\n",
        dir.path().join("alpha.sock").display()
    );
    let gateway = start(rescanning(dir.path(), "", &backends)).await;

    // After the socket appears, the scan sees alpha.sock, but it is already registered by the hand-written config, so it is neither probed nor replaced.
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    until("hand-written alpha connected", || available(&gateway, "alpha")).await;
    let_scans_run().await;

    assert_eq!(gateway.registered_ids(), ["alpha"], "the same id has only one slot");
    assert!(gateway.discovery().registered.is_empty());
    let alpha = gateway.config().backend.iter().find(|b| b.id == "alpha").unwrap();
    assert_eq!(alpha.request_timeout_ms, 1234, "hand-written tuning values kept");
}

#[tokio::test]
async fn with_interval_zero_nothing_is_scanned_after_startup_and_explicit_lists_stay() {
    let dir = tempfile::tempdir().unwrap();
    let both = [Declared::Pinyin, Declared::Speech];
    let _alpha = fake(dir.path(), "alpha", &both, &[]).await;
    let gateway = start(config(dir.path(), "pinyin_engines = [\"alpha\"]\nspeech_engines = [\"alpha\"]", "")).await;
    assert_eq!(gateway.config().gateway.discover_interval_ms, 0);

    // Backends that appear after startup: with interval 0 there is no scan, so nothing is registered.
    let _late = fake(dir.path(), "late", &both, &[]).await;
    let_scans_run().await;

    assert_eq!(gateway.registered_ids(), ["alpha"], "no more scanning when the interval is 0");
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha"], "written list unchanged");
    assert_eq!(gateway.engine_list(Capability::Speech), ["alpha"], "written list unchanged");
    assert!(!gateway.multi_pinyin() && !gateway.multi_speech());
}

#[tokio::test]
async fn without_discover_nothing_changes() {
    let dir = tempfile::tempdir().unwrap();
    let alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\n[[backend]]\nid = \"alpha\"\naddress = \"unix:{}\"\n",
        dir.path().join("alpha.sock").display()
    );
    let gateway = start(GatewayConfig::from_toml_str(&text).unwrap()).await;
    assert_eq!(ids(&gateway), ["alpha"], "directory is not scanned when automatic registration is off");
    assert_eq!(gateway.discovery().directory, None);
    drop(alpha);
}
