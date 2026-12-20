//! The `postprocess` profile against a small stand-in completion service (the profile checks the contract of `protocol/postprocess/`, not any one model; the local translation container it was written for
//! was removed in decision 0068).

use std::time::Duration;

use pinshuo_probe::{connect, run, Options, Profile, Report, Status, Target};
use pinshuo_proto::engine::{GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse, HealthReason, HealthState};
use pinshuo_proto::postprocess::postprocess_service_server::{PostprocessService, PostprocessServiceServer};
use pinshuo_proto::postprocess::{CompleteRequest, CompleteResponse, CompleteStatus};
use pinshuo_proto::{feature, label};
use tokio::net::UnixListener;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::{Request, Response, Status as GrpcStatus};

/// A completion service that translates one declared instruction and refuses the rest.
#[derive(Clone)]
struct Stand {
    /// What a translation answers.
    answer: &'static str,
    ready: bool,
}

#[tonic::async_trait]
impl PostprocessService for Stand {
    async fn get_capabilities(&self, _: Request<GetCapabilitiesRequest>) -> Result<Response<GetCapabilitiesResponse>, GrpcStatus> {
        Ok(Response::new(GetCapabilitiesResponse::new("stand").with_engine_version("0.0.0").with_label(label::KIND, "postprocess").with_feature(feature::TRANSLATION)))
    }

    async fn get_health(&self, _: Request<GetHealthRequest>) -> Result<Response<GetHealthResponse>, GrpcStatus> {
        let (state, reason) = if self.ready { (HealthState::Ready, HealthReason::None) } else { (HealthState::Unavailable, HealthReason::DependencyMissing) };
        Ok(Response::new(GetHealthResponse { state: state as i32, reason: reason as i32, detail: String::new(), resources: None }))
    }

    async fn complete(&self, request: Request<CompleteRequest>) -> Result<Response<CompleteResponse>, GrpcStatus> {
        let request = request.into_inner();
        let declared = request.instruction.starts_with("Translate the text into") && !request.text.trim().is_empty();
        let (status, text) = if declared { (CompleteStatus::Done, self.answer.to_string()) } else { (CompleteStatus::Refused, String::new()) };
        Ok(Response::new(CompleteResponse { status: status as i32, text, elapsed_ms: 1 }))
    }
}

async fn probe(service: Stand) -> Report {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stand.sock");
    let listener = UnixListener::bind(&path).unwrap();
    tokio::spawn(async move { tonic::transport::Server::builder().add_service(PostprocessServiceServer::new(service)).serve_with_incoming(UnixListenerStream::new(listener)).await });
    let target: Target = format!("unix:{}", path.display()).parse().unwrap();
    let channel = connect(&target).await.expect("connect");
    let options = Options { profile: Profile::Postprocess, timeout: Duration::from_secs(3), ..Options::default() };
    run(channel, &target.to_string(), &options).await
}

fn status(report: &Report, id: &str) -> Status {
    report.find(id).unwrap_or_else(|| panic!("missing check {id}:\n{}", report.render_text())).status
}

#[tokio::test]
async fn a_service_that_answers_passes_every_check() {
    let report = probe(Stand { answer: "Hello, the weather is nice today.", ready: true }).await;
    assert!(report.passed(false), "{}", report.render_text());
    for id in ["D1", "D2", "D3", "D5", "D6", "H1", "C1", "C2", "C3", "C4"] {
        assert_eq!(status(&report, id), Status::Pass, "{id}:\n{}", report.render_text());
    }
    assert_eq!(report.engine_id, "stand");
    // The text of the answer is not in the report unless asked for.
    assert!(!report.render_text().contains("Hello, the weather"), "{}", report.render_text());
}

#[tokio::test]
async fn a_service_that_gives_nothing_fails_the_translation_check() {
    let report = probe(Stand { answer: "", ready: true }).await;
    assert_eq!(status(&report, "C1"), Status::Fail, "{}", report.render_text());
    assert!(!report.passed(false));
}

#[tokio::test]
async fn a_service_that_is_not_ready_does_not_get_to_the_behavior_checks() {
    let report = probe(Stand { answer: "Hello", ready: false }).await;
    assert_eq!(status(&report, "C0"), Status::Skip, "{}", report.render_text());
    assert_eq!(status(&report, "H2"), Status::Warn);
}

#[tokio::test]
async fn an_engine_backend_is_not_a_completion_service() {
    use pinshuo_backend_fake::{start, FakeConfig, ListenAddr};
    let server = start(ListenAddr::Tcp("127.0.0.1:0".parse().unwrap()), FakeConfig::default()).await.expect("start fake backend");
    let ListenAddr::Tcp(addr) = server.addr().clone() else { panic!("tcp") };
    let target: Target = format!("tcp:{addr}").parse().unwrap();
    let channel = connect(&target).await.unwrap();
    let options = Options { profile: Profile::Postprocess, timeout: Duration::from_secs(2), ..Options::default() };
    let report = run(channel, &target.to_string(), &options).await;
    assert_eq!(status(&report, "D1"), Status::Fail, "{}", report.render_text());
    server.shutdown().await.expect("shutdown");
}
