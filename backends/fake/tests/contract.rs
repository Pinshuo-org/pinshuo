//! Contract tests for the fake backend: `cargo test -p pinshuo-backend-fake --test contract`.
//!
//! Every test calls the real service through a gRPC client (loopback TCP or Unix socket); internal functions are not called directly.
//! Assertions check concrete values, so any deviation in behavior fails the test.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_backend_fake::{
    start, FakeConfig, FakeServer, Faults, HealthConfig, HealthState, ListenAddr, SpeechConfig,
};
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::speech_poll_result::State as SpeechState;
use pinshuo_proto::engine::{
    pinyin_key_response, pinyin_reset_response, pinyin_select_response, speech_ack_response,
    speech_cancel_response, speech_poll_response, speech_press_response,
    speech_release_response, EngineError, ErrorCode, GetCapabilitiesRequest,
    GetHealthRequest, HealthReason, HealthState as PbHealthState, KeyEvent, PinyinCode,
    PinyinKeyRequest, PinyinResetRequest, PinyinResult, PinyinSelectRequest, SelectKey,
    SpeechAckRequest, SpeechCancelRequest, SpeechPollRequest, SpeechPollResult,
    SpeechPressRequest, SpeechReleaseRequest,
};
use pinshuo_proto::{feature, label, Capability, Level, ENGINE_PROTOCOL_MAJOR};
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::Code;
use tower::service_fn;

type Client = EngineServiceClient<Channel>;

const VK_BACKSPACE: u32 = 0x08;
const VK_ESCAPE: u32 = 0x1B;
const VK_PAGE_UP: u32 = 0x21;
const VK_PAGE_DOWN: u32 = 0x22;
const VK_SPACE: u32 = 0x20;
const VK_DIGIT_1: u32 = 0x31;

// ---------------------------------------------------------------------------
// Startup and connection
// ---------------------------------------------------------------------------

fn loopback_zero() -> ListenAddr {
    ListenAddr::Tcp("127.0.0.1:0".parse().expect("loopback address"))
}

/// Starts the fake backend on loopback TCP and returns a connected client.
async fn serve_tcp(config: FakeConfig) -> (FakeServer, Client) {
    let server = start(loopback_zero(), config).await.expect("start fake backend");
    let ListenAddr::Tcp(addr) = server.addr().clone() else {
        panic!("loopback TCP listener should return a tcp address");
    };
    let client = EngineServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("connect to fake backend");
    (server, client)
}

/// Connects to the fake backend over a Unix socket. tonic's Endpoint is only a placeholder; the real connection is made by the connector.
async fn connect_unix(path: &Path) -> Client {
    let path: PathBuf = path.to_path_buf();
    let channel = Endpoint::from_static("http://pinshuo.local")
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path).await.map(TokioIo::new) }
        }))
        .await
        .expect("connect over unix socket");
    EngineServiceClient::new(channel)
}

fn socket_path(tag: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "pinshuo-fake-test-{tag}-{}.sock",
        std::process::id()
    ));
    // A previous abnormal exit may have left the file; the test creates this path itself, so deleting it is harmless.
    let _ = std::fs::remove_file(&path);
    path
}

fn config_with(faults: impl FnOnce(&mut Faults)) -> FakeConfig {
    let mut config = FakeConfig::default();
    faults(&mut config.faults);
    config
}

// ---------------------------------------------------------------------------
// Call helpers. Business errors are returned as Err; transport errors panic directly.
// ---------------------------------------------------------------------------

fn letter(c: char) -> KeyEvent {
    KeyEvent {
        virtual_key: c.to_ascii_uppercase() as u32,
        modifiers: None,
    }
}

fn raw_key(virtual_key: u32) -> KeyEvent {
    KeyEvent {
        virtual_key,
        modifiers: None,
    }
}

async fn key(
    client: &mut Client,
    session: &str,
    key: KeyEvent,
    page_size: u32,
) -> Result<PinyinResult, EngineError> {
    let reply = client
        .pinyin_key(PinyinKeyRequest {
            session_id: session.to_string(),
            key: Some(key),
            candidate_page_size: page_size,
            more_keys: Vec::new(),
        })
        .await
        .expect("PinyinKey transport should succeed")
        .into_inner();
    match reply.outcome.expect("PinyinKey must carry an outcome") {
        pinyin_key_response::Outcome::Result(r) => Ok(r),
        pinyin_key_response::Outcome::Error(e) => Err(e),
    }
}

/// Types the letters one by one and returns the last result (every step must be accepted).
async fn type_letters(client: &mut Client, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        let r = key(client, session, letter(c), 0)
            .await
            .expect("letter key should be accepted");
        last = Some(r);
    }
    last.expect("input text must not be empty")
}

async fn select(
    client: &mut Client,
    session: &str,
    snapshot: u64,
    index: u32,
    select_key: SelectKey,
) -> Result<PinyinResult, EngineError> {
    let reply = client
        .pinyin_select(PinyinSelectRequest {
            session_id: session.to_string(),
            snapshot,
            index,
            select_key: select_key as i32,
        })
        .await
        .expect("PinyinSelect transport should succeed")
        .into_inner();
    match reply.outcome.expect("PinyinSelect must carry an outcome") {
        pinyin_select_response::Outcome::Result(r) => Ok(r),
        pinyin_select_response::Outcome::Error(e) => Err(e),
    }
}

async fn reset(client: &mut Client, session: &str) -> Result<(), EngineError> {
    let reply = client
        .pinyin_reset(PinyinResetRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("PinyinReset transport should succeed")
        .into_inner();
    match reply.outcome.expect("PinyinReset must carry an outcome") {
        pinyin_reset_response::Outcome::Result(_) => Ok(()),
        pinyin_reset_response::Outcome::Error(e) => Err(e),
    }
}

async fn press(client: &mut Client, session: &str) -> Result<(), EngineError> {
    let reply = client
        .speech_press(SpeechPressRequest {
            session_id: session.to_string(), ..Default::default() })
        .await
        .expect("SpeechPress transport should succeed")
        .into_inner();
    match reply.outcome.expect("SpeechPress must carry an outcome") {
        speech_press_response::Outcome::Result(_) => Ok(()),
        speech_press_response::Outcome::Error(e) => Err(e),
    }
}

async fn release(client: &mut Client, session: &str) -> Result<(), EngineError> {
    let reply = client
        .speech_release(SpeechReleaseRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("SpeechRelease transport should succeed")
        .into_inner();
    match reply.outcome.expect("SpeechRelease must carry an outcome") {
        speech_release_response::Outcome::Result(_) => Ok(()),
        speech_release_response::Outcome::Error(e) => Err(e),
    }
}

async fn poll(client: &mut Client, session: &str) -> Result<SpeechPollResult, EngineError> {
    let reply = client
        .speech_poll(SpeechPollRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("SpeechPoll transport should succeed")
        .into_inner();
    match reply.outcome.expect("SpeechPoll must carry an outcome") {
        speech_poll_response::Outcome::Result(r) => Ok(r),
        speech_poll_response::Outcome::Error(e) => Err(e),
    }
}

async fn ack(client: &mut Client, session: &str) -> Result<(), EngineError> {
    let reply = client
        .speech_ack(SpeechAckRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("SpeechAck transport should succeed")
        .into_inner();
    match reply.outcome.expect("SpeechAck must carry an outcome") {
        speech_ack_response::Outcome::Result(_) => Ok(()),
        speech_ack_response::Outcome::Error(e) => Err(e),
    }
}

async fn cancel(client: &mut Client, session: &str) -> Result<(), EngineError> {
    let reply = client
        .speech_cancel(SpeechCancelRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("SpeechCancel transport should succeed")
        .into_inner();
    match reply.outcome.expect("SpeechCancel must carry an outcome") {
        speech_cancel_response::Outcome::Result(_) => Ok(()),
        speech_cancel_response::Outcome::Error(e) => Err(e),
    }
}

fn error_code(e: &EngineError) -> ErrorCode {
    ErrorCode::try_from(e.code).expect("error code should be a value from the protocol")
}

fn texts_of(r: &PinyinResult) -> Vec<String> {
    r.candidates
        .as_ref()
        .expect("this step should carry candidates")
        .texts
        .clone()
}

fn snapshot_of(r: &PinyinResult) -> u64 {
    r.candidates.as_ref().expect("this step should carry candidates").snapshot
}

fn speech_state(r: &SpeechPollResult) -> &SpeechState {
    r.state.as_ref().expect("poll result must carry state")
}

// ---------------------------------------------------------------------------
// Capabilities and transport
// ---------------------------------------------------------------------------

/// The declaration must pass the spec check: no Error-level problems.
fn assert_no_declaration_errors(caps: &pinshuo_proto::engine::GetCapabilitiesResponse) {
    let errors: Vec<_> = caps.validate().into_iter().filter(|i| i.level == Level::Error).collect();
    assert!(errors.is_empty(), "declaration is not compliant:{errors:?}");
}

#[tokio::test]
async fn declares_pinyin_and_speech_as_one_exclusive_engine() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities")
        .into_inner();

    assert_eq!(caps.protocol_major(), ENGINE_PROTOCOL_MAJOR);
    assert_eq!(
        caps.capabilities(),
        vec![Capability::Pinyin, Capability::Speech],
        "by default both pinyin and speech are declared"
    );
    assert!(caps.feature_enabled(feature::EXCLUSIVE), "pinyin and speech share the engine, so exclusivity must be declared");
    assert_eq!(caps.engine_id, "fake");
    assert_eq!(caps.labels.get(label::KIND).map(String::as_str), Some("fake"));
    assert_no_declaration_errors(&caps);
    server.shutdown().await.expect("shutdown");
}

async fn level(client: &mut Client, session: &str) -> Result<f32, EngineError> {
    let reply = client
        .speech_level(pinshuo_proto::engine::SpeechLevelRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("SpeechLevel transport should succeed")
        .into_inner();
    match reply.outcome.expect("SpeechLevel must carry an outcome") {
        pinshuo_proto::engine::speech_level_response::Outcome::Result(r) => Ok(r.level),
        pinshuo_proto::engine::speech_level_response::Outcome::Error(e) => Err(e),
    }
}

#[tokio::test]
async fn speech_level_cycles_while_recording_and_ends_at_release() {
    let mut config = FakeConfig::default();
    config.speech.level = true;
    let (server, mut client) = serve_tcp(config).await;
    let caps = client.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    assert!(caps.feature_enabled(feature::SPEECH_LEVEL), "input level was declared");
    assert_no_declaration_errors(&caps);

    assert_eq!(error_code(&level(&mut client, "s1").await.unwrap_err()), ErrorCode::UnknownSession, "no session");
    press(&mut client, "s1").await.unwrap();
    let mut seen = Vec::new();
    for _ in 0..5 {
        seen.push(level(&mut client, "s1").await.unwrap());
    }
    assert_eq!(seen, vec![0.2, 0.4, 0.6, 0.8, 0.2], "cycles by call count");
    assert_eq!(error_code(&level(&mut client, "other").await.unwrap_err()), ErrorCode::UnknownSession, "another session");
    release(&mut client, "s1").await.unwrap();
    assert_eq!(error_code(&level(&mut client, "s1").await.unwrap_err()), ErrorCode::UnknownSession, "no level after release");
    server.shutdown().await;
}

#[tokio::test]
async fn vocabulary_and_candidate_depth_are_declared_only_when_configured() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;
    let caps = client.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    assert!(!caps.feature_enabled(feature::VOCABULARY));
    assert!(!caps.feature_enabled(feature::CANDIDATE_DEPTH));
    server.shutdown().await;

    let config = FakeConfig { supports_vocabulary: true, candidate_depth_pages: 3, ..FakeConfig::default() };
    let (server, mut client) = serve_tcp(config).await;
    let caps = client.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    assert!(caps.feature_enabled(feature::VOCABULARY));
    assert!(caps.feature_enabled(feature::CANDIDATE_DEPTH));
    assert_no_declaration_errors(&caps);
    server.shutdown().await;
}

#[tokio::test]
async fn speech_level_without_declaration_is_a_transport_status_and_not_declared() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;
    let caps = client.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    assert!(!caps.feature_enabled(feature::SPEECH_LEVEL), "input level is not declared by default");
    let status = client
        .speech_level(pinshuo_proto::engine::SpeechLevelRequest { session_id: "s1".to_string() })
        .await
        .expect_err("should be a gRPC status when not declared");
    assert_eq!(status.code(), tonic::Code::Unimplemented);
    server.shutdown().await;
}

#[tokio::test]
async fn unix_socket_serves_the_same_protocol_and_is_removed_on_shutdown() {
    let path = socket_path("unix");
    let server = start(ListenAddr::Unix(path.clone()), FakeConfig::default())
        .await
        .expect("start on unix socket");
    assert!(path.exists(), "socket file should exist after startup");

    let mut client = connect_unix(&path).await;
    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("call GetCapabilities over unix socket")
        .into_inner();
    assert_eq!(caps.engine_id, "fake");

    let r = type_letters(&mut client, "u1", "n").await;
    assert_eq!(r.code, PinyinCode::Composing as i32);
    assert_eq!(r.preedit, "n", "key result over unix socket matches TCP");

    server.shutdown().await.expect("shutdown");
    assert!(!path.exists(), "socket file should be deleted after shutdown");
}

#[tokio::test]
async fn speech_rpc_without_declared_capability_is_a_transport_status() {
    let config = FakeConfig {
        capabilities: vec![Capability::Pinyin],
        ..FakeConfig::default()
    };
    let (server, mut client) = serve_tcp(config).await;

    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities")
        .into_inner();
    assert_eq!(caps.capabilities(), vec![Capability::Pinyin], "only pinyin is declared");
    assert!(!caps.feature_enabled(feature::EXCLUSIVE), "exclusivity is not declared with only one capability");
    assert_no_declaration_errors(&caps);

    // An undeclared capability is a protocol-level failure: gRPC UNIMPLEMENTED, not a business error code.
    let status = client
        .speech_press(SpeechPressRequest {
            session_id: "voice-1".to_string(), ..Default::default() })
        .await
        .expect_err("should return a gRPC status when speech is not declared");
    assert_eq!(status.code(), Code::Unimplemented);
    server.shutdown().await.expect("shutdown");
}

// ---------------------------------------------------------------------------
// Pinyin
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pinyin_full_flow_builds_preedit_then_space_commits_first_candidate() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let mut previews = Vec::new();
    let mut last = None;
    for c in "nihao".chars() {
        let r = key(&mut client, "p1", letter(c), 0).await.expect("letter");
        assert_eq!(r.code, PinyinCode::Composing as i32);
        previews.push(r.preedit.clone());
        last = Some(r);
    }
    assert_eq!(previews, ["n", "ni", "nih", "niha", "nihao"], "preedit grows letter by letter");

    let last = last.expect("at least one step");
    let texts = texts_of(&last);
    assert_eq!(texts[0], "你好", "the first choice for a whole pinyin is the entry");
    assert_eq!(last.cursor, 5, "cursor is at the end of the preedit");

    let snapshot = snapshot_of(&last);
    let committed = select(&mut client, "p1", snapshot, 0, SelectKey::Space)
        .await
        .expect("space selects the first choice");
    assert_eq!(committed.code, PinyinCode::Committed as i32);
    assert_eq!(committed.commit_text, "你好");
    assert!(committed.preedit.is_empty(), "preedit is empty after the whole text is committed");
    assert!(committed.candidates.is_none(), "no candidates after the whole text is committed");

    // The composition has ended, so the old snapshot is invalid.
    let stale = select(&mut client, "p1", snapshot, 0, SelectKey::Space)
        .await
        .expect_err("snapshot should be invalid after the composition ends");
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);

    // A new composition can start after the previous one ends.
    let next = type_letters(&mut client, "p1", "w").await;
    assert_eq!(next.preedit, "w");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn candidates_page_by_five_and_second_page_is_selected_by_index() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let r = type_letters(&mut client, "pg", "shi").await;
    let texts = texts_of(&r);
    assert!(texts.len() >= 12, "same pinyin should have at least 12 candidates, actual {}", texts.len());
    assert_eq!(texts.len(), 14, "the lexicon has 14 candidates for shi");
    assert_eq!(
        r.candidates.as_ref().expect("candidates").page_size,
        5,
        "default candidate page size is 5"
    );
    assert_eq!(&texts[..5], ["是", "十", "时", "事", "市"], "first page");
    assert_eq!(&texts[5..10], ["实", "室", "视", "试", "世"], "second page");

    // Paging keys are handed back to the front end, which pages via Gateway: the engine state is unchanged.
    let page_down = key(&mut client, "pg", raw_key(VK_PAGE_DOWN), 0)
        .await
        .expect("PgDn should return a result");
    assert_eq!(page_down.code, PinyinCode::Unhandled as i32);
    let page_up = key(&mut client, "pg", raw_key(VK_PAGE_UP), 0)
        .await
        .expect("PgUp should return a result");
    assert_eq!(page_up.code, PinyinCode::Unhandled as i32);

    // Space and digit keys are likewise handed back during a composition: selection goes through PinyinSelect, with select_key.
    let space = key(&mut client, "pg", raw_key(VK_SPACE), 0)
        .await
        .expect("space should return a result");
    assert_eq!(space.code, PinyinCode::Unhandled as i32, "space does not select a candidate in PinyinKey");
    let digit = key(&mut client, "pg", raw_key(VK_DIGIT_1), 0)
        .await
        .expect("digit key should return a result");
    assert_eq!(digit.code, PinyinCode::Unhandled as i32, "digit key does not select a candidate in PinyinKey");

    // The first candidate on the second page has index 5; digit key 1 takes effect within the page.
    let snapshot = snapshot_of(&r);
    let picked = select(&mut client, "pg", snapshot, 5, SelectKey::Digit)
        .await
        .expect("select the first candidate on the second page");
    assert_eq!(picked.code, PinyinCode::Committed as i32);
    assert_eq!(picked.commit_text, "实", "index 5 is the first on the second page");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn digit_selection_and_stale_or_out_of_range_selections_are_rejected() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let first = type_letters(&mut client, "d1", "ni").await;
    let old_snapshot = snapshot_of(&first);

    // Type one more letter: candidates are regenerated, and the old snapshot becomes invalid.
    let second = type_letters(&mut client, "d1", "h").await;
    assert_ne!(snapshot_of(&second), old_snapshot, "the snapshot number changes on every recalculation");
    let stale = select(&mut client, "d1", old_snapshot, 0, SelectKey::Digit)
        .await
        .expect_err("an old snapshot can no longer be used");
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);

    // Out-of-range index for the current snapshot.
    let snapshot = snapshot_of(&second);
    let out = select(&mut client, "d1", snapshot, 99, SelectKey::Digit)
        .await
        .expect_err("index out of range");
    assert_eq!(error_code(&out), ErrorCode::InvalidCandidate);

    // No select key given.
    let unspecified = select(&mut client, "d1", snapshot, 0, SelectKey::Unspecified)
        .await
        .expect_err("select key is not set");
    assert_eq!(error_code(&unspecified), ErrorCode::InvalidRequest);

    // Another session cannot use this snapshot.
    let other = select(&mut client, "d2", snapshot, 0, SelectKey::Digit)
        .await
        .expect_err("snapshot belongs to d1");
    assert_eq!(error_code(&other), ErrorCode::StaleSnapshot);

    // The composition is "nih": candidates for prefix "ni" still exist; index 2 is "泥", which consumes only "ni".
    let picked = select(&mut client, "d1", snapshot, 2, SelectKey::Digit)
        .await
        .expect("digit selection");
    assert_eq!(picked.commit_text, "泥", "index 2 of composition nih comes from the entry for prefix ni");
    assert_eq!(picked.preedit, "h", "consumes only ni, leaving h");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn partial_commit_keeps_remaining_pinyin_and_regenerates_candidates() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let whole = type_letters(&mut client, "pc", "nihao").await;
    let texts = texts_of(&whole);
    assert_eq!(texts[0], "你好");
    assert_eq!(texts[2], "你", "the first candidate for prefix ni comes after the whole-word match");

    // Commit only "你": consumes ni, and the remaining hao stays in the preedit.
    let partial = select(&mut client, "pc", snapshot_of(&whole), 2, SelectKey::Digit)
        .await
        .expect("partial commit");
    assert_eq!(partial.code, PinyinCode::Committed as i32);
    assert_eq!(partial.commit_text, "你");
    assert_eq!(partial.preedit, "hao", "remaining pinyin stays in the preedit");
    assert_eq!(partial.cursor, 3);
    let remaining = texts_of(&partial);
    assert_eq!(remaining[0], "好", "remaining hao regenerates candidates");
    assert_ne!(
        snapshot_of(&partial),
        snapshot_of(&whole),
        "snapshot changed after regenerating candidates"
    );

    // Space commits the first remaining choice; the composition ends.
    let rest = select(&mut client, "pc", snapshot_of(&partial), 0, SelectKey::Space)
        .await
        .expect("space commits the remainder");
    assert_eq!(rest.commit_text, "好");
    assert!(rest.preedit.is_empty());
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn backspace_and_escape_end_composition_without_commit_and_release_engine() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    type_letters(&mut client, "bs", "ab").await;
    let after_one = key(&mut client, "bs", raw_key(VK_BACKSPACE), 0)
        .await
        .expect("backspace");
    assert_eq!(after_one.code, PinyinCode::Composing as i32);
    assert_eq!(after_one.preedit, "a", "backspace deletes the last letter");

    let emptied = key(&mut client, "bs", raw_key(VK_BACKSPACE), 0)
        .await
        .expect("backspace on empty");
    assert_eq!(emptied.code, PinyinCode::Cancelled as i32, "composition ends when emptied, nothing committed");
    assert!(emptied.commit_text.is_empty());

    type_letters(&mut client, "bs", "ni").await;
    let escaped = key(&mut client, "bs", raw_key(VK_ESCAPE), 0)
        .await
        .expect("Esc");
    assert_eq!(escaped.code, PinyinCode::Cancelled as i32);
    assert!(escaped.commit_text.is_empty(), "Esc does not commit text");

    // The composition is cleared and the engine is released: another session can start speech.
    press(&mut client, "voice-after-esc")
        .await
        .expect("speech can start after the pinyin composition ends");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn pinyin_key_validation_and_page_size_are_enforced() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let zero_key = key(&mut client, "v", raw_key(0), 0).await.expect_err("key code 0");
    assert_eq!(error_code(&zero_key), ErrorCode::InvalidKey);

    let big_key = key(&mut client, "v", raw_key(255), 0)
        .await
        .expect_err("key code 255");
    assert_eq!(error_code(&big_key), ErrorCode::InvalidKey);

    let big_page = key(&mut client, "v", letter('n'), 10)
        .await
        .expect_err("candidate page size 10");
    assert_eq!(error_code(&big_page), ErrorCode::InvalidRequest);

    let empty_session = key(&mut client, "", letter('n'), 0)
        .await
        .expect_err("session_id is empty");
    assert_eq!(error_code(&empty_session), ErrorCode::InvalidRequest);

    // After specifying page size 3, the result echoes 3.
    let r = key(&mut client, "v", letter('s'), 3)
        .await
        .expect("letter");
    assert_eq!(r.candidates.expect("candidates").page_size, 3);
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn pinyin_reset_invalidates_only_its_own_session() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let a = type_letters(&mut client, "A", "ni").await;
    let snapshot = snapshot_of(&a);

    // Resetting session B does not affect A's composition.
    reset(&mut client, "B").await.expect("reset B");
    let still = select(&mut client, "A", snapshot, 0, SelectKey::Digit)
        .await
        .expect("A's snapshot is still valid");
    assert_eq!(still.commit_text, "你");

    // After resetting its own composition, the snapshot is invalid.
    let b = type_letters(&mut client, "A", "hao").await;
    reset(&mut client, "A").await.expect("reset A");
    let stale = select(&mut client, "A", snapshot_of(&b), 0, SelectKey::Space)
        .await
        .expect_err("snapshot invalid after reset");
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);
    server.shutdown().await.expect("shutdown");
}

// ---------------------------------------------------------------------------
// Speech
// ---------------------------------------------------------------------------

fn speech_config(final_text: &str) -> FakeConfig {
    FakeConfig {
        speech: SpeechConfig {
            final_text: final_text.to_string(),
            ..SpeechConfig::default()
        },
        ..FakeConfig::default()
    }
}

#[tokio::test]
async fn speech_full_flow_press_draft_release_final_ack() {
    let (server, mut client) = serve_tcp(speech_config("今天天气不错")).await;

    press(&mut client, "v1").await.expect("press");
    assert!(
        matches!(speech_state(&poll(&mut client, "v1").await.expect("poll while recording")), SpeechState::Pending(_)),
        "pending while recording"
    );

    release(&mut client, "v1").await.expect("release");
    assert!(
        matches!(speech_state(&poll(&mut client, "v1").await.expect("first poll after release")), SpeechState::Pending(_)),
        "pending first after release"
    );

    // Two drafts: prefixes that grow step by step.
    let mut drafts = Vec::new();
    for _ in 0..2 {
        let r = poll(&mut client, "v1").await.expect("draft");
        match speech_state(&r) {
            SpeechState::Draft(d) => drafts.push(d.text.clone()),
            other => panic!("expected a draft, actual {other:?}"),
        }
    }
    assert_eq!(drafts, ["今天", "今天天气"], "drafts are step-by-step prefixes of the final text");

    // The final result is fixed and can be returned repeatedly.
    for _ in 0..2 {
        let r = poll(&mut client, "v1").await.expect("final result");
        match speech_state(&r) {
            SpeechState::FinalResult(f) => assert_eq!(f.text, "今天天气不错"),
            other => panic!("expected a final result, actual {other:?}"),
        }
    }

    ack(&mut client, "v1").await.expect("ack");
    let after = ack(&mut client, "v1").await.expect_err("session ended after ack");
    assert_eq!(error_code(&after), ErrorCode::UnknownSession);

    // After speech ends, the engine is released and pinyin can start.
    let typed = type_letters(&mut client, "p-after-voice", "n").await;
    assert_eq!(typed.preedit, "n");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn ack_before_final_is_rejected_and_cancel_discards_the_session() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    press(&mut client, "v2").await.expect("press");
    let early = ack(&mut client, "v2").await.expect_err("cannot ack before the key is released");
    assert_eq!(error_code(&early), ErrorCode::FinalNotReady);

    release(&mut client, "v2").await.expect("release");
    let before_final = ack(&mut client, "v2").await.expect_err("no final result yet");
    assert_eq!(error_code(&before_final), ErrorCode::FinalNotReady);

    cancel(&mut client, "v2").await.expect("cancel can be sent at any time");
    let gone = poll(&mut client, "v2").await.expect_err("session does not exist after cancel");
    assert_eq!(error_code(&gone), ErrorCode::UnknownSession);
    let again = cancel(&mut client, "v2").await.expect_err("repeated cancel");
    assert_eq!(error_code(&again), ErrorCode::UnknownSession);
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn cancel_while_recording_also_releases_engine() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    press(&mut client, "v3").await.expect("press");
    cancel(&mut client, "v3").await.expect("cancel while recording");

    // After cancel, another session can type pinyin, showing the engine was released.
    let typed = type_letters(&mut client, "p3", "hao").await;
    assert_eq!(typed.preedit, "hao");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn no_speech_returns_no_speech_and_ends_the_session() {
    let config = FakeConfig {
        speech: SpeechConfig {
            no_speech: true,
            ..SpeechConfig::default()
        },
        ..FakeConfig::default()
    };
    let (server, mut client) = serve_tcp(config).await;

    press(&mut client, "v4").await.expect("press");
    release(&mut client, "v4").await.expect("release");
    assert!(matches!(
        speech_state(&poll(&mut client, "v4").await.expect("pending")),
        SpeechState::Pending(_)
    ));
    let r = poll(&mut client, "v4").await.expect("no speech");
    assert!(
        matches!(speech_state(&r), SpeechState::NoSpeech(_)),
        "no speech should return no_speech, actual {:?}",
        speech_state(&r)
    );

    // The session ends after no_speech, so no ack is needed.
    let gone = ack(&mut client, "v4").await.expect_err("session has ended");
    assert_eq!(error_code(&gone), ErrorCode::UnknownSession);
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn speech_session_belongs_to_one_session_id() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    press(&mut client, "owner").await.expect("press");
    let intruder = poll(&mut client, "intruder").await.expect_err("another session cannot poll");
    assert_eq!(error_code(&intruder), ErrorCode::UnknownSession);
    let second_press = press(&mut client, "intruder").await.expect_err("engine is already held");
    assert_eq!(error_code(&second_press), ErrorCode::EngineHeldBySpeech);
    server.shutdown().await.expect("shutdown");
}

// ---------------------------------------------------------------------------
// Exclusivity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pinyin_and_speech_are_mutually_exclusive_with_protocol_codes() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    // During a pinyin composition, another session cannot start speech: a conflict error code, not a transport error.
    type_letters(&mut client, "A", "ni").await;
    let held = press(&mut client, "B").await.expect_err("speech rejected while pinyin is held");
    assert_eq!(error_code(&held), ErrorCode::EngineHeldByPinyin);

    // Starting speech in the same session clears its pinyin composition.
    press(&mut client, "A").await.expect("same session starts speech");
    let cleared = key(&mut client, "A", letter('h'), 0).await.expect_err("pinyin rejected while speech is in progress");
    assert_eq!(error_code(&cleared), ErrorCode::SessionSpeechInProgress);

    // While speech is in progress, pinyin from other sessions is rejected.
    let other = key(&mut client, "B", letter('n'), 0)
        .await
        .expect_err("pinyin rejected while speech is held");
    assert_eq!(error_code(&other), ErrorCode::EngineHeldBySpeech);

    // While speech is in progress, speech from other sessions is also rejected.
    let second = press(&mut client, "B").await.expect_err("speech is held");
    assert_eq!(error_code(&second), ErrorCode::EngineHeldBySpeech);

    // After cancelling speech, pinyin can start.
    cancel(&mut client, "A").await.expect("cancel");
    type_letters(&mut client, "B", "n").await;
    server.shutdown().await.expect("shutdown");
}

// ---------------------------------------------------------------------------
// Health and unavailability
// ---------------------------------------------------------------------------

async fn health_of(client: &mut Client) -> (i32, i32, String) {
    let h = client
        .get_health(GetHealthRequest {})
        .await
        .expect("GetHealth")
        .into_inner();
    (h.state, h.reason, h.detail)
}

#[tokio::test]
async fn health_reports_configured_ready_degraded_and_unavailable() {
    let cases = [
        (
            HealthState::Ready,
            "",
            PbHealthState::Ready,
            HealthReason::None,
        ),
        (
            HealthState::Degraded,
            "响应变慢",
            PbHealthState::Degraded,
            HealthReason::SlowResponse,
        ),
        (
            HealthState::Unavailable,
            "模拟故障",
            PbHealthState::Unavailable,
            HealthReason::Failed,
        ),
    ];
    for (state, detail, want_state, want_reason) in cases {
        let config = FakeConfig {
            health: HealthConfig {
                state,
                detail: detail.to_string(),
            },
            ..FakeConfig::default()
        };
        let (server, mut client) = serve_tcp(config).await;
        let (got_state, got_reason, got_detail) = health_of(&mut client).await;
        assert_eq!(got_state, want_state as i32, "state {state:?}");
        assert_eq!(got_reason, want_reason as i32, "reason {state:?}");
        assert_eq!(got_detail, detail);
        server.shutdown().await.expect("shutdown");
    }
}

#[tokio::test]
async fn engine_unavailable_is_a_business_error_and_health_reports_unavailable() {
    let config = config_with(|f| f.engine_unavailable = true);
    let (server, mut client) = serve_tcp(config).await;

    // Capability declaration and health check can still be called, and health reports unavailable.
    client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("capability declaration is not affected by engine unavailable");
    let (state, reason, _) = health_of(&mut client).await;
    assert_eq!(state, PbHealthState::Unavailable as i32);
    assert_eq!(reason, HealthReason::Failed as i32);

    // Session RPCs return the ENGINE_UNAVAILABLE business error, not a transport error.
    let pinyin = key(&mut client, "u", letter('n'), 0)
        .await
        .expect_err("pinyin rejected");
    assert_eq!(error_code(&pinyin), ErrorCode::EngineUnavailable);
    let speech = press(&mut client, "u").await.expect_err("speech rejected");
    assert_eq!(error_code(&speech), ErrorCode::EngineUnavailable);
    server.shutdown().await.expect("shutdown");
}

// ---------------------------------------------------------------------------
// Fault injection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fixed_delay_is_applied_to_every_rpc() {
    let delay = Duration::from_millis(80);
    let config = config_with(|f| f.delay = delay);
    let (server, mut client) = serve_tcp(config).await;

    let started = Instant::now();
    client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities");
    let caps_elapsed = started.elapsed();
    assert!(
        caps_elapsed >= delay,
        "GetCapabilities should take at least {delay:?}, actual {caps_elapsed:?}"
    );

    let started = Instant::now();
    client
        .get_health(GetHealthRequest {})
        .await
        .expect("GetHealth");
    assert!(started.elapsed() >= delay, "GetHealth should take at least {delay:?}");

    let started = Instant::now();
    key(&mut client, "lat", letter('n'), 0)
        .await
        .expect("PinyinKey");
    assert!(started.elapsed() >= delay, "PinyinKey should take at least {delay:?}");
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn failure_after_n_calls_returns_unavailable_from_call_n_plus_one() {
    let config = config_with(|f| f.fail_after_calls = Some(2));
    let (server, mut client) = serve_tcp(config).await;

    // The first two calls succeed: counting covers all RPCs.
    client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("call 1 succeeds");
    client
        .get_health(GetHealthRequest {})
        .await
        .expect("call 2 succeeds");

    // From call 3 onward, calls fail and keep failing.
    let third = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect_err("call 3 should fail");
    assert_eq!(third.code(), Code::Unavailable);
    let fourth = client
        .get_health(GetHealthRequest {})
        .await
        .expect_err("call 4 still fails");
    assert_eq!(fourth.code(), Code::Unavailable);
    server.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn service_disconnects_after_configured_time() {
    let config = config_with(|f| f.disconnect_after = Some(Duration::from_millis(200)));
    let mut server = start(loopback_zero(), config).await.expect("start");
    let ListenAddr::Tcp(addr) = server.addr().clone() else {
        panic!("should be a tcp address");
    };
    let mut client = EngineServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("can connect before disconnect");
    client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("calls succeed before disconnect");

    // Wait until the disconnect time passes; the service ends on its own.
    server
        .wait_closed()
        .await
        .expect("disconnecting as configured is a normal end");
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(
        client
            .get_capabilities(GetCapabilitiesRequest {})
            .await
            .is_err(),
        "calls on existing connections should fail after disconnect"
    );
    assert!(
        EngineServiceClient::connect(format!("http://{addr}"))
            .await
            .is_err(),
        "new connections should fail after disconnect"
    );
}

// ---------------------------------------------------------------------------
// Config validation: invalid values are reported as errors, never silently fall back
// ---------------------------------------------------------------------------

#[test]
fn invalid_listen_addresses_are_rejected_when_parsed() {
    for bad in [
        "tcp:0.0.0.0:0",          // not loopback
        "tcp:localhost:1",        // only numeric addresses are accepted
        "unix:relative.sock",     // relative path
        "unix:/no-such-dir-xyzzy/a.sock", // parent directory does not exist
        "http://127.0.0.1:1",     // unknown form
        "",
    ] {
        assert!(
            bad.parse::<ListenAddr>().is_err(),
            "{bad:?} should be rejected"
        );
    }
    let ok: ListenAddr = "tcp:127.0.0.1:0".parse().expect("loopback address is accepted");
    assert!(matches!(ok, ListenAddr::Tcp(a) if a.port() == 0));
}

#[tokio::test]
async fn invalid_configuration_fails_to_start() {
    let no_caps = FakeConfig {
        capabilities: Vec::new(),
        ..FakeConfig::default()
    };
    assert!(start(loopback_zero(), no_caps).await.is_err(), "cannot start without capabilities");

    let empty_text = FakeConfig {
        speech: SpeechConfig {
            final_text: String::new(),
            ..SpeechConfig::default()
        },
        ..FakeConfig::default()
    };
    assert!(start(loopback_zero(), empty_text).await.is_err(), "cannot start with empty final text");

    let path = socket_path("exists");
    std::fs::write(&path, b"occupied").expect("prepare a file that already exists");
    let clash = start(ListenAddr::Unix(path.clone()), FakeConfig::default()).await;
    assert!(clash.is_err(), "an existing path is never overwritten");
    assert!(path.exists(), "the original file must not be deleted when rejected");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn speech_config_debug_output_hides_recognized_text() {
    let config = SpeechConfig {
        final_text: "机密识别文字".to_string(),
        ..SpeechConfig::default()
    };
    let shown = format!("{config:?}");
    assert!(!shown.contains("机密识别文字"), "debug output must not contain recognized text: {shown}");
    assert!(shown.contains("final_text_chars"), "only the character count is shown");
}

// ---------------------------------------------------------------------------
// Command line
// ---------------------------------------------------------------------------

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a temporary port");
    listener.local_addr().expect("local address").port()
}

#[test]
fn cli_rejects_invalid_values_with_exit_code_two() {
    let bin = env!("CARGO_BIN_EXE_pinshuo-backend-fake");
    let port = free_loopback_port();
    let listen = format!("tcp:127.0.0.1:{port}");

    let listen = listen.as_str();
    let cases: [(&str, Vec<&str>); 4] = [
        ("invalid listen address", vec!["--listen", "bogus"]),
        ("invalid capability name", vec!["--listen", listen, "--capability", "wrong"]),
        ("invalid health state", vec!["--listen", listen, "--health", "great"]),
        ("empty final text", vec!["--listen", listen, "--speech-final-text", ""]),
    ];
    for (what, args) in cases {
        let out = Command::new(bin)
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .expect("run the fake backend binary");
        assert_eq!(out.status.code(), Some(2), "{what}: should fail with exit code 2");
        assert!(!out.stderr.is_empty(), "{what}: should state the reason");
    }
}

#[tokio::test]
async fn cli_serves_with_delay_injected_from_the_command_line() {
    let bin = env!("CARGO_BIN_EXE_pinshuo-backend-fake");
    let port = free_loopback_port();
    let mut child = Command::new(bin)
        .args([
            "--listen",
            &format!("tcp:127.0.0.1:{port}"),
            "--delay-ms",
            "80",
            "--capability",
            "speech",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the fake backend binary");

    // Wait for the port to accept connections, up to 10 seconds.
    let url = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut client = loop {
        match EngineServiceClient::connect(url.clone()).await {
            Ok(c) => break c,
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(e) => {
                let _ = child.kill();
                panic!("fake backend was not ready within 10 seconds: {e}");
            }
        }
    };

    let started = Instant::now();
    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("GetCapabilities")
        .into_inner();
    let elapsed = started.elapsed();
    let _ = child.kill();
    let _ = child.wait();

    assert_eq!(
        caps.capabilities(),
        vec![Capability::Speech],
        "command line --capability speech declares only speech"
    );
    assert_no_declaration_errors(&caps);
    assert!(
        elapsed >= Duration::from_millis(80),
        "the 80 ms delay injected on the command line should take effect, actual {elapsed:?}"
    );
}
