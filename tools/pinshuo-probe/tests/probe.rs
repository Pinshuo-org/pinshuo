//! Tests for the checker: `cargo test -p pinshuo-probe`.
//!
//! The subjects are real in-process gRPC services: a fake backend (compliant) and a few deliberately non-compliant stubs. Assertions name the specific check IDs and results.

use std::time::Duration;

use pinshuo_backend_fake::{start, FakeConfig, HealthConfig, HealthState, ListenAddr, SpeechConfig, UtteranceEcho};
use pinshuo_probe::{connect, run, Expectation, Options, Profile, Report, Status, Target};
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::*;
use pinshuo_proto::{feature, label, Capability};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;
use tonic::{Request, Response, Status as GrpcStatus};

fn fast() -> Options {
    Options { timeout: Duration::from_secs(2), speech_timeout: Duration::from_secs(5), ..Options::default() }
}

async fn probe_fake(config: FakeConfig, options: Options) -> Report {
    let server = start(ListenAddr::Tcp("127.0.0.1:0".parse().unwrap()), config).await.expect("start fake backend");
    let ListenAddr::Tcp(addr) = server.addr().clone() else { panic!("should be a tcp address") };
    let target: Target = format!("tcp:{addr}").parse().unwrap();
    let channel = connect(&target).await.expect("connect");
    let report = run(channel, &target.to_string(), &options).await;
    server.shutdown().await.expect("shutdown");
    report
}

fn status(report: &Report, id: &str) -> Status {
    report.find(id).unwrap_or_else(|| panic!("missing check {id}:\n{}", report.render_text())).status
}

fn full_fake() -> FakeConfig {
    FakeConfig {
        supports_vocabulary: true,
        candidate_depth_pages: 3,
        speech: SpeechConfig { level: true, ..SpeechConfig::default() },
        ..FakeConfig::default()
    }
}

#[tokio::test]
async fn a_conforming_backend_passes_every_check() {
    let report = probe_fake(full_fake(), fast()).await;
    let text = report.render_text();
    assert_eq!(report.count(Status::Fail), 0, "{text}");
    assert_eq!(report.count(Status::Warn), 0, "{text}");
    assert!(report.passed(true));
    for id in ["D1", "D3", "H1", "P3", "P9", "P12", "P13", "P14", "S2", "S3", "S7", "S11", "X1", "X3"] {
        assert_eq!(status(&report, id), Status::Pass, "{id}\n{text}");
    }
    assert_eq!(report.engine_id, "fake");
    assert_eq!(report.protocol, "1.5");
}

#[tokio::test]
async fn a_backend_that_echoes_the_utterance_id_passes_s15() {
    let config = FakeConfig {
        speech: SpeechConfig { utterance_echo: UtteranceEcho::Echo, ..SpeechConfig::default() },
        ..FakeConfig::default()
    };
    let report = probe_fake(config, fast()).await;
    assert_eq!(status(&report, "S15"), Status::Pass, "{}", report.render_text());
}

#[tokio::test]
async fn a_backend_that_declares_utterance_id_but_answers_with_another_fails_s15() {
    let config = FakeConfig {
        speech: SpeechConfig { utterance_echo: UtteranceEcho::Wrong, ..SpeechConfig::default() },
        ..FakeConfig::default()
    };
    let report = probe_fake(config, fast()).await;
    assert_eq!(status(&report, "S15"), Status::Fail, "{}", report.render_text());
}

#[tokio::test]
async fn checks_follow_the_declaration() {
    let config = FakeConfig { capabilities: vec![Capability::Pinyin], ..FakeConfig::default() };
    let report = probe_fake(config, fast()).await;
    assert_eq!(report.count(Status::Fail), 0, "{}", report.render_text());
    assert!(report.find("P3").is_some());
    assert!(report.find("S2").is_none(), "voice is not checked when no voice is declared");
    assert!(report.find("X1").is_none(), "mutual exclusion is not checked with only one capability");
    assert_eq!(status(&report, "D8"), Status::Pass, "no vocabulary declared, SetVocabulary should be UNIMPLEMENTED");
    assert_eq!(status(&report, "D9"), Status::Pass, "no read-depth declared, PinyinCandidates should be UNIMPLEMENTED");
}

#[tokio::test]
async fn the_full_profile_fails_when_a_capability_is_missing() {
    let config = FakeConfig { capabilities: vec![Capability::Pinyin], ..FakeConfig::default() };
    let report = probe_fake(config, Options { profile: Profile::Full, ..fast() }).await;
    assert_eq!(status(&report, "D6"), Status::Fail);
    assert!(!report.passed(false));
}

#[tokio::test]
async fn the_declaration_profile_does_not_touch_sessions() {
    let report = probe_fake(full_fake(), Options { profile: Profile::Declaration, ..fast() }).await;
    assert!(report.find("P3").is_none());
    assert!(report.find("S2").is_none());
    assert!(report.passed(true), "{}", report.render_text());
}

#[tokio::test]
async fn require_asserts_declared_annotations_and_labels() {
    let options = Options {
        require: vec![
            "feature.pinshuo.dev/candidate-depth=1".parse::<Expectation>().unwrap(),
            "feature.pinshuo.dev/candidate-depth=2".parse().unwrap(),
            "feature.pinshuo.dev/speech-level".parse().unwrap(),
            "pinshuo.dev/kind=fake".parse().unwrap(),
            "pinshuo.dev/kind=asr".parse().unwrap(),
            "feature.pinshuo.dev/nothing".parse().unwrap(),
        ],
        ..Options { profile: Profile::Declaration, ..fast() }
    };
    let report = probe_fake(full_fake(), options).await;
    let results: Vec<Status> = report.checks.iter().filter(|c| c.id == "D7").map(|c| c.status).collect();
    assert_eq!(
        results,
        vec![Status::Pass, Status::Fail, Status::Pass, Status::Pass, Status::Fail, Status::Fail],
        "{}",
        report.render_text()
    );
}

#[tokio::test]
async fn an_unavailable_backend_skips_the_behaviour_checks() {
    let config = FakeConfig {
        health: HealthConfig { state: HealthState::Unavailable, detail: String::new() },
        ..FakeConfig::default()
    };
    let report = probe_fake(config, fast()).await;
    assert_eq!(status(&report, "H2"), Status::Warn);
    assert_eq!(status(&report, "P0"), Status::Skip);
    assert!(report.find("P3").is_none());
}

#[tokio::test]
async fn content_check_warns_and_hides_text_by_default() {
    let secret = "秘密词语";
    let config = FakeConfig {
        speech: SpeechConfig { final_text: "语音秘密内容".to_string(), ..SpeechConfig::default() },
        ..FakeConfig::default()
    };
    let hidden = Options { expect_candidates: vec![("nihao".to_string(), secret.to_string())], ..fast() };
    let report = probe_fake(config.clone(), hidden).await;
    assert_eq!(status(&report, "P14"), Status::Warn);
    assert_eq!(report.count(Status::Fail), 0);
    for output in [report.render_text(), report.render_json()] {
        assert!(!output.contains(secret), "expected text is not printed by default: {output}");
        assert!(!output.contains("语音秘密内容"), "recognized text is not printed");
        assert!(!output.contains("你好"), "candidate text is not printed");
    }

    let shown = Options { expect_candidates: vec![("nihao".to_string(), secret.to_string())], show_text: true, ..fast() };
    let report = probe_fake(config, shown).await;
    assert!(report.render_text().contains(secret), "plain text only with show_text");
}

#[tokio::test]
async fn the_json_report_is_machine_readable() {
    let report = probe_fake(FakeConfig::default(), Options { profile: Profile::Declaration, ..fast() }).await;
    let value: serde_json::Value = serde_json::from_str(&report.render_json()).expect("valid JSON");
    assert_eq!(value["engine_id"], "fake");
    assert_eq!(value["checks"][0]["id"], "D1");
    assert_eq!(value["checks"][0]["status"], "pass");
    assert_eq!(value["checks"][0]["requirement"], "MUST");
}

// ---- deliberately non-compliant stubs ----

/// Implements only declarations and health; everything else is UNIMPLEMENTED.
struct Stub(GetCapabilitiesResponse);

#[tonic::async_trait]
impl EngineService for Stub {
    async fn get_capabilities(&self, _: Request<GetCapabilitiesRequest>) -> Result<Response<GetCapabilitiesResponse>, GrpcStatus> {
        Ok(Response::new(self.0.clone()))
    }
    async fn get_health(&self, _: Request<GetHealthRequest>) -> Result<Response<GetHealthResponse>, GrpcStatus> {
        Ok(Response::new(GetHealthResponse {
            state: pinshuo_proto::engine::HealthState::Ready as i32,
            reason: HealthReason::None as i32,
            detail: String::new(),
            resources: None,
        }))
    }
    async fn pinyin_key(&self, _: Request<PinyinKeyRequest>) -> Result<Response<PinyinKeyResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn pinyin_select(&self, _: Request<PinyinSelectRequest>) -> Result<Response<PinyinSelectResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn pinyin_reset(&self, _: Request<PinyinResetRequest>) -> Result<Response<PinyinResetResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn pinyin_candidates(&self, _: Request<PinyinCandidatesRequest>) -> Result<Response<PinyinCandidatesResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn speech_press(&self, _: Request<SpeechPressRequest>) -> Result<Response<SpeechPressResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn speech_release(&self, _: Request<SpeechReleaseRequest>) -> Result<Response<SpeechReleaseResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn speech_poll(&self, _: Request<SpeechPollRequest>) -> Result<Response<SpeechPollResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn speech_ack(&self, _: Request<SpeechAckRequest>) -> Result<Response<SpeechAckResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn speech_cancel(&self, _: Request<SpeechCancelRequest>) -> Result<Response<SpeechCancelResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    type SpeechAudioStream = pinshuo_proto::NoSpeechAudio;

    async fn speech_audio(
        &self,
        _: tonic::Request<tonic::Streaming<pinshuo_proto::engine::SpeechAudioIn>>,
    ) -> Result<tonic::Response<Self::SpeechAudioStream>, tonic::Status> {
        pinshuo_proto::speech_audio_unimplemented()
    }

    async fn speech_level(&self, _: Request<SpeechLevelRequest>) -> Result<Response<SpeechLevelResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
    async fn set_vocabulary(&self, _: Request<SetVocabularyRequest>) -> Result<Response<SetVocabularyResponse>, GrpcStatus> {
        Err(GrpcStatus::unimplemented("stub"))
    }
}

async fn probe_stub(declaration: GetCapabilitiesResponse, options: Options) -> Report {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(
        Server::builder()
            .add_service(EngineServiceServer::new(Stub(declaration)))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let target: Target = format!("tcp:{addr}").parse().unwrap();
    let channel = connect(&target).await.expect("connect");
    let report = run(channel, &target.to_string(), &options).await;
    task.abort();
    report
}

#[tokio::test]
async fn a_different_major_version_fails() {
    let mut declaration = GetCapabilitiesResponse::new("stub").with_capability(Capability::Pinyin);
    declaration.protocol = Some(ProtocolVersion { major: 2, minor: 0 });
    let report = probe_stub(declaration, Options { profile: Profile::Declaration, ..fast() }).await;
    assert_eq!(status(&report, "D2"), Status::Fail);
}

#[tokio::test]
async fn an_invalid_declaration_fails_and_a_suspicious_one_warns() {
    let bad = GetCapabilitiesResponse::new("stub")
        .with_capability(Capability::Pinyin)
        .with_annotation("no-prefix", "1")
        .with_feature(feature::SPEECH_LEVEL);
    let report = probe_stub(bad, Options { profile: Profile::Declaration, ..fast() }).await;
    assert_eq!(status(&report, "D3"), Status::Fail);
    let detail = &report.find("D3").unwrap().detail;
    assert!(detail.contains("no-prefix") && detail.contains(feature::SPEECH_LEVEL), "{detail}");

    let odd = GetCapabilitiesResponse::new("stub")
        .with_capability(Capability::Pinyin)
        .with_label(label::KIND, "ime")
        .with_annotation("feature.pinshuo.dev/vocabluary", "1");
    let report = probe_stub(odd, Options { profile: Profile::Declaration, ..fast() }).await;
    assert_eq!(status(&report, "D3"), Status::Pass);
    assert_eq!(status(&report, "D4"), Status::Warn);
    assert!(report.passed(false) && !report.passed(true), "warnings count as failures under strict");
}

#[tokio::test]
async fn a_declared_capability_that_is_unimplemented_fails() {
    let declaration = GetCapabilitiesResponse::new("stub").with_engine_version("1").with_capability(Capability::Pinyin);
    let report = probe_stub(declaration, fast()).await;
    assert_eq!(status(&report, "P3"), Status::Fail);
    assert!(report.count(Status::Fail) > 0);
}
