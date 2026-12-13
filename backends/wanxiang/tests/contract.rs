//! 万象后端的契约测试:`cargo test -p pinshuo-backend-wanxiang --test contract`。
//!
//! 全部经 gRPC 客户端对真的服务调用(回环 TCP)。输入法用 [`MockIme`] 替身,不依赖 librime 和万象数据,
//! 所以在没有 librime 的机器上也能跑。真实 librime 的行为见 `tests/real_rime.rs`。
//! 断言都写了具体取值,任何一处行为偏离都会失败。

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

/// 启动一个已就绪的后端(输入法已挂上)。
async fn ready() -> Harness {
    let h = booting().await;
    h.engine.attach(h.ime.clone());
    h
}

/// 启动一个已就绪、声明了读深(最多 `depth_pages` 页)的后端。
async fn ready_with_depth(depth_pages: u32) -> Harness {
    let h = booting_with_depth(depth_pages).await;
    h.engine.attach(h.ime.clone());
    h
}

/// 启动一个还在启动中的后端(输入法没挂上)。
async fn booting() -> Harness {
    booting_with_depth(0).await
}

async fn booting_with_depth(depth_pages: u32) -> Harness {
    let engine = Arc::new(Engine::new(EngineConfig {
        candidate_depth_pages: depth_pages,
        ..EngineConfig::default()
    }));
    let ime = Arc::new(MockIme::new());
    let listen = ListenAddr::Tcp("127.0.0.1:0".parse().expect("回环地址"));
    let server = start(listen, engine.clone()).await.expect("启动万象后端");
    let ListenAddr::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    let client = EngineServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("连接万象后端");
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
        .expect("PinyinKey 的 gRPC 调用")
        .into_inner();
    match response.outcome.expect("应有 outcome") {
        pinyin_key_response::Outcome::Result(r) => Ok(r),
        pinyin_key_response::Outcome::Error(e) => Err(e),
    }
}

async fn type_text(client: &mut Client, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(press(client, session, letter(c)).await.expect("字母应被处理"));
    }
    last.expect("至少一个字母")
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
        .expect("PinyinSelect 的 gRPC 调用")
        .into_inner();
    match response.outcome.expect("应有 outcome") {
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
        .expect("PinyinReset 的 gRPC 调用")
        .into_inner();
    match response.outcome.expect("应有 outcome") {
        pinyin_reset_response::Outcome::Result(()) => Ok(()),
        pinyin_reset_response::Outcome::Error(e) => Err(e),
    }
}

fn code_of(result: &PinyinResult) -> PinyinCode {
    PinyinCode::try_from(result.code).expect("结果码应是已知取值")
}

fn error_code(error: &EngineError) -> ErrorCode {
    ErrorCode::try_from(error.code).expect("错误码应是已知取值")
}

fn texts(result: &PinyinResult) -> Vec<&str> {
    result
        .candidates
        .as_ref()
        .expect("应带候选")
        .texts
        .iter()
        .map(String::as_str)
        .collect()
}

// ---------------------------------------------------------------------------
// 能力与健康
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
    assert!(!caps.feature_enabled(feature::EXCLUSIVE), "输入法会话彼此独立,不互斥");
    assert_eq!(caps.engine_id, "wanxiang");
    assert_eq!(caps.labels.get(label::KIND).map(String::as_str), Some("ime"));
    assert!(!caps.feature_enabled(feature::SPEECH_LEVEL));
    assert!(!caps.feature_enabled(feature::VOCABULARY));
    let errors: Vec<_> = caps.validate().into_iter().filter(|i| i.level == Level::Error).collect();
    assert!(errors.is_empty(), "声明不合规:{errors:?}");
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
    let error = press(&mut h.client, "s1", letter('n')).await.expect_err("未就绪应拒绝");
    assert_eq!(error_code(&error), ErrorCode::EngineUnavailable);
    h.engine.attach(h.ime.clone());
    assert_eq!(
        code_of(&press(&mut h.client, "s1", letter('n')).await.unwrap()),
        PinyinCode::Composing
    );
}

// ---------------------------------------------------------------------------
// 拼音组合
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
    assert_eq!(list.page_size, 5, "请求页大小为 0 时用默认 5");
    assert_ne!(list.snapshot, 0);
}

#[tokio::test]
async fn every_result_gets_a_new_snapshot() {
    let mut h = ready().await;
    let a = press(&mut h.client, "s1", letter('n')).await.unwrap();
    let b = press(&mut h.client, "s1", letter('i')).await.unwrap();
    let a = a.candidates.unwrap().snapshot;
    let b = b.candidates.unwrap().snapshot;
    assert!(b > a, "快照号递增:{a} 然后 {b}");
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
    assert!(result.candidates.is_none(), "整段上屏后没有候选");

    // 组合已结束,旧快照失效。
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
        "整段匹配在前,最长前缀在后"
    );
    let snapshot = typed.candidates.as_ref().unwrap().snapshot;

    // 选"你好"(消耗 nihao):按协议当场上屏已选的文字,预编辑只剩拼音,候选换成剩余部分的。
    // (输入法自己把已选文字留在组合里;后端把它取出来,剩余拼音重放进干净的组合。)
    let partial = select(&mut h.client, "s1", snapshot, 2, SelectKey::Digit).await.unwrap();
    assert_eq!(code_of(&partial), PinyinCode::Committed);
    assert_eq!(partial.commit_text, "你好");
    assert_eq!(partial.preedit, "ma", "预编辑只有剩余拼音,没有已选的汉字");
    assert_eq!(partial.cursor, 2);
    assert_eq!(texts(&partial), vec!["吗", "马", "码", "妈"]);
    let next = partial.candidates.as_ref().unwrap().snapshot;
    assert_ne!(next, snapshot, "部分选词之后换新快照");

    // 旧快照不能再用。
    let stale = select(&mut h.client, "s1", snapshot, 0, SelectKey::Space).await.unwrap_err();
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);

    // 选完最后一段:上屏剩下的文字,组合结束。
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

    // 已选的文字已经上屏,退格只改剩余拼音,不会撤销选词。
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
    assert_eq!(result.commit_text, "nihao", "回车上屏原始拼音,不是候选");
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
        assert_eq!(code_of(&result), PinyinCode::Unhandled, "键 {vk:#x}");
    }
    assert_eq!(h.ime.session_count(), 0, "没有开始组合就不该占用输入法会话");
}

#[tokio::test]
async fn unmapped_keys_and_modified_keys_are_unhandled() {
    let mut h = ready().await;
    type_text(&mut h.client, "s1", "ni").await;
    // F1 没有映射。
    let f1 = press(&mut h.client, "s1", 0x70).await.unwrap();
    assert_eq!(code_of(&f1), PinyinCode::Unhandled);
    // Ctrl+字母交还前端。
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
    // 组合没有被这两个键改动。
    let still = type_text(&mut h.client, "s1", "h").await;
    assert_eq!(still.preedit, "nih");
}

// ---------------------------------------------------------------------------
// 会话、重置与错误
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sessions_are_independent() {
    let mut h = ready().await;
    let a = type_text(&mut h.client, "A", "ni").await;
    let b = type_text(&mut h.client, "B", "hao").await;
    assert_eq!(a.preedit, "ni");
    assert_eq!(b.preedit, "hao", "第二个会话也能同时组合,不返回 ENGINE_HELD_BY_PINYIN");

    // 在 A 里选词,B 的组合和快照不受影响。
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
    // 重置之后空格没有组合可处理。
    assert_eq!(
        code_of(&press(&mut h.client, "s1", VK_SPACE).await.unwrap()),
        PinyinCode::Unhandled
    );
    // 能重新开始组合。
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
        panic!("select_key 未设置应返回业务错误");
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
        "空闲会话应被淘汰,现有 {}",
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
    assert_eq!(result.commit_text, "你", "正在组合的会话不能被淘汰");
}

// ---------------------------------------------------------------------------
// 没有声明的能力
// ---------------------------------------------------------------------------

#[tokio::test]
async fn speech_and_vocabulary_are_unimplemented() {
    let mut h = ready().await;
    let speech = h
        .client
        .speech_press(SpeechPressRequest {
            session_id: "s1".to_string(),
        })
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
// 读深(决策 0018)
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
    assert!(errors.is_empty(), "声明不合规:{errors:?}");

    let result = type_text(&mut h.client, "s1", "nihao").await;
    assert_eq!(texts(&result), vec!["你好", "拟好", "你", "尼", "泥"], "按键只带第一页");
    let list = result.candidates.unwrap();

    let deep = read_deeper(&mut h.client, "s1", list.snapshot, 2).await.unwrap();
    assert_eq!(deep.snapshot, list.snapshot, "读深不换快照");
    assert_eq!(deep.texts, ["你好", "拟好", "你", "尼", "泥", "呢", "拟", "逆", "倪"]);
    assert_eq!(deep.page_size, 5);

    // 只读 1 页:不比按键返回的更少。
    let one = read_deeper(&mut h.client, "s1", list.snapshot, 1).await.unwrap();
    assert_eq!(one.texts.len(), 9, "已经读到的不会缩回去");
}

#[tokio::test]
async fn depth_pages_are_capped_by_the_declared_limit() {
    let mut h = ready_with_depth(1).await;
    let result = type_text(&mut h.client, "s1", "nihao").await;
    let list = result.candidates.unwrap();
    let deep = read_deeper(&mut h.client, "s1", list.snapshot, 9).await.unwrap();
    assert_eq!(deep.texts.len(), 5, "上限 1 页");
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
