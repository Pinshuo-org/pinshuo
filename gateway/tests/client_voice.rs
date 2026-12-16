//! 语音会话与合并上屏(G3)的测试:`cargo test -p pinshuo-gateway --test client_voice`。
//!
//! 两类后端,都是真的 gRPC 服务:
//! - 假后端(`pinshuo-backend-fake`)。大部分流程用它:按住、松开、草稿、最终结果、无语音、取消、
//!   后端断开和重启、与拼音的合并上屏、引擎占用冲突。
//! - 语音桩(`VoiceStub`)。记录每次按下、松开、确认(SpeechAck)、取消(SpeechCancel)的次数和顺序,
//!   可注入"暂时拒绝"和"慢速按下",并可在停止后以同一端口重启、保留引擎占用状态。假后端做不到这些检查。
//!
//! 前端是真的 Gateway 前端服务,客户端经回环 TCP 连接,走完整的 gRPC 路径。
//!
//! 所有等待都有上限:`bounded`(单次 RPC 或连接)、`wait_until`(轮询)、`collect_segment` 与 `wait_event`
//! (读事件流,带截止时间)。超时即失败并给出清楚的说明,不会挂起。断言写了具体取值。
//!
//! 与源码的已知差异(在代码和 README 中声明,这里也用测试固定):
//! - 开始语音要求事件流已打开(结果只经 SessionEvents 送达)。没有流时 SpeechPress 返回 INVALID_REQUEST。
//! - Cancel 在本地段已结束时即成功,即使后端拒绝取消(失败记为待取消,下次调用前补做)。
//! - 松开时探测发现连接已变(静默重启)返回 CAPABILITY_UNAVAILABLE "语音会话已丢失",ENDED 随后推出,
//!   不另推 speech_error(RPC 错误已经告知)。
//! - 识别中丢失时,事件流的错误说明可能是 "语音会话已丢失" 或 "语音能力不可用":取决于识别轮询先发现,
//!   还是能力快照变化先被事件流发现。两者错误码都是 CAPABILITY_UNAVAILABLE,且段都以 ENDED 结束。
//! - ENDED 的语义(调优 1):后端可达时,ENDED 到达时引擎已释放。所有结束路径都在 ENDED 之前取消一次;
//!   正常结束的取消答复为会话不存在。后端真的不可用时 ENDED 仍然推出,待取消留到下一次调用前补做。
//!   这些由下面的 `link_change_*`、`unreachable_backend_*`、`empty_poll_*`、`*_drop_*`、`pending_cancel_*` 固定。
//! - 调优 2 补充:释放失败的三条路径(`release_transport_failure_*`、`release_engine_error_*`、`empty_release_reply_*`)、
//!   识别中的轮询失败(`poll_*`)、过期确认不得结束新段(`stale_ack_*`)、取消答复为会话不存在不留待取消标记
//!   (`unknown_session_*`)、识别中后端变为不可用(`backend_turning_unavailable_*`)。同端口重绑只在上限内重试 AddrInUse。
//! - 调优 2 第二轮补充:引擎答复无语音时收尾先取消(`no_speech_from_the_engine_*`)、轮询中连接变化的收尾先取消
//!   (`link_change_while_polling_*`)、按下进行中事件流关闭时不留段且引擎已释放(`event_stream_closed_during_press_*`)。

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeError, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen, SpeechConfig,
};
use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, close_session_response, open_session_response, pinyin_key_response,
    pinyin_page_response, pinyin_reset_response, pinyin_select_response, session_event,
    speech_cancel_response, speech_press_response, speech_release_response, ClientErrorCode,
    CloseSessionRequest, GetCapabilitiesRequest, KeyEvent, OpenSessionRequest, PageDirection,
    PinyinKeyRequest, PinyinOutcome, PinyinPageRequest, PinyinResetRequest, PinyinResult,
    PinyinSelectRequest, SessionEventsRequest, SpeechCancelRequest, SpeechPhase,
    SpeechPressRequest, SpeechReleaseRequest,
};
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::{
    self as eng, speech_ack_response as eng_ack, speech_cancel_response as eng_cancel,
    speech_poll_response as eng_poll, speech_poll_result as eng_poll_result,
    speech_press_response as eng_press, speech_release_response as eng_release,
    ErrorCode, HealthReason, HealthState as EngHealthState,
};
use pinshuo_proto::Capability as EngineCapability;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Request, Response, Status, Streaming};

/// 每个等待的上限。
const WAIT: Duration = Duration::from_secs(10);

/// 假后端默认脚本的最终文字。草稿是它的前缀:第 1 个草稿 "你",第 2 个草稿 "你好",最终 "你好世界"。
const FINAL_TEXT: &str = "你好世界";
const DRAFT_1: &str = "你";
const DRAFT_2: &str = "你好";

const LOST_MESSAGE: &str = "语音会话已丢失,请重新按下";
const UNAVAILABLE_MESSAGE: &str = "语音能力不可用,拼音照常可用";
const TIMEOUT_MESSAGE: &str = "语音识别超时,未得到最终结果";
const NEEDS_STREAM_MESSAGE: &str = "语音需要先打开 SessionEvents 事件流";
const PINYIN_COMPOSING_MESSAGE: &str = "拼音组合未空,不能开始语音,请先选词或重置";
const BUSY_MESSAGE: &str = "引擎正被另一个会话占用,请稍后再试";

fn letter(c: char) -> u32 {
    c.to_ascii_uppercase() as u32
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

/// 轮询一个条件,直到为真,最多 `WAIT`。
async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "{WAIT:?} 内未满足:{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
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
// 启动:Gateway、前端、假后端、语音桩
// ---------------------------------------------------------------------------

/// 测试用的 Gateway 配置。`speech_final_ms` 是松开后等待最终结果的上限(测试里取短值)。
fn gateway_config(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
    speech_final_ms: u64,
) -> GatewayConfig {
    let mut text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\nspeech_final_timeout_ms = {speech_final_ms}\n"
    );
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
async fn start_frontend(
    backends: &[(&str, String)],
    request_timeout_ms: u64,
    health_interval_ms: u64,
    speech_final_ms: u64,
) -> Frontend {
    let gateway = bounded(
        "Gateway 启动",
        Gateway::start(gateway_config(
            backends,
            request_timeout_ms,
            health_interval_ms,
            speech_final_ms,
        )),
    )
    .await
    .expect("Gateway 应能启动");
    let listener = bounded(
        "绑定前端回环端口",
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))),
    )
    .await
    .expect("前端应能绑定回环端口");
    let addr = listener.local_addr().expect("TCP 监听有地址");
    Frontend {
        server: listener.serve(Arc::new(gateway)),
        addr,
    }
}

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

fn both() -> Vec<EngineCapability> {
    vec![EngineCapability::Pinyin, EngineCapability::Speech]
}

fn pinyin_only() -> Vec<EngineCapability> {
    vec![EngineCapability::Pinyin]
}

/// 语音脚本:最终文字 FINAL_TEXT,其余取默认值(1 次待定、2 个草稿)。
fn script() -> SpeechConfig {
    SpeechConfig {
        final_text: FINAL_TEXT.to_string(),
        ..SpeechConfig::default()
    }
}

/// 松开后一直没有文字。用于识别中的状态,由测试自己结束。
fn pending_forever() -> SpeechConfig {
    SpeechConfig {
        pending_polls: u32::MAX,
        ..script()
    }
}

/// 启动假后端。`port` 为 0 时由系统分配;指定端口时用于重启。
async fn start_fake(
    port: u16,
    capabilities: Vec<EngineCapability>,
    speech: SpeechConfig,
    health: FakeHealth,
) -> FakeServer {
    let config = FakeConfig {
        capabilities,
        speech,
        health: HealthConfig {
            state: health,
            detail: "测试注入".to_string(),
        },
        faults: Faults::default(),
        ..FakeConfig::default()
    };
    // 同端口重启时,上一个假后端释放端口到这里重新绑定之间,同一进程的其他连接可能恰好占用该端口
    // (AddrInUse)。只在 `WAIT` 上限内重试这一种错误;其他错误与超时直接失败。
    let deadline = Instant::now() + WAIT;
    loop {
        let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], port)));
        match bounded("启动假后端", start_fake_server(listen, config.clone())).await {
            Ok(server) => return server,
            Err(FakeError::Io(error))
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("假后端应能启动:{error:?}"),
        }
    }
}

fn port_of(server: &FakeServer) -> u16 {
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    addr.port()
}

async fn shutdown_fake(fake: FakeServer) {
    bounded("关闭假后端", fake.shutdown())
        .await
        .expect("假后端应能正常关闭");
}

/// 一台假后端加一个前端,声明的能力都可用后返回。
struct Rig {
    frontend: Frontend,
    client: Client,
    fake: Option<FakeServer>,
    port: u16,
    capabilities: Vec<EngineCapability>,
}

async fn rig_with(
    capabilities: Vec<EngineCapability>,
    speech: SpeechConfig,
    health: FakeHealth,
    health_ms: u64,
    speech_final_ms: u64,
) -> Rig {
    let fake = start_fake(0, capabilities.clone(), speech, health).await;
    let port = port_of(&fake);
    let frontend = start_frontend(
        &[("fake", format!("tcp:127.0.0.1:{port}"))],
        300,
        health_ms,
        speech_final_ms,
    )
    .await;
    let mut client = connect(frontend.addr).await;
    if capabilities.contains(&EngineCapability::Pinyin) {
        wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    }
    if capabilities.contains(&EngineCapability::Speech) {
        wait_capability(&mut client, pb::Capability::Speech, |s| s.usable).await;
    }
    Rig {
        frontend,
        client,
        fake: Some(fake),
        port,
        capabilities,
    }
}

async fn rig(speech: SpeechConfig, health_ms: u64, speech_final_ms: u64) -> Rig {
    rig_with(
        both(),
        speech,
        FakeHealth::Ready,
        health_ms,
        speech_final_ms,
    )
    .await
}

impl Rig {
    /// 立即停止假后端,再以同一端口、给定脚本重启(引擎状态全新)。前端在此期间没有调用。
    async fn restart_immediately(&mut self, speech: SpeechConfig) {
        let fake = self.fake.take().expect("假后端在运行");
        shutdown_fake(fake).await;
        self.fake = Some(
            start_fake(
                self.port,
                self.capabilities.clone(),
                speech,
                FakeHealth::Ready,
            )
            .await,
        );
    }

    async fn finish(mut self) {
        if let Some(fake) = self.fake.take() {
            shutdown_fake(fake).await;
        }
        shutdown_frontend(self.frontend).await;
    }
}

/// 语音桩的服务:可停止,也可在同一端口重启。
struct StubServer {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

async fn serve_voice(addr: SocketAddr, state: Arc<StubState>) -> StubServer {
    let listener = bind_listener(addr).await;
    let local = listener.local_addr().expect("语音桩有地址");
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        Server::builder()
            .add_service(EngineServiceServer::new(VoiceStub(state)))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = stopped.await;
            })
            .await
            .expect("语音桩服务应能运行");
    });
    StubServer {
        addr: local,
        stop: Some(stop),
        task,
    }
}

/// 绑定语音桩的监听端口并交给服务。端口为 0 时由系统分配;指定端口时用于同端口重启。
/// 同端口重启的竞争与 [`start_fake`] 相同,因此同样只在 `WAIT` 上限内重试 AddrInUse。
async fn bind_listener(addr: SocketAddr) -> TcpListener {
    let deadline = Instant::now() + WAIT;
    loop {
        match bounded("绑定语音桩端口", TcpListener::bind(addr)).await {
            Ok(listener) => return listener,
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("语音桩端口应可绑定:{error}"),
        }
    }
}

async fn stop_stub(mut stub: StubServer) {
    if let Some(stop) = stub.stop.take() {
        let _ = stop.send(());
    }
    bounded("停止语音桩", stub.task)
        .await
        .expect("语音桩任务不应 panic");
}

// ---------------------------------------------------------------------------
// 客户端调用辅助:业务错误和传输错误分开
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
        open_session_response::Outcome::Result(result) => result.session_id,
        open_session_response::Outcome::Error(error) => panic!("打开会话失败:{error:?}"),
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
    let response = bounded(
        "PinyinKey",
        client.pinyin_key(PinyinKeyRequest {
            session_id: session_id.to_string(),
            key: Some(KeyEvent {
                virtual_key,
                modifiers: None,
            }),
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
) -> Result<PinyinResult, pb::ClientError> {
    let response = bounded(
        "PinyinSelect",
        client.pinyin_select(PinyinSelectRequest {
            session_id: session_id.to_string(),
            index_in_page,
            snapshot: 0,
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

async fn press(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechPress",
        client.speech_press(SpeechPressRequest {
            session_id: session_id.to_string(),
            speech_engines: Vec::new(),
        }),
    )
    .await
    .expect("SpeechPress 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        speech_press_response::Outcome::Result(()) => Ok(()),
        speech_press_response::Outcome::Error(error) => Err(error),
    }
}

async fn release(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechRelease",
        client.speech_release(SpeechReleaseRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("SpeechRelease 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        speech_release_response::Outcome::Result(()) => Ok(()),
        speech_release_response::Outcome::Error(error) => Err(error),
    }
}

async fn cancel(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechCancel",
        client.speech_cancel(SpeechCancelRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("SpeechCancel 传输应成功")
    .into_inner();
    match response.outcome.expect("应有 outcome") {
        speech_cancel_response::Outcome::Result(()) => Ok(()),
        speech_cancel_response::Outcome::Error(error) => Err(error),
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

/// 检查语音调用的业务错误:错误码和说明都是固定的。
fn assert_speech_error(
    result: Result<(), pb::ClientError>,
    expected: ClientErrorCode,
    message: &str,
) {
    match result {
        Err(error) => {
            assert_eq!(code(&error), expected, "错误码;实际 {error:?}");
            assert_eq!(error.message, message, "错误说明");
        }
        Ok(()) => panic!("应返回 {expected:?},实际成功"),
    }
}

/// 逐个字母按键,返回最后一次结果。
async fn type_letters(client: &mut Client, session_id: &str, text: &str) -> PinyinResult {
    let mut last = None;
    for c in text.chars() {
        last = Some(
            key(client, session_id, letter(c))
                .await
                .expect("按键应成功"),
        );
    }
    last.expect("至少一个字母")
}

// ---------------------------------------------------------------------------
// 事件流
// ---------------------------------------------------------------------------

/// 事件流的读取端。每条事件的序号从 1 开始、逐条连续,由 [`next_event`] 检查。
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

async fn next_event(events: &mut EventStream) -> pb::SessionEvent {
    let message = bounded("读取事件", events.stream.message())
        .await
        .expect("事件流不应出错")
        .expect("事件流不应提前结束");
    assert_eq!(
        message.seq,
        events.last_seq + 1,
        "事件序号必须从 1 开始、逐条连续"
    );
    events.last_seq = message.seq;
    message
}

/// 事件的简化表示,只保留测试需要的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Ev {
    Phase(SpeechPhase),
    Draft(String),
    Final(String),
    NoSpeech,
    /// 输入电平,百分数(四舍五入)。
    Level(u32),
    /// 语音错误:错误码和说明。
    Error(ClientErrorCode, String),
    Status,
}

fn seen(event: session_event::Event) -> Ev {
    match event {
        session_event::Event::Status(_) => Ev::Status,
        session_event::Event::SpeechPhase(phase) => {
            Ev::Phase(SpeechPhase::try_from(phase).expect("阶段有效"))
        }
        session_event::Event::Draft(draft) => Ev::Draft(draft.text),
        session_event::Event::FinalResult(fin) => Ev::Final(fin.text),
        session_event::Event::NoSpeech(_) => Ev::NoSpeech,
        session_event::Event::SpeechError(error) => {
            // 错误说明是固定文字,不含识别文字:对每一个观察到的语音错误都检查。
            assert!(
                !error.message.contains(FINAL_TEXT) && !error.message.contains(DRAFT_1),
                "错误说明不得含识别文字:{}",
                error.message
            );
            Ev::Error(code(&error), error.message.clone())
        }
        session_event::Event::SpeechLevel(level) => Ev::Level((level.level * 100.0).round() as u32),
        // 多引擎事件只在配置了 speech_engines 时出现;单引擎测试里不会有。
        session_event::Event::SpeechLanes(_) | session_event::Event::SpeechChoice(_) => Ev::Status,
    }
}

/// 读取下一条非状态事件。
async fn next_speech_event(events: &mut EventStream) -> Ev {
    loop {
        let ev = seen(next_event(events).await.event.expect("事件应有内容"));
        if ev != Ev::Status {
            return ev;
        }
    }
}

/// 读取语音事件直到段结束(ENDED),返回这一段的事件。能力状态事件不计入。有截止时间。
async fn collect_segment(events: &mut EventStream) -> Vec<Ev> {
    let deadline = Instant::now() + WAIT;
    let mut out = Vec::new();
    loop {
        assert!(
            Instant::now() < deadline,
            "{WAIT:?} 内语音段未结束,已收到 {out:?}"
        );
        let ev = next_speech_event(events).await;
        let ended = ev == Ev::Phase(SpeechPhase::Ended);
        out.push(ev);
        if ended {
            return out;
        }
    }
}

/// 读事件直到出现满足条件的事件,最多 `WAIT`。
async fn wait_event(events: &mut EventStream, what: &str, ready: impl Fn(&Ev) -> bool) -> Ev {
    let deadline = Instant::now() + WAIT;
    loop {
        assert!(Instant::now() < deadline, "{WAIT:?} 内未收到{what}");
        let ev = next_speech_event(events).await;
        if ready(&ev) {
            return ev;
        }
    }
}

// ---------------------------------------------------------------------------
// 语音桩:记录调用,可注入拒绝和慢速;引擎占用状态可跨重启保留
// ---------------------------------------------------------------------------

/// 桩的共享状态。测试保留一份句柄来检查记录,并可在重启后继续使用同一份状态。
#[derive(Default)]
struct StubState {
    /// 为真:语音相关调用返回 gRPC UNAVAILABLE(后端暂时拒绝)。健康检查不受影响。
    refuse: AtomicBool,
    /// 为真:SpeechCancel 记录后返回业务错误 ENGINE_UNAVAILABLE(后端仍可达,拼音照常可用)。
    cancel_engine_error: AtomicBool,
    /// 每次 SpeechPress 在处理前等待的毫秒数。
    press_delay_ms: AtomicU64,
    /// 为真:SpeechPoll 一直返回待定。否则返回最终文字。
    pending_forever: AtomicBool,
    /// 为真:SpeechPoll 答复无语音并结束会话(引擎不再持有会话),与真实引擎的 no_speech 一致。
    no_speech: AtomicBool,
    /// 为真:SpeechPoll 的回复里没有结果(outcome 为空)。用于检查网关对空回复的收尾。
    poll_empty: AtomicBool,
    /// 为真:引擎也声明并接受拼音。用于检查网关在语音中不把拼音按键交给引擎。
    pinyin: AtomicBool,
    /// 每次 SpeechCancel 在答复之前等待的毫秒数(应低于前端的请求超时)。
    cancel_delay_ms: AtomicU64,
    /// SpeechCancel 已经答复。
    cancel_answered: AtomicBool,
    /// 接下来的这么多次 SpeechCancel 以传输失败结束(gRPC UNAVAILABLE),不记录调用,引擎状态不变。
    cancel_refuse_next: AtomicU64,
    /// 为真:SpeechRelease 以传输失败结束(gRPC UNAVAILABLE),不记录调用,引擎状态不变。
    release_transport_refuse: AtomicBool,
    /// 为真:SpeechRelease 记录后返回业务错误 ENGINE_UNAVAILABLE(后端可达),引擎状态不变。
    release_engine_error: AtomicBool,
    /// 为真:SpeechRelease 记录后回复里没有结果(outcome 为空)。
    release_empty: AtomicBool,
    /// 每次 SpeechAck 在释放引擎上的语音之后、答复之前等待的毫秒数(用来让确认在途)。
    ack_delay_ms: AtomicU64,
    /// SpeechAck 已经答复。
    ack_answered: AtomicBool,
    /// 为真:SpeechPoll 以传输失败结束(gRPC UNAVAILABLE),不记录调用。
    poll_transport_refuse: AtomicBool,
    /// 为真:SpeechPoll 记录后返回业务错误 ENGINE_UNAVAILABLE。
    poll_engine_error: AtomicBool,
    /// 为真:SpeechPoll 记录后回复的结果里没有状态(state 为空)。
    poll_no_state: AtomicBool,
    /// 为真:GetHealth 报告不可用(后端仍可达)。
    health_unavailable: AtomicBool,
    /// 引擎当前由哪个会话持有语音(引擎同一时间只允许一个)。
    held_by: Mutex<Option<String>>,
    /// 按顺序记录的调用:操作名和会话标识。不记文字。被拒绝的调用不记录。
    calls: Mutex<Vec<(&'static str, String)>>,
}

impl StubState {
    fn record(&self, op: &'static str, session_id: &str) {
        self.calls
            .lock()
            .expect("记录锁")
            .push((op, session_id.to_string()));
    }

    fn count(&self, op: &str) -> usize {
        self.calls
            .lock()
            .expect("记录锁")
            .iter()
            .filter(|(name, _)| *name == op)
            .count()
    }

    fn ops(&self) -> Vec<&'static str> {
        self.calls
            .lock()
            .expect("记录锁")
            .iter()
            .map(|(name, _)| *name)
            .collect()
    }

    fn held(&self) -> Option<String> {
        self.held_by.lock().expect("持有锁").clone()
    }
}

/// 语音桩。只实现语音和健康检查;拼音方法返回 UNIMPLEMENTED(这台桩只声明语音)。
struct VoiceStub(Arc<StubState>);

fn stub_error(code: ErrorCode, message: &str) -> eng::EngineError {
    eng::EngineError {
        code: code as i32,
        message: message.to_string(),
    }
}

impl VoiceStub {
    fn capabilities(&self) -> Vec<EngineCapability> {
        let mut caps = vec![EngineCapability::Speech];
        if self.0.pinyin.load(Ordering::SeqCst) {
            caps.push(EngineCapability::Pinyin);
        }
        caps
    }

    fn refusing(&self) -> Result<(), Status> {
        if self.0.refuse.load(Ordering::SeqCst) {
            return Err(Status::unavailable("测试注入:后端拒绝"));
        }
        Ok(())
    }
}

#[tonic::async_trait]
impl EngineService for VoiceStub {
    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, Status> {
        Err(Status::unimplemented("后端未声明读深能力"))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<pinshuo_proto::engine::SetVocabularyRequest>,
    ) -> Result<Response<pinshuo_proto::engine::SetVocabularyResponse>, Status> {
        Err(Status::unimplemented("后端没有声明词表能力"))
    }

    async fn get_capabilities(
        &self,
        _request: Request<eng::GetCapabilitiesRequest>,
    ) -> Result<Response<eng::GetCapabilitiesResponse>, Status> {
        self.refusing()?;
        let mut declaration = eng::GetCapabilitiesResponse::new("stub")
            .with_feature(pinshuo_proto::feature::EXCLUSIVE);
        for capability in self.capabilities() {
            declaration = declaration.with_capability(capability);
        }
        Ok(Response::new(declaration))
    }

    async fn get_health(
        &self,
        _request: Request<eng::GetHealthRequest>,
    ) -> Result<Response<eng::GetHealthResponse>, Status> {
        self.refusing()?;
        let state = if self.0.health_unavailable.load(Ordering::SeqCst) {
            EngHealthState::Unavailable
        } else {
            EngHealthState::Ready
        };
        Ok(Response::new(eng::GetHealthResponse {
            state: state as i32,
            reason: HealthReason::None as i32,
            detail: String::new(),
            resources: None,
        }))
    }

    async fn pinyin_key(
        &self,
        request: Request<eng::PinyinKeyRequest>,
    ) -> Result<Response<eng::PinyinKeyResponse>, Status> {
        if !self.0.pinyin.load(Ordering::SeqCst) {
            return Err(Status::unimplemented("语音桩不实现拼音"));
        }
        self.0
            .record("pinyin_key", &request.into_inner().session_id);
        Ok(Response::new(eng::PinyinKeyResponse {
            outcome: Some(eng::pinyin_key_response::Outcome::Result(
                eng::PinyinResult {
                    code: eng::PinyinCode::Composing as i32,
                    commit_text: String::new(),
                    preedit: "n".to_string(),
                    cursor: 1,
                    candidates: None,
                },
            )),
        }))
    }

    async fn pinyin_select(
        &self,
        _request: Request<eng::PinyinSelectRequest>,
    ) -> Result<Response<eng::PinyinSelectResponse>, Status> {
        Err(Status::unimplemented("语音桩不实现拼音"))
    }

    async fn pinyin_reset(
        &self,
        _request: Request<eng::PinyinResetRequest>,
    ) -> Result<Response<eng::PinyinResetResponse>, Status> {
        Err(Status::unimplemented("语音桩不实现拼音"))
    }

    async fn speech_press(
        &self,
        request: Request<eng::SpeechPressRequest>,
    ) -> Result<Response<eng::SpeechPressResponse>, Status> {
        self.refusing()?;
        let session_id = request.into_inner().session_id;
        self.0.record("press", &session_id);
        // 引擎先接受(或拒绝)这次按下,再等待 press_delay_ms 才回复:模拟"后端已生效,回复很慢"。
        // 慢回复使 Gateway 超时并断开连接,在途的处理函数随之被丢弃,因此接受必须在等待之前发生。
        let outcome = {
            let mut held = self.0.held_by.lock().expect("持有锁");
            match held.as_deref() {
                None => {
                    *held = Some(session_id);
                    eng_press::Outcome::Result(())
                }
                Some(owner) if owner == session_id => eng_press::Outcome::Error(stub_error(
                    ErrorCode::SessionSpeechInProgress,
                    "同一会话的语音尚未结束",
                )),
                Some(_) => eng_press::Outcome::Error(stub_error(
                    ErrorCode::EngineHeldBySpeech,
                    "引擎正被语音会话占用",
                )),
            }
        };
        let delay = self.0.press_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        Ok(Response::new(eng::SpeechPressResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_release(
        &self,
        request: Request<eng::SpeechReleaseRequest>,
    ) -> Result<Response<eng::SpeechReleaseResponse>, Status> {
        self.refusing()?;
        if self.0.release_transport_refuse.load(Ordering::SeqCst) {
            return Err(Status::unavailable("测试注入:释放的调用传输失败"));
        }
        let session_id = request.into_inner().session_id;
        self.0.record("release", &session_id);
        if self.0.release_empty.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechReleaseResponse { outcome: None }));
        }
        let outcome = if self.0.release_engine_error.load(Ordering::SeqCst) {
            eng_release::Outcome::Error(stub_error(ErrorCode::EngineUnavailable, "引擎重启中"))
        } else if self.0.held().as_deref() == Some(session_id.as_str()) {
            eng_release::Outcome::Result(())
        } else {
            eng_release::Outcome::Error(stub_error(ErrorCode::UnknownSession, "语音会话不存在"))
        };
        Ok(Response::new(eng::SpeechReleaseResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_poll(
        &self,
        request: Request<eng::SpeechPollRequest>,
    ) -> Result<Response<eng::SpeechPollResponse>, Status> {
        self.refusing()?;
        if self.0.poll_transport_refuse.load(Ordering::SeqCst) {
            return Err(Status::unavailable("测试注入:轮询的调用传输失败"));
        }
        let session_id = request.into_inner().session_id;
        self.0.record("poll", &session_id);
        if self.0.poll_empty.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechPollResponse { outcome: None }));
        }
        if self.0.poll_engine_error.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechPollResponse {
                outcome: Some(eng_poll::Outcome::Error(stub_error(
                    ErrorCode::EngineUnavailable,
                    "引擎重启中",
                ))),
            }));
        }
        if self.0.poll_no_state.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechPollResponse {
                outcome: Some(eng_poll::Outcome::Result(eng::SpeechPollResult {
                    state: None,
                })),
            }));
        }
        let outcome = if self.0.held().as_deref() != Some(session_id.as_str()) {
            eng_poll::Outcome::Error(stub_error(ErrorCode::UnknownSession, "语音会话不存在"))
        } else if self.0.pending_forever.load(Ordering::SeqCst) {
            eng_poll::Outcome::Result(eng::SpeechPollResult {
                state: Some(eng_poll_result::State::Pending(eng::SpeechPending {})),
            })
        } else if self.0.no_speech.load(Ordering::SeqCst) {
            // 引擎判定无语音并结束会话:之后会话不再持有引擎上的语音。
            *self.0.held_by.lock().expect("持有锁") = None;
            eng_poll::Outcome::Result(eng::SpeechPollResult {
                state: Some(eng_poll_result::State::NoSpeech(eng::SpeechNoSpeech {})),
            })
        } else {
            eng_poll::Outcome::Result(eng::SpeechPollResult {
                state: Some(eng_poll_result::State::FinalResult(eng::SpeechFinal {
                    text: FINAL_TEXT.to_string(),
                })),
            })
        };
        Ok(Response::new(eng::SpeechPollResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_ack(
        &self,
        request: Request<eng::SpeechAckRequest>,
    ) -> Result<Response<eng::SpeechAckResponse>, Status> {
        self.refusing()?;
        let session_id = request.into_inner().session_id;
        self.0.record("ack", &session_id);
        let outcome = {
            let mut held = self.0.held_by.lock().expect("持有锁");
            if held.as_deref() == Some(session_id.as_str()) {
                *held = None;
                eng_ack::Outcome::Result(())
            } else {
                eng_ack::Outcome::Error(stub_error(ErrorCode::UnknownSession, "语音会话不存在"))
            }
        };
        // 引擎已释放本会话之后才慢答复:用来让确认在途。
        let delay = self.0.ack_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        self.0.ack_answered.store(true, Ordering::SeqCst);
        Ok(Response::new(eng::SpeechAckResponse {
            outcome: Some(outcome),
        }))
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
        _request: Request<eng::SpeechLevelRequest>,
    ) -> Result<Response<eng::SpeechLevelResponse>, Status> {
        Err(Status::unimplemented("测试桩不提供输入电平"))
    }

    async fn speech_cancel(
        &self,
        request: Request<eng::SpeechCancelRequest>,
    ) -> Result<Response<eng::SpeechCancelResponse>, Status> {
        self.refusing()?;
        if self
            .0
            .cancel_refuse_next
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(Status::unavailable("测试注入:取消的调用传输失败"));
        }
        let session_id = request.into_inner().session_id;
        self.0.record("cancel", &session_id);
        if self.0.cancel_engine_error.load(Ordering::SeqCst) {
            return Ok(Response::new(eng::SpeechCancelResponse {
                outcome: Some(eng_cancel::Outcome::Error(stub_error(
                    ErrorCode::EngineUnavailable,
                    "引擎重启中",
                ))),
            }));
        }
        let outcome = {
            let mut held = self.0.held_by.lock().expect("持有锁");
            if held.as_deref() == Some(session_id.as_str()) {
                *held = None;
                eng_cancel::Outcome::Result(())
            } else {
                eng_cancel::Outcome::Error(stub_error(ErrorCode::UnknownSession, "语音会话不存在"))
            }
        };
        let delay = self.0.cancel_delay_ms.load(Ordering::SeqCst);
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        self.0.cancel_answered.store(true, Ordering::SeqCst);
        Ok(Response::new(eng::SpeechCancelResponse {
            outcome: Some(outcome),
        }))
    }
}

/// 一台语音桩加一个前端(只声明语音能力),语音可用后返回。
struct StubRig {
    frontend: Frontend,
    client: Client,
    stub: Option<StubServer>,
    state: Arc<StubState>,
    addr: SocketAddr,
}

async fn stub_rig(health_ms: u64, speech_final_ms: u64) -> StubRig {
    stub_rig_with(Arc::new(StubState::default()), health_ms, speech_final_ms).await
}

async fn stub_rig_with(state: Arc<StubState>, health_ms: u64, speech_final_ms: u64) -> StubRig {
    stub_rig_request(state, 300, health_ms, speech_final_ms).await
}

/// 同 [`stub_rig_with`],但可指定前端对后端的请求超时。需要比取消延迟留出更大余量时使用。
async fn stub_rig_request(
    state: Arc<StubState>,
    request_ms: u64,
    health_ms: u64,
    speech_final_ms: u64,
) -> StubRig {
    let stub = serve_voice(SocketAddr::from(([127, 0, 0, 1], 0)), state.clone()).await;
    let addr = stub.addr;
    let frontend = start_frontend(
        &[("stub", format!("tcp:{addr}"))],
        request_ms,
        health_ms,
        speech_final_ms,
    )
    .await;
    let mut client = connect(frontend.addr).await;
    wait_capability(&mut client, pb::Capability::Speech, |s| s.usable).await;
    if state.pinyin.load(Ordering::SeqCst) {
        wait_capability(&mut client, pb::Capability::Pinyin, |s| s.usable).await;
    }
    StubRig {
        frontend,
        client,
        stub: Some(stub),
        state,
        addr,
    }
}

impl StubRig {
    /// 停止语音桩(后端真的不可用);引擎状态保留在 `state` 里。
    async fn stop(&mut self) {
        let stub = self.stub.take().expect("语音桩在运行");
        stop_stub(stub).await;
    }

    /// 以同一端口、同一份状态启动语音桩。
    async fn start(&mut self) {
        self.stub = Some(serve_voice(self.addr, self.state.clone()).await);
    }

    /// 停止语音桩,再以同一端口、同一份状态重启:引擎仍记着原来的会话占用。
    async fn restart_keeping_state(&mut self) {
        self.stop().await;
        self.start().await;
    }

    /// 停止语音桩,再以同一端口重启,但引擎状态全新:桩真的丢了会话。
    async fn restart_losing_state(&mut self) {
        self.stop().await;
        self.state = Arc::new(StubState::default());
        self.start().await;
    }

    async fn finish(mut self) {
        if let Some(stub) = self.stub.take() {
            stop_stub(stub).await;
        }
        shutdown_frontend(self.frontend).await;
    }
}

// ===========================================================================
// 假后端:完整流程、合并上屏、引擎占用冲突、能力不可用与降级、静默重启
// ===========================================================================

/// 按住、松开、草稿、最终结果、结束:事件顺序精确;之后另一会话能按下,说明引擎已释放。
#[tokio::test]
async fn full_flow_emits_the_ordered_events_and_frees_the_engine() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Draft(DRAFT_1.to_string()),
            Ev::Draft(DRAFT_2.to_string()),
            Ev::Final(FINAL_TEXT.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "一段语音的事件顺序"
    );

    // 引擎已释放:另一个会话现在可以按下。
    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("段结束后引擎应已释放,另一会话可以按下");
    cancel(&mut rig.client, &b).await.expect("清理");
    rig.finish().await;
}

/// 一段语音完成后,Gateway 记下"按下到松开"和"松开到最终文字",经能力查询里的后端状态给出语音实时率(决策 0034)。
/// 统计每 5 秒才发布一次,所以最多等一个窗口。
#[tokio::test]
async fn a_finished_segment_shows_up_as_speech_traffic_in_the_backend_status() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    tokio::time::sleep(Duration::from_millis(200)).await;
    release(&mut rig.client, &a).await.expect("松开应成功");
    let _ = collect_segment(&mut events).await;

    let deadline = Instant::now() + WAIT;
    let traffic = loop {
        let backends = bounded(
            "GetCapabilities",
            rig.client.get_capabilities(GetCapabilitiesRequest {}),
        )
        .await
        .expect("GetCapabilities 应成功")
        .into_inner()
        .backends;
        // 中途的一次发布可能还没带上这一段;等到语音段数是 1。
        if let Some(traffic) = backends.iter().filter_map(|b| b.traffic.clone()).find(|t| t.speech_segments == 1) {
            break traffic;
        }
        assert!(Instant::now() < deadline, "{WAIT:?} 内后端状态没带上语音统计;最后状态 {backends:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(traffic.has_realtime_factor, "按下到松开隔了 200 毫秒,音频时长大于 0");
    // 假后端马上给出最终结果:等待远小于音频时长。
    assert!(traffic.realtime_factor_milli < 1000, "实时率 {}‰", traffic.realtime_factor_milli);
    assert!(traffic.final_wait_p50_ms < 5_000);
    assert!(traffic.has_per_key == false, "这段只有语音调用,没有拼音按键");
    rig.finish().await;
}

/// 输入电平:后端声明了就在录音期间推给前端(量化后,只推变化),松开之后不再推;
/// 其余的事件顺序与没有电平时一致。
#[tokio::test]
async fn level_events_flow_while_listening_and_stop_at_release() {
    let mut rig = rig(
        SpeechConfig {
            level: true,
            ..script()
        },
        50,
        10_000,
    )
    .await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    // 假后端按调用次数循环 0.2、0.4、0.6、0.8;等到至少看到前三个。
    let mut levels = Vec::new();
    while levels.len() < 3 {
        match next_speech_event(&mut events).await {
            Ev::Level(percent) => levels.push(percent),
            Ev::Phase(SpeechPhase::Listening) => {}
            other => panic!("录音中只应有阶段和电平事件,收到 {other:?}"),
        }
    }
    assert_eq!(levels, vec![20, 40, 60], "电平按后端给出的顺序逐个推送");

    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    // 松开后(进入识别)不再有电平事件;之前已排队的电平允许先到。
    let recognizing = segment
        .iter()
        .position(|ev| *ev == Ev::Phase(SpeechPhase::Recognizing))
        .expect("应进入识别阶段");
    assert!(
        segment[recognizing..]
            .iter()
            .all(|ev| !matches!(ev, Ev::Level(_))),
        "识别阶段不应再推电平:{segment:?}"
    );
    assert!(
        segment.contains(&Ev::Final(FINAL_TEXT.to_string())),
        "语音本身不受影响:{segment:?}"
    );
    rig.finish().await;
}

/// 无语音:推出 no_speech 然后 ENDED,不推草稿和最终结果;引擎已结束会话,另一会话可以按下。
#[tokio::test]
async fn no_speech_ends_without_a_final_result() {
    let mut rig = rig(
        SpeechConfig {
            no_speech: true,
            ..script()
        },
        50,
        10_000,
    )
    .await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::NoSpeech,
            Ev::Phase(SpeechPhase::Ended),
        ],
        "无语音:没有草稿和最终结果"
    );

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("无语音结束后引擎应已释放");
    cancel(&mut rig.client, &b).await.expect("清理");
    rig.finish().await;
}

/// 合并上屏:拼音组合非空时按住语音返回 PINYIN_COMPOSING,组合保留;选词后组合上屏为 "你"。
#[tokio::test]
async fn pinyin_composition_blocks_press_and_is_kept() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    let composing = type_letters(&mut rig.client, &a, "ni").await;
    assert_eq!(composing.code, PinyinOutcome::Composing as i32);
    assert_eq!(composing.preedit, "ni");

    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::PinyinComposing,
        PINYIN_COMPOSING_MESSAGE,
    );

    // 组合没有被丢弃:选第一个候选,整段上屏为 "你"。
    let committed = select(&mut rig.client, &a, 0).await.expect("选词应成功");
    assert_eq!(committed.code, PinyinOutcome::Committed as i32);
    assert_eq!(committed.commit_text, "你", "组合应保留到选词");
    assert!(!committed.composition_lost, "组合没有丢失");

    // 组合空了,语音可以开始。
    press(&mut rig.client, &a)
        .await
        .expect("组合为空后应可以按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 语音段进行中:拼音按键、翻页和选词返回 SPEECH_IN_PROGRESS;重置允许,且不结束语音。
/// 段结束后拼音恢复。
#[tokio::test]
async fn speech_in_progress_blocks_pinyin_keys_pages_and_selects_but_not_reset() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    assert_error(
        key(&mut rig.client, &a, letter('n')).await,
        ClientErrorCode::SpeechInProgress,
    );
    assert_error(
        page(&mut rig.client, &a, PageDirection::Next).await,
        ClientErrorCode::SpeechInProgress,
    );
    assert_error(
        select(&mut rig.client, &a, 0).await,
        ClientErrorCode::SpeechInProgress,
    );
    // 重置允许:它清空拼音组合(这里为空),语音段不受影响。
    reset(&mut rig.client, &a).await.expect("语音中重置应成功");

    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert!(
        segment.contains(&Ev::Final(FINAL_TEXT.to_string())),
        "重置不应打断语音:{segment:?}"
    );

    let after = key(&mut rig.client, &a, letter('n'))
        .await
        .expect("段结束后拼音应恢复");
    assert_eq!(after.code, PinyinOutcome::Composing as i32);
    rig.finish().await;
}

/// 同一会话内拼音与语音交替:选词上屏后按住语音,段结束后再输入拼音。
#[tokio::test]
async fn pinyin_and_speech_alternate_within_one_session() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    type_letters(&mut rig.client, &a, "ni").await;
    let committed = select(&mut rig.client, &a, 0).await.expect("选词应成功");
    assert_eq!(committed.commit_text, "你");

    press(&mut rig.client, &a).await.expect("组合为空后按下");
    release(&mut rig.client, &a).await.expect("松开");
    let segment = collect_segment(&mut events).await;
    assert!(segment.contains(&Ev::Final(FINAL_TEXT.to_string())));

    let again = key(&mut rig.client, &a, letter('h'))
        .await
        .expect("段结束后可以再次输入拼音");
    assert_eq!(again.code, PinyinOutcome::Composing as i32);
    assert_eq!(again.preedit, "h");
    rig.finish().await;
}

/// 两会话争用引擎。第一部分:A 说话时,B 的拼音和语音都返回 ENGINE_BUSY,A 的最终结果不受影响。
/// 第二部分:B 占着拼音组合时,A 的按下返回 ENGINE_BUSY,B 的组合保持完整可用。
#[tokio::test]
async fn two_sessions_contend_for_the_engine_without_touching_each_other() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let b = open(&mut rig.client, "test-frontend").await;
    let mut events_a = subscribe(&mut rig.client, &a).await;
    let _events_b = subscribe(&mut rig.client, &b).await;

    // 第一部分:A 说话时,B 争用。
    press(&mut rig.client, &a).await.expect("A 按下");
    assert_error(
        key(&mut rig.client, &b, letter('n')).await,
        ClientErrorCode::EngineBusy,
    );
    assert_speech_error(
        press(&mut rig.client, &b).await,
        ClientErrorCode::EngineBusy,
        BUSY_MESSAGE,
    );
    // B 的失败没有给 B 留下需要清理的东西:取消 B 成功。
    cancel(&mut rig.client, &b).await.expect("B 取消应成功");
    release(&mut rig.client, &a)
        .await
        .expect("A 松开应不受影响");
    let segment = collect_segment(&mut events_a).await;
    assert!(
        segment.contains(&Ev::Final(FINAL_TEXT.to_string())),
        "A 的最终结果不应被 B 的争用破坏:{segment:?}"
    );

    // 第二部分:B 占着拼音组合时,A 的按下被拒绝;B 的组合保持完整。
    type_letters(&mut rig.client, &b, "ni").await;
    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::EngineBusy,
        BUSY_MESSAGE,
    );
    let committed = select(&mut rig.client, &b, 0).await.expect("B 选词应成功");
    assert_eq!(committed.commit_text, "你", "B 的组合应保持完整");
    assert!(!committed.composition_lost, "B 没有组合被丢弃");

    // B 上屏后引擎释放,A 可以说话。
    press(&mut rig.client, &a)
        .await
        .expect("B 上屏后 A 可以按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 没有语音后端(只声明拼音):按下返回 CAPABILITY_UNAVAILABLE,拼音照常工作。
#[tokio::test]
async fn without_a_speech_backend_speech_is_unavailable_and_pinyin_still_works() {
    let mut rig = rig_with(pinyin_only(), script(), FakeHealth::Ready, 50, 10_000).await;
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| !s.usable).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    );
    let composing = key(&mut rig.client, &a, letter('n'))
        .await
        .expect("语音不可用时拼音照常");
    assert_eq!(composing.code, PinyinOutcome::Composing as i32);
    rig.finish().await;
}

/// 降级的语音后端(DEGRADED 仍然可用):完整流程照常走通。
#[tokio::test]
async fn degraded_speech_backend_still_serves_a_full_flow() {
    let mut rig = rig_with(both(), script(), FakeHealth::Degraded, 50, 10_000).await;
    let status = wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    assert_eq!(
        status.state,
        pb::ServiceState::Degraded as i32,
        "语音应报告为降级"
    );

    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a).await.expect("降级时可以按下");
    release(&mut rig.client, &a).await.expect("降级时可以松开");
    let segment = collect_segment(&mut events).await;
    assert!(segment.contains(&Ev::Final(FINAL_TEXT.to_string())));
    rig.finish().await;
}

/// 聆听中静默重启:前端不做任何调用,事件流自己告知 "语音会话已丢失" 并推出 ENDED。
/// 之后语音恢复可用。
#[tokio::test]
async fn silent_restart_while_listening_is_announced_on_the_stream_without_a_call() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    wait_event(&mut events, "LISTENING 阶段", |ev| {
        *ev == Ev::Phase(SpeechPhase::Listening)
    })
    .await;

    rig.restart_immediately(script()).await;
    // 前端不做任何调用,只等事件:语音段丢失,随后 ENDED。
    let lost = wait_event(&mut events, "语音丢失错误", |ev| {
        matches!(ev, Ev::Error(..))
    })
    .await;
    assert_eq!(
        lost,
        Ev::Error(
            ClientErrorCode::CapabilityUnavailable,
            LOST_MESSAGE.to_string()
        ),
        "聆听中丢失应告知语音会话已丢失"
    );
    wait_event(&mut events, "ENDED", |ev| {
        *ev == Ev::Phase(SpeechPhase::Ended)
    })
    .await;

    // 后端回来之后语音可以重新开始。
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("恢复后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 识别中静默重启:事件流告知丢失并推出 ENDED。丢失由识别轮询或能力快照变化发现,
/// 两者都返回 CAPABILITY_UNAVAILABLE;这里固定错误码、说明的两种可能,以及段以 ENDED 结束。
#[tokio::test]
async fn silent_restart_while_recognizing_ends_the_segment_with_an_unavailable_error() {
    let mut rig = rig(pending_forever(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    wait_event(&mut events, "RECOGNIZING 阶段", |ev| {
        *ev == Ev::Phase(SpeechPhase::Recognizing)
    })
    .await;

    rig.restart_immediately(pending_forever()).await;
    let error = wait_event(&mut events, "语音错误", |ev| {
        matches!(ev, Ev::Error(..))
    })
    .await;
    let Ev::Error(error_code, message) = error else {
        panic!("上一步已匹配 Error,这里不可达");
    };
    assert_eq!(error_code, ClientErrorCode::CapabilityUnavailable);
    assert!(
        message == LOST_MESSAGE || message == UNAVAILABLE_MESSAGE,
        "识别中丢失的说明应为丢失或不可用,实际 {message:?}"
    );
    wait_event(&mut events, "ENDED", |ev| {
        *ev == Ev::Phase(SpeechPhase::Ended)
    })
    .await;
    rig.finish().await;
}

/// 不能开始的请求:没有事件流时按下返回 INVALID_REQUEST;空闲时松开返回 NOT_IN_SPEECH。
#[tokio::test]
async fn press_without_an_event_stream_and_release_while_idle_are_rejected() {
    let mut rig = rig(script(), 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;

    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::InvalidRequest,
        NEEDS_STREAM_MESSAGE,
    );
    assert_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::NotInSpeech,
    );

    // 打开事件流后,按下即可开始,之前的拒绝没有留下状态。
    let _events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a).await.expect("开流后可以按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 引擎已接受按下、回复还在延迟中时事件流关闭:按下返回时没有接收方。段不得留在会话上,
/// 拒绝之前取消已到达引擎并答复,引擎不再持有会话;之后重新开流,按下可以开始。
#[tokio::test]
async fn event_stream_closed_during_press_releases_the_engine_before_rejecting() {
    let state = Arc::new(StubState::default());
    state.press_delay_ms.store(2_000, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 4_000, 10_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let events = subscribe(&mut rig.client, &a).await;

    let mut other = rig.client.clone();
    let session = a.clone();
    let pressing = tokio::spawn(async move { press(&mut other, &session).await });
    wait_until("引擎已接受按下", || rig.state.count("press") == 1).await;
    drop(events);

    let result = bounded("按下返回", async {
        pressing.await.expect("按下任务")
    })
    .await;
    assert_speech_error(
        result,
        ClientErrorCode::InvalidRequest,
        NEEDS_STREAM_MESSAGE,
    );
    assert_eq!(rig.state.count("cancel"), 1, "拒绝之前取消已到达引擎");
    assert_eq!(rig.state.held(), None, "拒绝之后引擎不再持有会话");

    let _events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a)
        .await
        .expect("重新开流后可以按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 语音中的拼音按键在网关被拒绝,引擎没有被询问:即使引擎声明并接受拼音,
/// 网关也按合并上屏的规则返回 SPEECH_IN_PROGRESS,且 pinyin_key 没有到达桩。
#[tokio::test]
async fn pinyin_key_during_speech_is_rejected_before_the_engine_is_asked() {
    let state = Arc::new(StubState::default());
    state.pinyin.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_with(state, 1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    assert_error(
        key(&mut rig.client, &a, letter('n')).await,
        ClientErrorCode::SpeechInProgress,
    );
    assert_eq!(
        rig.state.count("pinyin_key"),
        0,
        "语音中拼音按键不应发给引擎"
    );
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

// ===========================================================================
// 语音桩:确认、取消、超时、拒绝、关闭、静默重启的调用记录
// ===========================================================================

/// 松开后静默重启(引擎仍记着占用):松开先探测,发现连接已变,返回 "语音会话已丢失",
/// 且不把松开发给新连接。没有这个检查时,重启后的引擎仍接受松开,测试就会失败。
#[tokio::test]
async fn release_after_a_silent_restart_reports_speech_lost() {
    let mut rig = stub_rig(3_000_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    assert_eq!(rig.state.held().as_deref(), Some(a.as_str()));

    // 前端不做调用,语音桩静默重启,引擎状态保留。
    rig.restart_keeping_state().await;
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        LOST_MESSAGE,
    );
    assert_eq!(
        rig.state.count("release"),
        0,
        "连接已变时不得把松开发给新连接"
    );
    // 松开时发现连接已变:段照样结束(ENDED),收尾取消经新连接到达引擎并释放会话。
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "松开时发现连接已变,段以 ENDED 结束"
    );
    assert_eq!(rig.state.count("cancel"), 1, "收尾取消到达了重启后的语音桩");
    assert_eq!(rig.state.held(), None, "ENDED 到达时引擎已不持有会话");
    rig.finish().await;
}

/// 识别超时:松开后一直没有最终结果,推出 speech_error(超时)然后 ENDED;
/// 取消在 ENDED 之前已经到达引擎(段结束时先清理后端,再推 ENDED)。
#[tokio::test]
async fn final_timeout_emits_speech_error_then_ended_after_cancel_reached_the_engine() {
    // 请求超时取 2000 毫秒,取消的答复延迟 300 毫秒:余量 1700 毫秒,满载下也不会因超时而变成另一条路径。
    // 若收尾没有等取消答复就推出 ENDED,下面的 cancel_answered 检查会失败。
    let mut rig = stub_rig_request(Arc::new(StubState::default()), 2_000, 1_000, 300).await;
    rig.state.pending_forever.store(true, Ordering::SeqCst);
    rig.state.cancel_delay_ms.store(300, Ordering::SeqCst);
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Error(
                ClientErrorCode::CapabilityUnavailable,
                TIMEOUT_MESSAGE.to_string()
            ),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "超时的事件顺序"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "ENDED 到达时取消已经到达引擎");
    assert_eq!(rig.state.held(), None, "引擎已释放");

    // 引擎释放后再次按下可以开始。
    press(&mut rig.client, &a).await.expect("超时后引擎已释放");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 最终结果:只推一次,确认(SpeechAck)在 ENDED 之前到达引擎,随后引擎释放,不发取消。
#[tokio::test]
async fn final_result_is_acked_before_ended_and_frees_the_engine() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Final(FINAL_TEXT.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "最终结果的事件顺序"
    );
    assert_eq!(rig.state.count("ack"), 1, "最终结果只确认一次");
    // 所有结束路径都经同一个收尾,并在 ENDED 之前取消一次。确认已释放引擎,取消的答复是会话不存在,
    // 按已释放处理。最后一次调用必须是这个取消(在 ENDED 之前到达)。
    assert_eq!(
        rig.state.ops().last(),
        Some(&"cancel"),
        "ENDED 之前的最后一次调用是收尾取消"
    );
    assert_eq!(rig.state.count("cancel"), 1, "正常结束也只取消一次");
    assert_eq!(rig.state.held(), None, "确认后引擎释放");

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("确认后另一会话可以按下");
    cancel(&mut rig.client, &b).await.expect("清理");
    rig.finish().await;
}

/// 取消幂等:第一次取消结束段并释放引擎;之后的取消直接成功,不再发到引擎。
#[tokio::test]
async fn cancel_is_idempotent_and_frees_the_engine() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    cancel(&mut rig.client, &a).await.expect("第一次取消应成功");
    cancel(&mut rig.client, &a)
        .await
        .expect("第二次取消应成功(幂等)");
    assert_eq!(rig.state.count("cancel"), 1, "只向引擎取消一次");
    assert_eq!(rig.state.held(), None, "取消后引擎释放");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "取消结束段,不推草稿或最终结果"
    );

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("取消后另一会话可以按下");
    cancel(&mut rig.client, &b).await.expect("清理");
    rig.finish().await;
}

/// 关闭会话释放语音:关闭时取消到达引擎,另一会话随后可以按下。
#[tokio::test]
async fn close_session_releases_speech_on_the_engine() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    close(&mut rig.client, &a).await.expect("关闭应成功");
    let state = rig.state.clone();
    wait_until("关闭时取消到达引擎", move || {
        state.count("cancel") == 1
    })
    .await;
    assert_eq!(rig.state.held(), None, "关闭后引擎释放");

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("关闭后另一会话可以按下");
    cancel(&mut rig.client, &b).await.expect("清理");
    rig.finish().await;
}

/// 慢速按下超时:按下返回 CAPABILITY_UNAVAILABLE;但引擎已经接受了这次按下,持有这个会话。
/// 下一次按下之前,待取消先补做,然后按下成功。调用顺序必须是 press、cancel、press。
#[tokio::test]
async fn slow_press_times_out_and_the_cancel_is_sent_before_the_next_press() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let _events = subscribe(&mut rig.client, &a).await;

    rig.state.press_delay_ms.store(1_000, Ordering::SeqCst);
    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    );

    // 引擎已接受超时的那次按下(只是回复慢):它现在持有 A。
    let state = rig.state.clone();
    wait_until("延迟的按下在引擎上完成", move || {
        state.held().is_some()
    })
    .await;
    rig.state.press_delay_ms.store(0, Ordering::SeqCst);
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;

    press(&mut rig.client, &a)
        .await
        .expect("下一次按下应先补做取消,然后成功");
    // 取消的答复若因连接在这期间变化而不被信任,网关会再取消一次(见 release_on_engine),所以允许多次取消。
    // 要求:第一次按下之后全部是取消,至少一次,之后才是最后一次按下。
    let ops = rig.state.ops();
    assert!(
        ops.len() >= 3
            && ops[0] == "press"
            && ops[ops.len() - 1] == "press"
            && ops[1..ops.len() - 1].iter().all(|op| *op == "cancel"),
        "待取消必须先于下一次按下到达引擎,实际调用 {ops:?}"
    );
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 后端暂时拒绝取消:取消仍然成功(段已结束),待取消保留;后端恢复后,下一次按下之前补做取消。
#[tokio::test]
async fn refused_cancel_still_succeeds_and_is_retried_before_the_next_press() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.state.refuse.store(true, Ordering::SeqCst);
    cancel(&mut rig.client, &a)
        .await
        .expect("后端拒绝时取消仍然成功(本地段已结束)");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "取消结束段"
    );

    rig.state.refuse.store(false, Ordering::SeqCst);
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("后端恢复后下一次按下应先补做取消,然后成功");
    assert_eq!(
        rig.state.ops(),
        vec!["press", "cancel", "press"],
        "被拒绝的取消之后补做,在下一次按下之前"
    );
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

// ===========================================================================
// 收尾(G3 调优 1):ENDED 之前引擎已释放。连接变化、空回复、前端断开、后端不可用
// ===========================================================================

/// 轮询回复为空时的说明(与 speech.rs 的固定文字一致)。
const EMPTY_REPLY_MESSAGE: &str = "后端没有返回结果";

/// 静默重启,引擎保留会话:聆听中丢失由事件流的连接检查发现。收尾的取消在 ENDED 之前到达引擎并已答复,
/// 所以 ENDED 到达时引擎已不持有会话,取消恰好一次。取消的答复慢于前端的常规时间,ENDED 必须等它。
#[tokio::test]
async fn link_change_with_retained_engine_state_releases_before_ended() {
    let state = Arc::new(StubState::default());
    state.cancel_delay_ms.store(300, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 2_000, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.restart_keeping_state().await;
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.first(), Some(&Ev::Phase(SpeechPhase::Listening)));
    assert!(
        segment.contains(&Ev::Error(
            ClientErrorCode::CapabilityUnavailable,
            LOST_MESSAGE.to_string()
        )),
        "连接变化应告知语音会话已丢失,实际 {segment:?}"
    );
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "ENDED 到达时取消恰好一次");
    assert_eq!(rig.state.held(), None, "ENDED 到达时引擎已不持有会话");

    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("收尾之后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 事件泵发现连接变化结束语音段(泵的 sync_link 路径):取消的答复延迟 300 毫秒,ENDED 必须等它。
/// 识别轮询挂起,段不会由轮询先结束,因此结束者是泵或轮询的连接失败,两者都必须先取消再推 ENDED。
#[tokio::test]
async fn link_change_while_polling_releases_before_ended() {
    let state = Arc::new(StubState::default());
    state.cancel_delay_ms.store(300, Ordering::SeqCst);
    state.pending_forever.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 2_000, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Listening)
    );
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Recognizing)
    );
    rig.restart_keeping_state().await;
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert!(
        matches!(
            segment.get(segment.len() - 2),
            Some(Ev::Error(ClientErrorCode::CapabilityUnavailable, message))
                if message == LOST_MESSAGE || message == UNAVAILABLE_MESSAGE
        ),
        "连接变化应以语音能力错误结束,实际 {segment:?}"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "ENDED 到达时取消恰好一次");
    assert_eq!(rig.state.held(), None, "ENDED 到达时引擎已不持有会话");

    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("收尾之后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 无语音(桩):轮询答复 no_speech 并结束会话。前端先收到 no_speech,然后 ENDED;ENDED 之前收尾已经取消一次
/// (引擎答复会话不存在,按已释放处理),之后可以重新按下。取消的答复延迟 300 毫秒,ENDED 必须等它。
#[tokio::test]
async fn no_speech_from_the_engine_cancels_before_ended() {
    let state = Arc::new(StubState::default());
    state.no_speech.store(true, Ordering::SeqCst);
    state.cancel_delay_ms.store(300, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 2_000, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::NoSpeech,
            Ev::Phase(SpeechPhase::Ended),
        ],
        "无语音:没有草稿和最终结果"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "无语音结束时取消恰好一次");
    assert_eq!(rig.state.held(), None, "引擎已结束会话");

    press(&mut rig.client, &a)
        .await
        .expect("无语音结束后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 静默重启,桩真的丢了会话(新引擎不持有它):ENDED 仍按序到达;收尾的取消到达新引擎,
/// 答复为会话不存在,按已释放处理,之后可以重新按下。
#[tokio::test]
async fn link_change_with_lost_engine_state_still_ends_and_is_released() {
    let mut rig = stub_rig(50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.restart_losing_state().await;
    let segment = collect_segment(&mut events).await;
    assert!(
        segment.contains(&Ev::Error(
            ClientErrorCode::CapabilityUnavailable,
            LOST_MESSAGE.to_string()
        )),
        "连接变化应告知语音会话已丢失,实际 {segment:?}"
    );
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert_eq!(rig.state.count("cancel"), 1, "收尾取消到达了新引擎");
    assert_eq!(rig.state.held(), None, "新引擎不持有会话");

    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("收尾之后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 后端真的不可用(引擎状态保留,取消到不了引擎):ENDED 仍然推出,不让前端卡在语音状态;
/// 之后后端恢复,下一次语音调用之前补做取消,然后按下才成功。
/// 这是声明的选择:后端不可用时 ENDED 可能先于引擎释放。
#[tokio::test]
async fn unreachable_backend_still_ends_and_the_cancel_is_sent_before_the_next_call() {
    let mut rig = stub_rig(50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.stop().await;
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment.last(),
        Some(&Ev::Phase(SpeechPhase::Ended)),
        "后端不可用时 ENDED 仍然推出"
    );
    assert_eq!(rig.state.count("cancel"), 0, "后端不可用时取消到不了引擎");
    assert!(
        rig.state.held().is_some(),
        "引擎仍持有会话:此时 ENDED 先于释放,待取消留到下一次调用"
    );

    rig.start().await;
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("下一次按下应先补做取消,然后成功");
    assert_eq!(
        rig.state.ops(),
        vec!["press", "cancel", "press"],
        "待取消必须在下一次按下之前到达引擎"
    );
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 轮询回复为空(后端回复里没有结果):段以"后端没有返回结果"结束,收尾取消在 ENDED 之前到达引擎;
/// 之后引擎已释放,同一会话可以再按下。
#[tokio::test]
async fn empty_poll_reply_ends_the_segment_after_the_cancel_reached_the_engine() {
    let mut rig = stub_rig(1_000, 10_000).await;
    rig.state.poll_empty.store(true, Ordering::SeqCst);
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Error(ClientErrorCode::Internal, EMPTY_REPLY_MESSAGE.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "空回复的事件顺序"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "ENDED 到达时取消已经到达引擎");
    assert_eq!(rig.state.held(), None, "引擎已释放");

    rig.state.poll_empty.store(false, Ordering::SeqCst);
    press(&mut rig.client, &a)
        .await
        .expect("空回复之后引擎已释放,可以再按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 前端连接断开(不是 CloseSession):语音在引擎上被释放(取消到达引擎),另一个前端随后可以按下。
#[tokio::test]
async fn frontend_connection_drop_releases_speech() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let mut victim = connect(rig.frontend.addr).await;
    let a = open(&mut victim, "victim-frontend").await;
    let events = subscribe(&mut victim, &a).await;
    press(&mut victim, &a).await.expect("按下应成功");
    assert_eq!(
        rig.state.held().as_deref(),
        Some(a.as_str()),
        "按下后引擎持有会话"
    );

    // 断开整条连接,没有 CloseSession。
    drop(events);
    drop(victim);
    let state = rig.state.clone();
    wait_until("前端连接断开后语音在引擎上释放", move || {
        state.held().is_none() && state.count("cancel") == 1
    })
    .await;

    let b = open(&mut rig.client, "test-frontend").await;
    let _b_events = subscribe(&mut rig.client, &b).await;
    press(&mut rig.client, &b)
        .await
        .expect("断开后另一会话可以按下");
    cancel(&mut rig.client, &b).await.expect("清理");
    rig.finish().await;
}

/// 前端断开事件流(连接和会话都还在):没有接收方的语音段结束并取消,引擎释放。
/// 在重新打开事件流之前不能按下;重新打开之后可以。
#[tokio::test]
async fn event_stream_drop_while_listening_releases_speech() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let events = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a).await.expect("按下应成功");
    assert_eq!(rig.state.held().as_deref(), Some(a.as_str()));

    drop(events);
    let state = rig.state.clone();
    wait_until("事件流断开后语音在引擎上释放", move || {
        state.held().is_none() && state.count("cancel") == 1
    })
    .await;
    assert_speech_error(
        press(&mut rig.client, &a).await,
        ClientErrorCode::InvalidRequest,
        NEEDS_STREAM_MESSAGE,
    );

    let _again = subscribe(&mut rig.client, &a).await;
    press(&mut rig.client, &a)
        .await
        .expect("重新打开事件流后可以按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 后端不可用时留下的待取消,在拼音调用之前补做(不必等下一次语音调用)。
#[tokio::test]
async fn pending_cancel_is_settled_before_a_pinyin_call() {
    let state = Arc::new(StubState::default());
    state.pinyin.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_with(state, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.stop().await;
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));

    rig.start().await;
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    wait_capability(&mut rig.client, pb::Capability::Pinyin, |s| s.usable).await;
    // 桩的拼音回复只有预编辑、没有候选,网关按不完整回复拒绝它。这里只关心调用顺序:
    // 拼音按键到达引擎之前,待取消必须已经到达。
    let _ = key(&mut rig.client, &a, letter('n')).await;
    // 补做是尽力而为的(不等待后端重连):若拼音调用之前取消已到达引擎,它必须排在拼音按键之前;
    // 否则待取消仍保留,由下一次语音调用补做。两种情况下取消都不得丢失或重复。
    let ops = rig.state.ops();
    if ops.contains(&"cancel") {
        assert_eq!(
            ops,
            vec!["press", "cancel", "pinyin_key"],
            "拼音调用之前已经补做语音的取消"
        );
    } else {
        assert_eq!(
            ops,
            vec!["press", "pinyin_key"],
            "待取消保留到下一次语音调用"
        );
        cancel(&mut rig.client, &a)
            .await
            .expect("下一次语音调用补做待取消");
        assert!(rig.state.count("cancel") >= 1, "待取消最终到达引擎");
        assert_eq!(rig.state.held(), None, "引擎已释放");
    }
    rig.finish().await;
}

/// 拼音调用(它先经 `settle` 补做取消)时引擎仍拒绝取消:补做失败,待取消必须保留,
/// 之后的按下(引擎恢复)先补做取消,然后才成功。只有拼音路径的补做能让失败被错误地清除。
/// 这里用引擎的业务错误而不是传输拒绝:传输拒绝会让整个后端不可用,拼音调用就走不到补做。
#[tokio::test]
async fn refused_settle_keeps_the_pending_cancel_for_the_next_press() {
    let state = Arc::new(StubState::default());
    state.pinyin.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_with(state, 1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.state.cancel_engine_error.store(true, Ordering::SeqCst);
    cancel(&mut rig.client, &a)
        .await
        .expect("引擎拒绝取消时取消仍然成功(本地段已结束)");
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));

    // 引擎仍拒绝:拼音按键先做补做取消,失败;按键本身的结果不重要,这里只看调用顺序。
    let _ = key(&mut rig.client, &a, letter('n')).await;
    rig.state.cancel_engine_error.store(false, Ordering::SeqCst);
    press(&mut rig.client, &a)
        .await
        .expect("下一次按下应先补做取消,然后成功");
    assert_eq!(
        rig.state.ops(),
        vec!["press", "cancel", "cancel", "pinyin_key", "cancel", "press"],
        "拼音调用的补做失败之后,待取消仍保留,直到下一次按下之前成功到达引擎"
    );
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 收尾的取消在后端刚断开时发出:后端在 300 ms 后回来,取消必须等到它回来(上限 BACKEND_WAIT = 1 秒),
/// 并在 ENDED 之前释放引擎。不等待的实现在断开的瞬间放弃,取消到不了引擎。
#[tokio::test]
async fn release_waits_for_a_backend_that_comes_back_within_the_bound() {
    let mut rig = stub_rig(50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    let addr = rig.addr;
    let state = rig.state.clone();
    rig.stop().await;
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| !s.usable).await;
    // 断开之后 100 ms 才回来:收尾的取消应在这段时间里等待(等待上限之内,不会因为回来得晚而失败)。
    let restart = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        serve_voice(addr, state).await
    });
    let segment = collect_segment(&mut events).await;
    rig.stub = Some(
        bounded("重启语音桩", restart)
            .await
            .expect("重启任务不应 panic"),
    );
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert_eq!(
        rig.state.count("cancel"),
        1,
        "取消等到后端回来之后才到达引擎"
    );
    assert_eq!(rig.state.held(), None, "ENDED 到达时引擎已释放");

    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("释放之后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 连接已断开但网关还没有察觉(健康检查间隔很长):前端的取消先拿到旧的句柄,调用因传输失败而失败。
/// 收尾的释放必须在等待上限之内重试,等后端回来后把取消送到引擎;不能只因为第一次失败就放弃。
#[tokio::test]
async fn release_retries_a_cancel_that_hit_a_dropped_link() {
    let state = Arc::new(StubState::default());
    let mut rig = stub_rig_request(state, 300, 10_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    let addr = rig.addr;
    let state = rig.state.clone();
    rig.stop().await;
    // 桩立即在同一端口回来,但取消的第一次调用注入为传输失败(不记录、引擎状态不变),
    // 之后的重试到达已经在监听的新桩。不依赖固定等待时间,满载下也不会因回来得晚而超出等待上限。
    rig.state.cancel_refuse_next.store(1, Ordering::SeqCst);
    rig.stub = Some(serve_voice(addr, state).await);
    cancel(&mut rig.client, &a)
        .await
        .expect("取消成功(本地段已结束)");
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert_eq!(
        rig.state.count("cancel"),
        1,
        "取消在等待上限内重试,并到达引擎"
    );
    assert_eq!(rig.state.held(), None, "引擎已释放");
    rig.finish().await;
}

// ===========================================================================
// 收尾(G3 调优 2):释放失败的各条结束路径、过期确认、取消答复为会话不存在
// ===========================================================================

/// 在 `window` 之内不应有任何语音事件(能力状态事件不计入,但仍按序消费)。用于断言"过期的事件什么也不做"。
async fn assert_no_speech_event_within(events: &mut EventStream, window: Duration) {
    let deadline = Instant::now() + window;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        match tokio::time::timeout(left, events.stream.message()).await {
            Err(_) => return,
            Ok(message) => {
                let message = message
                    .expect("事件流不应出错")
                    .expect("事件流不应提前结束");
                events.last_seq = message.seq;
                let ev = seen(message.event.expect("事件应有内容"));
                assert_eq!(ev, Ev::Status, "过期的事件不应产生语音事件,实际 {ev:?}");
            }
        }
    }
}

/// 松开时 RPC 传输失败(调用没有得到答复,引擎可能已收到):段照样结束,RPC 报告语音不可用。
/// 结束路径必须在 ENDED 之前对引擎取消;ENDED 到达时引擎已不持有会话。
#[tokio::test]
async fn release_transport_failure_cancels_the_engine_before_ended() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.state
        .release_transport_refuse
        .store(true, Ordering::SeqCst);
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    );
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "释放失败的段以 ENDED 结束(RPC 已经告知错误)"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "收尾取消恰好一次");
    assert_eq!(rig.state.held(), None, "ENDED 到达时引擎已不持有会话");

    rig.state
        .release_transport_refuse
        .store(false, Ordering::SeqCst);
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("收尾之后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 松开时引擎返回业务错误(后端可达):段以语音不可用结束,收尾取消在 ENDED 之前到达引擎并释放会话。
#[tokio::test]
async fn release_engine_error_cancels_the_engine_before_ended() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.state.release_engine_error.store(true, Ordering::SeqCst);
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    );
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "引擎错误的段以 ENDED 结束"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "收尾取消恰好一次");
    assert_eq!(rig.state.held(), None, "ENDED 到达时引擎已不持有会话");

    rig.state
        .release_engine_error
        .store(false, Ordering::SeqCst);
    press(&mut rig.client, &a)
        .await
        .expect("收尾之后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 松开时回复为空(没有 outcome):段以"后端没有返回结果"结束,收尾取消在 ENDED 之前到达引擎。
#[tokio::test]
async fn empty_release_reply_cancels_the_engine_before_ended() {
    let mut rig = stub_rig(1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    rig.state.release_empty.store(true, Ordering::SeqCst);
    assert_speech_error(
        release(&mut rig.client, &a).await,
        ClientErrorCode::Internal,
        EMPTY_REPLY_MESSAGE,
    );
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "空回复的松开以 ENDED 结束"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "收尾取消恰好一次");
    assert_eq!(rig.state.held(), None, "ENDED 到达时引擎已不持有会话");

    rig.state.release_empty.store(false, Ordering::SeqCst);
    press(&mut rig.client, &a)
        .await
        .expect("收尾之后可以重新按下");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 最终结果已送出、确认仍在途时,取消结束了第一段;第二段随后开始。过期的确认答复到达时不得结束第二段:
/// 段的结束只针对它自己的编号(`is_current`)。第二段必须仍然可以松开并正常结束。
#[tokio::test]
async fn stale_ack_cannot_end_a_newer_segment() {
    let state = Arc::new(StubState::default());
    state.ack_delay_ms.store(300, Ordering::SeqCst);
    let mut rig = stub_rig_request(state, 2_000, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("第一段按下应成功");
    release(&mut rig.client, &a)
        .await
        .expect("第一段松开应成功");
    // 最终结果已送出,确认在途(引擎已释放会话,但答复被拖慢)。
    let state = rig.state.clone();
    wait_until("第一段的确认在途", move || state.count("ack") == 1).await;
    cancel(&mut rig.client, &a).await.expect("取消第一段应成功");
    let first = collect_segment(&mut events).await;
    assert_eq!(
        first,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Final(FINAL_TEXT.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "取消结束第一段,确认仍在途"
    );

    press(&mut rig.client, &a)
        .await
        .expect("第二段按下应成功:第一段已结束");
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Listening),
        "第二段开始"
    );
    let state = rig.state.clone();
    wait_until("过期的确认已答复", move || {
        state.ack_answered.load(Ordering::SeqCst)
    })
    .await;
    assert_no_speech_event_within(&mut events, Duration::from_millis(300)).await;

    release(&mut rig.client, &a)
        .await
        .expect("第二段松开应成功:过期的确认不得结束它");
    let second = collect_segment(&mut events).await;
    assert_eq!(
        second,
        vec![
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Final(FINAL_TEXT.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "第二段正常结束"
    );
    assert_eq!(rig.state.held(), None, "第二段结束后引擎已释放");
    rig.finish().await;
}

/// 取消的答复为会话不存在(UNKNOWN_SESSION)时视为已取消,不是拒绝:正常结束之后不留待取消标记,
/// 下一次按下之前不发出多余的取消,按下本身成功。
#[tokio::test]
async fn unknown_session_answer_to_the_cancel_leaves_no_pending_cancel() {
    // 健康检查周期取长:短周期下一次健康探测的失败会改变连接代数,使取消的答复不被信任,那是另一条路径。
    let mut rig = stub_rig(10_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    let segment = collect_segment(&mut events).await;
    assert_eq!(segment.last(), Some(&Ev::Phase(SpeechPhase::Ended)));
    assert_eq!(rig.state.count("cancel"), 1, "正常结束的收尾取消恰好一次");
    assert_eq!(rig.state.held(), None, "确认之后引擎已释放");

    press(&mut rig.client, &a).await.expect("下一次按下应成功");
    assert_eq!(
        rig.state.count("cancel"),
        1,
        "UNKNOWN_SESSION 不得留下待取消标记,按下之前不发多余的取消"
    );
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}

/// 识别中的轮询失败(传输失败、引擎错误、回复没有结果)的收尾:段以给定错误结束,
/// 收尾取消在 ENDED 之前到达引擎并释放会话。`configure` 设置桩的注入点。
async fn recognition_failure_ends_after_cancel(
    configure: fn(&StubState),
    code: ClientErrorCode,
    message: &str,
) {
    let state = Arc::new(StubState::default());
    configure(&state);
    let mut rig = stub_rig_with(state, 1_000, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a)
        .await
        .expect("松开应成功:失败发生在识别中");
    let segment = collect_segment(&mut events).await;
    assert_eq!(
        segment,
        vec![
            Ev::Phase(SpeechPhase::Listening),
            Ev::Phase(SpeechPhase::Recognizing),
            Ev::Error(code, message.to_string()),
            Ev::Phase(SpeechPhase::Ended),
        ],
        "识别中的失败以错误和 ENDED 结束"
    );
    assert!(
        rig.state.cancel_answered.load(Ordering::SeqCst),
        "ENDED 只能在取消已得到引擎答复之后推出"
    );
    assert_eq!(rig.state.count("cancel"), 1, "收尾取消恰好一次");
    assert_eq!(rig.state.held(), None, "ENDED 到达时引擎已不持有会话");
    rig.finish().await;
}

/// 识别中轮询传输失败:段以语音不可用结束,取消在 ENDED 之前到达引擎。
#[tokio::test]
async fn poll_transport_failure_cancels_the_engine_before_ended() {
    recognition_failure_ends_after_cancel(
        |s| s.poll_transport_refuse.store(true, Ordering::SeqCst),
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    )
    .await;
}

/// 识别中轮询得到引擎错误:段以语音不可用结束,取消在 ENDED 之前到达引擎。
#[tokio::test]
async fn poll_engine_error_cancels_the_engine_before_ended() {
    recognition_failure_ends_after_cancel(
        |s| s.poll_engine_error.store(true, Ordering::SeqCst),
        ClientErrorCode::CapabilityUnavailable,
        UNAVAILABLE_MESSAGE,
    )
    .await;
}

/// 识别中轮询的回复没有状态:段以"后端没有返回结果"结束,取消在 ENDED 之前到达引擎。
#[tokio::test]
async fn poll_without_a_state_cancels_the_engine_before_ended() {
    recognition_failure_ends_after_cancel(
        |s| s.poll_no_state.store(true, Ordering::SeqCst),
        ClientErrorCode::Internal,
        EMPTY_REPLY_MESSAGE,
    )
    .await;
}

/// 识别中后端变为不可用(健康检查报告不可用,连接仍在):识别轮询发现语音能力不可用,段以
/// "语音能力不可用"结束。后端不可用时取消到不了引擎,引擎仍持有会话,待取消留到后端恢复后、下一次按下之前补做。
#[tokio::test]
async fn backend_turning_unavailable_while_recognizing_ends_the_segment() {
    let state = Arc::new(StubState::default());
    state.pending_forever.store(true, Ordering::SeqCst);
    let mut rig = stub_rig_with(state, 50, 10_000).await;
    let a = open(&mut rig.client, "test-frontend").await;
    let mut events = subscribe(&mut rig.client, &a).await;

    press(&mut rig.client, &a).await.expect("按下应成功");
    release(&mut rig.client, &a).await.expect("松开应成功");
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Listening)
    );
    assert_eq!(
        next_speech_event(&mut events).await,
        Ev::Phase(SpeechPhase::Recognizing)
    );

    rig.state.health_unavailable.store(true, Ordering::SeqCst);
    let segment = collect_segment(&mut events).await;
    // 说明文字取决于识别轮询先发现,还是能力快照变化先被事件流发现(见模块说明):两者都是 CAPABILITY_UNAVAILABLE。
    assert_eq!(segment.len(), 2, "错误之后紧接 ENDED,实际 {segment:?}");
    match &segment[0] {
        Ev::Error(ClientErrorCode::CapabilityUnavailable, message)
            if message == UNAVAILABLE_MESSAGE || message == LOST_MESSAGE => {}
        other => panic!("识别中能力变为不可用:应为语音能力不可用错误,实际 {other:?}"),
    }
    assert_eq!(segment[1], Ev::Phase(SpeechPhase::Ended));
    assert_eq!(rig.state.count("cancel"), 0, "后端不可用时取消到不了引擎");
    assert!(rig.state.held().is_some(), "引擎仍持有会话,待取消留到之后");

    rig.state.health_unavailable.store(false, Ordering::SeqCst);
    wait_capability(&mut rig.client, pb::Capability::Speech, |s| s.usable).await;
    press(&mut rig.client, &a)
        .await
        .expect("后端恢复后下一次按下应先补做取消,然后成功");
    assert_eq!(rig.state.count("cancel"), 1, "待取消在下一次按下之前补做");
    cancel(&mut rig.client, &a).await.expect("清理");
    rig.finish().await;
}
