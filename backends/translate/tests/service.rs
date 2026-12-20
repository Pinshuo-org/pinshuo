//! The adapter's service against a fake `llama-server`: answers, a stall cut at its deadline, garbage, nothing, a model that is loading or busy, the declaration and the health states.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::{closed_port, serve, Fake, Mode, TRANSLATE_TO_ENGLISH};
use pinshuo_backend_translate::Config;
use pinshuo_proto::engine::{GetCapabilitiesRequest, GetHealthRequest, HealthReason, HealthState};
use pinshuo_proto::postprocess::{CompleteRequest, CompleteStatus};
use pinshuo_proto::{feature, label};
use tonic::Code;

fn request(text: &str, deadline_ms: u32) -> CompleteRequest {
    CompleteRequest { instruction: TRANSLATE_TO_ENGLISH.to_string(), text: text.to_string(), deadline_ms }
}

#[tokio::test]
async fn a_translation_is_answered_with_done_and_the_prompt_is_as_measured() {
    let fake = Fake::start(Mode::Answer("  Hello, world.  ".into())).await;
    let dir = tempfile::tempdir().unwrap();
    let mut client = serve(dir.path(), Config::new("translate", fake.addr)).await;
    let r = client.complete(request("你好,世界。", 2000)).await.unwrap().into_inner();
    assert_eq!(r.status, CompleteStatus::Done as i32);
    assert_eq!(r.text, "Hello, world.");
    let seen = fake.requests();
    assert_eq!(seen.len(), 1);
    let body = &seen[0];
    // One user message: the instruction, a blank line, the text. Greedy, no prompt cache, a bounded answer.
    assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], format!("{TRANSLATE_TO_ENGLISH}\n\n你好,世界。"));
    assert_eq!(body["temperature"], 0);
    assert_eq!(body["top_k"], 1);
    assert_eq!(body["cache_prompt"], false);
    assert_eq!(body["stream"], false);
    let max_tokens = body["max_tokens"].as_u64().unwrap();
    assert!((64..=512).contains(&max_tokens), "{max_tokens}");
}

#[tokio::test]
async fn a_chunked_answer_is_read() {
    let fake = Fake::start(Mode::Chunked("Good morning".into())).await;
    let dir = tempfile::tempdir().unwrap();
    let mut client = serve(dir.path(), Config::new("translate", fake.addr)).await;
    let r = client.complete(request("早上好", 2000)).await.unwrap().into_inner();
    assert_eq!((r.status, r.text.as_str()), (CompleteStatus::Done as i32, "Good morning"));
}

#[tokio::test]
async fn a_stalled_model_is_cut_at_the_deadline_and_the_server_is_told_to_stop() {
    let fake = Fake::start(Mode::Stall).await;
    let dir = tempfile::tempdir().unwrap();
    let mut client = serve(dir.path(), Config::new("translate", fake.addr)).await;
    let started = Instant::now();
    let error = client.complete(request("你好,世界。", 400)).await.unwrap_err();
    let took = started.elapsed();
    assert_eq!(error.code(), Code::DeadlineExceeded);
    assert!(took >= Duration::from_millis(380) && took < Duration::from_millis(900), "{took:?}");
    // Hanging up is what stops a real server's generation: the fake saw the connection close.
    for _ in 0..50 {
        if fake.hung_up.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fake.hung_up.load(Ordering::SeqCst), 1, "the connection to the model server must be closed at the deadline");
    // And the slot is free again: the next request is served.
    fake.set(Mode::Answer("Hello".into()));
    let r = client.complete(request("你好", 2000)).await.unwrap().into_inner();
    assert_eq!(r.status, CompleteStatus::Done as i32);
}

#[tokio::test]
async fn nothing_usable_from_the_model_is_an_internal_error() {
    for mode in [Mode::Garbage, Mode::Empty, Mode::NotJson, Mode::Status(500)] {
        let fake = Fake::start(mode.clone()).await;
        let dir = tempfile::tempdir().unwrap();
        let mut client = serve(dir.path(), Config::new("translate", fake.addr)).await;
        let error = client.complete(request("你好", 2000)).await.unwrap_err();
        assert_eq!(error.code(), Code::Internal, "{mode:?}");
        assert!(!error.message().contains("你好"), "the text must not come back in an error");
    }
}

#[tokio::test]
async fn a_model_that_is_not_there_or_still_loading_is_refused_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = serve(dir.path(), Config::new("translate", closed_port().await)).await;
    let started = Instant::now();
    let r = client.complete(request("你好", 5000)).await.unwrap().into_inner();
    assert_eq!((r.status, r.text.as_str()), (CompleteStatus::Refused as i32, ""));
    assert!(started.elapsed() < Duration::from_millis(500), "refused at once, not after the deadline");

    let fake = Fake::start(Mode::Answer("Hello".into())).await;
    fake.set_loading(true);
    let dir = tempfile::tempdir().unwrap();
    let mut client = serve(dir.path(), Config::new("translate", fake.addr)).await;
    let r = client.complete(request("你好", 5000)).await.unwrap().into_inner();
    assert_eq!(r.status, CompleteStatus::Refused as i32);
}

#[tokio::test]
async fn what_was_not_declared_is_refused_without_calling_the_model() {
    let fake = Fake::start(Mode::Answer("x".into())).await;
    let dir = tempfile::tempdir().unwrap();
    let mut client = serve(dir.path(), Config::new("translate", fake.addr)).await;
    let cases = [
        CompleteRequest { instruction: "Rewrite the text in a formal tone.".into(), text: "hello".into(), deadline_ms: 1000 },
        request("   ", 1000),
        request(&"字".repeat(401), 1000),
        request("hello", 20),
        request("hello", 600_000),
    ];
    for case in cases {
        let r = client.complete(case).await.unwrap().into_inner();
        assert_eq!(r.status, CompleteStatus::Refused as i32);
        assert!(r.text.is_empty());
    }
    assert!(fake.requests().is_empty(), "a refused request never reaches the model");
}

#[tokio::test]
async fn one_request_at_a_time_and_a_waiting_one_keeps_its_own_deadline() {
    let fake = Fake::start(Mode::Slow(Duration::from_millis(600), "First".into())).await;
    let dir = tempfile::tempdir().unwrap();
    let client = serve(dir.path(), Config::new("translate", fake.addr)).await;
    let (mut a, mut b, mut c) = (client.clone(), client.clone(), client.clone());
    let first = tokio::spawn(async move { a.complete(request("一", 3000)).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // This one waits for the slot and has time for it.
    let second = tokio::spawn(async move { b.complete(request("二", 3000)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    // This one does not: the slot is busy for longer than its deadline.
    let third = c.complete(request("三", 300)).await.unwrap().into_inner();
    assert_eq!(third.status, CompleteStatus::Refused as i32);
    assert_eq!(first.await.unwrap().unwrap().into_inner().status, CompleteStatus::Done as i32);
    assert_eq!(second.await.unwrap().unwrap().into_inner().status, CompleteStatus::Done as i32);
    assert_eq!(fake.max_active.load(Ordering::SeqCst), 1, "the model server must see one request at a time");
}

#[tokio::test]
async fn the_declaration_is_a_postprocess_container_with_translation_only() {
    let fake = Fake::start(Mode::Answer("x".into())).await;
    let dir = tempfile::tempdir().unwrap();
    let mut client = serve(dir.path(), Config::new("translate", fake.addr)).await;
    let declaration = client.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    assert_eq!(declaration.engine_id, "translate");
    assert_eq!(declaration.labels.get(label::KIND).map(String::as_str), Some("postprocess"));
    assert!(declaration.feature_enabled(feature::TRANSLATION));
    assert!(!declaration.feature_enabled(feature::PINYIN) && !declaration.feature_enabled(feature::SPEECH));
    let errors: Vec<_> = declaration.validate().into_iter().filter(|i| i.level == pinshuo_proto::Level::Error).collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[tokio::test]
async fn health_tells_ready_loading_starting_failed_and_missing_model_apart() {
    let dir = tempfile::tempdir().unwrap();
    let state = |r: pinshuo_proto::engine::GetHealthResponse| (HealthState::try_from(r.state).unwrap(), HealthReason::try_from(r.reason).unwrap());

    let fake = Fake::start(Mode::Answer("x".into())).await;
    let mut client = serve(dir.path(), Config::new("translate", fake.addr)).await;
    assert_eq!(state(client.get_health(GetHealthRequest {}).await.unwrap().into_inner()), (HealthState::Ready, HealthReason::None));
    fake.set_loading(true);
    assert_eq!(state(client.get_health(GetHealthRequest {}).await.unwrap().into_inner()), (HealthState::Unavailable, HealthReason::Starting));

    // Nothing listens: starting while the grace period lasts, failed after it.
    let dir2 = tempfile::tempdir().unwrap();
    let mut client = serve(dir2.path(), Config::new("translate", closed_port().await)).await;
    assert_eq!(state(client.get_health(GetHealthRequest {}).await.unwrap().into_inner()), (HealthState::Unavailable, HealthReason::Starting));
    let dir3 = tempfile::tempdir().unwrap();
    let mut config = Config::new("translate", closed_port().await);
    config.startup_grace = Duration::ZERO;
    let mut client = serve(dir3.path(), config).await;
    assert_eq!(state(client.get_health(GetHealthRequest {}).await.unwrap().into_inner()), (HealthState::Unavailable, HealthReason::Failed));

    // The model file is not mounted: a missing dependency, whatever the server says.
    let dir4 = tempfile::tempdir().unwrap();
    let mut config = Config::new("translate", fake.addr);
    config.model = Some(dir4.path().join("no-such-model.gguf"));
    let mut client = serve(dir4.path(), config).await;
    let r = client.get_health(GetHealthRequest {}).await.unwrap().into_inner();
    assert_eq!(state(r.clone()), (HealthState::Unavailable, HealthReason::DependencyMissing));
    assert!(!r.detail.is_empty());
}
