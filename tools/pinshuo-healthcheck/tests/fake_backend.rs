//! Checks the health-check program against a real gRPC service (a fake backend on a Unix socket).

use std::time::Duration;

use pinshuo_backend_fake::{start, FakeConfig, HealthConfig, HealthState, ListenAddr};
use pinshuo_healthcheck::{check, Mode};

async fn verdict_for(state: HealthState, mode: Mode) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("fake.sock");
    let config = FakeConfig { health: HealthConfig { state, detail: String::new() }, ..FakeConfig::default() };
    let server = start(ListenAddr::Unix(sock.clone()), config).await.expect("start fake backend");
    let verdict = check(&sock, mode, Duration::from_secs(3)).await;
    server.shutdown().await.expect("shutdown");
    (verdict.healthy, verdict.line)
}

#[tokio::test]
async fn ready_backend_is_healthy() {
    let (healthy, line) = verdict_for(HealthState::Ready, Mode::Health).await;
    assert!(healthy, "{line}");
}

#[tokio::test]
async fn degraded_backend_is_still_healthy() {
    let (healthy, line) = verdict_for(HealthState::Degraded, Mode::Health).await;
    assert!(healthy, "{line}");
}

#[tokio::test]
async fn unavailable_backend_is_unhealthy_but_connectable() {
    let (healthy, line) = verdict_for(HealthState::Unavailable, Mode::Health).await;
    assert!(!healthy, "{line}");
    let (connectable, line) = verdict_for(HealthState::Unavailable, Mode::ConnectOnly).await;
    assert!(connectable, "{line}");
}
