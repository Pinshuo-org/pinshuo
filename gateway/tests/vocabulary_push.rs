//! Tests for vocabulary push (decision 0008): `cargo test -p pinshuo-gateway --test vocabulary_push`。
//!
//! A real Gateway plus a fake backend (declaring or not declaring the vocabulary capability). Covers: one push first on a new connection, another push after the vocabulary file changes,
//! an empty table pushed when the vocabulary is emptied, no push when there is no vocabulary, and backends that do not declare the vocabulary capability are never called. Every wait has an upper bound.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeServer, ListenAddr as FakeListen,
};
use pinshuo_gateway::{Capability, Gateway, GatewayConfig, ServiceState};
use pinshuo_proto::Capability as EngineCapability;

const WAIT: Duration = Duration::from_secs(10);

fn unique_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pinshuo-push-test-{tag}-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(dir.join("voice-terms")).unwrap();
    std::fs::create_dir_all(dir.join("hotwords")).unwrap();
    dir
}

fn write(dir: &Path, kind: &str, text: &str) {
    std::fs::write(dir.join(kind).join("test.txt"), text).unwrap();
}

async fn start_fake(supports_vocabulary: bool) -> FakeServer {
    let config = FakeConfig {
        capabilities: vec![EngineCapability::Speech],
        supports_vocabulary,
        ..FakeConfig::default()
    };
    let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)));
    tokio::time::timeout(WAIT, start_fake_server(listen, config))
        .await
        .expect("starting fake backend timed out")
        .expect("fake backend should start")
}

fn port_of(server: &FakeServer) -> u16 {
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listener should return a tcp address");
    };
    addr.port()
}

async fn start_gateway(fake: &FakeServer, vocabulary_dir: &Path) -> Gateway {
    let text = format!(
        "[gateway]\nlisten = \"unix:/run/pinshuo-test/gateway.sock\"\nvocabulary_dir = {:?}\n\
         \n[[backend]]\nid = \"fake\"\naddress = \"tcp:127.0.0.1:{}\"\n\
         request_timeout_ms = 500\nconnect_timeout_ms = 500\n\
         health_interval_ms = 50\nretry_initial_ms = 50\nretry_max_ms = 200\n",
        vocabulary_dir.to_str().unwrap(),
        port_of(fake)
    );
    let config = GatewayConfig::from_toml_str(&text).expect("test config should be valid");
    let gateway = tokio::time::timeout(WAIT, Gateway::start(config))
        .await
        .expect("Gateway start timed out")
        .expect("Gateway should start");
    let deadline = Instant::now() + WAIT;
    while gateway.capability(Capability::Speech).state != ServiceState::Available {
        assert!(Instant::now() < deadline, "speech capability stayed unavailable");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    gateway
}

/// Waits until the fake backend has received the vocabulary `calls` times, and returns the most recent vocabulary.
async fn wait_for_calls(fake: &FakeServer, calls: u32) -> Vec<String> {
    let deadline = Instant::now() + WAIT;
    loop {
        let (phrases, got) = fake.vocabulary();
        if got >= calls {
            return phrases;
        }
        assert!(
            Instant::now() < deadline,
            "fake backend received the vocabulary only {got} times within {WAIT:?}, expected {calls}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn the_vocabulary_is_pushed_once_on_a_new_connection_with_terms_first() {
    let dir = unique_dir("connect");
    write(&dir, "voice-terms", "HagiCode | Hegic Code\n");
    write(&dir, "hotwords", "热词 reci\nHagiCode hagicode\n");
    let fake = start_fake(true).await;
    let _gateway = start_gateway(&fake, &dir).await;
    let phrases = wait_for_calls(&fake, 1).await;
    assert_eq!(phrases, vec!["HagiCode", "热词"], "correct spelling of terms comes first; de-duplicated");
    // Content unchanged, so no resend.
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(fake.vocabulary().1, 1, "vocabulary unchanged, so no push");
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn editing_the_files_pushes_the_new_vocabulary_without_a_restart() {
    let dir = unique_dir("edit");
    write(&dir, "hotwords", "热词 reci\n");
    let fake = start_fake(true).await;
    let _gateway = start_gateway(&fake, &dir).await;
    assert_eq!(wait_for_calls(&fake, 1).await, vec!["热词"]);
    let edited = Instant::now();
    write(&dir, "hotwords", "热词 reci\n新词 xinci\n");
    assert_eq!(wait_for_calls(&fake, 2).await, vec!["热词", "新词"]);
    // After a successful push, a vocabulary change is sent again quickly (only after a failure is there a retry interval).
    assert!(
        edited.elapsed() < Duration::from_secs(3),
        "resent only after {:?} following a file change",
        edited.elapsed()
    );
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn emptying_the_vocabulary_pushes_an_empty_list_so_the_backend_forgets() {
    let dir = unique_dir("empty");
    write(&dir, "hotwords", "热词 reci\n");
    let fake = start_fake(true).await;
    let _gateway = start_gateway(&fake, &dir).await;
    assert_eq!(wait_for_calls(&fake, 1).await, vec!["热词"]);
    write(&dir, "hotwords", "# 都删了\n");
    assert!(wait_for_calls(&fake, 2).await.is_empty());
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn nothing_is_pushed_when_there_is_no_vocabulary() {
    let dir = unique_dir("none");
    let fake = start_fake(true).await;
    let _gateway = start_gateway(&fake, &dir).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(fake.vocabulary().1, 0, "a backend on a new connection has no vocabulary to begin with, so an empty table need not be sent");
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_backend_that_does_not_declare_vocabulary_is_never_called() {
    let dir = unique_dir("undeclared");
    write(&dir, "hotwords", "热词 reci\n");
    let fake = start_fake(false).await;
    let _gateway = start_gateway(&fake, &dir).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        fake.vocabulary().1,
        0,
        "did not declare supports_vocabulary, so the Gateway does not call SetVocabulary"
    );
    std::fs::remove_dir_all(dir).ok();
}
