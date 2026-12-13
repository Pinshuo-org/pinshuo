//! 假后端的契约测试:`cargo test -p pinshuo-backend-fake --test contract`。
//!
//! 全部经 gRPC 客户端对真的服务调用(回环 TCP 或 Unix socket),不直接调用内部函数。
//! 断言都写了具体取值,任何一处行为偏离都会失败。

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
// 启动与连接
// ---------------------------------------------------------------------------

fn loopback_zero() -> ListenAddr {
    ListenAddr::Tcp("127.0.0.1:0".parse().expect("回环地址"))
}

/// 在回环 TCP 上启动假后端,并返回已连接的客户端。
async fn serve_tcp(config: FakeConfig) -> (FakeServer, Client) {
    let server = start(loopback_zero(), config).await.expect("启动假后端");
    let ListenAddr::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    let client = EngineServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("连接假后端");
    (server, client)
}

/// 经 Unix socket 连接假后端。tonic 的 Endpoint 只是占位,真正的连接由 connector 完成。
async fn connect_unix(path: &Path) -> Client {
    let path: PathBuf = path.to_path_buf();
    let channel = Endpoint::from_static("http://pinshuo.local")
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path).await.map(TokioIo::new) }
        }))
        .await
        .expect("经 unix socket 连接");
    EngineServiceClient::new(channel)
}

fn socket_path(tag: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "pinshuo-fake-test-{tag}-{}.sock",
        std::process::id()
    ));
    // 上一次异常退出可能留下了文件;测试自己创建的路径,删除无妨。
    let _ = std::fs::remove_file(&path);
    path
}

fn config_with(faults: impl FnOnce(&mut Faults)) -> FakeConfig {
    let mut config = FakeConfig::default();
    faults(&mut config.faults);
    config
}

// ---------------------------------------------------------------------------
// 调用辅助。业务错误作为 Err 返回,传输错误直接 panic。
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
        .expect("PinyinKey 传输应正常")
        .into_inner();
    match reply.outcome.expect("PinyinKey 必须带 outcome") {
        pinyin_key_response::Outcome::Result(r) => Ok(r),
        pinyin_key_response::Outcome::Error(e) => Err(e),
    }
}

/// 逐个字母输入,返回最后一次结果(每一步都必须被接受)。
async fn type_letters(client: &mut Client, session: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        let r = key(client, session, letter(c), 0)
            .await
            .expect("字母按键应被接受");
        last = Some(r);
    }
    last.expect("输入文本不能为空")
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
        .expect("PinyinSelect 传输应正常")
        .into_inner();
    match reply.outcome.expect("PinyinSelect 必须带 outcome") {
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
        .expect("PinyinReset 传输应正常")
        .into_inner();
    match reply.outcome.expect("PinyinReset 必须带 outcome") {
        pinyin_reset_response::Outcome::Result(_) => Ok(()),
        pinyin_reset_response::Outcome::Error(e) => Err(e),
    }
}

async fn press(client: &mut Client, session: &str) -> Result<(), EngineError> {
    let reply = client
        .speech_press(SpeechPressRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("SpeechPress 传输应正常")
        .into_inner();
    match reply.outcome.expect("SpeechPress 必须带 outcome") {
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
        .expect("SpeechRelease 传输应正常")
        .into_inner();
    match reply.outcome.expect("SpeechRelease 必须带 outcome") {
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
        .expect("SpeechPoll 传输应正常")
        .into_inner();
    match reply.outcome.expect("SpeechPoll 必须带 outcome") {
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
        .expect("SpeechAck 传输应正常")
        .into_inner();
    match reply.outcome.expect("SpeechAck 必须带 outcome") {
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
        .expect("SpeechCancel 传输应正常")
        .into_inner();
    match reply.outcome.expect("SpeechCancel 必须带 outcome") {
        speech_cancel_response::Outcome::Result(_) => Ok(()),
        speech_cancel_response::Outcome::Error(e) => Err(e),
    }
}

fn error_code(e: &EngineError) -> ErrorCode {
    ErrorCode::try_from(e.code).expect("错误码应是协议里的取值")
}

fn texts_of(r: &PinyinResult) -> Vec<String> {
    r.candidates
        .as_ref()
        .expect("这一步应带候选")
        .texts
        .clone()
}

fn snapshot_of(r: &PinyinResult) -> u64 {
    r.candidates.as_ref().expect("这一步应带候选").snapshot
}

fn speech_state(r: &SpeechPollResult) -> &SpeechState {
    r.state.as_ref().expect("轮询结果必须带 state")
}

// ---------------------------------------------------------------------------
// 能力与传输
// ---------------------------------------------------------------------------

/// 声明必须通过规范检查:没有 Error 级问题。
fn assert_no_declaration_errors(caps: &pinshuo_proto::engine::GetCapabilitiesResponse) {
    let errors: Vec<_> = caps.validate().into_iter().filter(|i| i.level == Level::Error).collect();
    assert!(errors.is_empty(), "声明不合规:{errors:?}");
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
        "默认同时声明拼音和语音"
    );
    assert!(caps.feature_enabled(feature::EXCLUSIVE), "拼音与语音共用引擎,必须声明互斥");
    assert_eq!(caps.engine_id, "fake");
    assert_eq!(caps.labels.get(label::KIND).map(String::as_str), Some("fake"));
    assert_no_declaration_errors(&caps);
    server.shutdown().await.expect("关闭");
}

async fn level(client: &mut Client, session: &str) -> Result<f32, EngineError> {
    let reply = client
        .speech_level(pinshuo_proto::engine::SpeechLevelRequest {
            session_id: session.to_string(),
        })
        .await
        .expect("SpeechLevel 传输应正常")
        .into_inner();
    match reply.outcome.expect("SpeechLevel 必须带 outcome") {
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
    assert!(caps.feature_enabled(feature::SPEECH_LEVEL), "声明了输入电平");
    assert_no_declaration_errors(&caps);

    assert_eq!(error_code(&level(&mut client, "s1").await.unwrap_err()), ErrorCode::UnknownSession, "没有会话");
    press(&mut client, "s1").await.unwrap();
    let mut seen = Vec::new();
    for _ in 0..5 {
        seen.push(level(&mut client, "s1").await.unwrap());
    }
    assert_eq!(seen, vec![0.2, 0.4, 0.6, 0.8, 0.2], "按调用次数循环");
    assert_eq!(error_code(&level(&mut client, "other").await.unwrap_err()), ErrorCode::UnknownSession, "别的会话");
    release(&mut client, "s1").await.unwrap();
    assert_eq!(error_code(&level(&mut client, "s1").await.unwrap_err()), ErrorCode::UnknownSession, "松开后没有电平");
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
    assert!(!caps.feature_enabled(feature::SPEECH_LEVEL), "缺省不声明输入电平");
    let status = client
        .speech_level(pinshuo_proto::engine::SpeechLevelRequest { session_id: "s1".to_string() })
        .await
        .expect_err("未声明时应是 gRPC 状态");
    assert_eq!(status.code(), tonic::Code::Unimplemented);
    server.shutdown().await;
}

#[tokio::test]
async fn unix_socket_serves_the_same_protocol_and_is_removed_on_shutdown() {
    let path = socket_path("unix");
    let server = start(ListenAddr::Unix(path.clone()), FakeConfig::default())
        .await
        .expect("在 unix socket 上启动");
    assert!(path.exists(), "启动后 socket 文件应存在");

    let mut client = connect_unix(&path).await;
    let caps = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("经 unix socket 调用 GetCapabilities")
        .into_inner();
    assert_eq!(caps.engine_id, "fake");

    let r = type_letters(&mut client, "u1", "n").await;
    assert_eq!(r.code, PinyinCode::Composing as i32);
    assert_eq!(r.preedit, "n", "经 unix socket 的按键结果与 TCP 一致");

    server.shutdown().await.expect("关闭");
    assert!(!path.exists(), "关闭后 socket 文件应被删除");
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
    assert_eq!(caps.capabilities(), vec![Capability::Pinyin], "只声明拼音");
    assert!(!caps.feature_enabled(feature::EXCLUSIVE), "只有一项能力时不声明互斥");
    assert_no_declaration_errors(&caps);

    // 未声明的能力是协议层面的失败:gRPC UNIMPLEMENTED,不是业务错误码。
    let status = client
        .speech_press(SpeechPressRequest {
            session_id: "voice-1".to_string(),
        })
        .await
        .expect_err("未声明语音能力时应返回 gRPC 状态");
    assert_eq!(status.code(), Code::Unimplemented);
    server.shutdown().await.expect("关闭");
}

// ---------------------------------------------------------------------------
// 拼音
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pinyin_full_flow_builds_preedit_then_space_commits_first_candidate() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let mut previews = Vec::new();
    let mut last = None;
    for c in "nihao".chars() {
        let r = key(&mut client, "p1", letter(c), 0).await.expect("字母");
        assert_eq!(r.code, PinyinCode::Composing as i32);
        previews.push(r.preedit.clone());
        last = Some(r);
    }
    assert_eq!(previews, ["n", "ni", "nih", "niha", "nihao"], "预编辑逐字增长");

    let last = last.expect("至少一步");
    let texts = texts_of(&last);
    assert_eq!(texts[0], "你好", "整段拼音的首选是词条");
    assert_eq!(last.cursor, 5, "光标在预编辑末尾");

    let snapshot = snapshot_of(&last);
    let committed = select(&mut client, "p1", snapshot, 0, SelectKey::Space)
        .await
        .expect("空格选首选");
    assert_eq!(committed.code, PinyinCode::Committed as i32);
    assert_eq!(committed.commit_text, "你好");
    assert!(committed.preedit.is_empty(), "整段上屏后预编辑为空");
    assert!(committed.candidates.is_none(), "整段上屏后没有候选");

    // 组合已结束,旧快照失效。
    let stale = select(&mut client, "p1", snapshot, 0, SelectKey::Space)
        .await
        .expect_err("组合结束后快照应失效");
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);

    // 组合结束后可以开始新的组合。
    let next = type_letters(&mut client, "p1", "w").await;
    assert_eq!(next.preedit, "w");
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn candidates_page_by_five_and_second_page_is_selected_by_index() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let r = type_letters(&mut client, "pg", "shi").await;
    let texts = texts_of(&r);
    assert!(texts.len() >= 12, "同一拼音至少 12 个候选,实际 {}", texts.len());
    assert_eq!(texts.len(), 14, "词表里 shi 有 14 个候选");
    assert_eq!(
        r.candidates.as_ref().expect("候选").page_size,
        5,
        "候选页大小默认 5"
    );
    assert_eq!(&texts[..5], ["是", "十", "时", "事", "市"], "第一页");
    assert_eq!(&texts[5..10], ["实", "室", "视", "试", "世"], "第二页");

    // 翻页键交还前端,由 Gateway 翻页:引擎状态不变。
    let page_down = key(&mut client, "pg", raw_key(VK_PAGE_DOWN), 0)
        .await
        .expect("PgDn 应得到结果");
    assert_eq!(page_down.code, PinyinCode::Unhandled as i32);
    let page_up = key(&mut client, "pg", raw_key(VK_PAGE_UP), 0)
        .await
        .expect("PgUp 应得到结果");
    assert_eq!(page_up.code, PinyinCode::Unhandled as i32);

    // 空格和数字键在组合中同样交还前端:选词走 PinyinSelect,带 select_key。
    let space = key(&mut client, "pg", raw_key(VK_SPACE), 0)
        .await
        .expect("空格应得到结果");
    assert_eq!(space.code, PinyinCode::Unhandled as i32, "空格不在 PinyinKey 里选词");
    let digit = key(&mut client, "pg", raw_key(VK_DIGIT_1), 0)
        .await
        .expect("数字键应得到结果");
    assert_eq!(digit.code, PinyinCode::Unhandled as i32, "数字键不在 PinyinKey 里选词");

    // 第二页的第 1 个候选,下标为 5,数字键 1 在页内生效。
    let snapshot = snapshot_of(&r);
    let picked = select(&mut client, "pg", snapshot, 5, SelectKey::Digit)
        .await
        .expect("按第二页第一个候选选词");
    assert_eq!(picked.code, PinyinCode::Committed as i32);
    assert_eq!(picked.commit_text, "实", "下标 5 是第二页第一个");
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn digit_selection_and_stale_or_out_of_range_selections_are_rejected() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let first = type_letters(&mut client, "d1", "ni").await;
    let old_snapshot = snapshot_of(&first);

    // 再按一个字母,候选被重新生成,旧快照随之失效。
    let second = type_letters(&mut client, "d1", "h").await;
    assert_ne!(snapshot_of(&second), old_snapshot, "快照号每次重算都会变");
    let stale = select(&mut client, "d1", old_snapshot, 0, SelectKey::Digit)
        .await
        .expect_err("旧快照不能再用");
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);

    // 当前快照的越界下标。
    let snapshot = snapshot_of(&second);
    let out = select(&mut client, "d1", snapshot, 99, SelectKey::Digit)
        .await
        .expect_err("下标越界");
    assert_eq!(error_code(&out), ErrorCode::InvalidCandidate);

    // 没有指定选择键。
    let unspecified = select(&mut client, "d1", snapshot, 0, SelectKey::Unspecified)
        .await
        .expect_err("选择键未设置");
    assert_eq!(error_code(&unspecified), ErrorCode::InvalidRequest);

    // 另一个会话不能用这份快照。
    let other = select(&mut client, "d2", snapshot, 0, SelectKey::Digit)
        .await
        .expect_err("快照属于 d1");
    assert_eq!(error_code(&other), ErrorCode::StaleSnapshot);

    // 组合是 "nih":前缀 "ni" 的候选仍在,下标 2 是 "泥",只消耗 "ni"。
    let picked = select(&mut client, "d1", snapshot, 2, SelectKey::Digit)
        .await
        .expect("数字选词");
    assert_eq!(picked.commit_text, "泥", "组合 nih 的下标 2 来自前缀 ni 的词条");
    assert_eq!(picked.preedit, "h", "只消耗 ni,剩余 h");
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn partial_commit_keeps_remaining_pinyin_and_regenerates_candidates() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let whole = type_letters(&mut client, "pc", "nihao").await;
    let texts = texts_of(&whole);
    assert_eq!(texts[0], "你好");
    assert_eq!(texts[2], "你", "前缀 ni 的第一个候选排在整词之后");

    // 只上屏 "你",消耗 ni,剩余 hao 留在预编辑。
    let partial = select(&mut client, "pc", snapshot_of(&whole), 2, SelectKey::Digit)
        .await
        .expect("部分上屏");
    assert_eq!(partial.code, PinyinCode::Committed as i32);
    assert_eq!(partial.commit_text, "你");
    assert_eq!(partial.preedit, "hao", "剩余拼音留在预编辑");
    assert_eq!(partial.cursor, 3);
    let remaining = texts_of(&partial);
    assert_eq!(remaining[0], "好", "剩余 hao 重新生成候选");
    assert_ne!(
        snapshot_of(&partial),
        snapshot_of(&whole),
        "重新生成候选后快照变了"
    );

    // 空格上屏剩余的首选,组合结束。
    let rest = select(&mut client, "pc", snapshot_of(&partial), 0, SelectKey::Space)
        .await
        .expect("空格上屏剩余");
    assert_eq!(rest.commit_text, "好");
    assert!(rest.preedit.is_empty());
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn backspace_and_escape_end_composition_without_commit_and_release_engine() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    type_letters(&mut client, "bs", "ab").await;
    let after_one = key(&mut client, "bs", raw_key(VK_BACKSPACE), 0)
        .await
        .expect("退格");
    assert_eq!(after_one.code, PinyinCode::Composing as i32);
    assert_eq!(after_one.preedit, "a", "退格删除最后一个字母");

    let emptied = key(&mut client, "bs", raw_key(VK_BACKSPACE), 0)
        .await
        .expect("退格删空");
    assert_eq!(emptied.code, PinyinCode::Cancelled as i32, "删空后组合结束,不提交");
    assert!(emptied.commit_text.is_empty());

    type_letters(&mut client, "bs", "ni").await;
    let escaped = key(&mut client, "bs", raw_key(VK_ESCAPE), 0)
        .await
        .expect("Esc");
    assert_eq!(escaped.code, PinyinCode::Cancelled as i32);
    assert!(escaped.commit_text.is_empty(), "Esc 不提交文本");

    // 组合已清空,引擎释放:另一个会话可以开始语音。
    press(&mut client, "voice-after-esc")
        .await
        .expect("拼音组合结束后语音可以开始");
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn pinyin_key_validation_and_page_size_are_enforced() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let zero_key = key(&mut client, "v", raw_key(0), 0).await.expect_err("键码 0");
    assert_eq!(error_code(&zero_key), ErrorCode::InvalidKey);

    let big_key = key(&mut client, "v", raw_key(255), 0)
        .await
        .expect_err("键码 255");
    assert_eq!(error_code(&big_key), ErrorCode::InvalidKey);

    let big_page = key(&mut client, "v", letter('n'), 10)
        .await
        .expect_err("候选页大小 10");
    assert_eq!(error_code(&big_page), ErrorCode::InvalidRequest);

    let empty_session = key(&mut client, "", letter('n'), 0)
        .await
        .expect_err("session_id 为空");
    assert_eq!(error_code(&empty_session), ErrorCode::InvalidRequest);

    // 指定页大小 3 后,结果回显 3。
    let r = key(&mut client, "v", letter('s'), 3)
        .await
        .expect("字母");
    assert_eq!(r.candidates.expect("候选").page_size, 3);
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn pinyin_reset_invalidates_only_its_own_session() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    let a = type_letters(&mut client, "A", "ni").await;
    let snapshot = snapshot_of(&a);

    // 会话 B 的重置不影响 A 的组合。
    reset(&mut client, "B").await.expect("B 重置");
    let still = select(&mut client, "A", snapshot, 0, SelectKey::Digit)
        .await
        .expect("A 的快照仍然有效");
    assert_eq!(still.commit_text, "你");

    // 重置自己的组合后,快照失效。
    let b = type_letters(&mut client, "A", "hao").await;
    reset(&mut client, "A").await.expect("A 重置");
    let stale = select(&mut client, "A", snapshot_of(&b), 0, SelectKey::Space)
        .await
        .expect_err("重置后快照失效");
    assert_eq!(error_code(&stale), ErrorCode::StaleSnapshot);
    server.shutdown().await.expect("关闭");
}

// ---------------------------------------------------------------------------
// 语音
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

    press(&mut client, "v1").await.expect("按下");
    assert!(
        matches!(speech_state(&poll(&mut client, "v1").await.expect("录音中轮询")), SpeechState::Pending(_)),
        "录音中为 pending"
    );

    release(&mut client, "v1").await.expect("松开");
    assert!(
        matches!(speech_state(&poll(&mut client, "v1").await.expect("松开后第一次")), SpeechState::Pending(_)),
        "松开后先 pending"
    );

    // 两个草稿:逐步变长的前缀。
    let mut drafts = Vec::new();
    for _ in 0..2 {
        let r = poll(&mut client, "v1").await.expect("草稿");
        match speech_state(&r) {
            SpeechState::Draft(d) => drafts.push(d.text.clone()),
            other => panic!("期望草稿,实际 {other:?}"),
        }
    }
    assert_eq!(drafts, ["今天", "今天天气"], "草稿是最终文字的逐步前缀");

    // 最终结果固定不变,并可重复返回。
    for _ in 0..2 {
        let r = poll(&mut client, "v1").await.expect("最终结果");
        match speech_state(&r) {
            SpeechState::FinalResult(f) => assert_eq!(f.text, "今天天气不错"),
            other => panic!("期望最终结果,实际 {other:?}"),
        }
    }

    ack(&mut client, "v1").await.expect("确认");
    let after = ack(&mut client, "v1").await.expect_err("确认后会话已结束");
    assert_eq!(error_code(&after), ErrorCode::UnknownSession);

    // 语音结束后引擎释放,拼音可以开始。
    let typed = type_letters(&mut client, "p-after-voice", "n").await;
    assert_eq!(typed.preedit, "n");
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn ack_before_final_is_rejected_and_cancel_discards_the_session() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    press(&mut client, "v2").await.expect("按下");
    let early = ack(&mut client, "v2").await.expect_err("未松键时不能确认");
    assert_eq!(error_code(&early), ErrorCode::FinalNotReady);

    release(&mut client, "v2").await.expect("松开");
    let before_final = ack(&mut client, "v2").await.expect_err("还没有最终结果");
    assert_eq!(error_code(&before_final), ErrorCode::FinalNotReady);

    cancel(&mut client, "v2").await.expect("取消随时可以发起");
    let gone = poll(&mut client, "v2").await.expect_err("取消后会话不存在");
    assert_eq!(error_code(&gone), ErrorCode::UnknownSession);
    let again = cancel(&mut client, "v2").await.expect_err("重复取消");
    assert_eq!(error_code(&again), ErrorCode::UnknownSession);
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn cancel_while_recording_also_releases_engine() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    press(&mut client, "v3").await.expect("按下");
    cancel(&mut client, "v3").await.expect("录音中取消");

    // 取消后另一个会话可以拼音输入,说明引擎已释放。
    let typed = type_letters(&mut client, "p3", "hao").await;
    assert_eq!(typed.preedit, "hao");
    server.shutdown().await.expect("关闭");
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

    press(&mut client, "v4").await.expect("按下");
    release(&mut client, "v4").await.expect("松开");
    assert!(matches!(
        speech_state(&poll(&mut client, "v4").await.expect("pending")),
        SpeechState::Pending(_)
    ));
    let r = poll(&mut client, "v4").await.expect("无语音");
    assert!(
        matches!(speech_state(&r), SpeechState::NoSpeech(_)),
        "无语音时返回 no_speech,实际 {:?}",
        speech_state(&r)
    );

    // no_speech 之后会话已结束,不需要 ack。
    let gone = ack(&mut client, "v4").await.expect_err("会话已结束");
    assert_eq!(error_code(&gone), ErrorCode::UnknownSession);
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn speech_session_belongs_to_one_session_id() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    press(&mut client, "owner").await.expect("按下");
    let intruder = poll(&mut client, "intruder").await.expect_err("别的会话不能轮询");
    assert_eq!(error_code(&intruder), ErrorCode::UnknownSession);
    let second_press = press(&mut client, "intruder").await.expect_err("引擎已被占用");
    assert_eq!(error_code(&second_press), ErrorCode::EngineHeldBySpeech);
    server.shutdown().await.expect("关闭");
}

// ---------------------------------------------------------------------------
// 互斥
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pinyin_and_speech_are_mutually_exclusive_with_protocol_codes() {
    let (server, mut client) = serve_tcp(FakeConfig::default()).await;

    // 拼音组合中,另一个会话不能开始语音:占用冲突错误码,不是传输错误。
    type_letters(&mut client, "A", "ni").await;
    let held = press(&mut client, "B").await.expect_err("拼音占用时语音被拒绝");
    assert_eq!(error_code(&held), ErrorCode::EngineHeldByPinyin);

    // 同一会话开始语音会清空它的拼音组合。
    press(&mut client, "A").await.expect("同一会话开始语音");
    let cleared = key(&mut client, "A", letter('h'), 0).await.expect_err("语音进行中拼音被拒绝");
    assert_eq!(error_code(&cleared), ErrorCode::SessionSpeechInProgress);

    // 语音进行中,其他会话的拼音被拒绝。
    let other = key(&mut client, "B", letter('n'), 0)
        .await
        .expect_err("语音占用时拼音被拒绝");
    assert_eq!(error_code(&other), ErrorCode::EngineHeldBySpeech);

    // 语音进行中,其他会话的语音也被拒绝。
    let second = press(&mut client, "B").await.expect_err("语音占用");
    assert_eq!(error_code(&second), ErrorCode::EngineHeldBySpeech);

    // 取消语音后,拼音可以开始。
    cancel(&mut client, "A").await.expect("取消");
    type_letters(&mut client, "B", "n").await;
    server.shutdown().await.expect("关闭");
}

// ---------------------------------------------------------------------------
// 健康与不可用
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
        assert_eq!(got_state, want_state as i32, "状态 {state:?}");
        assert_eq!(got_reason, want_reason as i32, "原因 {state:?}");
        assert_eq!(got_detail, detail);
        server.shutdown().await.expect("关闭");
    }
}

#[tokio::test]
async fn engine_unavailable_is_a_business_error_and_health_reports_unavailable() {
    let config = config_with(|f| f.engine_unavailable = true);
    let (server, mut client) = serve_tcp(config).await;

    // 能力声明和健康检查仍然可以调用,而且健康状态报告不可用。
    client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("能力声明不受引擎不可用影响");
    let (state, reason, _) = health_of(&mut client).await;
    assert_eq!(state, PbHealthState::Unavailable as i32);
    assert_eq!(reason, HealthReason::Failed as i32);

    // 会话类 RPC 返回业务错误 ENGINE_UNAVAILABLE,不是传输错误。
    let pinyin = key(&mut client, "u", letter('n'), 0)
        .await
        .expect_err("拼音被拒绝");
    assert_eq!(error_code(&pinyin), ErrorCode::EngineUnavailable);
    let speech = press(&mut client, "u").await.expect_err("语音被拒绝");
    assert_eq!(error_code(&speech), ErrorCode::EngineUnavailable);
    server.shutdown().await.expect("关闭");
}

// ---------------------------------------------------------------------------
// 故障注入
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
        "GetCapabilities 应至少耗时 {delay:?},实际 {caps_elapsed:?}"
    );

    let started = Instant::now();
    client
        .get_health(GetHealthRequest {})
        .await
        .expect("GetHealth");
    assert!(started.elapsed() >= delay, "GetHealth 应至少耗时 {delay:?}");

    let started = Instant::now();
    key(&mut client, "lat", letter('n'), 0)
        .await
        .expect("PinyinKey");
    assert!(started.elapsed() >= delay, "PinyinKey 应至少耗时 {delay:?}");
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn failure_after_n_calls_returns_unavailable_from_call_n_plus_one() {
    let config = config_with(|f| f.fail_after_calls = Some(2));
    let (server, mut client) = serve_tcp(config).await;

    // 前两次正常:计数针对所有 RPC。
    client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("第 1 次调用正常");
    client
        .get_health(GetHealthRequest {})
        .await
        .expect("第 2 次调用正常");

    // 第 3 次起失败,而且一直失败。
    let third = client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect_err("第 3 次调用应失败");
    assert_eq!(third.code(), Code::Unavailable);
    let fourth = client
        .get_health(GetHealthRequest {})
        .await
        .expect_err("第 4 次调用仍然失败");
    assert_eq!(fourth.code(), Code::Unavailable);
    server.shutdown().await.expect("关闭");
}

#[tokio::test]
async fn service_disconnects_after_configured_time() {
    let config = config_with(|f| f.disconnect_after = Some(Duration::from_millis(200)));
    let mut server = start(loopback_zero(), config).await.expect("启动");
    let ListenAddr::Tcp(addr) = server.addr().clone() else {
        panic!("应为 tcp 地址");
    };
    let mut client = EngineServiceClient::connect(format!("http://{addr}"))
        .await
        .expect("断开前可以连接");
    client
        .get_capabilities(GetCapabilitiesRequest {})
        .await
        .expect("断开前调用正常");

    // 等到断开时间过去,服务自行结束。
    server
        .wait_closed()
        .await
        .expect("按配置断开是正常结束");
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(
        client
            .get_capabilities(GetCapabilitiesRequest {})
            .await
            .is_err(),
        "断开后已有连接的调用应失败"
    );
    assert!(
        EngineServiceClient::connect(format!("http://{addr}"))
            .await
            .is_err(),
        "断开后新连接应失败"
    );
}

// ---------------------------------------------------------------------------
// 配置校验:无效取值直接报错,不静默回退
// ---------------------------------------------------------------------------

#[test]
fn invalid_listen_addresses_are_rejected_when_parsed() {
    for bad in [
        "tcp:0.0.0.0:0",          // 非回环
        "tcp:localhost:1",        // 只接受数字地址
        "unix:relative.sock",     // 相对路径
        "unix:/no-such-dir-xyzzy/a.sock", // 父目录不存在
        "http://127.0.0.1:1",     // 未知写法
        "",
    ] {
        assert!(
            bad.parse::<ListenAddr>().is_err(),
            "{bad:?} 应被拒绝"
        );
    }
    let ok: ListenAddr = "tcp:127.0.0.1:0".parse().expect("回环地址可以");
    assert!(matches!(ok, ListenAddr::Tcp(a) if a.port() == 0));
}

#[tokio::test]
async fn invalid_configuration_fails_to_start() {
    let no_caps = FakeConfig {
        capabilities: Vec::new(),
        ..FakeConfig::default()
    };
    assert!(start(loopback_zero(), no_caps).await.is_err(), "没有能力不能启动");

    let empty_text = FakeConfig {
        speech: SpeechConfig {
            final_text: String::new(),
            ..SpeechConfig::default()
        },
        ..FakeConfig::default()
    };
    assert!(start(loopback_zero(), empty_text).await.is_err(), "最终文字为空不能启动");

    let path = socket_path("exists");
    std::fs::write(&path, b"occupied").expect("准备一个已存在的文件");
    let clash = start(ListenAddr::Unix(path.clone()), FakeConfig::default()).await;
    assert!(clash.is_err(), "已存在的路径不会被覆盖");
    assert!(path.exists(), "被拒绝时原文件不能被删除");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn speech_config_debug_output_hides_recognized_text() {
    let config = SpeechConfig {
        final_text: "机密识别文字".to_string(),
        ..SpeechConfig::default()
    };
    let shown = format!("{config:?}");
    assert!(!shown.contains("机密识别文字"), "调试输出不能带识别文字: {shown}");
    assert!(shown.contains("final_text_chars"), "只给出字数");
}

// ---------------------------------------------------------------------------
// 命令行
// ---------------------------------------------------------------------------

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定临时端口");
    listener.local_addr().expect("本地地址").port()
}

#[test]
fn cli_rejects_invalid_values_with_exit_code_two() {
    let bin = env!("CARGO_BIN_EXE_pinshuo-backend-fake");
    let port = free_loopback_port();
    let listen = format!("tcp:127.0.0.1:{port}");

    let listen = listen.as_str();
    let cases: [(&str, Vec<&str>); 4] = [
        ("监听地址无效", vec!["--listen", "bogus"]),
        ("能力名无效", vec!["--listen", listen, "--capability", "wrong"]),
        ("健康状态无效", vec!["--listen", listen, "--health", "great"]),
        ("最终文字为空", vec!["--listen", listen, "--speech-final-text", ""]),
    ];
    for (what, args) in cases {
        let out = Command::new(bin)
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .expect("运行假后端二进制");
        assert_eq!(out.status.code(), Some(2), "{what}: 应以退出码 2 报错");
        assert!(!out.stderr.is_empty(), "{what}: 应说明原因");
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
        .expect("启动假后端二进制");

    // 等待端口可连接,最多 10 秒。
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
                panic!("假后端未在 10 秒内就绪: {e}");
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
        "命令行 --capability speech 只声明语音"
    );
    assert_no_declaration_errors(&caps);
    assert!(
        elapsed >= Duration::from_millis(80),
        "命令行注入的 80 毫秒延迟应生效,实际 {elapsed:?}"
    );
}
