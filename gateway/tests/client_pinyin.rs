//! 前端 gRPC 服务(ClientService)的测试:`cargo test -p pinshuo-gateway --test client_pinyin`。
//!
//! 后端是进程内真的 gRPC 假后端(pinshuo-backend-fake);前端是真的 Gateway 前端服务,
//! 客户端通过回环 TCP 或 Unix socket 连接,走完整的 gRPC 路径。二进制级别的测试用
//! `CARGO_BIN_EXE_pinshuo-gateway` 启动真正的可执行文件。
//!
//! 所有等待都有上限(`WAIT`,或 `bounded`、`wait_capability`、`wait_exit`),超时即失败,不会挂起。
//! 断言写了具体取值。

use std::future::Future;
use std::net::{SocketAddr, TcpListener as StdListener};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeError, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen,
};
use pinshuo_gateway::{
    FrontendError, FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress,
};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, close_session_response, open_session_response, pinyin_key_response,
    pinyin_page_response, pinyin_reset_response, pinyin_select_response, session_event,
    speech_cancel_response, speech_press_response, speech_release_response, ClientErrorCode,
    CloseSessionRequest, GetCapabilitiesRequest, KeyEvent, Modifiers, OpenSessionRequest,
    PageDirection, PinyinEventsRequest, PinyinKeyRequest, PinyinOutcome, PinyinPageRequest,
    PinyinResetRequest, PinyinResult, PinyinSelectRequest, SessionEventsRequest, SpeechCancelRequest,
    SpeechPressRequest, SpeechReleaseRequest,
};
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::{
    pinyin_key_response as eng_key_response, pinyin_reset_response as eng_reset_response,
    pinyin_select_response as eng_select_response, CandidateList,
    GetCapabilitiesRequest as EngGetCapabilities,
    GetCapabilitiesResponse as EngGetCapabilitiesResponse, GetHealthRequest as EngGetHealth,
    GetHealthResponse as EngGetHealthResponse, HealthReason, HealthState as EngHealthState,
    PinyinCode, PinyinKeyRequest as EngKeyRequest, PinyinKeyResponse as EngKeyResponse,
    PinyinResetRequest as EngResetRequest, PinyinResetResponse as EngResetResponse,
    PinyinResult as EngPinyinResult, PinyinSelectRequest as EngSelectRequest,
    PinyinSelectResponse as EngSelectResponse, SpeechAckRequest, SpeechAckResponse,
    SpeechCancelRequest as EngSpeechCancel, SpeechCancelResponse as EngSpeechCancelResponse,
    SpeechPollRequest, SpeechPollResponse, SpeechPressRequest as EngSpeechPress,
    SpeechPressResponse as EngSpeechPressResponse, SpeechReleaseRequest as EngSpeechRelease,
    SpeechReleaseResponse as EngSpeechReleaseResponse,
};
use pinshuo_proto::Capability as EngineCapability;
#[allow(dead_code)]
mod common;
use common::reserve_port;

use tokio::net::{TcpListener, UnixStream};
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;
use tonic::transport::{Channel, Endpoint};
use tonic::Request;
use tonic::Response;
use tonic::Streaming;
use tower::service_fn;

/// 每个等待的上限。
const WAIT: Duration = Duration::from_secs(10);

const VK_BACK: u32 = 0x08;
const VK_ESC: u32 = 0x1B;
const VK_PRIOR: u32 = 0x21;
const VK_SPACE: u32 = 0x20;
const VK_NEXT: u32 = 0x22;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;

fn letter(c: char) -> u32 {
    c.to_ascii_uppercase() as u32
}

fn digit(n: u32) -> u32 {
    0x30 + n
}

type Client = ClientServiceClient<Channel>;

// ---------------------------------------------------------------------------
// 有上限的等待
// ---------------------------------------------------------------------------

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未完成:{what}"))
}

/// 轮询能力状态,直到满足条件,最多 `WAIT`。
async fn wait_capability(
    client: &mut Client,
    capability: pb::Capability,
    ready: impl Fn(&pb::CapabilityStatus) -> bool,
) -> pb::CapabilityStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        let status = capability_status(client, capability).await;
        if ready(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "{WAIT:?} 内能力状态未满足条件;最后状态 {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// 配置、后端与前端的启动
// ---------------------------------------------------------------------------

/// 测试用的 Gateway 配置。健康检查间隔由调用方给出(50 ms 用于快速观察,1000 ms 是生产默认)。
fn gateway_config(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
) -> GatewayConfig {
    let mut text = String::from("[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n");
    for (id, address) in backends {
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"{address}\"\n\
             request_timeout_ms = {request_timeout_ms}\nconnect_timeout_ms = {request_timeout_ms}\n\
             health_interval_ms = {health_interval_ms}\nretry_initial_ms = 50\nretry_max_ms = 200\n"
        ));
    }
    GatewayConfig::from_toml_str(&text).expect("测试配置应有效")
}

struct Frontend {
    server: FrontendServer,
    addr: SocketAddr,
}

/// 启动 Gateway 与回环 TCP 上的前端服务。
async fn start_frontend(backends: &[(&str, String)]) -> Frontend {
    start_frontend_timed(backends, 300).await
}

async fn start_frontend_timed(backends: &[(&str, String)], request_timeout_ms: u64) -> Frontend {
    start_frontend_with_health(backends, request_timeout_ms, 50).await
}

/// 启动前端服务,健康检查间隔由调用方给出。
async fn start_frontend_with_health(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
) -> Frontend {
    let gateway = bounded(
        "Gateway 启动",
        Gateway::start(gateway_config(
            backends,
            request_timeout_ms,
            health_interval_ms,
        )),
    )
    .await
    .expect("Gateway 应能启动");
    let listener =
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
            .await
            .expect("前端应能绑定回环端口");
    let addr = listener.local_addr().expect("TCP 监听有地址");
    Frontend {
        server: listener.serve(Arc::new(gateway)),
        addr,
    }
}

/// 关闭前端服务,最多 `WAIT`。
async fn shutdown_frontend(frontend: Frontend) {
    bounded("关闭前端服务", frontend.server.shutdown())
        .await
        .expect("前端服务应能正常关闭");
}

async fn connect(addr: SocketAddr) -> Client {
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("端点地址有效");
    let channel = bounded("连接前端", endpoint.connect())
        .await
        .expect("前端应可连接");
    ClientServiceClient::new(channel)
}

/// 假后端:声明给定能力,可选故障注入。返回地址,给 Gateway 登记。
async fn start_fake(
    capabilities: &[EngineCapability],
    faults: Faults,
    health: FakeHealth,
) -> (FakeServer, String) {
    let config = FakeConfig {
        capabilities: capabilities.to_vec(),
        health: HealthConfig {
            state: health,
            detail: "测试注入".to_string(),
        },
        faults,
        ..FakeConfig::default()
    };
    let server = bounded(
        "启动假后端",
        start_fake_listen(
            FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
            config,
        ),
    )
    .await;
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    (server, format!("tcp:127.0.0.1:{}", addr.port()))
}

async fn start_fake_listen(listen: FakeListen, config: FakeConfig) -> FakeServer {
    start_fake_server(listen, config)
        .await
        .expect("假后端应能启动")
}

/// 在 Unix socket 路径上启动假后端(路径必须是绝对路径,且不存在)。返回 Gateway 登记用的地址。
async fn start_fake_unix(path: &Path, capabilities: &[EngineCapability]) -> FakeServer {
    let config = FakeConfig {
        capabilities: capabilities.to_vec(),
        ..FakeConfig::default()
    };
    bounded(
        "启动 Unix 假后端",
        start_fake_listen(FakeListen::Unix(path.to_path_buf()), config),
    )
    .await
}

async fn start_fake_on(port: u16, capabilities: &[EngineCapability]) -> FakeServer {
    let config = FakeConfig {
        capabilities: capabilities.to_vec(),
        ..FakeConfig::default()
    };
    // 同端口重启:上一个假后端释放端口到这里重新绑定之间,端口可能尚未回收(AddrInUse)。
    // 只在 `WAIT` 上限内重试这一种错误;其他错误与超时直接失败。
    let deadline = Instant::now() + WAIT;
    loop {
        let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], port)));
        match bounded("重新启动假后端", start_fake_server(listen, config.clone())).await {
            Ok(server) => return server,
            Err(FakeError::Io(error))
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("假后端应能重新启动:{error:?}"),
        }
    }
}

async fn shutdown_fake(fake: FakeServer) {
    bounded("关闭假后端", fake.shutdown())
        .await
        .expect("假后端应能正常关闭");
}

fn both() -> [EngineCapability; 2] {
    [EngineCapability::Pinyin, EngineCapability::Speech]
}

/// 一个没有人监听的后端地址。Gateway 登记它但不会因此启动失败,能力状态为不可达。
fn dead_backend() -> String {
    // 预留后不释放:端口只绑定、不监听,连接被拒绝;别的测试也拿不到它。测试进程结束时一并释放。
    let reserved = reserve_port();
    let address = format!("tcp:127.0.0.1:{}", reserved.port());
    std::mem::forget(reserved);
    address
}

/// 分配一个当前没有人监听的回环端口。
fn free_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .expect("分配端口")
        .local_addr()
        .expect("端口地址")
        .port()
}

// ---------------------------------------------------------------------------
// 客户端调用辅助:把业务错误和传输错误分开
// ---------------------------------------------------------------------------

async fn open(client: &mut Client, frontend_id: &str) -> String {
    let response = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: frontend_id.to_string(),
        }),
    )
    .await
    .expect("OpenSession 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        open_session_response::Outcome::Result(result) => {
            assert_eq!(result.protocol_version, 1);
            result.session_id
        }
        open_session_response::Outcome::Error(error) => panic!("打开会话失败:{error:?}"),
    }
}

async fn open_outcome(client: &mut Client, frontend_id: &str) -> Result<String, pb::ClientError> {
    let response = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: frontend_id.to_string(),
        }),
    )
    .await
    .expect("OpenSession 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        open_session_response::Outcome::Result(result) => Ok(result.session_id),
        open_session_response::Outcome::Error(error) => Err(error),
    }
}

async fn close(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "CloseSession",
        client.close_session(CloseSessionRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("CloseSession 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        close_session_response::Outcome::Result(()) => Ok(()),
        close_session_response::Outcome::Error(error) => Err(error),
    }
}

async fn key(
    client: &mut Client,
    session_id: &str,
    virtual_key: u32,
) -> Result<PinyinResult, pb::ClientError> {
    key_event(
        client,
        session_id,
        Some(KeyEvent {
            virtual_key,
            modifiers: None,
        }),
    )
    .await
}

async fn key_event(
    client: &mut Client,
    session_id: &str,
    key: Option<KeyEvent>,
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinKey",
        client.pinyin_key(PinyinKeyRequest {
            session_id: session_id.to_string(),
            key,
            ..Default::default()
        }),
    )
    .await
    .expect("PinyinKey 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        pinyin_key_response::Outcome::Result(result) => Ok(result),
        pinyin_key_response::Outcome::Error(error) => Err(error),
    }
}

async fn shifted_key(
    client: &mut Client,
    session_id: &str,
    virtual_key: u32,
) -> Result<PinyinResult, pb::ClientError> {
    key_event(
        client,
        session_id,
        Some(KeyEvent {
            virtual_key,
            modifiers: Some(Modifiers {
                shift: true,
                ..Modifiers::default()
            }),
        }),
    )
    .await
}

async fn page(
    client: &mut Client,
    session_id: &str,
    direction: PageDirection,
) -> Result<pb::CandidatePage, pb::ClientError> {
    let response = bounded(
        "PinyinPage",
        client.pinyin_page(PinyinPageRequest {
            session_id: session_id.to_string(),
            direction: direction as i32,
        }),
    )
    .await
    .expect("PinyinPage 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        pinyin_page_response::Outcome::Page(page) => Ok(page),
        pinyin_page_response::Outcome::Error(error) => Err(error),
    }
}

async fn select(
    client: &mut Client,
    session_id: &str,
    index_in_page: u32,
    snapshot: u64,
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinSelect",
        client.pinyin_select(PinyinSelectRequest {
            session_id: session_id.to_string(),
            index_in_page,
            snapshot,
        }),
    )
    .await
    .expect("PinyinSelect 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        pinyin_select_response::Outcome::Result(result) => Ok(result),
        pinyin_select_response::Outcome::Error(error) => Err(error),
    }
}

async fn reset(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "PinyinReset",
        client.pinyin_reset(PinyinResetRequest {
            session_id: session_id.to_string(),
            ..Default::default()
        }),
    )
    .await
    .expect("PinyinReset 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        pinyin_reset_response::Outcome::Result(()) => Ok(()),
        pinyin_reset_response::Outcome::Error(error) => Err(error),
    }
}

async fn capabilities(client: &mut Client) -> Vec<pb::CapabilityStatus> {
    bounded(
        "GetCapabilities",
        client.get_capabilities(GetCapabilitiesRequest {}),
    )
    .await
    .expect("GetCapabilities 应成功")
    .into_inner()
    .capabilities
}

async fn capability_status(
    client: &mut Client,
    capability: pb::Capability,
) -> pb::CapabilityStatus {
    capabilities(client)
        .await
        .into_iter()
        .find(|status| status.capability == capability as i32)
        .expect("应有该能力的状态")
}

fn code(error: &pb::ClientError) -> ClientErrorCode {
    ClientErrorCode::try_from(error.code).expect("错误码应可识别")
}

fn assert_error(result: Result<impl std::fmt::Debug, pb::ClientError>, expected: ClientErrorCode) {
    match result {
        Err(error) => assert_eq!(code(&error), expected, "错误:{error:?}"),
        Ok(value) => panic!("应返回 {expected:?},实际成功:{value:?}"),
    }
}

/// 把键序列依次送入会话,每个键都必须成功。返回最后一次的结果。
async fn type_keys(client: &mut Client, session_id: &str, keys: &[u32]) -> PinyinResult {
    let mut last = None;
    for &vk in keys {
        last = Some(key(client, session_id, vk).await.expect("按键应成功"));
    }
    last.expect("至少一个按键")
}

fn texts(page: &pb::CandidatePage) -> Vec<&str> {
    page.texts.iter().map(String::as_str).collect()
}

fn compose(keys: &str) -> Vec<u32> {
    keys.chars().map(letter).collect()
}

// ---------------------------------------------------------------------------
// 能力
// ---------------------------------------------------------------------------

#[tokio::test]
async fn capabilities_report_both_usable_when_both_backends_are_ready() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;

    let status = wait_capability(&mut client, pb::Capability::Speech, |s| s.usable).await;
    assert_eq!(status.state, pb::ServiceState::Available as i32);
    let pinyin = capability_status(&mut client, pb::Capability::Pinyin).await;
    assert_eq!(pinyin.state, pb::ServiceState::Available as i32);
    assert!(pinyin.usable);
    assert_eq!(capabilities(&mut client).await.len(), 2);

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn pinyin_only_backend_reports_speech_not_configured() {
    let (fake, address) = start_fake(
        &[EngineCapability::Pinyin],
        Faults::default(),
        FakeHealth::Ready,
    )
    .await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;

    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let speech = capability_status(&mut client, pb::Capability::Speech).await;
    assert_eq!(speech.state, pb::ServiceState::Unavailable as i32);
    assert_eq!(speech.reason, pb::StatusReason::NotConfigured as i32);
    assert!(!speech.usable);

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// 拼音:组合、翻页、选词
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pinyin_composes_pages_and_moves_highlight_across_pages() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    // "ni" 有 14 个候选:每页 5 个,共 3 页。
    let first = type_keys(&mut client, &session, &compose("ni")).await;
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    assert_eq!(first.preedit, "ni");
    assert_eq!(first.cursor, 2);
    let p = first.page.expect("组合中应带候选页");
    assert_eq!(p.page_index, 0);
    assert_eq!(p.page_count, 3);
    assert_eq!(p.page_size, 5);
    assert_eq!(p.total, 14);
    assert_eq!(texts(&p), ["你", "尼", "泥", "呢", "拟"]);
    assert_eq!(p.highlight_in_page, 0);

    // PgDn 翻到第二页,高亮落在第二页第一项。
    let second = key(&mut client, &session, VK_NEXT).await.expect("PgDn");
    let p = second.page.expect("候选页");
    assert_eq!(p.page_index, 1);
    assert_eq!(texts(&p), ["逆", "倪", "腻", "匿", "溺"]);
    assert_eq!(p.highlight_in_page, 0);

    // 再 PgDn 到最后一页(4 个候选),再按一次 PgDn 不变。
    key(&mut client, &session, VK_NEXT).await.expect("PgDn");
    let last = key(&mut client, &session, VK_NEXT)
        .await
        .expect("PgDn 到末页之后");
    let p = last.page.expect("候选页");
    assert_eq!(p.page_index, 2);
    assert_eq!(texts(&p), ["妮", "昵", "霓", "怩"]);
    assert_eq!(p.highlight_in_page, 0);

    // PgUp 上翻一页:第二页第一项(全表下标 5)。
    let up_page = key(&mut client, &session, VK_PRIOR).await.expect("PgUp");
    let p = up_page.page.expect("候选页");
    assert_eq!(p.page_index, 1);
    assert_eq!(p.highlight_in_page, 0);

    // PinyinPage 上一页:第一页第一项(全表下标 0)。已在第一页时再上翻不变。
    let back = page(&mut client, &session, PageDirection::Previous)
        .await
        .expect("PinyinPage 上一页");
    assert_eq!(back.page_index, 0);
    assert_eq!(back.highlight_in_page, 0);
    let still_first = page(&mut client, &session, PageDirection::Previous)
        .await
        .expect("已是第一页,再上翻不变");
    assert_eq!(still_first.page_index, 0);

    // 下移五次到第二页第一项(下标 5),再上移一次越过页首,落在第一页最后一项(下标 4)。
    for _ in 0..5 {
        key(&mut client, &session, VK_DOWN).await.expect("Down");
    }
    let crossed = key(&mut client, &session, VK_UP)
        .await
        .expect("Up 越过页首");
    let p = crossed.page.expect("候选页");
    assert_eq!(p.page_index, 0);
    assert_eq!(p.highlight_in_page, 4);

    // 再下移两次:第二页第二项(下标 6,"倪")。
    key(&mut client, &session, VK_DOWN).await.expect("Down");
    let down = key(&mut client, &session, VK_DOWN).await.expect("Down");
    let p = down.page.expect("候选页");
    assert_eq!(p.page_index, 1);
    assert_eq!(p.highlight_in_page, 1);

    // 空格上屏高亮项。
    let committed = key(&mut client, &session, VK_SPACE).await.expect("空格");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert_eq!(committed.commit_text, "倪");
    assert_eq!(committed.preedit, "");
    assert!(committed.page.is_none());

    // 组合已结束,候选快照失效。
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn digit_selects_row_on_page_and_empty_row_is_swallowed() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    // "shi" 有 14 个候选,第三页只有 4 个:第 5 行是空的。
    type_keys(&mut client, &session, &compose("shi")).await;
    key(&mut client, &session, VK_NEXT).await.expect("PgDn");
    let third = key(&mut client, &session, VK_NEXT).await.expect("PgDn");
    assert_eq!(third.page.as_ref().expect("候选页").page_index, 2);

    // 数字 0 和 6 到 9 不交给引擎,交还应用:组合不变。
    let unhandled = key(&mut client, &session, digit(0)).await.expect("数字 0");
    assert_eq!(unhandled.code, PinyinOutcome::Unhandled as i32);
    assert_eq!(unhandled.preedit, "shi");
    let unhandled = key(&mut client, &session, digit(7)).await.expect("数字 7");
    assert_eq!(unhandled.code, PinyinOutcome::Unhandled as i32);

    // 数字 5 落在第三页的空行上:被吞掉,组合和页都不变。
    let swallowed = key(&mut client, &session, digit(5)).await.expect("数字 5");
    assert_eq!(swallowed.code, PinyinOutcome::Composing as i32);
    assert_eq!(swallowed.preedit, "shi");
    let p = swallowed.page.expect("候选页");
    assert_eq!(p.page_index, 2);
    assert_eq!(p.total, 14);

    // 数字 2 选第三页第二行:第三页是 势、释、使、施,所以是 "释"。
    let selected = key(&mut client, &session, digit(2)).await.expect("数字 2");
    assert_eq!(selected.code, PinyinOutcome::Committed as i32);
    assert_eq!(selected.commit_text, "释");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn shifted_keys_are_unhandled_and_leave_composition_alone() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    // 没有组合时,Shift+字母 不开始组合。
    let idle = shifted_key(&mut client, &session, letter('n'))
        .await
        .expect("Shift+N");
    assert_eq!(idle.code, PinyinOutcome::Unhandled as i32);
    assert_eq!(idle.preedit, "");

    type_keys(&mut client, &session, &compose("ni")).await;
    let ctrl = key_event(
        &mut client,
        &session,
        Some(KeyEvent {
            virtual_key: letter('h'),
            modifiers: Some(Modifiers {
                control: true,
                ..Modifiers::default()
            }),
        }),
    )
    .await
    .expect("Ctrl+H");
    assert_eq!(ctrl.code, PinyinOutcome::Unhandled as i32);
    assert_eq!(ctrl.preedit, "ni");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn partial_commit_leaves_remaining_pinyin_in_preedit() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    // "nihao":整段候选 你好、尼豪 在最前;之后是前缀 "ni" 的 14 个候选。第 3 项(下标 2)是 "你"。
    let composing = type_keys(&mut client, &session, &compose("nihao")).await;
    assert_eq!(composing.preedit, "nihao");
    assert_eq!(composing.page.as_ref().expect("候选页").total, 16);
    assert_eq!(
        texts(composing.page.as_ref().expect("候选页"))[..2],
        ["你好", "尼豪"]
    );

    let partial = select(&mut client, &session, 2, 0).await.expect("选第三项");
    assert_eq!(partial.code, PinyinOutcome::Committed as i32);
    assert_eq!(partial.commit_text, "你");
    assert_eq!(partial.preedit, "hao", "只消耗了 ni,剩下 hao 留在预编辑里");
    let p = partial.page.expect("剩余拼音重新生成候选");
    assert_eq!(p.total, 10);
    assert_eq!(p.texts.first().map(String::as_str), Some("好"));

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn backspace_and_escape_edit_and_cancel_the_composition() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    type_keys(&mut client, &session, &compose("ni")).await;
    let back = key(&mut client, &session, VK_BACK).await.expect("退格");
    assert_eq!(back.code, PinyinOutcome::Composing as i32);
    assert_eq!(back.preedit, "n");

    let cancelled = key(&mut client, &session, VK_ESC).await.expect("Esc");
    assert_eq!(cancelled.code, PinyinOutcome::Cancelled as i32);
    assert_eq!(cancelled.preedit, "");
    assert!(cancelled.page.is_none());
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn select_checks_snapshot_and_page_bounds_and_reset_clears_composition() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    let composing = type_keys(&mut client, &session, &compose("ni")).await;
    let snapshot = composing.page.as_ref().expect("候选页").snapshot;

    // 快照与当前不一致:过期。
    assert_error(
        select(&mut client, &session, 0, snapshot + 1000).await,
        ClientErrorCode::StaleCandidates,
    );
    // 页内下标超出每页 5 个:无效候选。
    assert_error(
        select(&mut client, &session, 5, 0).await,
        ClientErrorCode::InvalidCandidate,
    );
    // 正确的快照,选页内第 5 项(下标 4),"拟"。
    let chosen = select(&mut client, &session, 4, snapshot)
        .await
        .expect("选第五项");
    assert_eq!(chosen.code, PinyinOutcome::Committed as i32);
    assert_eq!(chosen.commit_text, "拟");

    // 重置:组合清空,之后的选词和翻页都是过期。
    type_keys(&mut client, &session, &compose("ni")).await;
    reset(&mut client, &session).await.expect("重置");
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let restarted = key(&mut client, &session, letter('n'))
        .await
        .expect("重置后重新组合");
    assert_eq!(restarted.code, PinyinOutcome::Composing as i32);
    assert_eq!(restarted.preedit, "n");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// 请求错误与未知会话
// ---------------------------------------------------------------------------

#[tokio::test]
async fn invalid_requests_and_unknown_sessions_return_client_errors() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    assert_error(
        open_outcome(&mut client, "").await,
        ClientErrorCode::InvalidRequest,
    );
    assert_error(
        open_outcome(&mut client, &"x".repeat(65)).await,
        ClientErrorCode::InvalidRequest,
    );

    let session = open(&mut client, "test-frontend").await;
    assert_error(
        key(&mut client, "", letter('n')).await,
        ClientErrorCode::InvalidRequest,
    );
    assert_error(
        key_event(&mut client, &session, None).await,
        ClientErrorCode::InvalidRequest,
    );
    assert_error(
        key(&mut client, &session, 0).await,
        ClientErrorCode::InvalidRequest,
    );
    assert_error(
        key(&mut client, &session, 255).await,
        ClientErrorCode::InvalidRequest,
    );

    // 有组合时,未指定的翻页方向是请求错误。
    type_keys(&mut client, &session, &compose("ni")).await;
    assert_error(
        page(&mut client, &session, PageDirection::Unspecified).await,
        ClientErrorCode::InvalidRequest,
    );
    reset(&mut client, &session).await.expect("重置");

    let unknown = "0123456789abcdef0123456789abcdef";
    assert_error(
        key(&mut client, unknown, letter('n')).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        page(&mut client, unknown, PageDirection::Next).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        select(&mut client, unknown, 0, 0).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        reset(&mut client, unknown).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        close(&mut client, unknown).await,
        ClientErrorCode::UnknownSession,
    );

    // 关闭后再关闭,以及关闭后的按键,都是未知会话。
    close(&mut client, &session).await.expect("第一次关闭");
    assert_error(
        close(&mut client, &session).await,
        ClientErrorCode::UnknownSession,
    );
    assert_error(
        key(&mut client, &session, letter('n')).await,
        ClientErrorCode::UnknownSession,
    );

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// 会话隔离、关闭与断开
// ---------------------------------------------------------------------------

#[tokio::test]
async fn second_session_is_busy_while_first_composes_and_proceeds_after_close() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let a = open(&mut client, "frontend-a").await;
    let b = open(&mut client, "frontend-b").await;
    assert_ne!(a, b, "会话标识互不相同");

    type_keys(&mut client, &a, &compose("ni")).await;
    // B 的字母键需要引擎,而引擎正被 A 占用。
    assert_error(
        key(&mut client, &b, letter('h')).await,
        ClientErrorCode::EngineBusy,
    );
    // A 的组合不受影响。
    let still = page(&mut client, &a, PageDirection::Next)
        .await
        .expect("A 翻页");
    assert_eq!(still.page_index, 1);

    // A 结束组合后,B 可以开始。
    key(&mut client, &a, VK_ESC).await.expect("A 取消");
    let b_now = key(&mut client, &b, letter('h')).await.expect("B 开始组合");
    assert_eq!(b_now.code, PinyinOutcome::Composing as i32);
    assert_eq!(b_now.preedit, "h");

    close(&mut client, &a).await.expect("关闭 A");
    close(&mut client, &b).await.expect("关闭 B");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn close_session_releases_the_engine_for_other_sessions() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let a = open(&mut client, "frontend-a").await;
    let b = open(&mut client, "frontend-b").await;
    type_keys(&mut client, &a, &compose("ni")).await;
    assert_error(
        key(&mut client, &b, letter('n')).await,
        ClientErrorCode::EngineBusy,
    );

    // 关闭 A 时释放它在引擎上的组合,B 立即可以使用引擎。
    close(&mut client, &a).await.expect("关闭 A");
    let b_now = key(&mut client, &b, letter('n')).await.expect("B 使用引擎");
    assert_eq!(b_now.code, PinyinOutcome::Composing as i32);

    close(&mut client, &b).await.expect("关闭 B");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn dropping_the_frontend_connection_releases_its_sessions() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut observer = connect(frontend.addr).await;
    wait_capability(&mut observer, pb::Capability::Pinyin, |s| s.usable).await;

    // 第一条连接打开会话并占用引擎,然后断开(不关闭会话)。
    {
        let mut owner = connect(frontend.addr).await;
        let session = open(&mut owner, "owner").await;
        type_keys(&mut owner, &session, &compose("ni")).await;
        let probe = open(&mut observer, "probe").await;
        assert_error(
            key(&mut observer, &probe, letter('n')).await,
            ClientErrorCode::EngineBusy,
        );
    }

    // 连接断开后,会话随之释放,引擎可用。等待有上限。
    let deadline = Instant::now() + WAIT;
    loop {
        let probe = open(&mut observer, "probe").await;
        match key(&mut observer, &probe, letter('n')).await {
            Ok(result) => {
                assert_eq!(result.code, PinyinOutcome::Composing as i32);
                break;
            }
            Err(error) => {
                assert_eq!(
                    code(&error),
                    ClientErrorCode::EngineBusy,
                    "只允许暂时的占用: {error:?}"
                );
            }
        }
        assert!(Instant::now() < deadline, "{WAIT:?} 内引擎未被释放");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn shutdown_releases_sessions_and_ends_their_event_streams() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address.clone())]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "frontend-a").await;
    type_keys(&mut client, &session, &compose("ni")).await;
    let mut events = subscribe(&mut client, &session).await;
    // 先读完开流时的两条状态。
    next_event(&mut events).await;
    next_event(&mut events).await;

    shutdown_frontend(frontend).await;
    // 关闭后事件流结束:没有更多消息。
    assert!(
        next_message(&mut events).await.is_none(),
        "关闭后事件流应结束"
    );

    // 引擎已被 reset:新的前端连到同一个假后端,可以直接组合。
    let second = start_frontend(&[("fake", address)]).await;
    let mut client2 = connect(second.addr).await;
    wait_capability(&mut client2, pb::Capability::Pinyin, |s| s.usable).await;
    let session2 = open(&mut client2, "frontend-b").await;
    let fresh = key(&mut client2, &session2, letter('n'))
        .await
        .expect("引擎应已释放");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);

    shutdown_frontend(second).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// 能力不可用、降级与超时
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unavailable_backend_is_reported_and_keys_are_rejected() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Unavailable).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;

    let status = wait_capability(&mut client, pb::Capability::Pinyin, |s| {
        s.state == pb::ServiceState::Unavailable as i32
    })
    .await;
    assert!(!status.usable);
    assert_eq!(status.reason, pb::StatusReason::Failed as i32);

    let session = open(&mut client, "test-frontend").await;
    assert_error(
        key(&mut client, &session, letter('n')).await,
        ClientErrorCode::CapabilityUnavailable,
    );

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn degraded_backend_stays_usable() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Degraded).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;

    let status = wait_capability(&mut client, pb::Capability::Pinyin, |s| {
        s.state == pb::ServiceState::Degraded as i32
    })
    .await;
    assert!(status.usable, "降级仍然可用");
    assert_eq!(status.reason, pb::StatusReason::SlowResponse as i32);

    let session = open(&mut client, "test-frontend").await;
    let result = key(&mut client, &session, letter('n'))
        .await
        .expect("降级时仍可组合");
    assert_eq!(result.code, PinyinOutcome::Composing as i32);

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn slow_backend_times_out_and_keys_are_rejected() {
    // 假后端每个 RPC 都等 1 秒,请求超时 200 毫秒:健康检查超时,拼音不可用。
    let faults = Faults {
        delay: Duration::from_secs(1),
        ..Faults::default()
    };
    let (fake, address) = start_fake(&both(), faults, FakeHealth::Ready).await;
    let frontend = start_frontend_timed(&[("fake", address)], 200).await;
    let mut client = connect(frontend.addr).await;

    let status = wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    assert_eq!(status.state, pb::ServiceState::Unavailable as i32);

    let session = open(&mut client, "test-frontend").await;
    assert_error(
        key(&mut client, &session, letter('n')).await,
        ClientErrorCode::CapabilityUnavailable,
    );

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn backend_restart_mid_composition_drops_it_and_recovers() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = address
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .expect("假后端端口");
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;
    next_event(&mut events).await;
    next_event(&mut events).await;
    type_keys(&mut client, &session, &compose("ni")).await;

    // 后端停止:事件流推送拼音不可用;组合在下一次调用时失败,并被丢弃。
    shutdown_fake(fake).await;
    let unusable = wait_event_status(&mut events, pb::Capability::Pinyin, |s| !s.usable).await;
    assert_eq!(unusable.state, pb::ServiceState::Unavailable as i32);

    // 组合在不可用被观察到时已经丢弃(不等前端的下一次调用),所以翻页看到的是没有候选。
    // 这里原先断言的是 CAPABILITY_UNAVAILABLE,那是惰性丢弃的行为,已被 G2 修复替换。
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    // 之后的翻页同样是过期候选,而不是继续使用旧组合。
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );

    // 后端在同一端口重新启动:能力恢复,会话可以重新组合(引擎先被 reset)。
    let restarted = start_fake_on(port, &both()).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("恢复后组合");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(fresh.preedit, "n");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

// ---------------------------------------------------------------------------
// 中断与重连:组合丢弃与告知(G2 修复惰性丢弃)
// ---------------------------------------------------------------------------

fn port_of(address: &str) -> u16 {
    address
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .expect("假后端端口")
}

/// 拼音事件流(PinyinEvents)的读取端,与语音的 SessionEvents 分开。每条事件的序号必须从 1 开始、逐条加一。
struct PinyinStream {
    stream: Streaming<pb::PinyinEvent>,
    last_seq: u64,
}

async fn subscribe_pinyin(client: &mut Client, session_id: &str) -> PinyinStream {
    let stream = bounded(
        "PinyinEvents",
        client.pinyin_events(PinyinEventsRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("PinyinEvents 应开始")
    .into_inner();
    PinyinStream {
        stream,
        last_seq: 0,
    }
}

async fn next_pinyin_event(events: &mut PinyinStream) -> pb::PinyinEvent {
    let event = bounded("读取拼音事件", events.stream.message())
        .await
        .expect("拼音事件流不应出错")
        .expect("拼音事件流不应提前结束");
    assert_eq!(event.seq, events.last_seq + 1, "事件序号必须从 1 开始、逐条连续");
    events.last_seq = event.seq;
    event
}

/// 等拼音组合丢弃事件,返回它带的错误。其间收到的其他拼音事件(候选更新)跳过。最多 `WAIT`。
async fn wait_composition_lost(events: &mut PinyinStream) -> pb::ClientError {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "{WAIT:?} 内未收到拼音组合丢弃事件");
        if let Some(pb::pinyin_event::Event::CompositionLost(error)) = next_pinyin_event(events).await.event {
            return error;
        }
    }
}

/// 后端停止,Gateway 观察到不可用之后,在前端下一次调用之前同端口重启并恢复可用。
/// 前端在这期间没有任何调用。返回新的假后端。
async fn restart_unseen_by_frontend(
    client: &mut Client,
    fake: FakeServer,
    port: u16,
) -> FakeServer {
    shutdown_fake(fake).await;
    wait_capability(client, pb::Capability::Pinyin, |s| !s.usable).await;
    let restarted = start_fake_on(port, &both()).await;
    wait_capability(client, pb::Capability::Pinyin, |s| s.usable).await;
    restarted
}

#[tokio::test]
async fn backend_down_drops_composition_and_event_stream_tells_the_frontend() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;
    next_event(&mut events).await;
    next_event(&mut events).await;
    let mut pinyin = subscribe_pinyin(&mut client, &session).await;
    type_keys(&mut client, &session, &compose("ni")).await;

    // 后端停止:组合在观察到不可用时即被丢弃,并经拼音事件流告知前端,不等前端的下一次调用。
    shutdown_fake(fake).await;
    wait_event_status(&mut events, pb::Capability::Pinyin, |s| !s.usable).await;
    let error = wait_composition_lost(&mut pinyin).await;
    assert_eq!(code(&error), ClientErrorCode::CapabilityUnavailable);

    // 中断期间:按键不会产生新的(幽灵)组合,翻页是过期候选。
    assert_error(
        key(&mut client, &session, letter('a')).await,
        ClientErrorCode::CapabilityUnavailable,
    );
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );

    // 后端恢复:会话从空组合开始;事件已经告知,按键结果不再重复告知。
    let restarted = start_fake_on(port, &both()).await;
    wait_event_status(&mut events, pb::Capability::Pinyin, |s| s.usable).await;
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("恢复后组合");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(fresh.preedit, "n");
    assert!(
        !fresh.composition_lost,
        "事件已送达,按键结果不应再带组合丢失"
    );

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

#[tokio::test]
async fn backend_restart_before_next_call_drops_composition_and_reports_it_once() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // 前端没有订阅事件流:组合丢失只能从下一次按键结果得知。
    let session = open(&mut client, "test-frontend").await;
    type_keys(&mut client, &session, &compose("ni")).await;

    let restarted = restart_unseen_by_frontend(&mut client, fake, port).await;

    // 重连之后的第一次调用:连接已换代,旧组合被丢弃,翻页不在旧组合上继续。
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    // 组合丢失随下一次按键结果告知一次:空格不上屏旧组合,按未处理交还应用。
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("空格应成功");
    assert_eq!(space.code, PinyinOutcome::Unhandled as i32);
    assert!(space.composition_lost, "组合丢失应随下一次按键结果告知");
    assert_eq!(space.preedit, "");
    assert!(space.page.is_none());
    // 只告知一次:之后的结果不再带它,会话可以继续使用。
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("恢复后组合");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(fresh.preedit, "n");
    assert!(!fresh.composition_lost, "组合丢失只告知一次");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

#[tokio::test]
async fn frontend_reset_consumes_the_lost_notice() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    type_keys(&mut client, &session, &compose("ni")).await;
    let restarted = restart_unseen_by_frontend(&mut client, fake, port).await;

    // 前端主动重置:它已经清空预编辑,之后的结果不应再告知组合丢失。
    reset(&mut client, &session).await.expect("重置");
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("空格应成功");
    assert_eq!(space.code, PinyinOutcome::Unhandled as i32);
    assert!(!space.composition_lost, "重置之后不应再告知组合丢失");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

// ---------------------------------------------------------------------------
// 静默重启:后端在两次前端调用之间重启,Gateway 没有观察到断开(G2 第三次修复)
// ---------------------------------------------------------------------------

/// 后端停止后立即在同一端口重启。中间没有等待 Gateway 观察到断开:重启快于健康检查周期。
async fn restart_immediately(fake: FakeServer, port: u16) -> FakeServer {
    shutdown_fake(fake).await;
    start_fake_on(port, &both()).await
}

/// 组合 "ni" 之后,后端在两次前端调用之间重启。前端在这期间没有任何调用。
/// 返回前端、客户端、会话和重启后的假后端。
async fn compose_then_restart_silently(health_ms: u64) -> (Frontend, Client, String, FakeServer) {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend_with_health(&[("fake", address)], 300, health_ms).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;
    type_keys(&mut client, &session, &compose("ni")).await;
    let restarted = restart_immediately(fake, port).await;
    // 后端已经回到线上。若 Gateway 在重启间隙观察到了不可用,等它恢复;没有观察到则立即满足。
    // 之后的按键结果只由组合丢弃规则决定,不再受重启间隙的瞬时不可用影响。
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    (frontend, client, session, restarted)
}

/// 静默重启之后的第一次调用是翻页:不在旧组合上继续,组合丢失随下一次按键结果告知。
async fn silent_restart_then_page(health_ms: u64) {
    let (frontend, mut client, session, restarted) = compose_then_restart_silently(health_ms).await;
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("空格应成功");
    assert_eq!(
        space.code,
        PinyinOutcome::Unhandled as i32,
        "旧组合不得上屏"
    );
    assert!(space.composition_lost, "组合丢失应告知前端");
    assert_eq!(space.preedit, "");
    assert!(space.page.is_none());
    // 会话可以继续使用,组合丢失只告知一次。
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("恢复后组合");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(fresh.preedit, "n");
    assert!(!fresh.composition_lost, "组合丢失只告知一次");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

/// 静默重启之后的第一次调用是空格:旧组合不上屏,按未处理交还应用,并告知组合丢失。
async fn silent_restart_then_space(health_ms: u64) {
    let (frontend, mut client, session, restarted) = compose_then_restart_silently(health_ms).await;
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("空格应成功");
    assert_eq!(
        space.code,
        PinyinOutcome::Unhandled as i32,
        "旧组合不得上屏"
    );
    assert!(space.composition_lost, "组合丢失应告知前端");
    assert_eq!(space.preedit, "");
    assert!(space.page.is_none());
    // 之后的翻页没有候选,而不是旧组合的候选。
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("恢复后组合");
    assert_eq!(fresh.preedit, "n");
    assert!(!fresh.composition_lost, "组合丢失只告知一次");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

/// 静默重启之后的第一次调用是字母:旧组合 "ni" 不被续写(预编辑只有新字母),组合丢失随这次结果告知。
async fn silent_restart_then_letter(health_ms: u64) {
    let (frontend, mut client, session, restarted) = compose_then_restart_silently(health_ms).await;
    let fresh = key(&mut client, &session, letter('a'))
        .await
        .expect("字母应成功");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert_eq!(
        fresh.preedit, "a",
        "旧组合 ni 不得被续写或替换为静默的新组合"
    );
    assert!(fresh.composition_lost, "组合丢失应随这次按键结果告知");
    let next = key(&mut client, &session, letter('i'))
        .await
        .expect("继续组合");
    assert_eq!(next.preedit, "ai");
    assert!(!next.composition_lost, "组合丢失只告知一次");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

#[tokio::test]
async fn silent_restart_page_drops_composition_at_50ms() {
    silent_restart_then_page(50).await;
}

#[tokio::test]
async fn silent_restart_space_drops_composition_at_50ms() {
    silent_restart_then_space(50).await;
}

#[tokio::test]
async fn silent_restart_letter_drops_composition_at_50ms() {
    silent_restart_then_letter(50).await;
}

#[tokio::test]
async fn silent_restart_page_drops_composition_at_1000ms() {
    silent_restart_then_page(1000).await;
}

#[tokio::test]
async fn silent_restart_space_drops_composition_at_1000ms() {
    silent_restart_then_space(1000).await;
}

#[tokio::test]
async fn silent_restart_letter_drops_composition_at_1000ms() {
    silent_restart_then_letter(1000).await;
}

/// Unix socket 上的后端静默重启:同样丢弃组合并告知前端(连接器对 Unix 地址同样计数)。
#[tokio::test]
async fn silent_restart_over_unix_socket_drops_composition() {
    let dir = tempfile::tempdir().expect("临时目录");
    let path = dir.path().join("backend.sock");
    let fake = start_fake_unix(&path, &both()).await;
    let frontend = start_frontend(&[("fake", format!("unix:{}", path.display()))]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    type_keys(&mut client, &session, &compose("ni")).await;
    shutdown_fake(fake).await;
    let restarted = start_fake_unix(&path, &both()).await;

    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let space = key(&mut client, &session, VK_SPACE)
        .await
        .expect("空格应成功");
    assert_eq!(
        space.code,
        PinyinOutcome::Unhandled as i32,
        "旧组合不得上屏"
    );
    assert!(space.composition_lost, "组合丢失应告知前端");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

/// 订阅事件流的前端不调用也会得知:后端静默重启后,下一次健康检查经当前通道重建连接,
/// 连接计数变化,拼音事件流推送 `composition_lost`。等待有上限。
#[tokio::test]
async fn silent_restart_is_announced_on_the_event_stream_without_a_call() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let port = port_of(&address);
    let frontend = start_frontend_with_health(&[("fake", address)], 300, 50).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut pinyin = subscribe_pinyin(&mut client, &session).await;
    type_keys(&mut client, &session, &compose("ni")).await;

    let restarted = restart_immediately(fake, port).await;
    // 前端不做任何调用,只等事件。
    let error = wait_composition_lost(&mut pinyin).await;
    assert_eq!(code(&error), ClientErrorCode::CapabilityUnavailable);

    // 事件已经告知。等拼音能力恢复可用后再按键:之后的按键结果不再重复告知组合丢失。
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let fresh = key(&mut client, &session, letter('n'))
        .await
        .expect("恢复后组合");
    assert_eq!(fresh.preedit, "n");
    assert!(
        !fresh.composition_lost,
        "事件已送达,按键结果不应再带组合丢失"
    );

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(restarted).await;
}

/// 拼音事件流与语音的 SessionEvents 分开:只开拼音事件流,不开语音流,组合丢弃照样送达。
#[tokio::test]
async fn pinyin_event_stream_alone_carries_composition_lost() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut pinyin = subscribe_pinyin(&mut client, &session).await;
    type_keys(&mut client, &session, &compose("ni")).await;

    shutdown_fake(fake).await;
    let event = next_pinyin_event(&mut pinyin).await;
    assert_eq!(event.seq, 1);
    let Some(pb::pinyin_event::Event::CompositionLost(error)) = event.event else {
        panic!("应为组合丢弃:{event:?}");
    };
    assert_eq!(code(&error), ClientErrorCode::CapabilityUnavailable);

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
}

#[tokio::test]
async fn pinyin_event_stream_for_an_unknown_session_reports_it_and_ends() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    let mut stream = bounded(
        "PinyinEvents",
        client.pinyin_events(PinyinEventsRequest {
            session_id: "no-such-session".to_string(),
        }),
    )
    .await
    .expect("流应开始")
    .into_inner();
    let event = bounded("读取", stream.message())
        .await
        .expect("不应出错")
        .expect("应有一条错误事件");
    let Some(pb::pinyin_event::Event::Error(error)) = event.event else {
        panic!("应为 error:{event:?}");
    };
    assert_eq!(code(&error), ClientErrorCode::UnknownSession);
    assert!(bounded("读取", stream.message()).await.expect("不应出错").is_none());
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// 正常使用不误丢弃:连续按键、翻页、跨过多个健康检查周期
// ---------------------------------------------------------------------------

/// 在 `window` 内不应收到任何事件。窗口有上限;窗口内若有缓存的事件也会被发现。
async fn assert_no_events(events: &mut EventStream, window: Duration) {
    match tokio::time::timeout(window, events.stream.message()).await {
        Err(_) => {}
        Ok(Ok(Some(event))) => panic!("正常使用时事件流不应有事件,实际 seq={}", event.seq),
        Ok(Ok(None)) => panic!("正常使用时事件流不应结束"),
        Ok(Err(status)) => panic!("事件流不应出错:{status}"),
    }
}

/// 正常的连续按键和翻页,中间跨过多个健康检查周期:组合始终保持,不告知丢失,事件流保持安静。
async fn normal_use_keeps_composition(health_ms: u64) {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend_with_health(&[("fake", address)], 300, health_ms).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;
    next_event(&mut events).await;
    next_event(&mut events).await;

    let first = type_keys(&mut client, &session, &compose("ni")).await;
    assert_eq!(first.preedit, "ni");
    assert!(!first.composition_lost);
    let total = first.page.as_ref().expect("有候选").total;

    // 每一步之间停过一个健康检查周期以上,让健康检查循环也运行过。
    let rounds = if health_ms >= 1000 { 2 } else { 8 };
    let pause = Duration::from_millis(health_ms + 30);
    for round in 0..rounds {
        tokio::time::sleep(pause).await;
        let candidates = page(&mut client, &session, PageDirection::Next)
            .await
            .unwrap_or_else(|e| panic!("第 {round} 轮翻页应成功:{e:?}"));
        assert_eq!(candidates.total, total, "翻页不改变组合");
        let moved = key(&mut client, &session, VK_DOWN)
            .await
            .expect("下移应成功");
        assert_eq!(moved.code, PinyinOutcome::Composing as i32);
        assert_eq!(moved.preedit, "ni", "组合仍是 ni");
        assert!(!moved.composition_lost, "正常使用不告知组合丢失");
    }

    tokio::time::sleep(pause).await;
    let committed = key(&mut client, &session, VK_SPACE)
        .await
        .expect("空格应成功");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert!(!committed.composition_lost);
    assert_no_events(&mut events, Duration::from_millis(100)).await;

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn normal_typing_and_paging_keeps_composition_at_50ms() {
    normal_use_keeps_composition(50).await;
}

#[tokio::test]
async fn normal_typing_and_paging_keeps_composition_at_1000ms() {
    normal_use_keeps_composition(1000).await;
}

// ---------------------------------------------------------------------------
// 语音 RPC:G2 不实现
// ---------------------------------------------------------------------------

/// G3 起语音 RPC 已实现(完整测试见 `client_voice.rs`)。G2 的 UNIMPLEMENTED 桩已经替换:
/// 这里改为检查真实行为——未知会话和空会话标识返回业务错误(ClientError),不是 gRPC 状态。
#[tokio::test]
async fn speech_rpcs_reject_unknown_sessions_with_client_errors() {
    let frontend = start_frontend(&[("dead", dead_backend())]).await;
    let mut client = connect(frontend.addr).await;

    let press = bounded(
        "SpeechPress",
        client.speech_press(SpeechPressRequest {
            session_id: "x".into(),
            speech_engines: Vec::new(),
        }),
    )
    .await
    .expect("语音 RPC 不再返回 gRPC 错误")
    .into_inner();
    match press.outcome.expect("应有 outcome") {
        speech_press_response::Outcome::Error(error) => {
            assert_eq!(code(&error), ClientErrorCode::UnknownSession)
        }
        speech_press_response::Outcome::Result(()) => panic!("未知会话不应开始语音"),
    }
    let release = bounded(
        "SpeechRelease",
        client.speech_release(SpeechReleaseRequest {
            session_id: "x".into(),
        }),
    )
    .await
    .expect("语音 RPC 不再返回 gRPC 错误")
    .into_inner();
    match release.outcome.expect("应有 outcome") {
        speech_release_response::Outcome::Error(error) => {
            assert_eq!(code(&error), ClientErrorCode::UnknownSession)
        }
        speech_release_response::Outcome::Result(()) => panic!("未知会话不应松开语音"),
    }
    let cancel = bounded(
        "SpeechCancel",
        client.speech_cancel(SpeechCancelRequest {
            session_id: "x".into(),
        }),
    )
    .await
    .expect("语音 RPC 不再返回 gRPC 错误")
    .into_inner();
    match cancel.outcome.expect("应有 outcome") {
        speech_cancel_response::Outcome::Error(error) => {
            assert_eq!(code(&error), ClientErrorCode::UnknownSession)
        }
        speech_cancel_response::Outcome::Result(()) => panic!("未知会话的取消不应成功"),
    }
    let empty = bounded(
        "SpeechPress 空会话",
        client.speech_press(SpeechPressRequest {
            session_id: String::new(),
            speech_engines: Vec::new(),
        }),
    )
    .await
    .expect("语音 RPC 不再返回 gRPC 错误")
    .into_inner();
    match empty.outcome.expect("应有 outcome") {
        speech_press_response::Outcome::Error(error) => {
            assert_eq!(code(&error), ClientErrorCode::InvalidRequest)
        }
        speech_press_response::Outcome::Result(()) => panic!("空会话标识不应开始语音"),
    }

    shutdown_frontend(frontend).await;
}

// ---------------------------------------------------------------------------
// SessionEvents
// ---------------------------------------------------------------------------

/// 事件流的读取端。每条事件的序号必须从 1 开始、逐条加一,由 [`next_message`] 检查。
struct EventStream {
    stream: Streaming<pb::SessionEvent>,
    last_seq: u64,
}

async fn subscribe(client: &mut Client, session_id: &str) -> EventStream {
    let stream = bounded(
        "SessionEvents",
        client.session_events(SessionEventsRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("SessionEvents 应开始")
    .into_inner();
    EventStream {
        stream,
        last_seq: 0,
    }
}

async fn next_message(events: &mut EventStream) -> Option<pb::SessionEvent> {
    let message = bounded("读取事件", events.stream.message())
        .await
        .expect("事件流不应出错");
    if let Some(event) = &message {
        assert_eq!(
            event.seq,
            events.last_seq + 1,
            "事件序号必须从 1 开始、逐条连续"
        );
        events.last_seq = event.seq;
    }
    message
}

async fn next_event(events: &mut EventStream) -> pb::SessionEvent {
    next_message(events).await.expect("事件流不应提前结束")
}

/// 读事件直到某能力的状态满足条件,返回该状态。序号连续性由 [`next_message`] 检查。
async fn wait_event_status(
    events: &mut EventStream,
    capability: pb::Capability,
    ready: impl Fn(&pb::CapabilityStatus) -> bool,
) -> pb::CapabilityStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(
            Instant::now() < deadline,
            "{WAIT:?} 内未收到满足条件的状态事件"
        );
        let event = next_event(events).await;
        if let Some(session_event::Event::Status(status)) = &event.event {
            if status.capability == capability as i32 && ready(status) {
                return status.clone();
            }
        }
    }
}

#[tokio::test]
async fn session_events_push_initial_statuses_then_changes_with_contiguous_seq() {
    // 假后端在 1.5 秒后断开:之后两种能力都变为不可用,事件流应推送变化。
    let faults = Faults {
        disconnect_after: Some(Duration::from_millis(1500)),
        ..Faults::default()
    };
    let (fake, address) = start_fake(&both(), faults, FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;

    // 开流时全量推送:拼音、语音各一条,seq 从 1 开始。
    let first = next_event(&mut events).await;
    let second = next_event(&mut events).await;
    assert_eq!(first.seq, 1);
    assert_eq!(second.seq, 2);
    let mut seen = Vec::new();
    for event in [&first, &second] {
        match &event.event {
            Some(session_event::Event::Status(status)) => seen.push(status.capability),
            other => panic!("开流时应推送状态,实际 {other:?}"),
        }
    }
    seen.sort_unstable();
    assert_eq!(
        seen,
        vec![pb::Capability::Pinyin as i32, pb::Capability::Speech as i32]
    );

    // 之后只推变化:断开后拼音变为不可用,序号连续递增。
    let pinyin = wait_event_status(&mut events, pb::Capability::Pinyin, |s| !s.usable).await;
    assert_eq!(pinyin.state, pb::ServiceState::Unavailable as i32);

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

#[tokio::test]
async fn session_events_for_unknown_session_is_one_error_then_end() {
    let frontend = start_frontend(&[("dead", dead_backend())]).await;
    let mut client = connect(frontend.addr).await;

    let mut events = subscribe(&mut client, "0123456789abcdef0123456789abcdef").await;
    let only = next_event(&mut events).await;
    assert_eq!(only.seq, 1);
    match only.event {
        Some(session_event::Event::SpeechError(error)) => {
            assert_eq!(code(&error), ClientErrorCode::UnknownSession);
        }
        other => panic!("应推送 UNKNOWN_SESSION 的 speech_error,实际 {other:?}"),
    }
    assert!(
        next_message(&mut events).await.is_none(),
        "之后事件流应结束"
    );

    shutdown_frontend(frontend).await;
}

#[tokio::test]
async fn session_events_end_when_the_session_is_closed() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let mut events = subscribe(&mut client, &session).await;
    next_event(&mut events).await;
    next_event(&mut events).await;

    close(&mut client, &session).await.expect("关闭会话");
    assert!(
        next_message(&mut events).await.is_none(),
        "关闭会话后事件流应结束"
    );

    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

// ---------------------------------------------------------------------------
// 传输:Unix socket 与监听错误
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unix_socket_is_owner_only_and_serves_requests() {
    let dir = tempfile::tempdir().expect("临时目录");
    let path = dir.path().join("gateway.sock");
    let listener = FrontendListener::bind(&ListenAddress::Unix(path.clone()))
        .await
        .expect("绑定 Unix socket");
    assert_eq!(listener.socket_path(), Some(path.as_path()));

    let gateway = bounded(
        "Gateway 启动",
        Gateway::start(gateway_config(&[("dead", dead_backend())], 300, 50)),
    )
    .await
    .expect("Gateway 应能启动");
    let server = listener.serve(Arc::new(gateway));

    let mode = std::fs::metadata(&path)
        .expect("socket 文件")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "socket 只允许本用户访问");

    let connect_path = path.clone();
    let channel = bounded(
        "连接 Unix socket",
        Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(
            move |_: tonic::codegen::http::Uri| {
                let connect_path = connect_path.clone();
                async move { UnixStream::connect(connect_path).await.map(TokioIo::new) }
            },
        )),
    )
    .await
    .expect("应能经 Unix socket 连接");
    let mut client = ClientServiceClient::new(channel);

    let response = bounded(
        "GetCapabilities",
        client.get_capabilities(GetCapabilitiesRequest {}),
    )
    .await
    .expect("GetCapabilities 应成功")
    .into_inner();
    assert_eq!(response.protocol_version, 1);
    assert_eq!(response.capabilities.len(), 2, "两种能力各一条");
    assert!(
        response.capabilities.iter().all(|s| !s.usable),
        "没有登记后端时都不可用"
    );

    bounded("关闭", server.shutdown())
        .await
        .expect("关闭应成功");
    assert!(!path.exists(), "关闭后 socket 文件应被删除");
}

#[tokio::test]
async fn listen_errors_are_reported_without_changing_the_address() {
    // 端口已被占用。
    let occupied = TcpListener::bind("127.0.0.1:0").await.expect("占用端口");
    let taken = occupied.local_addr().expect("地址");
    let err = FrontendListener::bind(&ListenAddress::Tcp(taken))
        .await
        .err()
        .expect("占用的端口应绑定失败");
    assert!(
        matches!(err, FrontendError::AddressInUse { .. }),
        "实际 {err:?}"
    );

    // Unix socket 路径已存在:不覆盖,也不删除。
    let dir = tempfile::tempdir().expect("临时目录");
    let existing = dir.path().join("exists.sock");
    std::fs::write(&existing, b"keep").expect("占位文件");
    let err = FrontendListener::bind(&ListenAddress::Unix(existing.clone()))
        .await
        .err()
        .expect("已有文件应绑定失败");
    assert!(
        matches!(err, FrontendError::SocketPathExists { .. }),
        "实际 {err:?}"
    );
    assert_eq!(std::fs::read(&existing).expect("原文件仍在"), b"keep");

    // 父目录不存在。
    let missing = dir.path().join("no-such-dir").join("gw.sock");
    let err = FrontendListener::bind(&ListenAddress::Unix(missing))
        .await
        .err()
        .expect("父目录缺失应绑定失败");
    assert!(
        matches!(err, FrontendError::SocketParentMissing { .. }),
        "实际 {err:?}"
    );
}

// ---------------------------------------------------------------------------
// 二进制:真正的可执行文件
// ---------------------------------------------------------------------------

fn write_config(dir: &Path, listen: &str) -> PathBuf {
    let path = dir.join("gateway.toml");
    let dead = dead_backend();
    let text = format!(
        "[gateway]\nlisten = \"{listen}\"\nlexicon_path = \"off\"\n\n[[backend]]\nid = \"dead\"\naddress = \"{dead}\"\n"
    );
    std::fs::write(&path, text).expect("写配置");
    path
}

/// 子进程的守卫:离开作用域时,若仍在运行则杀掉,并回收。
/// 失败路径(panic、断言失败)也不会遗留挂起的 Gateway 进程。
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        // 已发出 SIGKILL,只回收它。回收有上限,不会在这里挂起。
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if !matches!(self.0.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl std::ops::Deref for ChildGuard {
    type Target = Child;
    fn deref(&self) -> &Child {
        &self.0
    }
}

impl std::ops::DerefMut for ChildGuard {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

fn spawn_gateway(config: &Path) -> ChildGuard {
    ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_pinshuo-gateway"))
            .arg("--config")
            .arg(config)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("启动 pinshuo-gateway"),
    )
}

/// 与 `spawn_gateway` 相同,但子进程从一开始就忽略 SIGINT,与后台作业(`cmd &`)继承的处置一致。
/// Gateway 必须在 socket 出现之后、任何 SIGINT 之前就已接管 Ctrl-C,否则信号会被静默丢弃,进程不退出。
fn spawn_gateway_inheriting_ignored_sigint(config: &Path) -> ChildGuard {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(env!("CARGO_BIN_EXE_pinshuo-gateway"));
    command
        .arg("--config")
        .arg(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: pre_exec 只在 fork 之后、exec 之前调用 signal(2),它是异步信号安全的。
    unsafe {
        command.pre_exec(|| {
            if libc::signal(libc::SIGINT, libc::SIG_IGN) == libc::SIG_ERR {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    ChildGuard(command.spawn().expect("启动 pinshuo-gateway"))
}

/// 等待子进程退出,最多 `WAIT`。超时则杀掉并失败。
fn wait_exit(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(status) = child.try_wait().expect("查询子进程状态") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("{WAIT:?} 内子进程未退出");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn binary_exits_zero_on_sigint_and_removes_its_socket() {
    let dir = tempfile::tempdir().expect("临时目录");
    let socket = dir.path().join("gw.sock");
    let config = write_config(dir.path(), &format!("unix:{}", socket.display()));
    let mut child = spawn_gateway_inheriting_ignored_sigint(&config);

    // 等待 socket 出现,表示前端已经监听。
    let deadline = Instant::now() + WAIT;
    while !socket.exists() {
        if let Some(status) = child.try_wait().expect("查询子进程状态") {
            panic!("子进程提前退出:{status}");
        }
        assert!(Instant::now() < deadline, "{WAIT:?} 内 socket 未出现");
        std::thread::sleep(Duration::from_millis(20));
    }

    // SIGINT 等同于 Ctrl-C:正常退出,并删除 socket 文件。
    let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
    assert_eq!(rc, 0, "发送 SIGINT");
    let status = wait_exit(&mut child);
    assert_eq!(status.code(), Some(0), "收到 Ctrl-C 应退出码 0");
    assert!(!socket.exists(), "退出后 socket 文件应被删除");
}

#[test]
fn binary_exits_one_when_the_listen_address_is_occupied() {
    let occupied = StdListener::bind("127.0.0.1:0").expect("占用端口");
    let port = occupied.local_addr().expect("地址").port();
    let dir = tempfile::tempdir().expect("临时目录");
    let config = write_config(dir.path(), &format!("tcp:127.0.0.1:{port}"));

    let mut child = spawn_gateway(&config);
    let status = wait_exit(&mut child);
    assert_eq!(status.code(), Some(1), "监听失败应退出码 1");
    drop(occupied);
}

#[test]
fn binary_exits_two_on_a_non_loopback_listen_address() {
    let dir = tempfile::tempdir().expect("临时目录");
    let config = write_config(dir.path(), &format!("tcp:0.0.0.0:{}", free_port()));

    let mut child = spawn_gateway(&config);
    let status = wait_exit(&mut child);
    assert_eq!(
        status.code(),
        Some(2),
        "非回环地址应在配置阶段拒绝,退出码 2"
    );
}

// ---------------------------------------------------------------------------
// 桩引擎:只实现拼音,用于 needs_reset 和 orphans 的测试
// ---------------------------------------------------------------------------

/// 只声明拼音。按键总是返回组合中("n"),reset 的每次调用都记下会话标识。
/// `key_fail_next` 让下一次按键返回 UNAVAILABLE;`reset_fail` 让 reset 返回 UNAVAILABLE。
#[derive(Default)]
struct PinyinStub {
    key_fail_next: AtomicBool,
    /// 非空:下一次按键返回这个引擎业务错误码(EngineError,不是 gRPC 传输错误),连接不变。只生效一次。
    key_error_next: Mutex<Option<i32>>,
    /// 为真:按键在记录之后阻塞,直到 `key_release` 被通知(或 `WAIT` 超时)。
    key_gate: AtomicBool,
    /// 按键进入阻塞时通知测试。
    key_entered: tokio::sync::Notify,
    /// 放行被阻塞的按键。
    key_release: tokio::sync::Notify,
    /// 为真:选词在记录之后阻塞,直到 `select_release` 被通知(或 `WAIT` 超时)。
    select_gate: AtomicBool,
    /// 选词进入阻塞时通知测试。
    select_entered: tokio::sync::Notify,
    /// 放行被阻塞的选词。
    select_release: tokio::sync::Notify,
    reset_fail: AtomicBool,
    resets: Mutex<Vec<String>>,
    /// 为真:reset 返回业务错误 ENGINE_UNAVAILABLE(不是传输错误),会话进入孤儿。
    reset_refuse: AtomicBool,
    /// 为真:健康检查返回 UNAVAILABLE,使 Gateway 观察到断开并重连。
    health_fail: AtomicBool,
    /// 为真:健康检查报告 UNAVAILABLE 状态(连接不断,不是传输错误)。
    health_unavailable: AtomicBool,
    /// 为真:reset 在记录之后阻塞,直到 `reset_release` 被通知(或 `WAIT` 超时)。
    reset_gate: AtomicBool,
    /// reset 进入阻塞时通知测试。
    reset_entered: tokio::sync::Notify,
    /// 放行被阻塞的 reset。
    reset_release: tokio::sync::Notify,
}

#[tonic::async_trait]
impl EngineService for PinyinStub {
    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("后端未声明读深能力"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("后端没有声明词表能力"))
    }

    async fn get_capabilities(
        &self,
        _request: Request<EngGetCapabilities>,
    ) -> Result<Response<EngGetCapabilitiesResponse>, tonic::Status> {
        Ok(Response::new(
            EngGetCapabilitiesResponse::new("stub")
                .with_capability(EngineCapability::Pinyin)
                .with_feature(pinshuo_proto::feature::EXCLUSIVE),
        ))
    }

    async fn get_health(
        &self,
        _request: Request<EngGetHealth>,
    ) -> Result<Response<EngGetHealthResponse>, tonic::Status> {
        if self.health_fail.load(Ordering::SeqCst) {
            return Err(tonic::Status::unavailable("测试注入:健康检查失败"));
        }
        if self.health_unavailable.load(Ordering::SeqCst) {
            return Ok(Response::new(EngGetHealthResponse {
                state: EngHealthState::Unavailable as i32,
                reason: HealthReason::Failed as i32,
                detail: "测试注入:健康不可用".to_string(),
                resources: None,
            }));
        }
        Ok(Response::new(EngGetHealthResponse {
            state: EngHealthState::Ready as i32,
            reason: HealthReason::None as i32,
            detail: String::new(),
            resources: None,
        }))
    }

    async fn pinyin_key(
        &self,
        _request: Request<EngKeyRequest>,
    ) -> Result<Response<EngKeyResponse>, tonic::Status> {
        if self.key_gate.load(Ordering::SeqCst) {
            self.key_entered.notify_one();
            if tokio::time::timeout(WAIT, self.key_release.notified())
                .await
                .is_err()
            {
                return Err(tonic::Status::unavailable("测试注入:按键放行超时"));
            }
        }
        if self.key_fail_next.swap(false, Ordering::SeqCst) {
            return Err(tonic::Status::unavailable("测试注入:按键失败"));
        }
        let injected = self.key_error_next.lock().expect("桩的错误锁").take();
        if let Some(code) = injected {
            return Ok(Response::new(EngKeyResponse {
                outcome: Some(eng_key_response::Outcome::Error(
                    pinshuo_proto::engine::EngineError {
                        code,
                        message: "测试注入:业务错误".to_string(),
                    },
                )),
            }));
        }
        let result = EngPinyinResult {
            code: PinyinCode::Composing as i32,
            commit_text: String::new(),
            preedit: "n".to_string(),
            cursor: 1,
            candidates: Some(CandidateList {
                snapshot: 1,
                texts: vec!["你".to_string()],
                page_size: 5,
                consumed_lens: Vec::new(),
            }),
        };
        Ok(Response::new(EngKeyResponse {
            outcome: Some(eng_key_response::Outcome::Result(result)),
        }))
    }

    async fn pinyin_select(
        &self,
        _request: Request<EngSelectRequest>,
    ) -> Result<Response<EngSelectResponse>, tonic::Status> {
        if self.select_gate.load(Ordering::SeqCst) {
            self.select_entered.notify_one();
            if tokio::time::timeout(WAIT, self.select_release.notified())
                .await
                .is_err()
            {
                return Err(tonic::Status::unavailable("测试注入:选词放行超时"));
            }
        }
        let result = EngPinyinResult {
            code: PinyinCode::Committed as i32,
            commit_text: "你".to_string(),
            preedit: String::new(),
            cursor: 0,
            candidates: None,
        };
        Ok(Response::new(EngSelectResponse {
            outcome: Some(eng_select_response::Outcome::Result(result)),
        }))
    }

    async fn pinyin_reset(
        &self,
        request: Request<EngResetRequest>,
    ) -> Result<Response<EngResetResponse>, tonic::Status> {
        // 先记录,再决定成败:测试可以数到每一次尝试。
        self.resets
            .lock()
            .expect("桩的记录锁")
            .push(request.into_inner().session_id);
        if self.reset_gate.load(Ordering::SeqCst) {
            self.reset_entered.notify_one();
            if tokio::time::timeout(WAIT, self.reset_release.notified())
                .await
                .is_err()
            {
                return Err(tonic::Status::unavailable("测试注入:放行超时"));
            }
        }
        if self.reset_refuse.load(Ordering::SeqCst) {
            return Ok(Response::new(EngResetResponse {
                outcome: Some(eng_reset_response::Outcome::Error(
                    pinshuo_proto::engine::EngineError {
                        code: pinshuo_proto::engine::ErrorCode::EngineUnavailable as i32,
                        message: "测试注入:reset 被拒绝".to_string(),
                    },
                )),
            }));
        }
        if self.reset_fail.load(Ordering::SeqCst) {
            return Err(tonic::Status::unavailable("测试注入:reset 失败"));
        }
        Ok(Response::new(EngResetResponse {
            outcome: Some(eng_reset_response::Outcome::Result(())),
        }))
    }

    async fn speech_press(
        &self,
        _request: Request<EngSpeechPress>,
    ) -> Result<Response<EngSpeechPressResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("桩不实现语音"))
    }

    async fn speech_release(
        &self,
        _request: Request<EngSpeechRelease>,
    ) -> Result<Response<EngSpeechReleaseResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("桩不实现语音"))
    }

    async fn speech_poll(
        &self,
        _request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("桩不实现语音"))
    }

    async fn speech_ack(
        &self,
        _request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("桩不实现语音"))
    }

    type SpeechAudioStream = pinshuo_proto::NoSpeechAudio;

    async fn speech_audio(
        &self,
        _: tonic::Request<tonic::Streaming<pinshuo_proto::engine::SpeechAudioIn>>,
    ) -> Result<tonic::Response<Self::SpeechAudioStream>, tonic::Status> {
        pinshuo_proto::speech_audio_unimplemented()
    }

    async fn speech_level(
        &self,
        _request: Request<pinshuo_proto::engine::SpeechLevelRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SpeechLevelResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("测试桩不提供输入电平"))
    }

    async fn speech_cancel(
        &self,
        _request: Request<EngSpeechCancel>,
    ) -> Result<Response<EngSpeechCancelResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("桩不实现语音"))
    }
}

#[tokio::test]
async fn needs_reset_after_a_failed_call_resets_the_engine_before_next_use() {
    let stub = Arc::new(PinyinStub::default());
    let address = serve_stub_shared(stub.clone()).await;
    let frontend = start_frontend(&[("stub", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let session = open(&mut client, "test-frontend").await;
    let first = key(&mut client, &session, letter('n'))
        .await
        .expect("组合开始");
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    assert!(
        stub.resets.lock().expect("记录").is_empty(),
        "正常路径不调用 reset"
    );

    // 按键失败:组合被丢弃,后端可能仍持有它,所以之后要先 reset。
    stub.key_fail_next.store(true, Ordering::SeqCst);
    assert_error(
        key(&mut client, &session, letter('i')).await,
        ClientErrorCode::CapabilityUnavailable,
    );
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    assert!(
        stub.resets.lock().expect("记录").is_empty(),
        "失败本身不调用 reset"
    );
    // 传输失败会让 Gateway 把后端标记为不可用,直到健康检查恢复:等它恢复再继续。
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // 下一次按键:先 reset 这个会话,再组合。
    let again = key(&mut client, &session, letter('i'))
        .await
        .expect("恢复后组合");
    assert_eq!(again.code, PinyinOutcome::Composing as i32);
    let resets = stub.resets.lock().expect("记录").clone();
    assert_eq!(resets.len(), 1, "恰好一次 reset:{resets:?}");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
}

#[tokio::test]
async fn failed_reset_on_release_is_retried_before_the_next_engine_call() {
    let stub = Arc::new(PinyinStub::default());
    let address = serve_stub_shared(stub.clone()).await;
    let frontend = start_frontend(&[("stub", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // 会话 A 正在组合;关闭时 reset 失败:A 记入 orphans,关闭仍然成功。
    let a = open(&mut client, "frontend-a").await;
    key(&mut client, &a, letter('n')).await.expect("A 组合");
    stub.reset_fail.store(true, Ordering::SeqCst);
    close(&mut client, &a)
        .await
        .expect("关闭 A 成功,即使 reset 失败");
    assert_eq!(
        stub.resets.lock().expect("记录").clone(),
        vec![a.clone()],
        "关闭时尝试过一次"
    );

    // reset 恢复正常。等后端恢复可用(失败的 reset 使其暂时不可用),再开 B。
    // B 的第一次引擎调用之前,orphan A 被重试。
    stub.reset_fail.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let b = open(&mut client, "frontend-b").await;
    let first = key(&mut client, &b, letter('n')).await.expect("B 组合");
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    assert_eq!(
        stub.resets.lock().expect("记录").clone(),
        vec![a.clone(), a.clone()],
        "B 的引擎调用之前,A 的 reset 被补做一次"
    );

    // 没有新的 orphan:之后的调用不再 reset。
    key(&mut client, &b, letter('i')).await.expect("B 继续组合");
    assert_eq!(stub.resets.lock().expect("记录").len(), 2);

    close(&mut client, &b).await.expect("关闭 B");
    shutdown_frontend(frontend).await;
}

/// 孤儿重试期间连接换代:会话的组合属于旧连接,重试等待时连接已经换代,
/// 之后的调用必须丢弃组合,不能在旧组合上继续(prepare 在取得句柄后再次比较连接)。
#[tokio::test]
async fn link_change_during_orphan_retry_drops_composition_before_use() {
    let stub = Arc::new(PinyinStub::default());
    let address = serve_stub_shared(stub.clone()).await;
    let frontend = start_frontend(&[("stub", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // 会话 C 组合(它的第一次引擎调用会先补做 A 的 reset)。
    let a = open(&mut client, "frontend-a").await;
    key(&mut client, &a, letter('n')).await.expect("A 组合");
    // reset 以业务错误拒绝(不是 gRPC 传输错误),所以不会让后端断开。
    stub.reset_refuse.store(true, Ordering::SeqCst);
    close(&mut client, &a).await.expect("关闭 A");
    stub.reset_refuse.store(false, Ordering::SeqCst);
    let c = open(&mut client, "frontend-c").await;
    key(&mut client, &c, letter('n')).await.expect("C 组合");

    // 会话 D 组合后关闭,reset 失败:D 成为孤儿,留给 C 的下一次调用去重试。
    let d = open(&mut client, "frontend-d").await;
    key(&mut client, &d, letter('n')).await.expect("D 组合");
    stub.reset_refuse.store(true, Ordering::SeqCst);
    close(&mut client, &d).await.expect("关闭 D");
    stub.reset_refuse.store(false, Ordering::SeqCst);

    // C 的翻页进入孤儿重试,其中的 reset 被阻塞。
    stub.reset_gate.store(true, Ordering::SeqCst);
    let mut other = client.clone();
    let c_for_page = c.clone();
    let pending =
        tokio::spawn(async move { page(&mut other, &c_for_page, PageDirection::Next).await });
    bounded("重试中的 reset 开始", stub.reset_entered.notified()).await;

    // 在阻塞期间断开并重连:连接换代,C 的组合不再属于当前连接。
    stub.health_fail.store(true, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    stub.health_fail.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    // 放行 reset:翻页在取得新连接的句柄后发现组合已丢失,返回 CAPABILITY_UNAVAILABLE。
    stub.reset_gate.store(false, Ordering::SeqCst);
    stub.reset_release.notify_one();
    let result = bounded("C 的翻页", pending)
        .await
        .expect("翻页任务不应 panic");
    assert_error(result, ClientErrorCode::CapabilityUnavailable);

    // 组合丢失随下一次按键结果告知;空格按未处理交还应用。
    let space = key(&mut client, &c, VK_SPACE).await.expect("空格应成功");
    assert_eq!(space.code, PinyinOutcome::Unhandled as i32);
    assert!(space.composition_lost, "组合丢失应随下一次按键结果告知");

    close(&mut client, &c).await.expect("关闭 C");
    shutdown_frontend(frontend).await;
}

/// 桩引擎上的一个会话,组合已开始("n")。返回桩、前端、客户端和会话 id。
async fn stub_with_composition() -> (Arc<PinyinStub>, Frontend, Client, String) {
    let stub = Arc::new(PinyinStub::default());
    let address = serve_stub_shared(stub.clone()).await;
    let frontend = start_frontend(&[("stub", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;
    let first = key(&mut client, &session, letter('n'))
        .await
        .expect("组合开始");
    assert_eq!(first.code, PinyinOutcome::Composing as i32);
    (stub, frontend, client, session)
}

/// 桩引擎在组合中途返回业务错误 `engine_code`(连接不变)。
/// 期望:这次调用返回 `expected`;组合被丢弃(页面查询得到过期候选);引擎会话先被 reset;
/// 下一次按键结果告知组合丢失;会话可以继续使用。
async fn engine_business_error_drops_composition(
    engine_code: pinshuo_proto::engine::ErrorCode,
    expected: ClientErrorCode,
) {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.key_error_next
        .lock()
        .expect("错误开关")
        .replace(engine_code as i32);
    assert_error(key(&mut client, &session, letter('i')).await, expected);
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let fresh = key(&mut client, &session, letter('o'))
        .await
        .expect("会话可以继续使用");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert!(fresh.composition_lost, "组合丢失应随下一次按键结果告知");
    assert_eq!(
        stub.resets.lock().expect("记录").clone(),
        vec![session.clone()],
        "丢弃后引擎会话先被 reset 一次"
    );

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
}

/// 业务错误 STALE_SNAPSHOT(引擎说组合已结束或快照过期)是可失效的失败:组合必须丢弃。
/// 这正是变异 M07(失败后不丢弃组合)要被检出的行为。
#[tokio::test]
async fn engine_stale_snapshot_business_error_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::StaleSnapshot,
        ClientErrorCode::StaleCandidates,
    )
    .await;
}

/// 可失效:INVALID_CANDIDATE 的按键结果。
#[tokio::test]
async fn engine_invalid_candidate_business_error_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::InvalidCandidate,
        ClientErrorCode::InvalidCandidate,
    )
    .await;
}

/// 可失效:ENGINE_UNAVAILABLE 业务错误(引擎自己报告不可用),对前端是能力不可用。
#[tokio::test]
async fn engine_unavailable_business_error_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::EngineUnavailable,
        ClientErrorCode::CapabilityUnavailable,
    )
    .await;
}

/// 可失效:SESSION_SPEECH_IN_PROGRESS(同一会话仍有语音)。
#[tokio::test]
async fn engine_session_speech_in_progress_business_error_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::SessionSpeechInProgress,
        ClientErrorCode::SpeechInProgress,
    )
    .await;
}

/// 可失效:ENGINE_HELD_BY_SPEECH 落在本会话自己的组合上时,组合也不可信,必须丢弃。
#[tokio::test]
async fn engine_held_by_speech_business_error_drops_own_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::EngineHeldBySpeech,
        ClientErrorCode::EngineBusy,
    )
    .await;
}

/// 可失效:未指定或无法解释的业务错误按内部错误处理,同样丢弃组合。
#[tokio::test]
async fn engine_unspecified_business_error_is_internal_and_drops_the_composition() {
    engine_business_error_drops_composition(
        pinshuo_proto::engine::ErrorCode::Unspecified,
        ClientErrorCode::Internal,
    )
    .await;
}

/// 不可失效:INVALID_REQUEST 说明请求参数有问题,不说明组合不可信。组合保留,页面仍可用,
/// 不 reset,不告知丢失。这里是 `session::fail` 的非失效分支;改坏成失效时这个测试失败。
#[tokio::test]
async fn engine_invalid_request_business_error_keeps_the_composition() {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.key_error_next
        .lock()
        .expect("错误开关")
        .replace(pinshuo_proto::engine::ErrorCode::InvalidRequest as i32);
    assert_error(
        key(&mut client, &session, letter('i')).await,
        ClientErrorCode::InvalidRequest,
    );

    let candidates = page(&mut client, &session, PageDirection::Next)
        .await
        .expect("组合仍在,翻页应成功");
    assert_eq!(texts(&candidates), vec!["你"]);
    let next = key(&mut client, &session, letter('i'))
        .await
        .expect("组合仍可继续");
    assert_eq!(next.code, PinyinOutcome::Composing as i32);
    assert!(!next.composition_lost, "参数错误不告知组合丢失");
    assert!(
        stub.resets.lock().expect("记录").is_empty(),
        "参数错误不需要 reset"
    );

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
}

/// 引擎占用(EngineBusy)只属于发出请求的这个会话:另一个会话的组合不受影响,
/// 而且被拒绝的会话没有组合,所以它不会收到虚假的组合丢失告知。真实假后端,引擎独占。
#[tokio::test]
async fn engine_busy_from_another_session_leaves_this_composition_alone() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    let a = open(&mut client, "frontend-a").await;
    type_keys(&mut client, &a, &compose("ni")).await;
    let b = open(&mut client, "frontend-b").await;
    assert_error(
        key(&mut client, &b, letter('n')).await,
        ClientErrorCode::EngineBusy,
    );

    // A 的组合完好:翻页有候选,按键继续组合,没有丢失告知。
    let candidates = page(&mut client, &a, PageDirection::Next)
        .await
        .expect("A 的组合仍在");
    assert!(candidates.total > 0);
    let moved = key(&mut client, &a, VK_DOWN).await.expect("A 继续组合");
    assert_eq!(moved.code, PinyinOutcome::Composing as i32);
    assert_eq!(moved.preedit, "ni");
    assert!(!moved.composition_lost, "另一会话被占用不得告知 A 组合丢失");

    // A 关闭后 B 可以组合,而且 B 没有收到虚假的组合丢失告知。
    close(&mut client, &a).await.expect("关闭 A");
    let b_first = key(&mut client, &b, letter('n'))
        .await
        .expect("B 在引擎空闲后组合");
    assert_eq!(b_first.code, PinyinOutcome::Composing as i32);
    assert_eq!(b_first.preedit, "n");
    assert!(!b_first.composition_lost, "B 没有组合被丢弃,不得告知");

    close(&mut client, &b).await.expect("关闭 B");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

/// 后端报告不可用(健康状态 UNAVAILABLE,连接没有断),之后在同一条连接上恢复。引擎在不可用期间可能已经
/// 丢失组合,所以恢复之后组合必须丢弃并告知,而不是在恢复后的后端上继续。
/// 改坏成只看连接计数、不记录不可用时,这个测试失败。
#[tokio::test]
async fn health_unavailable_then_recovery_on_the_same_connection_drops_composition() {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.health_unavailable.store(true, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    stub.health_unavailable.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;

    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let fresh = key(&mut client, &session, letter('o'))
        .await
        .expect("会话可以继续使用");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert!(fresh.composition_lost, "组合丢失应随下一次按键结果告知");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
}

/// 按键在引擎处理期间,拼音变为不可用(健康检查观察到)。回复到达时,组合所在的连接已经不是当前连接:
/// 回复不记入组合,这次调用返回 CAPABILITY_UNAVAILABLE,组合丢弃并随下一次结果告知。
/// 改坏成不做回复之后的比较时,这次按键会成功并记入组合,测试失败。
#[tokio::test]
async fn key_in_flight_when_backend_turns_unavailable_is_not_recorded() {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.key_gate.store(true, Ordering::SeqCst);
    let mut other = client.clone();
    let other_session = session.clone();
    let pending = tokio::spawn(async move { key(&mut other, &other_session, letter('i')).await });
    bounded("按键进入引擎", stub.key_entered.notified()).await;

    stub.health_fail.store(true, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    stub.key_gate.store(false, Ordering::SeqCst);
    stub.key_release.notify_one();
    let result = bounded("进行中的按键", pending)
        .await
        .expect("按键任务不应 panic");
    assert_error(result, ClientErrorCode::CapabilityUnavailable);

    stub.health_fail.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    assert_error(
        page(&mut client, &session, PageDirection::Next).await,
        ClientErrorCode::StaleCandidates,
    );
    let fresh = key(&mut client, &session, letter('o'))
        .await
        .expect("会话可以继续使用");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert!(fresh.composition_lost, "组合丢失应随下一次按键结果告知");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
}

/// 选词在引擎处理期间,拼音变为不可用(健康检查观察到)。回复到达时,组合所在的连接已经不是当前连接:
/// 选词不记入组合,这次调用返回 CAPABILITY_UNAVAILABLE,组合丢弃并随下一次按键结果告知。
/// 去掉选词回复之后的比较时,这次选词会成功,测试失败。
#[tokio::test]
async fn select_in_flight_when_backend_turns_unavailable_is_not_recorded() {
    let (stub, frontend, mut client, session) = stub_with_composition().await;
    stub.select_gate.store(true, Ordering::SeqCst);
    let mut other = client.clone();
    let other_session = session.clone();
    let pending = tokio::spawn(async move { select(&mut other, &other_session, 0, 0).await });
    bounded("选词进入引擎", stub.select_entered.notified()).await;

    stub.health_fail.store(true, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| !s.usable).await;
    stub.select_gate.store(false, Ordering::SeqCst);
    stub.select_release.notify_one();
    let result = bounded("进行中的选词", pending)
        .await
        .expect("选词任务不应 panic");
    assert_error(result, ClientErrorCode::CapabilityUnavailable);

    stub.health_fail.store(false, Ordering::SeqCst);
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let fresh = key(&mut client, &session, letter('o'))
        .await
        .expect("会话可以继续使用");
    assert_eq!(fresh.code, PinyinOutcome::Composing as i32);
    assert!(fresh.composition_lost, "组合丢失应随下一次按键结果告知");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
}

/// 在回环 TCP 的任意端口运行桩引擎,测试保留句柄以检查 reset 记录。服务随测试进程结束。
async fn serve_stub_shared(stub: Arc<PinyinStub>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定桩端口");
    let port = listener.local_addr().expect("桩端口地址").port();
    tokio::spawn(async move {
        let _ = Server::builder()
            .add_service(EngineServiceServer::new(SharedStub(stub)))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await;
    });
    format!("tcp:127.0.0.1:{port}")
}

/// 让 `Arc<PinyinStub>` 也能作为服务实现。
struct SharedStub(Arc<PinyinStub>);

#[tonic::async_trait]
impl EngineService for SharedStub {
    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("后端未声明读深能力"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("后端没有声明词表能力"))
    }

    async fn get_capabilities(
        &self,
        request: Request<EngGetCapabilities>,
    ) -> Result<Response<EngGetCapabilitiesResponse>, tonic::Status> {
        self.0.get_capabilities(request).await
    }
    async fn get_health(
        &self,
        request: Request<EngGetHealth>,
    ) -> Result<Response<EngGetHealthResponse>, tonic::Status> {
        self.0.get_health(request).await
    }
    async fn pinyin_key(
        &self,
        request: Request<EngKeyRequest>,
    ) -> Result<Response<EngKeyResponse>, tonic::Status> {
        self.0.pinyin_key(request).await
    }
    async fn pinyin_select(
        &self,
        request: Request<EngSelectRequest>,
    ) -> Result<Response<EngSelectResponse>, tonic::Status> {
        self.0.pinyin_select(request).await
    }
    async fn pinyin_reset(
        &self,
        request: Request<EngResetRequest>,
    ) -> Result<Response<EngResetResponse>, tonic::Status> {
        self.0.pinyin_reset(request).await
    }
    async fn speech_press(
        &self,
        request: Request<EngSpeechPress>,
    ) -> Result<Response<EngSpeechPressResponse>, tonic::Status> {
        self.0.speech_press(request).await
    }
    async fn speech_release(
        &self,
        request: Request<EngSpeechRelease>,
    ) -> Result<Response<EngSpeechReleaseResponse>, tonic::Status> {
        self.0.speech_release(request).await
    }
    async fn speech_poll(
        &self,
        request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, tonic::Status> {
        self.0.speech_poll(request).await
    }
    async fn speech_ack(
        &self,
        request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, tonic::Status> {
        self.0.speech_ack(request).await
    }
    type SpeechAudioStream = pinshuo_proto::NoSpeechAudio;

    async fn speech_audio(
        &self,
        _: tonic::Request<tonic::Streaming<pinshuo_proto::engine::SpeechAudioIn>>,
    ) -> Result<tonic::Response<Self::SpeechAudioStream>, tonic::Status> {
        pinshuo_proto::speech_audio_unimplemented()
    }

    async fn speech_level(
        &self,
        _request: Request<pinshuo_proto::engine::SpeechLevelRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SpeechLevelResponse>, tonic::Status> {
        Err(tonic::Status::unimplemented("测试桩不提供输入电平"))
    }

    async fn speech_cancel(
        &self,
        request: Request<EngSpeechCancel>,
    ) -> Result<Response<EngSpeechCancelResponse>, tonic::Status> {
        self.0.speech_cancel(request).await
    }
}

// ---------------------------------------------------------------------------
// 长输入、回滚、随机按键序列(决策外的测试要求,见 docs/testing/pinyin-input-requirements.md 的 G 系列)
// ---------------------------------------------------------------------------

/// 断言一次按键结果还在组合中,预编辑和光标是 `preedit`。
fn assert_composing(r: &PinyinResult, preedit: &str, what: &str) {
    assert_eq!(r.code, PinyinOutcome::Composing as i32, "{what}:应在组合中");
    assert_eq!(r.preedit, preedit, "{what}:预编辑");
    assert_eq!(r.cursor as usize, preedit.len(), "{what}:光标在末尾");
}

/// G1 超长输入经过 Gateway 一个字母不丢、不截断;Esc 能整个丢掉;逐个退格正好在最后一个字母删掉时结束组合,
/// 之后的退格交还应用(不能因为组合很长就多吞或少吞一次)。
#[tokio::test]
async fn long_input_keeps_every_letter_and_backspaces_to_empty_exactly() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    for n in [1usize, 2, 63, 64, 65, 200, 1000] {
        let started = Instant::now();
        let letters: String = "nihaoshizz".chars().cycle().take(n).collect();

        let last = type_keys(&mut client, &session, &compose(&letters)).await;
        assert_composing(&last, &letters, &format!("{n} 个字母"));

        // 再按一个字母、退一格:长度回到 n,预编辑不变。
        let more = key(&mut client, &session, letter('q')).await.expect("多一个字母");
        assert_composing(&more, &format!("{letters}q"), &format!("{n}+1"));
        let back = key(&mut client, &session, VK_BACK).await.expect("退一格");
        assert_composing(&back, &letters, &format!("{n}+1-1"));

        // Esc 丢掉整个组合。
        let esc = key(&mut client, &session, VK_ESC).await.expect("Esc");
        assert_eq!(esc.code, PinyinOutcome::Cancelled as i32, "{n}:Esc");
        assert_eq!(esc.preedit, "");
        assert!(esc.page.is_none());
        let after_esc = key(&mut client, &session, VK_ESC).await.expect("第二个 Esc");
        assert_eq!(after_esc.code, PinyinOutcome::Unhandled as i32, "{n}:没有组合的 Esc 交还应用");

        // 重打,逐个退格:每一步少一个字母,最后一个是 CANCELLED,再退一次是 UNHANDLED。
        type_keys(&mut client, &session, &compose(&letters)).await;
        for left in (1..n).rev() {
            let r = key(&mut client, &session, VK_BACK).await.expect("退格");
            assert_composing(&r, &letters[..left], &format!("{n} 退到 {left}"));
        }
        let emptied = key(&mut client, &session, VK_BACK).await.expect("删最后一个");
        assert_eq!(emptied.code, PinyinOutcome::Cancelled as i32, "{n}:删空的那次退格结束组合");
        let extra = key(&mut client, &session, VK_BACK).await.expect("多退一次");
        assert_eq!(extra.code, PinyinOutcome::Unhandled as i32, "{n}:组合已空,退格交还应用");
        // 每个键的平均耗时不随组合变长而跳变。后端的 TCP 服务端没关 Nagle 时,几百个字母之后每键固定多出 20 多毫秒
        // (1000 个字母整个测试 60 多秒);关掉之后约 1.5 毫秒。阈值留了 8 倍余量。
        let keys = (3 * n + 4) as u32;
        let per_key = started.elapsed() / keys;
        assert!(per_key < Duration::from_millis(12), "{n} 个字母:每键平均 {per_key:?},过慢");
    }

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

/// G2 回滚:退格再敲回去,页、候选、总数、高亮与退格之前一样(只有快照号换新);
/// 翻过页之后回滚,回到第一页(与全新输入一致);重置加重放与全新会话一致。
#[tokio::test]
async fn rolling_back_by_backspace_or_reset_gives_the_same_page_as_typing_fresh() {
    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    fn shape(r: &PinyinResult) -> (String, Vec<String>, u32, u32, u32, u32) {
        let p = r.page.as_ref().expect("候选页");
        (r.preedit.clone(), p.texts.clone(), p.page_index, p.page_count, p.total, p.highlight_in_page)
    }

    for target in ["ni", "nihao", "shi", "zhongguo", "shurufa", "nihaobucuo"] {
        let fresh = type_keys(&mut client, &session, &compose(target)).await;
        let fresh_shape = shape(&fresh);
        let fresh_snapshot = fresh.page.as_ref().unwrap().snapshot;

        // 退 1 到 3 个字母(不退空),再敲回去。
        for k in 1..=3.min(target.len() - 1) {
            for _ in 0..k {
                key(&mut client, &session, VK_BACK).await.expect("退格");
            }
            let mut last = None;
            for c in target[target.len() - k..].chars() {
                last = Some(key(&mut client, &session, letter(c)).await.expect("敲回"));
            }
            let again = last.unwrap();
            assert_eq!(shape(&again), fresh_shape, "{target}:退 {k} 再敲回,页要和全新输入一样");
            assert!(again.page.as_ref().unwrap().snapshot > fresh_snapshot, "{target}:快照号必须换新");
        }

        // 翻到最后一页再回滚:回到第一页。
        for _ in 0..4 {
            key(&mut client, &session, VK_NEXT).await.expect("PgDn");
        }
        key(&mut client, &session, VK_BACK).await.expect("退格");
        let tail = target.chars().last().unwrap();
        let again = key(&mut client, &session, letter(tail)).await.expect("敲回");
        assert_eq!(shape(&again), fresh_shape, "{target}:翻页之后回滚,回到第一页");

        // 重置加重放。
        let stale = again.page.as_ref().unwrap().snapshot;
        reset(&mut client, &session).await.expect("重置");
        assert_error(select(&mut client, &session, 0, stale).await, ClientErrorCode::StaleCandidates);
        let unhandled = key(&mut client, &session, VK_BACK).await.expect("重置后退格");
        assert_eq!(unhandled.code, PinyinOutcome::Unhandled as i32, "{target}:重置之后没有组合可退");
        let replayed = type_keys(&mut client, &session, &compose(target)).await;
        assert_eq!(shape(&replayed), fresh_shape, "{target}:重置加重放与全新输入一致");

        key(&mut client, &session, VK_ESC).await.expect("收尾");
    }

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}

/// G3 随机按键序列对拍:字母、退格、Esc、翻页、数字选词、重置,和一个用假后端公开词表写成的参考模型比。
/// 模型的状态只有"剩余拼音"和"当前页号"。每一步的预编辑、候选页、上屏文字都必须一致。
#[tokio::test]
async fn random_key_sequences_agree_with_the_reference_model() {
    use pinshuo_backend_fake::lexicon::candidates_for;

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            (x.wrapping_mul(0x2545_F491_4F6C_DD1D) % n as u64) as usize
        }
    }

    let (fake, address) = start_fake(&both(), Faults::default(), FakeHealth::Ready).await;
    let frontend = start_frontend(&[("fake", address)]).await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    let session = open(&mut client, "test-frontend").await;

    const WORDS: [&str; 6] = ["nihao", "shi", "zhongguo", "tianqi", "bucuo", "shurufa"];
    const PAGE: usize = 5;
    // 覆盖计数:防止序列偏到"拼出来的拼音都不在词表里",页面对拍就成了空转。
    let (mut pages_compared, mut flips, mut commits, mut partials, mut backspaced_pages) = (0usize, 0usize, 0usize, 0usize, 0usize);

    for seed in 1..=80u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut rest = String::new();
        let mut page_index = 0usize;
        let mut trail: Vec<String> = Vec::new();
        // 一个词一个词地打:粘住一个词,按它的字母顺序往下敲(偶尔夹一个随机字母),组合变空才换词。
        let mut word = WORDS[rng.below(WORDS.len())];

        macro_rules! fail {
            ($($arg:tt)*) => {{
                panic!("种子 {seed}:{}\n模型:剩余 {rest:?} 第 {page_index} 页\n操作:{}", format!($($arg)*), trail.join(" "))
            }};
        }

        for _ in 0..80 {
            let cands = candidates_for(&rest);
            let pages = cands.len().div_ceil(PAGE);
            let roll = rng.below(100);
            let result: PinyinResult;
            match roll {
                0..=49 => {
                    if rest.is_empty() {
                        word = WORDS[rng.below(WORDS.len())];
                    }
                    let c = if rng.below(12) == 0 {
                        (b'a' + rng.below(26) as u8) as char
                    } else {
                        word.chars().nth(rest.len() % word.len()).unwrap()
                    };
                    trail.push(format!("字母{c}"));
                    result = key(&mut client, &session, letter(c)).await.expect("字母");
                    rest.push(c);
                    page_index = 0;
                }
                50..=61 => {
                    trail.push("退格".into());
                    result = key(&mut client, &session, VK_BACK).await.expect("退格");
                    if rest.is_empty() {
                        if result.code != PinyinOutcome::Unhandled as i32 {
                            fail!("没有组合的退格应交还应用");
                        }
                        continue;
                    }
                    rest.pop();
                    page_index = 0;
                    if !candidates_for(&rest).is_empty() {
                        backspaced_pages += 1;
                    }
                    if rest.is_empty() {
                        if result.code != PinyinOutcome::Cancelled as i32 || result.page.is_some() {
                            fail!("删空应是 CANCELLED 且没有候选页:{result:?}");
                        }
                        continue;
                    }
                }
                62..=67 => {
                    trail.push("Esc".into());
                    result = key(&mut client, &session, VK_ESC).await.expect("Esc");
                    let want = if rest.is_empty() { PinyinOutcome::Unhandled } else { PinyinOutcome::Cancelled };
                    if result.code != want as i32 {
                        fail!("Esc 应是 {want:?},实际 {}", result.code);
                    }
                    rest.clear();
                    page_index = 0;
                    continue;
                }
                68..=75 => {
                    if cands.is_empty() {
                        continue;
                    }
                    let down = rng.below(2) == 0;
                    flips += 1;
                    trail.push(if down { "PgDn".into() } else { "PgUp".into() });
                    result = key(&mut client, &session, if down { VK_NEXT } else { VK_PRIOR }).await.expect("翻页");
                    page_index = if down { (page_index + 1).min(pages - 1) } else { page_index.saturating_sub(1) };
                }
                76..=92 => {
                    let d = 1 + rng.below(5);
                    trail.push(format!("数字{d}"));
                    result = key(&mut client, &session, digit(d as u32)).await.expect("数字");
                    if rest.is_empty() {
                        if result.code != PinyinOutcome::Unhandled as i32 {
                            fail!("没有组合的数字应交还应用");
                        }
                        continue;
                    }
                    let index = page_index * PAGE + d - 1;
                    if index >= cands.len() {
                        if result.code != PinyinOutcome::Composing as i32 {
                            fail!("空行上的数字应被吞掉,组合不变");
                        }
                    } else {
                        let chosen = &cands[index];
                        if result.code != PinyinOutcome::Committed as i32 || result.commit_text != chosen.text {
                            fail!("选第 {index} 项应上屏 {:?},实际 {} {:?}", chosen.text, result.code, result.commit_text);
                        }
                        commits += 1;
                        if chosen.consumed < rest.len() {
                            partials += 1;
                        }
                        rest = rest[chosen.consumed..].to_string();
                        page_index = 0;
                        if rest.is_empty() {
                            if !result.preedit.is_empty() || result.page.is_some() {
                                fail!("选完最后一段:组合结束,预编辑和候选页为空:{result:?}");
                            }
                            continue;
                        }
                    }
                }
                _ => {
                    trail.push("重置".into());
                    reset(&mut client, &session).await.expect("重置");
                    rest.clear();
                    page_index = 0;
                    continue;
                }
            }
            // 还在组合中:预编辑和候选页与模型一致。
            let cands = candidates_for(&rest);
            if result.preedit != rest {
                fail!("预编辑 {:?} 与模型不一致", result.preedit);
            }
            match result.page.as_ref() {
                None if cands.is_empty() => {}
                // 没有候选时 Gateway 给一页"总数为 0"的空页,也可以没有页:两种都算对。
                Some(p) if cands.is_empty() && p.total == 0 && p.texts.is_empty() => {}
                Some(p) if !cands.is_empty() => {
                    let want: Vec<&str> = cands.iter().skip(page_index * PAGE).take(PAGE).map(|c| c.text.as_str()).collect();
                    pages_compared += 1;
                    if texts(p) != want || p.total as usize != cands.len() || p.page_index as usize != page_index {
                        fail!("候选页 {:?} 与模型 {want:?}(共 {},第 {page_index} 页)不一致", texts(p), cands.len());
                    }
                }
                other => fail!("候选页 {other:?} 与模型(候选 {} 个)不一致", cands.len()),
            }
        }
        // 收尾:留着组合会占着后端,下一个种子要从空开始。
        key(&mut client, &session, VK_ESC).await.expect("收尾 Esc");
    }
    eprintln!("G3 覆盖:比对候选页 {pages_compared} 次,翻页 {flips} 次,选词上屏 {commits} 次(部分选词 {partials}),退格后仍有候选 {backspaced_pages} 次");
    assert!(pages_compared >= 400, "比对了 {pages_compared} 次候选页:序列太偏,对拍空转");
    assert!(flips >= 30 && commits >= 40 && partials >= 8 && backspaced_pages >= 40, "覆盖不足:翻页 {flips}、上屏 {commits}、部分选词 {partials}、退格 {backspaced_pages}");

    close(&mut client, &session).await.expect("关闭会话");
    shutdown_frontend(frontend).await;
    shutdown_fake(fake).await;
}
