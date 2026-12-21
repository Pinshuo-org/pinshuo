//! Behaviour of the adapter backend against a fake recognition service (same JSON-line interface). No real recognition engine or microphone is needed.

use std::path::Path;
use std::sync::{Arc, Mutex};

use pinshuo_backend_asr::{Config, Service};
use pinshuo_proto::engine::engine_service_server::EngineService;
use pinshuo_proto::engine::speech_poll_result::State;
use pinshuo_proto::engine::{
    speech_ack_response, speech_cancel_response, speech_poll_response, speech_press_response,
    set_vocabulary_response, speech_release_response, ErrorCode,
    GetCapabilitiesRequest, GetHealthRequest, HealthReason, HealthState, SetVocabularyRequest,
    SpeechAckRequest, SpeechCancelRequest, SpeechPollRequest, SpeechPressRequest,
    SpeechReleaseRequest,
};
use pinshuo_proto::{feature, label, Capability, Level};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tonic::Request;

/// Script of the fake service: each `speech.poll` takes the next entry; after the last one it keeps returning that.
#[derive(Clone)]
struct Fake {
    state: Arc<Mutex<FakeState>>,
}

struct FakeState {
    status: String,
    polls: Vec<String>,
    next: usize,
    release_reply: String,
    busy: bool,
    holder: Option<u32>,
    connections: u32,
    cancels: u32,
    dropped: u32,
    /// Every vocabulary received (params.phrases of vocabulary.set).
    vocabulary: Vec<Vec<String>>,
    /// The service refuses the vocabulary.
    vocabulary_refuse: bool,
}

impl Fake {
    fn start(dir: &Path, status: &str, polls: &[&str]) -> Fake {
        let fake = Fake {
            state: Arc::new(Mutex::new(FakeState {
                status: status.to_string(),
                polls: polls.iter().map(|s| s.to_string()).collect(),
                next: 0,
                release_reply: "{\"ok\":true,\"result\":{}}".to_string(),
                busy: false,
                holder: None,
                connections: 0,
                cancels: 0,
                dropped: 0,
                vocabulary: Vec::new(),
                vocabulary_refuse: false,
            })),
        };
        let listener = UnixListener::bind(dir.join("api.sock")).unwrap();
        let shared = fake.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let id = {
                    let mut s = shared.state.lock().unwrap();
                    s.connections += 1;
                    s.connections
                };
                tokio::spawn(shared.clone().serve(stream, id));
            }
        });
        fake
    }

    async fn serve(self, stream: tokio::net::UnixStream, id: u32) {
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            let method = value["method"].as_str().unwrap().to_string();
            let reply = {
                let mut s = self.state.lock().unwrap();
                match method.as_str() {
                    "status" => format!(
                        "{{\"ok\":true,\"result\":{{\"api\":1,\"state\":\"{}\",\"backend\":\"fake\"}}}}",
                        s.status
                    ),
                    "speech.press" => {
                        if s.holder.is_some() || s.busy {
                            "{\"ok\":false,\"error\":\"speech_busy\"}".to_string()
                        } else {
                            s.holder = Some(id);
                            s.next = 0;
                            "{\"ok\":true,\"result\":{\"session\":7}}".to_string()
                        }
                    }
                    "speech.release" => s.release_reply.clone(),
                    "speech.poll" => {
                        let i = s.next.min(s.polls.len() - 1);
                        s.next += 1;
                        let p = s.polls[i].clone();
                        if p.starts_with("ERR:") {
                            s.holder = None;
                            format!("{{\"ok\":false,\"error\":\"{}\"}}", &p[4..])
                        } else {
                            if p.contains("no_speech") {
                                s.holder = None;
                            }
                            format!("{{\"ok\":true,\"result\":{p}}}")
                        }
                    }
                    "speech.ack" => {
                        if s.next == 0 {
                            "{\"ok\":false,\"error\":\"final_not_ready\"}".to_string()
                        } else {
                            s.holder = None;
                            "{\"ok\":true,\"result\":{}}".to_string()
                        }
                    }
                    "vocabulary.set" => {
                        let phrases: Vec<String> = value["params"]["phrases"]
                            .as_array()
                            .map(|list| {
                                list.iter()
                                    .map(|p| p.as_str().unwrap().to_string())
                                    .collect()
                            })
                            .unwrap_or_default();
                        if s.vocabulary_refuse {
                            "{\"ok\":false,\"error\":\"invalid_vocabulary\"}".to_string()
                        } else {
        // The service adopts at most two entries, so the test can tell that the "adopted count" comes from the service's reply.
                            let accepted = phrases.len().min(2);
                            s.vocabulary.push(phrases);
                            format!("{{\"ok\":true,\"result\":{{\"accepted\":{accepted}}}}}")
                        }
                    }
                    "speech.cancel" => {
                        s.cancels += 1;
                        s.holder = None;
                        "{\"ok\":true,\"result\":{}}".to_string()
                    }
                    _ => "{\"ok\":false,\"error\":\"unknown_method\"}".to_string(),
                }
            };
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        }
        // Connection dropped: the holder gives up with it (consistent with the real service's drop_owner).
        let mut s = self.state.lock().unwrap();
        if s.holder == Some(id) {
            s.holder = None;
            s.dropped += 1;
        }
    }
}

fn service(dir: &Path) -> Service {
    Service::new(Config::new("fake", dir.join("api.sock"))).unwrap()
}

macro_rules! call {
    ($svc:expr, $method:ident, $req:expr, $outcome:path) => {
        match $svc
            .$method(Request::new($req))
            .await
            .unwrap()
            .into_inner()
            .outcome
            .unwrap()
        {
            $outcome(v) => Ok(v),
            _ => Err(()),
        }
    };
}

macro_rules! err_code {
    ($resp:expr, $variant:ident) => {{
        match $resp.await.unwrap().into_inner().outcome.unwrap() {
            speech_press_response::Outcome::Error(e) => e.code,
            _ => panic!("expected error"),
        }
    }};
}

async fn press(svc: &Service, id: &str) -> Result<(), ()> {
    call!(
        svc,
        speech_press,
        SpeechPressRequest {
            session_id: id.into(), ..Default::default() },
        speech_press_response::Outcome::Result
    )
}
async fn release(svc: &Service, id: &str) -> Result<(), ()> {
    call!(
        svc,
        speech_release,
        SpeechReleaseRequest {
            session_id: id.into()
        },
        speech_release_response::Outcome::Result
    )
}
async fn poll(svc: &Service, id: &str) -> Result<Option<State>, i32> {
    match svc
        .speech_poll(Request::new(SpeechPollRequest {
            session_id: id.into(),
        }))
        .await
        .unwrap()
        .into_inner()
        .outcome
        .unwrap()
    {
        speech_poll_response::Outcome::Result(r) => Ok(r.state),
        speech_poll_response::Outcome::Error(e) => Err(e.code),
    }
}
async fn ack(svc: &Service, id: &str) -> Result<(), i32> {
    match svc
        .speech_ack(Request::new(SpeechAckRequest {
            session_id: id.into(),
        }))
        .await
        .unwrap()
        .into_inner()
        .outcome
        .unwrap()
    {
        speech_ack_response::Outcome::Result(()) => Ok(()),
        speech_ack_response::Outcome::Error(e) => Err(e.code),
    }
}

#[tokio::test]
async fn declares_speech_only_with_its_engine_id() {
    let dir = tempfile::tempdir().unwrap();
    let svc = service(dir.path());
    let caps = svc
        .get_capabilities(Request::new(GetCapabilitiesRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(caps.capabilities(), vec![Capability::Speech]);
    assert_eq!(caps.engine_id, "fake");
    assert_eq!(caps.labels.get(label::KIND).map(String::as_str), Some("asr"));
    assert!(!caps.feature_enabled(feature::EXCLUSIVE));
    assert!(!caps.feature_enabled(feature::SPEECH_LEVEL));
    let errors: Vec<_> = caps.validate().into_iter().filter(|i| i.level == Level::Error).collect();
    assert!(errors.is_empty(), "capability declaration is non-compliant:{errors:?}");
}

/// Decision 0070: the `utterance_id` of the press comes back in every poll result; a press without one gets an empty echo.
#[tokio::test]
async fn polls_echo_the_utterance_id_of_the_press() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = Fake::start(dir.path(), "ready", &["{\"kind\":\"pending\"}", "{\"kind\":\"pending\"}"]);
    let svc = service(dir.path());
    let pressed = svc
        .speech_press(Request::new(SpeechPressRequest {
            session_id: "a".into(),
            utterance_id: "0b9d3c5e-1111-4222-8333-444455556666".into(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert!(matches!(pressed.outcome, Some(speech_press_response::Outcome::Result(()))));
    let polled = svc
        .speech_poll(Request::new(SpeechPollRequest { session_id: "a".into() }))
        .await
        .unwrap()
        .into_inner();
    match polled.outcome.unwrap() {
        speech_poll_response::Outcome::Result(r) => assert_eq!(r.utterance_id, "0b9d3c5e-1111-4222-8333-444455556666"),
        other => panic!("expected a result, got {other:?}"),
    }
    svc.speech_cancel(Request::new(SpeechCancelRequest { session_id: "a".into() })).await.unwrap();
}

#[tokio::test]
async fn a_full_session_goes_pending_draft_final_ack() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = Fake::start(
        dir.path(),
        "ready",
        &[
            "{\"kind\":\"pending\"}",
            "{\"kind\":\"draft\",\"text\":\"你好\"}",
            "{\"kind\":\"final\",\"text\":\"你好世界\"}",
        ],
    );
    let svc = service(dir.path());
    press(&svc, "s1").await.unwrap();
    release(&svc, "s1").await.unwrap();
    assert!(matches!(
        poll(&svc, "s1").await.unwrap(),
        Some(State::Pending(_))
    ));
    match poll(&svc, "s1").await.unwrap() {
        Some(State::Draft(d)) => assert_eq!(d.text, "你好"),
        other => panic!("{other:?}"),
    }
    match poll(&svc, "s1").await.unwrap() {
        Some(State::FinalResult(f)) => assert_eq!(f.text, "你好世界"),
        other => panic!("{other:?}"),
    }
    ack(&svc, "s1").await.unwrap();
    // Session ended: polling the same session id again is an unknown session.
    assert_eq!(
        poll(&svc, "s1").await.unwrap_err(),
        ErrorCode::UnknownSession as i32
    );
}

#[tokio::test]
async fn another_session_is_held_out_until_the_first_ends() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = Fake::start(dir.path(), "ready", &["{\"kind\":\"pending\"}"]);
    let svc = service(dir.path());
    press(&svc, "a").await.unwrap();
    let held = svc.speech_press(Request::new(SpeechPressRequest {
        session_id: "b".into(), ..Default::default() }));
    assert_eq!(err_code!(held, X), ErrorCode::EngineHeldBySpeech as i32);
    let cancel = svc
        .speech_cancel(Request::new(SpeechCancelRequest {
            session_id: "a".into(),
        }))
        .await
        .unwrap()
        .into_inner()
        .outcome
        .unwrap();
    assert!(matches!(
        cancel,
        speech_cancel_response::Outcome::Result(())
    ));
    press(&svc, "b").await.unwrap();
}

#[tokio::test]
async fn a_tap_reported_at_release_ends_as_no_speech_on_the_next_poll() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(dir.path(), "ready", &["{\"kind\":\"pending\"}"]);
    fake.state.lock().unwrap().release_reply =
        "{\"ok\":true,\"result\":{\"kind\":\"no_speech\"}}".to_string();
    let svc = service(dir.path());
    press(&svc, "s").await.unwrap();
    release(&svc, "s").await.unwrap();
    assert!(matches!(
        poll(&svc, "s").await.unwrap(),
        Some(State::NoSpeech(_))
    ));
    assert_eq!(
        poll(&svc, "s").await.unwrap_err(),
        ErrorCode::UnknownSession as i32
    );
}

#[tokio::test]
async fn no_speech_from_the_service_ends_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = Fake::start(dir.path(), "ready", &["{\"kind\":\"no_speech\"}"]);
    let svc = service(dir.path());
    press(&svc, "s").await.unwrap();
    release(&svc, "s").await.unwrap();
    assert!(matches!(
        poll(&svc, "s").await.unwrap(),
        Some(State::NoSpeech(_))
    ));
    press(&svc, "t").await.unwrap();
}

#[tokio::test]
async fn a_failed_recognition_is_unavailable_and_frees_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = Fake::start(dir.path(), "ready", &["ERR:recognition_failed"]);
    let svc = service(dir.path());
    press(&svc, "s").await.unwrap();
    release(&svc, "s").await.unwrap();
    assert_eq!(
        poll(&svc, "s").await.unwrap_err(),
        ErrorCode::EngineUnavailable as i32
    );
    press(&svc, "t").await.unwrap();
}

#[tokio::test]
async fn ack_before_the_final_keeps_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let _fake = Fake::start(
        dir.path(),
        "ready",
        &["{\"kind\":\"final\",\"text\":\"好\"}"],
    );
    let svc = service(dir.path());
    press(&svc, "s").await.unwrap();
    release(&svc, "s").await.unwrap();
    assert_eq!(
        ack(&svc, "s").await.unwrap_err(),
        ErrorCode::FinalNotReady as i32
    );
    assert!(matches!(
        poll(&svc, "s").await.unwrap(),
        Some(State::FinalResult(_))
    ));
    ack(&svc, "s").await.unwrap();
}

#[tokio::test]
async fn cancel_tells_the_service_and_unknown_sessions_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(dir.path(), "ready", &["{\"kind\":\"pending\"}"]);
    let svc = service(dir.path());
    let missing = svc
        .speech_cancel(Request::new(SpeechCancelRequest {
            session_id: "x".into(),
        }))
        .await
        .unwrap()
        .into_inner()
        .outcome
        .unwrap();
    assert!(
        matches!(missing, speech_cancel_response::Outcome::Error(e) if e.code == ErrorCode::UnknownSession as i32)
    );
    press(&svc, "s").await.unwrap();
    let _ = svc
        .speech_cancel(Request::new(SpeechCancelRequest {
            session_id: "s".into(),
        }))
        .await
        .unwrap();
    assert_eq!(fake.state.lock().unwrap().cancels, 1);
}

#[tokio::test]
async fn health_follows_the_service_state() {
    let dir = tempfile::tempdir().unwrap();
    let svc = service(dir.path());
    // No service is listening.
    let h = svc
        .get_health(Request::new(GetHealthRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(h.state, HealthState::Unavailable as i32);
    assert_eq!(h.reason, HealthReason::DependencyMissing as i32);

    let fake = Fake::start(dir.path(), "starting", &["{\"kind\":\"pending\"}"]);
    let h = svc
        .get_health(Request::new(GetHealthRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        (h.state, h.reason),
        (
            HealthState::Unavailable as i32,
            HealthReason::Starting as i32
        )
    );
    fake.state.lock().unwrap().status = "ready".into();
    let h = svc
        .get_health(Request::new(GetHealthRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        (h.state, h.reason),
        (HealthState::Ready as i32, HealthReason::None as i32)
    );
    fake.state.lock().unwrap().status = "stopped".into();
    let h = svc
        .get_health(Request::new(GetHealthRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        (h.state, h.reason),
        (HealthState::Unavailable as i32, HealthReason::Failed as i32)
    );
}

#[tokio::test]
async fn press_while_the_service_is_down_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let svc = service(dir.path());
    let resp = svc.speech_press(Request::new(SpeechPressRequest {
        session_id: "s".into(), ..Default::default() }));
    assert_eq!(err_code!(resp, X), ErrorCode::EngineUnavailable as i32);
}

fn vocabulary_service(dir: &Path) -> Service {
    let mut config = Config::new("fake", dir.join("api.sock"));
    config.vocabulary = true;
    Service::new(config).unwrap()
}

async fn set_vocabulary(svc: &Service, phrases: &[&str]) -> Result<u32, i32> {
    match svc
        .set_vocabulary(Request::new(SetVocabularyRequest {
            phrases: phrases.iter().map(|p| p.to_string()).collect(),
        }))
        .await
        .unwrap()
        .into_inner()
        .outcome
        .unwrap()
    {
        set_vocabulary_response::Outcome::Result(result) => Ok(result.accepted),
        set_vocabulary_response::Outcome::Error(e) => Err(e.code),
    }
}

#[tokio::test]
async fn declares_vocabulary_only_when_configured_to() {
    let dir = tempfile::tempdir().unwrap();
    let plain = service(dir.path())
        .get_capabilities(Request::new(GetCapabilitiesRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert!(!plain.feature_enabled(feature::VOCABULARY));
    let with = vocabulary_service(dir.path())
        .get_capabilities(Request::new(GetCapabilitiesRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert!(with.feature_enabled(feature::VOCABULARY));
    let errors: Vec<_> = with.validate().into_iter().filter(|i| i.level == Level::Error).collect();
    assert!(errors.is_empty(), "capability declaration is non-compliant:{errors:?}");
}

#[tokio::test]
async fn declares_a_speech_priority_only_when_configured_to() {
    use pinshuo_proto::Capability;
    let dir = tempfile::tempdir().unwrap();
    let plain = service(dir.path())
        .get_capabilities(Request::new(GetCapabilitiesRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(plain.priority(Capability::Speech), None);
    let mut config = Config::new("fake", dir.path().join("api.sock"));
    config.speech_priority = Some(40);
    let ranked = Service::new(config)
        .unwrap()
        .get_capabilities(Request::new(GetCapabilitiesRequest {}))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(ranked.priority(Capability::Speech), Some(40));
    let issues: Vec<_> = ranked.validate();
    assert!(issues.is_empty(), "capability declaration is non-compliant:{issues:?}");
}

#[tokio::test]
async fn the_vocabulary_is_forwarded_and_the_accepted_count_comes_from_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(dir.path(), "ready", &["{\"kind\":\"pending\"}"]);
    let svc = vocabulary_service(dir.path());
    assert_eq!(set_vocabulary(&svc, &["HagiCode", "热词", "第三个"]).await, Ok(2));
    assert_eq!(
        fake.state.lock().unwrap().vocabulary,
        vec![vec!["HagiCode".to_string(), "热词".to_string(), "第三个".to_string()]]
    );
        // An empty table is forwarded too: it makes the service forget the previous vocabulary.
    assert_eq!(set_vocabulary(&svc, &[]).await, Ok(0));
    assert_eq!(fake.state.lock().unwrap().vocabulary.len(), 2);
}

#[tokio::test]
async fn a_backend_not_configured_for_vocabulary_refuses_without_calling_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(dir.path(), "ready", &["{\"kind\":\"pending\"}"]);
    let svc = service(dir.path());
    let status = svc
        .set_vocabulary(Request::new(SetVocabularyRequest {
            phrases: vec!["x".to_string()],
        }))
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::Unimplemented);
    assert!(fake.state.lock().unwrap().vocabulary.is_empty());
}

#[tokio::test]
async fn a_service_that_refuses_the_vocabulary_is_an_invalid_request() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Fake::start(dir.path(), "ready", &["{\"kind\":\"pending\"}"]);
    fake.state.lock().unwrap().vocabulary_refuse = true;
    let svc = vocabulary_service(dir.path());
    assert_eq!(
        set_vocabulary(&svc, &["x"]).await,
        Err(ErrorCode::InvalidRequest as i32)
    );
}

#[tokio::test]
async fn the_vocabulary_while_the_service_is_down_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let svc = vocabulary_service(dir.path());
    assert_eq!(
        set_vocabulary(&svc, &["x"]).await,
        Err(ErrorCode::EngineUnavailable as i32)
    );
}
