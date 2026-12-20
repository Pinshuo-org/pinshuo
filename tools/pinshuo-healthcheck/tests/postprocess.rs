//! The health-check program against the completion service (`--postprocess`, the translation container): the same verdict, another service path.

use std::time::Duration;

use pinshuo_backend_fake::{start, FakeConfig, HealthConfig, HealthState as FakeState, ListenAddr};
use pinshuo_healthcheck::{check, Mode};
use pinshuo_proto::engine::{GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse, HealthReason, HealthState};
use pinshuo_proto::postprocess::postprocess_service_server::{PostprocessService, PostprocessServiceServer};
use pinshuo_proto::postprocess::{CompleteRequest, CompleteResponse};
use tokio_stream::wrappers::UnixListenerStream;
use tonic::{Request, Response, Status};

struct Stub(HealthState, HealthReason);

#[tonic::async_trait]
impl PostprocessService for Stub {
    async fn get_capabilities(&self, _: Request<GetCapabilitiesRequest>) -> Result<Response<GetCapabilitiesResponse>, Status> {
        Err(Status::unimplemented("not needed"))
    }
    async fn get_health(&self, _: Request<GetHealthRequest>) -> Result<Response<GetHealthResponse>, Status> {
        Ok(Response::new(GetHealthResponse { state: self.0 as i32, reason: self.1 as i32, detail: String::new(), resources: None }))
    }
    async fn complete(&self, _: Request<CompleteRequest>) -> Result<Response<CompleteResponse>, Status> {
        Err(Status::unimplemented("not needed"))
    }
}

async fn verdict(state: HealthState, reason: HealthReason, mode: Mode) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("translate.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder().add_service(PostprocessServiceServer::new(Stub(state, reason))).serve_with_incoming(UnixListenerStream::new(listener)).await
    });
    let v = check(&sock, mode, Duration::from_secs(3)).await;
    server.abort();
    v.healthy
}

#[tokio::test]
async fn the_completion_service_is_judged_like_an_engine() {
    assert!(verdict(HealthState::Ready, HealthReason::None, Mode::Postprocess).await);
    assert!(verdict(HealthState::Unavailable, HealthReason::DependencyMissing, Mode::Postprocess).await, "a missing model is reported, and a restart would not help");
    assert!(!verdict(HealthState::Unavailable, HealthReason::Starting, Mode::Postprocess).await);
    assert!(!verdict(HealthState::Unavailable, HealthReason::Failed, Mode::Postprocess).await);
}

#[tokio::test]
async fn the_two_service_paths_are_not_mixed_up() {
    // The engine check against a completion service has nothing to call, and the other way round.
    assert!(!verdict(HealthState::Ready, HealthReason::None, Mode::Health).await);
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("fake.sock");
    let config = FakeConfig { health: HealthConfig { state: FakeState::Ready, detail: String::new() }, ..FakeConfig::default() };
    let server = start(ListenAddr::Unix(sock.clone()), config).await.expect("start fake backend");
    assert!(!check(&sock, Mode::Postprocess, Duration::from_secs(3)).await.healthy);
    assert!(check(&sock, Mode::Health, Duration::from_secs(3)).await.healthy);
    server.shutdown().await.expect("shutdown");
}
