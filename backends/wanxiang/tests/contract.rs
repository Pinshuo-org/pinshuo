//! Contract tests for the Wanxiang backend: `cargo test -p pinshuo-backend-wanxiang --test contract`.
//!
//! Everything calls the real service through a gRPC client (loopback TCP). The IME is replaced by [`MockIme`], which does not depend on librime or Wanxiang data,
//! so it runs on machines without librime. For real librime behavior see `tests/real_rime.rs`.
//! Assertions use concrete values; any deviation in behavior fails the test.

use std::sync::Arc;

use pinshuo_backend_wanxiang::engine::{Engine, EngineConfig, Health};
use pinshuo_backend_wanxiang::mock::MockIme;
use pinshuo_backend_wanxiang::{start, ListenAddr, WanxiangServer};
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{
    pinyin_candidates_response, pinyin_key_response, pinyin_reset_response, pinyin_select_response, EngineError,
    ErrorCode, GetCapabilitiesRequest, GetHealthRequest, HealthReason, HealthState, KeyEvent,
    Modifiers, PinyinCandidatesRequest, PinyinCode, PinyinKeyRequest, PinyinResetRequest, PinyinResult,
    PinyinSelectRequest, SelectKey, SetVocabularyRequest, SpeechPressRequest,
};
use pinshuo_proto::{feature, label, Capability, Level, ENGINE_PROTOCOL_MAJOR};
use tonic::transport::Channel;
use tonic::Code;

type Client = EngineServiceClient<Channel>;

const VK_BACKSPACE: u32 = 0x08;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_DIGIT_1: u32 = 0x31;

struct Harness {
    _server: WanxiangServer,
    engine: Arc<Engine>,
    ime: Arc<MockIme>,
    client: Client,
}

/// Starts a ready backend (IME attached).
async fn ready() -> Harness {
    let h = booting().await;
    h.engine.attach(h.ime.clone());
    h
}

/// Starts a ready backend that declares deep reading (up to `depth_pages` pages).
async fn ready_with_depth(depth_pages: u32) -> Harness {
    let h = booting_with_depth(depth_pages).await;
    h.engine.attach(h.ime.clone());
    h
}

/// Starts a backend that is still starting (IME not attached).
async fn booting() -> Harness {
    booting_with_depth(0).await
}

async fn booting_with_depth(depth_pages: u32) -> Harness {
    let engine = Arc::new(Engine::new(EngineConfig {
        candidate_depth_pages: depth_pages,
        ..EngineConfig::default()
    }));
    let ime = Arc::new(MockIme::new());
    let listen = ListenAddr::Tcp("127.0.0.1:0".parse().expect("loopback address"));
    let server = start(listen, engine.clone()).await.expect("start the Wanxiang backend");
    let ListenAddr::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listen should return a tcp address");
    };
    let client = EngineServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("connect to the Wanxiang backend");
    Harness {
        _server: server,
        engine,
        ime,
        client,
    }
}

fn key(virtual_key: u32) -> Option<KeyEvent> {
    Some(KeyEvent {
        virtual_key,
        modifiers: None,
    })
}

fn letter(c: char) -> u32 {
    c.to_ascii_uppercase() as u32
}

async fn press(client: &mut Client, session: &str, vk: u32) -> Result<PinyinResult, EngineError> {
    press_with(client, session, key(vk), 0).await
}

async fn press_with(
    client: &mut Client,
    session: &str,
    key: Option<KeyEvent>,
    page_size: u32,
) -> Result<PinyinResult, EngineError> {
    let response = client
        .pinyin_key(PinyinKeyRequest {
            session_id: session.to_string(),
            key,
            candidate_page_size: page_size,
            more_keys: Vec::new(),
        })
        .await
        .expect("PinyinKey gRPC call")
        .into_inner();
    match response.outcome.expect("should have an outcome") {
        pinyin_key_response::Outcome::Result(r) => Ok(r),
        pinyin_key_response::Outcome::Error(e) => Err(e),
    }
}

async fn type_text(client: &mut Client, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(press(client, session, letter(c)).await.expect("letter should be handled"));
    }
    last.expect("at least one letter")
}

async fn select(
    client: &mut Client,
    session: &str,
    snapshot: u64,
    index: u32,
    select_key: SelectKey,
) -> Result<PinyinResult, EngineError> {
    let response = client
        .pinyin_select(PinyinSelectRequest {
            session_id: session.to_string(),
            snapshot,
            index,
            select_key: select_key as i32,
        })
        .await
        .expect("PinyinSelect gRPC call")
        .into_inner();
    match response.outcome.expect("should have an outcome") {
        pinyin_select_response::Outcome::Result(r) => Ok(r),
        pinyin_select_response::Outcome::Error(e) => Err(e),
    }
}

async fn reset(client: &mut Client, session: &str) -> Result<(), EngineError> {
    let response = client
        .pinyin_reset(PinyinResetRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("PinyinReset gRPC call")
        .into_inner();
    match response.outcome.expect("should have an outcome") {
        pinyin_reset_response::Outcome::Result(()) => Ok(()),
        pinyin_reset_response::Outcome::Error(e) => Err(e),
    }
}

fn code_of(result: &PinyinResult) -> PinyinCode {
    PinyinCode::try_from(result.code).expect("result code should be a known value")
}

fn error_code(error: &EngineError) -> ErrorCode {
    ErrorCode::try_from(error.code).expect("error code should be a known value")
}

fn texts(result: &PinyinResult) -> Vec<&str> {
    result
        .candidates
        .as_ref()
        .expect("should carry candidates")
        .texts
        .iter()
        .map(String::as_str)
        .collect()
}

// ---------------------------------------------------------------------------
// Capabilities and health
// ---------------------------------------------------------------------------

#[tokio::test]
async fn declares_only_pinyin_and_is_not_exclusive() {
    let mut h = ready().await;
    let caps = h
        .client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities")
        .into_inner();
    assert_eq!(caps.protocol_major(), ENGINE_PROTOCOL_MAJOR);
    assert_eq!(caps.capabilities(), vec![Capability::Pinyin]);
    assert!(!caps.feature_enabled(feature::EXCLUSIVE), "IME sessions are independent, not exclusive");
    assert_eq!(caps.engine_id, "wanxiang");
    assert_eq!(caps.labels.get(label::KIND).map(String::as_str), Some("ime"));
    assert!(!caps.feature_enabled(feature::SPEECH_LEVEL));
    assert!(!caps.feature_enabled(feature::VOCABULARY));
    let errors: Vec<_> = caps.validate().into_iter().filter(|i| i.level == Level::Error).collect();
    assert!(errors.is_empty(), "capability declaration is non-compliant:{errors:?}");
}

#[tokio::test]
async fn health_follows_startup() {
    let mut h = booting().await;
    let starting = h.client.get_health(GetHealthRequest {}).await.unwrap().into_inner();
    assert_eq!(starting.state, HealthState::Unavailable as i32);
    assert_eq!(starting.reason, HealthReason::Starting as i32);

    h.engine.attach(h.ime.clone());
    let ready = h.client.get_health(GetHealthRequest {}).await.unwrap().into_inner();
    assert_eq!(ready.state, HealthState::Ready as i32);
    assert_eq!(ready.reason, HealthReason::None as i32);
}

#[tokio::test]
async fn health_reports_missing_dependency_and_failure() {
    let mut h = booting().await;
    h.engine
        .set_health(Health::DependencyMissing("找不到万象方案文件".to_string()));
    let missing = h.client.get_health(GetHealthRequest {}).await.unwrap().into_inner();
    assert_eq!(missing.state, HealthState::Unavailable as i32);
    assert_eq!(missing.reason, HealthReason::DependencyMissing as i32);
    assert_eq!(missing.detail, "找不到万象方案文件");

    h.engine.set_health(Health::Failed("librime 初始化失败".to_string()));
    let failed = h.client.get_health(GetHealthRequest {}).await.unwrap().into_inner();
    assert_eq!(failed.reason, HealthReason::Failed as i32);
    assert_eq!(failed.detail, "librime 初始化失败");
}

#[tokio::test]
async fn pinyin_is_unavailable_until_the_engine_is_ready() {
    let mut h = booting().await;
    let error = press(&mut h.client, "s1", letter('n')).await.expect_err("should reject when not ready");
    assert_eq!(error_code(&error), ErrorCode::EngineUnavailable);
    h.engine.attach(h.ime.clone());
    assert_eq!(
        code_of(&press(&mut h.client, "s1", letter('n')).await.unwrap()),
        PinyinCode::Composing
    );
}

// ---------------------------------------------------------------------------
// Pinyin composition
// ---------------------------------------------------------------------------

#[tokio::test]
async fn letters_compose_and_return_candidates() {
    let mut h = ready().await;
    let first = press(&mut h.client, "s1", letter('n')).await.unwrap();
    assert_eq!(code_of(&first), PinyinCode::Composing);
    assert_eq!(first.preedit, "n");
    assert_eq!(first.cursor, 1);

    let result = type_text(&mut h.client, "s1", "ihao").await;
    assert_eq!(code_of(&result), PinyinCode::Composing);
    assert_eq!(result.preedit, "nihao");
    assert_eq!(result.cursor, 5);
    assert_eq!(texts(&result), vec!["你好", "拟好", "你", "尼", "泥", "呢", "拟", "逆", "倪"]);
    let list = result.candidates.as_ref().unwrap();
    assert_eq!(list.page_size, 5, "a request page size of 0 uses the default 5");
    assert_ne!(list.snapshot, 0);
}

#[tokio::test]
async fn every_result_gets_a_new_snapshot() {
    let mut h = ready().await;
    let a = press(&mut h.client, "s1", letter('n')).await.unwrap();
    let b = press(&mut h.client, "s1", letter('i')).await.unwrap();
    let a = a.candidates.unwrap().snapshot;
    let b = b.candidates.unwrap().snapshot;
    assert!(b > a, "snapshot number increases: {a} then {b}");
}

#[tokio::test]
async fn requested_page_size_is_echoed() {
    let mut h = ready().await;
    let result = press_with(&mut h.client, "s1", key(letter('n')), 7).await.unwrap();
    assert_eq!(result.candidates.unwrap().page_size, 7);
}

#[tokio::test]
async fn select_commits_the_whole_composition() {
    let mut h = ready().await;
    let typed = type_text(&mut h.client, "s1", "nihao").await;
    let snapshot = typed.candidates.as_ref().unwrap().snapshot;

    let result = select(&mut h.client, "s1", snapshot, 0, SelectKey::Space).await.unwrap();
    assert_eq!(code_of(&result), PinyinCode::Committed);
    assert_eq!(result.commit_text, "你好");
    assert_eq!(result.preedit, "");
    assert!(result.candidates.is_none(), "no candidates after the whole string is committed");

    // The composition has ended; the old snapshot is invalid.
    let stale = select(&mut h.client, "s1", snapshot, 0, SelectKey::Space).await.unwrap_err();
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);
}

#[tokio::test]
async fn partial_select_commits_the_chosen_text_and_keeps_the_rest() {
    let mut h = ready().await;
    let typed = type_text(&mut h.client, "s1", "nihaoma").await;
    assert_eq!(
        texts(&typed)[..4],
        ["你好吗", "你号码", "你好", "拟好"],
        "whole-string matches first, longest prefix last"
    );
    let snapshot = typed.candidates.as_ref().unwrap().snapshot;

    // Choose "你好" (consumes nihao): the chosen text is committed on the spot as the protocol requires, the preedit is only pinyin, and candidates are regenerated for the rest.
    // (The IME keeps the chosen text in the composition itself; the backend takes it out and replays the remaining pinyin into a clean composition.)
    let partial = select(&mut h.client, "s1", snapshot, 2, SelectKey::Digit).await.unwrap();
    assert_eq!(code_of(&partial), PinyinCode::Committed);
    assert_eq!(partial.commit_text, "你好");
    assert_eq!(partial.preedit, "ma", "preedit has only the remaining pinyin, no chosen characters");
    assert_eq!(partial.cursor, 2);
    assert_eq!(texts(&partial), vec!["吗", "马", "码", "妈"]);
    let next = partial.candidates.as_ref().unwrap().snapshot;
    assert_ne!(next, snapshot, "partial selection issues a new snapshot");

    // The old snapshot can no longer be used.
    let stale = select(&mut h.client, "s1", snapshot, 0, SelectKey::Space).await.unwrap_err();
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);

    // Last segment selected: commit the remaining text; the composition ends.
    let done = select(&mut h.client, "s1", next, 0, SelectKey::Space).await.unwrap();
    assert_eq!(code_of(&done), PinyinCode::Committed);
    assert_eq!(done.commit_text, "吗");
    assert_eq!(done.preedit, "");
    assert!(done.candidates.is_none());
}

#[tokio::test]
async fn after_a_partial_select_the_remaining_pinyin_is_edited_normally() {
    let mut h = ready().await;
    let typed = type_text(&mut h.client, "s1", "nihaoma").await;
    let snapshot = typed.candidates.unwrap().snapshot;
    select(&mut h.client, "s1", snapshot, 2, SelectKey::Digit).await.unwrap();

    // The chosen text is already committed; backspace only changes the remaining pinyin and does not undo the selection.
    let shorter = press(&mut h.client, "s1", VK_BACKSPACE).await.unwrap();
    assert_eq!(code_of(&shorter), PinyinCode::Composing);
    assert_eq!(shorter.preedit, "m");
    let gone = press(&mut h.client, "s1", VK_BACKSPACE).await.unwrap();
    assert_eq!(code_of(&gone), PinyinCode::Cancelled);
}

#[tokio::test]
async fn backspace_deletes_a_letter_then_cancels_when_empty() {
    let mut h = ready().await;
    type_text(&mut h.client, "s1", "ni").await;
    let one = press(&mut h.client, "s1", VK_BACKSPACE).await.unwrap();
    assert_eq!(code_of(&one), PinyinCode::Composing);
    assert_eq!(one.preedit, "n");

    let none = press(&mut h.client, "s1", VK_BACKSPACE).await.unwrap();
    assert_eq!(code_of(&none), PinyinCode::Cancelled);
    assert_eq!(none.commit_text, "");
    assert!(none.candidates.is_none());
}

#[tokio::test]
async fn return_commits_the_raw_pinyin() {
    let mut h = ready().await;
    type_text(&mut h.client, "s1", "nihao").await;
    let result = press(&mut h.client, "s1", VK_RETURN).await.unwrap();
    assert_eq!(code_of(&result), PinyinCode::Committed);
    assert_eq!(result.commit_text, "nihao", "Enter commits the raw pinyin, not a candidate");
    assert!(result.candidates.is_none());
}

#[tokio::test]
async fn escape_cancels_and_is_unhandled_without_a_composition() {
    let mut h = ready().await;
    type_text(&mut h.client, "s1", "ni").await;
    let cancelled = press(&mut h.client, "s1", VK_ESCAPE).await.unwrap();
    assert_eq!(code_of(&cancelled), PinyinCode::Cancelled);

    let again = press(&mut h.client, "s1", VK_ESCAPE).await.unwrap();
    assert_eq!(code_of(&again), PinyinCode::Unhandled);
}

#[tokio::test]
async fn keys_without_a_composition_are_unhandled_and_open_no_session() {
    let mut h = ready().await;
    for vk in [VK_SPACE, VK_DIGIT_1, VK_BACKSPACE, VK_RETURN, 0x25] {
        let result = press(&mut h.client, "s1", vk).await.unwrap();
        assert_eq!(code_of(&result), PinyinCode::Unhandled, "key {vk:#x}");
    }
    assert_eq!(h.ime.session_count(), 0, "should not occupy an IME session without starting a composition");
}

#[tokio::test]
async fn unmapped_keys_and_modified_keys_are_unhandled() {
    let mut h = ready().await;
    type_text(&mut h.client, "s1", "ni").await;
    // F1 has no mapping.
    let f1 = press(&mut h.client, "s1", 0x70).await.unwrap();
    assert_eq!(code_of(&f1), PinyinCode::Unhandled);
    // Ctrl+letter is returned to the frontend.
    let ctrl = press_with(
        &mut h.client,
        "s1",
        Some(KeyEvent {
            virtual_key: letter('a'),
            modifiers: Some(Modifiers {
                control: true,
                ..Default::default()
            }),
        }),
        0,
    )
    .await
    .unwrap();
    assert_eq!(code_of(&ctrl), PinyinCode::Unhandled);
    // These two keys did not change the composition.
    let still = type_text(&mut h.client, "s1", "h").await;
    assert_eq!(still.preedit, "nih");
}

// ---------------------------------------------------------------------------
// Sessions, reset and errors
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sessions_are_independent() {
    let mut h = ready().await;
    let a = type_text(&mut h.client, "A", "ni").await;
    let b = type_text(&mut h.client, "B", "hao").await;
    assert_eq!(a.preedit, "ni");
    assert_eq!(b.preedit, "hao", "the second session can also compose at the same time, not returning ENGINE_HELD_BY_PINYIN");

    // Select in A; B's composition and snapshot are unaffected.
    let a_snapshot = a.candidates.unwrap().snapshot;
    let committed = select(&mut h.client, "A", a_snapshot, 0, SelectKey::Space).await.unwrap();
    assert_eq!(committed.commit_text, "你");
    let b_snapshot = b.candidates.unwrap().snapshot;
    let b_done = select(&mut h.client, "B", b_snapshot, 0, SelectKey::Space).await.unwrap();
    assert_eq!(b_done.commit_text, "好");
}

#[tokio::test]
async fn a_session_cannot_use_another_sessions_snapshot() {
    let mut h = ready().await;
    let a = type_text(&mut h.client, "A", "ni").await;
    type_text(&mut h.client, "B", "ni").await;
    let error = select(
        &mut h.client,
        "B",
        a.candidates.unwrap().snapshot,
        0,
        SelectKey::Space,
    )
    .await
    .unwrap_err();
    assert_eq!(error_code(&error), ErrorCode::StaleSnapshot);
}

#[tokio::test]
async fn reset_clears_the_composition_and_invalidates_the_snapshot() {
    let mut h = ready().await;
    let typed = type_text(&mut h.client, "s1", "ni").await;
    let snapshot = typed.candidates.unwrap().snapshot;
    reset(&mut h.client, "s1").await.unwrap();

    let stale = select(&mut h.client, "s1", snapshot, 0, SelectKey::Space).await.unwrap_err();
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);
    // After reset, space has no composition to handle.
    assert_eq!(
        code_of(&press(&mut h.client, "s1", VK_SPACE).await.unwrap()),
        PinyinCode::Unhandled
    );
    // Can start a composition again.
    assert_eq!(type_text(&mut h.client, "s1", "hao").await.preedit, "hao");
}

#[tokio::test]
async fn reset_of_an_unknown_session_succeeds() {
    let mut h = ready().await;
    reset(&mut h.client, "never-seen").await.unwrap();
}

#[tokio::test]
async fn invalid_requests_are_rejected_with_business_errors() {
    let mut h = ready().await;

    let empty = press(&mut h.client, "", letter('n')).await.unwrap_err();
    assert_eq!(error_code(&empty), ErrorCode::InvalidRequest);

    let missing = press_with(&mut h.client, "s1", None, 0).await.unwrap_err();
    assert_eq!(error_code(&missing), ErrorCode::InvalidRequest);

    for vk in [0, 255, 1000] {
        let bad = press(&mut h.client, "s1", vk).await.unwrap_err();
        assert_eq!(error_code(&bad), ErrorCode::InvalidKey, "virtual_key {vk}");
    }

    let page = press_with(&mut h.client, "s1", key(letter('n')), 10).await.unwrap_err();
    assert_eq!(error_code(&page), ErrorCode::InvalidRequest);

    let typed = type_text(&mut h.client, "s1", "ni").await;
    let snapshot = typed.candidates.unwrap().snapshot;
    let no_key = h
        .client
        .pinyin_select(PinyinSelectRequest {
            session_id: "s1".to_string(),
            snapshot,
            index: 0,
            select_key: SelectKey::Unspecified as i32,
        })
        .await
        .unwrap()
        .into_inner();
    let Some(pinyin_select_response::Outcome::Error(e)) = no_key.outcome else {
        panic!("select_key unset should return a business error");
    };
    assert_eq!(error_code(&e), ErrorCode::InvalidRequest);

    let range = select(&mut h.client, "s1", snapshot, 999, SelectKey::Space).await.unwrap_err();
    assert_eq!(error_code(&range), ErrorCode::InvalidCandidate);

    let wrong = select(&mut h.client, "s1", snapshot + 1000, 0, SelectKey::Space)
        .await
        .unwrap_err();
    assert_eq!(error_code(&wrong), ErrorCode::StaleSnapshot);
}

#[tokio::test]
async fn failing_to_create_a_session_is_engine_unavailable() {
    let mut h = ready().await;
    h.ime.set_fail_create(true);
    let error = press(&mut h.client, "s1", letter('n')).await.unwrap_err();
    assert_eq!(error_code(&error), ErrorCode::EngineUnavailable);
    h.ime.set_fail_create(false);
    assert_eq!(
        code_of(&press(&mut h.client, "s1", letter('n')).await.unwrap()),
        PinyinCode::Composing
    );
}

#[tokio::test]
async fn idle_sessions_are_evicted_to_bound_memory() {
    let mut h = ready().await;
    for i in 0..60 {
        let id = format!("s{i}");
        press(&mut h.client, &id, letter('n')).await.unwrap();
        press(&mut h.client, &id, VK_ESCAPE).await.unwrap();
    }
    assert!(
        h.ime.session_count() <= 32,
        "idle sessions should be evicted; existing {}",
        h.ime.session_count()
    );
}

#[tokio::test]
async fn composing_sessions_are_never_evicted() {
    let mut h = ready().await;
    let typed = type_text(&mut h.client, "keep", "ni").await;
    let snapshot = typed.candidates.unwrap().snapshot;
    for i in 0..60 {
        let id = format!("s{i}");
        press(&mut h.client, &id, letter('n')).await.unwrap();
        press(&mut h.client, &id, VK_ESCAPE).await.unwrap();
    }
    let result = select(&mut h.client, "keep", snapshot, 0, SelectKey::Space).await.unwrap();
    assert_eq!(result.commit_text, "你", "a session that is composing cannot be evicted");
}

// ---------------------------------------------------------------------------
// Undeclared capabilities
// ---------------------------------------------------------------------------

#[tokio::test]
async fn speech_and_vocabulary_are_unimplemented() {
    let mut h = ready().await;
    let speech = h
        .client
        .speech_press(SpeechPressRequest {
            session_id: "s1".to_string(), ..Default::default() })
        .await
        .unwrap_err();
    assert_eq!(speech.code(), Code::Unimplemented);

    let vocab = h
        .client
        .set_vocabulary(SetVocabularyRequest {
            phrases: vec!["词".to_string()],
        })
        .await
        .unwrap_err();
    assert_eq!(vocab.code(), Code::Unimplemented);
}

// ---------------------------------------------------------------------------
// Deep read (decision 0018)
// ---------------------------------------------------------------------------

async fn read_deeper(client: &mut Client, session: &str, snapshot: u64, pages: u32) -> Result<pinshuo_proto::engine::CandidateList, EngineError> {
    let response = client
        .pinyin_candidates(PinyinCandidatesRequest { session_id: session.to_string(), snapshot, pages })
        .await
        .unwrap()
        .into_inner();
    match response.outcome.unwrap() {
        pinyin_candidates_response::Outcome::Candidates(list) => Ok(list),
        pinyin_candidates_response::Outcome::Error(e) => Err(e),
    }
}

#[tokio::test]
async fn depth_is_not_declared_by_default_and_the_rpc_is_unimplemented() {
    let mut h = ready().await;
    let caps = h.client.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    assert!(!caps.feature_enabled(feature::CANDIDATE_DEPTH));
    let status = h.client.pinyin_candidates(PinyinCandidatesRequest { session_id: "s1".into(), snapshot: 1, pages: 2 }).await.unwrap_err();
    assert_eq!(status.code(), Code::Unimplemented);
}

#[tokio::test]
async fn with_depth_keys_carry_only_the_first_page_and_depth_reads_the_rest() {
    let mut h = ready_with_depth(5).await;
    let caps = h.client.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    assert!(caps.feature_enabled(feature::CANDIDATE_DEPTH));
    let errors: Vec<_> = caps.validate().into_iter().filter(|i| i.level == Level::Error).collect();
    assert!(errors.is_empty(), "capability declaration is non-compliant:{errors:?}");

    let result = type_text(&mut h.client, "s1", "nihao").await;
    assert_eq!(texts(&result), vec!["你好", "拟好", "你", "尼", "泥"], "keys carry only the first page");
    let list = result.candidates.unwrap();

    let deep = read_deeper(&mut h.client, "s1", list.snapshot, 2).await.unwrap();
    assert_eq!(deep.snapshot, list.snapshot, "deep read does not change the snapshot");
    assert_eq!(deep.texts, ["你好", "拟好", "你", "尼", "泥", "呢", "拟", "逆", "倪"]);
    assert_eq!(deep.page_size, 5);

    // Reading 1 page only: not fewer than the keys returned.
    let one = read_deeper(&mut h.client, "s1", list.snapshot, 1).await.unwrap();
    assert_eq!(one.texts.len(), 9, "what has been read does not shrink back");
}

#[tokio::test]
async fn depth_pages_are_capped_by_the_declared_limit() {
    let mut h = ready_with_depth(1).await;
    let result = type_text(&mut h.client, "s1", "nihao").await;
    let list = result.candidates.unwrap();
    let deep = read_deeper(&mut h.client, "s1", list.snapshot, 9).await.unwrap();
    assert_eq!(deep.texts.len(), 5, "limit is 1 page");
}

#[tokio::test]
async fn candidates_beyond_the_first_page_can_be_selected_by_their_table_index() {
    let mut h = ready_with_depth(5).await;
    let result = type_text(&mut h.client, "s1", "nihao").await;
    let list = result.candidates.unwrap();
    read_deeper(&mut h.client, "s1", list.snapshot, 2).await.unwrap();
    let picked = select(&mut h.client, "s1", list.snapshot, 5, SelectKey::Digit).await.unwrap();
    assert_eq!(code_of(&picked), PinyinCode::Committed);
    assert_eq!(picked.commit_text, "呢");
}

#[tokio::test]
async fn depth_with_a_stale_snapshot_is_rejected_and_changes_nothing() {
    let mut h = ready_with_depth(5).await;
    let first = press(&mut h.client, "s1", letter('n')).await.unwrap();
    let old = first.candidates.unwrap().snapshot;
    let second = press(&mut h.client, "s1", letter('i')).await.unwrap();
    let err = read_deeper(&mut h.client, "s1", old, 2).await.unwrap_err();
    assert_eq!(error_code(&err), ErrorCode::StaleSnapshot);
    let err = read_deeper(&mut h.client, "other", second.candidates.unwrap().snapshot, 2).await.unwrap_err();
    assert_eq!(error_code(&err), ErrorCode::StaleSnapshot);
}
