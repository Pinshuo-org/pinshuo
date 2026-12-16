//! Gateway 后端登记、能力发现、健康与降级的测试:`cargo test -p pinshuo-gateway --test backends`。
//!
//! 后端是进程内真的 gRPC 服务。大部分用 pinshuo-backend-fake 的库 API;协议版本不兼容和
//! 慢调用的场景用本文件里的最小桩(实现同一份 EngineService),因为假后端不能改协议版本。
//! 所有等待都有上限(见 `wait_for`、`wait_until`、`shutdown_fake`、`start_gateway_timed`),
//! 断言都写了具体取值,任何偏离都会失败。

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;
use common::reserve_port;

use pinshuo_backend_fake::{
    start as start_fake, FakeConfig, FakeError, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen,
};
use pinshuo_gateway::{
    BackendAddress, BackendHandle, CallError, Capability, CapabilityStatus, ConfigError, Gateway,
    GatewayConfig, GatewayError, Hosting, ListenAddress, Location, ServiceState, Snapshot, StatusReason,
    DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_HEALTH_INTERVAL_MS, DEFAULT_REQUEST_TIMEOUT_MS,
    DEFAULT_RETRY_INITIAL_MS, DEFAULT_RETRY_MAX_MS,
};
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::pinyin_key_response;
use pinshuo_proto::engine::{
    GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse, HealthReason, HealthState, KeyEvent, PinyinCode,
    PinyinKeyRequest, PinyinKeyResponse, PinyinResetRequest, PinyinResetResponse,
    PinyinSelectRequest, PinyinSelectResponse, SpeechAckRequest, SpeechAckResponse,
    SpeechCancelRequest, SpeechCancelResponse, SpeechPollRequest, SpeechPollResponse,
    SpeechPressRequest, SpeechPressResponse, SpeechReleaseRequest, SpeechReleaseResponse,
};
use pinshuo_proto::{Capability as EngineCapability, ENGINE_PROTOCOL_MAJOR};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, Semaphore};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;
use tonic::{Request, Response, Status};

/// 每个等待的上限。超过即失败,不会无限等待。
const WAIT: Duration = Duration::from_secs(10);

/// 单次请求超时(毫秒)。假后端的延迟要明显大于它,才能触发超时。
const REQUEST_TIMEOUT_MS: u64 = 300;

/// 测试用的调节参数:健康检查间隔和重连等待。
#[derive(Clone, Copy)]
struct Timing {
    health_interval_ms: u64,
    retry_initial_ms: u64,
    /// 请求超时(毫秒),同时用作连接超时。
    request_timeout_ms: u64,
}

const FAST: Timing = Timing {
    health_interval_ms: 50,
    retry_initial_ms: 50,
    request_timeout_ms: REQUEST_TIMEOUT_MS,
};

// ---------------------------------------------------------------------------
// 配置与启动辅助
// ---------------------------------------------------------------------------

fn config_text(backends: &[(&str, String)], timing: Timing) -> String {
    let mut text = String::from("[gateway]\nlisten = \"unix:/run/pinshuo-test/gateway.sock\"\nvocabulary_dir = \"off\"\n");
    for (id, address) in backends {
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"{address}\"\n\
             request_timeout_ms = {}\nconnect_timeout_ms = {}\n\
             health_interval_ms = {}\nretry_initial_ms = {}\nretry_max_ms = {}\n",
            timing.request_timeout_ms,
            timing.request_timeout_ms,
            timing.health_interval_ms,
            timing.retry_initial_ms,
            timing.retry_initial_ms.max(200),
        ));
    }
    text
}

fn gateway_config(backends: &[(&str, String)], timing: Timing) -> GatewayConfig {
    GatewayConfig::from_toml_str(&config_text(backends, timing)).expect("测试配置应有效")
}

async fn start_gateway(backends: &[(&str, String)]) -> Gateway {
    start_gateway_timed(backends, FAST).await
}

async fn start_gateway_timed(backends: &[(&str, String)], timing: Timing) -> Gateway {
    // 启动会等每个后端的第一次尝试结束,这里也设上限,超时直接失败。
    tokio::time::timeout(WAIT, Gateway::start(gateway_config(backends, timing)))
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内 Gateway 未完成启动"))
        .expect("Gateway 应能启动")
}

fn tcp_addr(port: u16) -> String {
    format!("tcp:127.0.0.1:{port}")
}

/// 等待快照满足条件,最多 `WAIT`。超时直接失败并打印最后状态。
async fn wait_for(gateway: &Gateway, what: &str, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let mut updates = gateway.subscribe();
    let deadline = Instant::now() + WAIT;
    loop {
        let current = updates.borrow_and_update().clone();
        if ready(&current) {
            return current;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, updates.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => panic!("状态通道已关闭,等待失败:{what}"),
            Err(_) => panic!("{WAIT:?} 内未满足:{what};最后状态 {current:?}"),
        }
    }
}

/// 同 [`call_bounded`],并告诉调用统计这次调用承载的单位数(拼音按键是 1)。
async fn call_bounded_units<T, F>(handle: &BackendHandle, units: u32, request: F) -> Result<T, CallError>
where
    F: Future<Output = Result<T, Status>>,
{
    tokio::time::timeout(WAIT, handle.call_units(units, request))
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内调用未返回:请求超时机制可能已失效"))
}

/// 经句柄调用后端,整个过程最多 `WAIT`。调用本身已有请求超时;这里再加一层测试上限,
/// 即使超时机制失效,测试也会失败,而不是挂起。
async fn call_bounded<T, F>(handle: &BackendHandle, request: F) -> Result<T, CallError>
where
    F: Future<Output = Result<T, Status>>,
{
    tokio::time::timeout(WAIT, handle.call(request))
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内调用未返回:请求超时机制可能已失效"))
}

fn status_of(snapshot: &Snapshot, capability: Capability) -> &CapabilityStatus {
    snapshot.capability(capability).expect("快照应包含每种能力")
}

fn key_request(virtual_key: u32) -> PinyinKeyRequest {
    PinyinKeyRequest {
        session_id: "gateway-test".to_string(),
        key: Some(KeyEvent {
            virtual_key,
            modifiers: None,
        }),
        candidate_page_size: 0,
        more_keys: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// 假后端辅助
// ---------------------------------------------------------------------------

/// 关闭假后端并等待它的任务结束,最多 `WAIT`。超时或关闭出错都直接失败,并说明是哪一个后端。
async fn shutdown_fake(fake: FakeServer, what: &str) {
    match tokio::time::timeout(WAIT, fake.shutdown()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => panic!("关闭{what}失败:{error:?}"),
        Err(_) => panic!("{WAIT:?} 内未能关闭{what}:假后端的任务没有结束"),
    }
}

/// 启动假后端,最多 `WAIT`。绑定端口应当立即完成,这里只是保证不会无限等待。
async fn start_fake_bounded(listen: FakeListen, config: FakeConfig) -> FakeServer {
    tokio::time::timeout(WAIT, start_fake(listen, config))
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未能启动假后端"))
        .expect("启动假后端")
}

fn fake_config(capabilities: &[EngineCapability], health: FakeHealth) -> FakeConfig {
    FakeConfig {
        capabilities: capabilities.to_vec(),
        health: HealthConfig {
            state: health,
            detail: "测试注入".to_string(),
        },
        ..FakeConfig::default()
    }
}

fn slow_fake_config(capabilities: &[EngineCapability], delay: Duration) -> FakeConfig {
    FakeConfig {
        faults: Faults {
            delay,
            ..Faults::default()
        },
        ..fake_config(capabilities, FakeHealth::Ready)
    }
}

/// 在回环 TCP 的指定端口启动假后端。
///
/// 只用于同端口重启:上一个假后端释放端口后,在这里重新绑定同一端口。释放与重新绑定之间,同一测试进程里
/// 的其他连接或服务可能恰好占用该端口,此时绑定返回 `AddrInUse`。这种瞬时冲突在 `WAIT` 上限内重试,
/// 只重试这一种错误;其他错误、超时都直接失败。首次启动不走这里:端口由系统分配(见 `start_fake_any_port`)。
async fn start_fake_tcp(port: u16, config: FakeConfig) -> FakeServer {
    let deadline = Instant::now() + WAIT;
    loop {
        let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], port)));
        let started = tokio::time::timeout(WAIT, start_fake(listen, config.clone()))
            .await
            .unwrap_or_else(|_| panic!("{WAIT:?} 内未能启动假后端"));
        match started {
            Ok(server) => return server,
            Err(FakeError::Io(error))
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("启动假后端: {error:?}"),
        }
    }
}

/// 在回环 TCP 的任意端口启动假后端,返回服务和它的端口。端口由系统分配,不先取后绑。
async fn start_fake_any_port(config: FakeConfig) -> (FakeServer, u16) {
    let server = start_fake_bounded(
        FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        config,
    )
    .await;
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    (server, addr.port())
}

/// 在回环 TCP 的任意端口启动假后端,返回它的地址(给 Gateway 登记用)。
async fn start_fake_any(config: FakeConfig) -> (FakeServer, String) {
    let server = start_fake_bounded(
        FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        config,
    )
    .await;
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    (server, tcp_addr(addr.port()))
}

// ---------------------------------------------------------------------------
// 最小桩:协议版本或响应时间需要超出假后端能力时使用
// ---------------------------------------------------------------------------

/// 测试在运行时控制桩的健康响应,并统计它收到的能力发现和健康检查次数。
///
/// 假后端的健康状态在启动时固定,不能运行时切换,所以切换健康状态用这个桩。
/// 它不产生调用失败:只改变 GetHealth 的返回值,传输始终是通的。
#[derive(Clone)]
struct StubControl {
    health: Arc<Mutex<GetHealthResponse>>,
    capability_calls: Arc<AtomicU64>,
    health_calls: Arc<AtomicU64>,
    /// 为真时,下一次健康检查停在闸门前,直到测试放行。只作用于下一次。
    hold_next: Arc<AtomicBool>,
    /// 已有一次健康检查停在闸门前。
    held: Arc<AtomicBool>,
    /// 闸门:没有许可时停在闸门前的健康检查不返回。
    gate: Arc<Semaphore>,
    /// 为真时,下一次健康检查返回 UNAVAILABLE。只作用于下一次。
    fail_next: Arc<AtomicBool>,
}

impl StubControl {
    /// 初始为就绪。
    fn ready() -> Self {
        Self {
            health: Arc::new(Mutex::new(health_response(
                HealthState::Ready,
                HealthReason::None,
                "",
            ))),
            capability_calls: Arc::new(AtomicU64::new(0)),
            health_calls: Arc::new(AtomicU64::new(0)),
            hold_next: Arc::new(AtomicBool::new(false)),
            held: Arc::new(AtomicBool::new(false)),
            gate: Arc::new(Semaphore::new(0)),
            fail_next: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 之后的每次健康检查都返回这个状态。
    fn set_health(&self, state: HealthState, reason: HealthReason, detail: &str) {
        *self.health.lock().expect("桩的健康状态锁") = health_response(state, reason, detail);
    }

    /// 下一次健康检查停在闸门前,直到 `release_held_health`。
    fn hold_next_health(&self) {
        self.hold_next.store(true, Ordering::SeqCst);
    }

    /// 已有一次健康检查停在闸门前。
    fn held_health(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// 放行停在闸门前的健康检查。
    fn release_held_health(&self) {
        self.gate.add_permits(1);
    }

    /// 下一次健康检查返回 UNAVAILABLE(只一次)。
    fn fail_next_health(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }

    fn capability_calls(&self) -> u64 {
        self.capability_calls.load(Ordering::SeqCst)
    }

    fn health_calls(&self) -> u64 {
        self.health_calls.load(Ordering::SeqCst)
    }
}

fn health_response(state: HealthState, reason: HealthReason, detail: &str) -> GetHealthResponse {
    GetHealthResponse {
        state: state as i32,
        reason: reason as i32,
        detail: detail.to_string(),
        resources: None,
    }
}

/// 只实现能力发现、健康检查和拼音按键。其余 RPC 返回 UNIMPLEMENTED。
struct StubEngine {
    /// 声明里的协议主版本。
    protocol_version: u32,
    capabilities: Vec<EngineCapability>,
    /// 额外写进声明的注解(键,值):测试不认识的特性、修订号和厂商扩展。
    extra_annotations: Vec<(&'static str, &'static str)>,
    pinyin_delay: Duration,
    control: StubControl,
}

/// 声明拼音、协议版本正确、就绪的桩。
fn stub_with(control: StubControl) -> StubEngine {
    StubEngine {
        protocol_version: ENGINE_PROTOCOL_MAJOR,
        capabilities: vec![EngineCapability::Pinyin],
        extra_annotations: Vec::new(),
        pinyin_delay: Duration::ZERO,
        control,
    }
}

#[tonic::async_trait]
impl EngineService for StubEngine {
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
        _request: Request<GetCapabilitiesRequest>,
    ) -> Result<Response<GetCapabilitiesResponse>, Status> {
        self.control.capability_calls.fetch_add(1, Ordering::SeqCst);
        let mut declaration = GetCapabilitiesResponse::new("stub")
            .with_feature(pinshuo_proto::feature::EXCLUSIVE);
        declaration.protocol.as_mut().expect("new() 带协议版本").major = self.protocol_version;
        for capability in &self.capabilities {
            declaration = declaration.with_capability(*capability);
        }
        for (key, value) in &self.extra_annotations {
            declaration = declaration.with_annotation(key, *value);
        }
        Ok(Response::new(declaration))
    }

    async fn get_health(
        &self,
        _request: Request<GetHealthRequest>,
    ) -> Result<Response<GetHealthResponse>, Status> {
        self.control.health_calls.fetch_add(1, Ordering::SeqCst);
        if self.control.hold_next.swap(false, Ordering::SeqCst) {
            self.control.held.store(true, Ordering::SeqCst);
            // 由测试放行;许可只用一次。
            let permit = self.control.gate.acquire().await.expect("闸门不应被关闭");
            permit.forget();
        }
        if self.control.fail_next.swap(false, Ordering::SeqCst) {
            return Err(Status::unavailable("测试注入:健康检查失败"));
        }
        let current = self.control.health.lock().expect("桩的健康状态锁").clone();
        Ok(Response::new(current))
    }

    async fn pinyin_key(
        &self,
        _request: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        tokio::time::sleep(self.pinyin_delay).await;
        Ok(Response::new(PinyinKeyResponse { outcome: None }))
    }

    async fn pinyin_select(
        &self,
        _request: Request<PinyinSelectRequest>,
    ) -> Result<Response<PinyinSelectResponse>, Status> {
        Err(Status::unimplemented("桩只实现拼音按键"))
    }

    async fn pinyin_reset(
        &self,
        _request: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        Err(Status::unimplemented("桩只实现拼音按键"))
    }

    async fn speech_press(
        &self,
        _request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        Err(Status::unimplemented("桩只实现拼音按键"))
    }

    async fn speech_release(
        &self,
        _request: Request<SpeechReleaseRequest>,
    ) -> Result<Response<SpeechReleaseResponse>, Status> {
        Err(Status::unimplemented("桩只实现拼音按键"))
    }

    async fn speech_poll(
        &self,
        _request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, Status> {
        Err(Status::unimplemented("桩只实现拼音按键"))
    }

    async fn speech_ack(
        &self,
        _request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, Status> {
        Err(Status::unimplemented("桩只实现拼音按键"))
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
    ) -> Result<Response<pinshuo_proto::engine::SpeechLevelResponse>, Status> {
        Err(Status::unimplemented("测试桩不提供输入电平"))
    }

    async fn speech_cancel(
        &self,
        _request: Request<SpeechCancelRequest>,
    ) -> Result<Response<SpeechCancelResponse>, Status> {
        Err(Status::unimplemented("桩只实现拼音按键"))
    }
}

/// 在回环 TCP 的任意端口启动桩,返回它的地址。
async fn serve_stub(stub: StubEngine) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("绑定桩端口");
    let port = listener.local_addr().expect("桩端口地址").port();
    tokio::spawn(async move {
        let incoming = TcpListenerStream::new(listener);
        let _ = Server::builder()
            .add_service(EngineServiceServer::new(stub))
            .serve_with_incoming(incoming)
            .await;
    });
    tcp_addr(port)
}

/// 可以关闭、也可以在同一端口重新启动的桩服务。
struct RunningStub {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl RunningStub {
    /// 请求关闭并等待结束(有上限)。关闭后端口可以被再次使用。
    async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        tokio::time::timeout(WAIT, self.task)
            .await
            .expect("桩服务应在上限内关闭")
            .expect("桩服务任务不应 panic");
    }
}

/// 在回环 TCP 的任意端口启动桩,返回运行句柄和端口。监听器直接交给服务,端口不会被释放再绑定。
async fn serve_stub_any(stub: StubEngine) -> (RunningStub, u16) {
    let listener = tokio::time::timeout(WAIT, TcpListener::bind("127.0.0.1:0"))
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未能绑定桩端口"))
        .expect("绑定桩端口");
    let port = listener.local_addr().expect("桩端口地址").port();
    (spawn_stub(listener, stub), port)
}

/// 在回环 TCP 的指定端口启动桩(同端口重启)。上一个桩释放端口到这里重新绑定之间,同一进程的其他连接
/// 可能恰好占用该端口(AddrInUse):只在 `WAIT` 上限内重试这一种错误;其他错误与超时直接失败。
async fn serve_stub_on(port: u16, stub: StubEngine) -> RunningStub {
    let deadline = Instant::now() + WAIT;
    let listener = loop {
        let bound = tokio::time::timeout(WAIT, TcpListener::bind(("127.0.0.1", port)))
            .await
            .unwrap_or_else(|_| panic!("{WAIT:?} 内未能绑定桩端口"));
        match bound {
            Ok(listener) => break listener,
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("绑定桩端口:{error}"),
        }
    };
    spawn_stub(listener, stub)
}

/// 把已绑定的监听器交给桩服务,返回运行句柄。
fn spawn_stub(listener: TcpListener, stub: StubEngine) -> RunningStub {
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let incoming = TcpListenerStream::new(listener);
        let _ = Server::builder()
            .add_service(EngineServiceServer::new(stub))
            .serve_with_incoming_shutdown(incoming, async {
                let _ = stopped.await;
            })
            .await;
    });
    RunningStub {
        stop: Some(stop),
        task,
    }
}

// ---------------------------------------------------------------------------
// 配置解析
// ---------------------------------------------------------------------------

#[test]
fn example_config_parses_and_lists_every_tuning_key() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/gateway.example.toml");
    let text = std::fs::read_to_string(&path).expect("deploy/gateway.example.toml 应存在");
    let config = GatewayConfig::load(&path).expect("示例配置应能解析并通过校验");

    assert_eq!(
        config.gateway.listen,
        ListenAddress::Unix("/run/pinshuo/gateway.sock".into())
    );
    assert_eq!(config.backend.len(), 1);
    let backend = &config.backend[0];
    assert_eq!(backend.id, "doubao");
    assert_eq!(
        backend.address,
        BackendAddress::Tcp {
            host: "pinshuo-backend-doubao".to_string(),
            port: 50051,
        }
    );
    // 示例里写出的调节值就是代码里的默认值。
    assert_eq!(backend.request_timeout_ms, DEFAULT_REQUEST_TIMEOUT_MS);
    assert_eq!(backend.connect_timeout_ms, DEFAULT_CONNECT_TIMEOUT_MS);
    assert_eq!(backend.health_interval_ms, DEFAULT_HEALTH_INTERVAL_MS);
    assert_eq!(backend.retry_initial_ms, DEFAULT_RETRY_INITIAL_MS);
    assert_eq!(backend.retry_max_ms, DEFAULT_RETRY_MAX_MS);

    // 每个调节项都要在示例里以未注释的形式出现,方便查看和修改。
    for key in [
        "request_timeout_ms",
        "connect_timeout_ms",
        "health_interval_ms",
        "retry_initial_ms",
        "retry_max_ms",
    ] {
        let prefix = format!("{key} = ");
        assert!(
            text.lines()
                .any(|line| line.trim_start().starts_with(&prefix)),
            "示例配置缺少未注释的 {key}"
        );
    }
}

#[test]
fn the_compose_config_declares_every_backend_as_a_local_container() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/gateway.toml");
    let config = GatewayConfig::load(&path).expect("deploy/gateway.toml 应能解析并通过校验");
    assert!(!config.backend.is_empty());
    for backend in &config.backend {
        assert_eq!(backend.hosting(), Hosting::Container, "后端 {} 应声明为容器", backend.id);
        assert_eq!(backend.location(), Location::Local, "后端 {} 的 unix 地址应推为本地", backend.id);
    }
}

#[test]
fn defaults_apply_when_tuning_keys_are_omitted() {
    let text = "[gateway]\nlisten = \"unix:/run/pinshuo/gateway.sock\"\n\
                [[backend]]\nid = \"fake\"\naddress = \"tcp:127.0.0.1:50051\"\n";
    let config = GatewayConfig::from_toml_str(text).expect("只写必填项应能通过");
    let backend = &config.backend[0];
    assert_eq!(backend.request_timeout_ms, 500);
    assert_eq!(backend.connect_timeout_ms, 1000);
    assert_eq!(backend.health_interval_ms, 1000);
    assert_eq!(backend.retry_initial_ms, 200);
    assert_eq!(backend.retry_max_ms, 5000);
    assert_eq!(
        config.gateway.listen,
        ListenAddress::Unix("/run/pinshuo/gateway.sock".into())
    );
}

#[test]
fn hosting_and_location_are_declared_or_inferred_from_the_address() {
    let gw = "[gateway]\nlisten = \"unix:/run/pinshuo-test/gateway.sock\"\n";
    let load = |backend: &str| {
        GatewayConfig::from_toml_str(&format!("{gw}[[backend]]\nid = \"a\"\n{backend}"))
            .expect("配置应有效")
            .backend
            .remove(0)
    };
    // 什么都不写:托管方式未知;unix 套接字推为本地。
    let bare = load("address = \"unix:/run/pinshuo/a.sock\"\n");
    assert_eq!((bare.hosting(), bare.location()), (Hosting::Unknown, Location::Local));
    // 回环 tcp 和 localhost 推为本地。
    assert_eq!(load("address = \"tcp:127.0.0.1:1\"\n").location(), Location::Local);
    assert_eq!(load("address = \"tcp:[::1]:1\"\n").location(), Location::Local);
    assert_eq!(load("address = \"tcp:localhost:1\"\n").location(), Location::Local);
    // 容器服务名和局域网地址:不猜。
    assert_eq!(load("address = \"tcp:pinshuo-backend-doubao:50051\"\n").location(), Location::Unknown);
    assert_eq!(load("address = \"tcp:192.168.1.5:50051\"\n").location(), Location::Unknown);
    // 声明优先于推断。
    let declared = load("address = \"tcp:pinshuo-backend-doubao:50051\"\nhosting = \"container\"\nlocation = \"local\"\n");
    assert_eq!((declared.hosting(), declared.location()), (Hosting::Container, Location::Local));
    let remote = load("address = \"tcp:asr.example.com:50051\"\nhosting = \"process\"\nlocation = \"remote\"\n");
    assert_eq!((remote.hosting(), remote.location()), (Hosting::Process, Location::Remote));

    // 不合法的写法都报明确的错。
    for (backend, expected) in [
        ("address = \"tcp:h:1\"\nhosting = \"vm\"\n", "vm"),
        ("address = \"tcp:h:1\"\nhosting = \"unknown\"\n", "unknown"),
        ("address = \"tcp:h:1\"\nlocation = \"cloud\"\n", "cloud"),
        ("address = \"unix:/run/pinshuo/a.sock\"\nlocation = \"remote\"\n", "backend[0].location"),
        ("address = \"tcp:127.0.0.1:1\"\nlocation = \"remote\"\n", "backend[0].location"),
    ] {
        let text = format!("{gw}[[backend]]\nid = \"a\"\n{backend}");
        match GatewayConfig::from_toml_str(&text) {
            Ok(_) => panic!("应当报错(期望包含 {expected:?}):\n{text}"),
            Err(err) => assert!(err.to_string().contains(expected), "错误信息应包含 {expected:?},实际:{err}"),
        }
    }
}

#[test]
fn invalid_configs_fail_with_explicit_errors() {
    let gw = "[gateway]\nlisten = \"unix:/run/pinshuo-test/gateway.sock\"\n";
    let backend = "[[backend]]\nid = \"a\"\naddress = \"tcp:127.0.0.1:50051\"\n";
    let cases: Vec<(String, &str)> = vec![
        // 缺 [gateway] 表
        (backend.to_string(), "gateway"),
        // 缺 listen
        ("[gateway]\n".to_string(), "listen"),
        // 监听地址:unix 必须是绝对路径
        (
            format!("[gateway]\nlisten = \"unix:run/gw.sock\"\n{backend}"),
            "绝对路径",
        ),
        // 监听地址:只允许回环
        (
            format!("[gateway]\nlisten = \"tcp:0.0.0.0:50050\"\n{backend}"),
            "回环",
        ),
        // 监听地址:不认识的写法
        (
            format!("[gateway]\nlisten = \"http://127.0.0.1:50050\"\n{backend}"),
            "监听地址无效",
        ),
        // 后端地址:不认识的传输
        (
            format!("{gw}[[backend]]\nid = \"a\"\naddress = \"udp:127.0.0.1:1\"\n"),
            "后端地址无效",
        ),
        // 后端地址:tcp 缺端口
        (
            format!("{gw}[[backend]]\nid = \"a\"\naddress = \"tcp:localhost\"\n"),
            "后端地址无效",
        ),
        // 后端地址:端口为 0
        (
            format!("{gw}[[backend]]\nid = \"a\"\naddress = \"tcp:127.0.0.1:0\"\n"),
            "后端端口不能为 0",
        ),
        // 后端缺 address
        (format!("{gw}[[backend]]\nid = \"a\"\n"), "address"),
        // 后端 id 重复
        (format!("{gw}{backend}{backend}"), "后端 id 重复"),
        // 后端 id 为空
        (
            format!("{gw}[[backend]]\nid = \"\"\naddress = \"tcp:127.0.0.1:50051\"\n"),
            "backend[0].id",
        ),
        // 后端 id 含空格
        (
            format!("{gw}[[backend]]\nid = \"a b\"\naddress = \"tcp:127.0.0.1:50051\"\n"),
            "backend[0].id",
        ),
        // 没有后端
        (gw.to_string(), "至少要登记一个后端"),
        // 超时为 0
        (
            format!("{gw}{backend}request_timeout_ms = 0\n"),
            "request_timeout_ms",
        ),
        // 超过上限
        (
            format!("{gw}{backend}health_interval_ms = 3600001\n"),
            "health_interval_ms",
        ),
        // 拼错的字段名不被忽略
        (
            format!("{gw}{backend}requst_timeout_ms = 100\n"),
            "requst_timeout_ms",
        ),
        // 重试下限大于上限
        (
            format!("{gw}{backend}retry_initial_ms = 500\nretry_max_ms = 100\n"),
            "retry_initial_ms",
        ),
    ];

    for (text, expected) in &cases {
        match GatewayConfig::from_toml_str(text) {
            Ok(_) => panic!("应当报错(期望包含 {expected:?}),但配置通过了校验:\n{text}"),
            Err(err) => assert!(
                err.to_string().contains(expected),
                "错误信息应包含 {expected:?},实际:{err}\n配置:\n{text}"
            ),
        }
    }
}

#[test]
fn missing_config_file_is_a_read_error() {
    match GatewayConfig::load(Path::new("/nonexistent-pinshuo-test/gateway.toml")) {
        Ok(_) => panic!("不存在的配置文件不应通过"),
        Err(err) => assert!(
            matches!(err, ConfigError::Read { .. }),
            "应为读取错误,实际:{err}"
        ),
    }
}

// ---------------------------------------------------------------------------
// 能力发现与路由
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_backend_declaring_two_capabilities_routes_both() {
    let (_fake, address) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", address)]).await;

    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.state, ServiceState::Available, "{capability}");
        assert_eq!(status.reason, StatusReason::None, "{capability}");
        assert_eq!(status.route.as_deref(), Some("doubao"), "{capability}");
        assert!(status.usable(), "{capability}");
    }

    let backend = snapshot.backend("doubao").expect("登记表里应有 doubao");
    assert!(backend.connected);
    assert_eq!(backend.engine_id.as_deref(), Some("fake"));
    assert_eq!(backend.protocol_version, Some(ENGINE_PROTOCOL_MAJOR));
    assert_eq!(
        backend.capabilities,
        vec![Capability::Pinyin, Capability::Speech]
    );
    // 声明保留在登记表里,供 G2、G3 使用。
    assert_eq!(backend.engine_exclusive, Some(true));

    for capability in [Capability::Pinyin, Capability::Speech] {
        let handle = gateway
            .backend_for(capability)
            .unwrap_or_else(|e| panic!("{capability} 应取得句柄:{e}"));
        assert_eq!(handle.id(), "doubao");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_backends_each_declaring_one_capability_route_separately() {
    let (_pinyin, pinyin_address) =
        start_fake_any(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    let (_speech, speech_address) =
        start_fake_any(fake_config(&[EngineCapability::Speech], FakeHealth::Ready)).await;
    let gateway = start_gateway(&[
        ("pinyin-engine", pinyin_address),
        ("speech-engine", speech_address),
    ])
    .await;

    let snapshot = gateway.snapshot();
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    let speech = status_of(&snapshot, Capability::Speech);
    assert_eq!(pinyin.state, ServiceState::Available);
    assert_eq!(pinyin.route.as_deref(), Some("pinyin-engine"));
    assert_eq!(speech.state, ServiceState::Available);
    assert_eq!(speech.route.as_deref(), Some("speech-engine"));

    // 句柄真的指向对应的后端:经它发一次拼音按键,得到组词中的回复。
    let handle = gateway.backend_for(Capability::Pinyin).expect("拼音应可用");
    assert_eq!(handle.id(), "pinyin-engine");
    let mut client = handle.client();
    let reply = call_bounded(&handle, client.pinyin_key(key_request(0x4E)))
        .await
        .expect("拼音按键应返回")
        .into_inner();
    match reply.outcome {
        Some(pinyin_key_response::Outcome::Result(result)) => {
            assert_eq!(result.code, PinyinCode::Composing as i32);
        }
        other => panic!("拼音按键应返回结果,实际:{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_rejects_two_backends_declaring_the_same_capability() {
    let (_first, first) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    let (_second, second) =
        start_fake_any(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;

    // 启动会等每个后端的第一次尝试结束;这里设测试侧上限,启动挂起时失败而不是无限等待。
    let started = tokio::time::timeout(
        WAIT,
        Gateway::start(gateway_config(&[("alpha", first), ("beta", second)], FAST)),
    )
    .await
    .unwrap_or_else(|_| panic!("{WAIT:?} 内 Gateway 未完成启动(两个后端声明同一能力的场景)"));
    match started {
        Ok(_) => panic!("两个后端都声明拼音,启动应报冲突,不能静默选一个"),
        Err(GatewayError::Conflict {
            capability,
            backends,
        }) => {
            assert_eq!(capability, Capability::Pinyin);
            assert!(
                backends.contains("alpha") && backends.contains("beta"),
                "冲突信息应列出两个后端:{backends}"
            );
        }
        Err(other) => panic!("应为冲突错误,实际:{other}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backend_declaring_a_newer_protocol_is_unavailable_with_reason() {
    let address = serve_stub(StubEngine {
        protocol_version: ENGINE_PROTOCOL_MAJOR + 1,
        capabilities: vec![EngineCapability::Pinyin],
        extra_annotations: Vec::new(),
        pinyin_delay: Duration::ZERO,
        control: StubControl::ready(),
    })
    .await;
    // 不兼容不阻止启动:只把该后端标为不可用并说明原因。
    let gateway = start_gateway(&[("future", address)]).await;

    let snapshot = gateway.snapshot();
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::ProtocolMismatch);
    assert!(
        pinyin.detail.contains("主版本 2"),
        "原因应写出后端的协议主版本:{}",
        pinyin.detail
    );
    assert_eq!(pinyin.route, None);

    let backend = snapshot.backend("future").expect("登记表里应有 future");
    assert!(!backend.connected);
    assert_eq!(backend.protocol_version, Some(ENGINE_PROTOCOL_MAJOR + 1));
    assert!(matches!(
        gateway.backend_for(Capability::Pinyin),
        Err(GatewayError::Unavailable { .. })
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_features_revisions_and_vendor_annotations_are_ignored() {
    let address = serve_stub(StubEngine {
        extra_annotations: vec![
            // 项目保留域名下没登记的特性、认识的特性但修订号不认识、厂商自己的扩展、没有前缀的键。
            ("feature.pinshuo.dev/telepathy", "1"),
            ("feature.pinshuo.dev/candidate-depth", "99"),
            ("vendor.example.com/tuning", "fast"),
            ("no-prefix", "x"),
        ],
        ..stub_with(StubControl::ready())
    })
    .await;
    let gateway = start_gateway(&[("lenient", address)]).await;

    let snapshot = gateway.snapshot();
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Available, "{}", pinyin.detail);
    assert!(gateway.backend_for(Capability::Pinyin).is_ok());

    let backend = snapshot.backend("lenient").expect("登记表里应有 lenient");
    assert!(backend.connected);
    assert_eq!(backend.protocol_version, Some(ENGINE_PROTOCOL_MAJOR));
    assert_eq!(backend.capabilities, vec![Capability::Pinyin]);
    // 声明原样保留在登记表里,包括 Gateway 不认识的键,供排查用。
    assert_eq!(backend.annotations.get("vendor.example.com/tuning").map(String::as_str), Some("fast"));
    assert_eq!(backend.annotations.get("feature.pinshuo.dev/candidate-depth").map(String::as_str), Some("99"));
    assert!(backend.annotations.contains_key("no-prefix"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_registry_keeps_the_declared_version_labels_and_features() {
    let (_fake, address) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", address)]).await;

    let snapshot = gateway.snapshot();
    let backend = snapshot.backend("doubao").expect("登记表里应有 doubao");
    assert!(backend.engine_version.as_deref().is_some_and(|v| !v.is_empty()), "后端的版本应记下来");
    assert_eq!(backend.protocol_minor, Some(pinshuo_proto::ENGINE_PROTOCOL_MINOR));
    assert_eq!(backend.labels.get("pinshuo.dev/kind").map(String::as_str), Some("fake"));
    assert_eq!(backend.annotations.get("feature.pinshuo.dev/pinyin").map(String::as_str), Some("1"));
    assert_eq!(backend.annotations.get("feature.pinshuo.dev/exclusive").map(String::as_str), Some("1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resource_usage_reaches_the_client_status_only_when_declared() {
    const MIB: u64 = 1024 * 1024;
    let declared = FakeConfig {
        resource_usage: Some(pinshuo_backend_fake::FakeResources {
            memory_bytes: 64 * MIB + 12_345,
            memory_limit_bytes: 512 * MIB,
            pids: 4,
            disk_bytes: 8 * MIB,
        }),
        ..fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)
    };
    let (_with, with_address) = start_fake_any(declared).await;
    let (_without, without_address) =
        start_fake_any(fake_config(&[EngineCapability::Speech], FakeHealth::Ready)).await;
    let gateway = start_gateway(&[("with", with_address), ("without", without_address)]).await;

    // 第一次健康检查(50 毫秒一次)之后才有读数;内存按 1 MiB 取整,CPU 要等一个窗口,先不要求。
    let snapshot = wait_for(&gateway, "声明了 resource-usage 的后端带上资源占用", |snapshot| {
        snapshot.backend("with").is_some_and(|b| b.resources.is_some())
    })
    .await;
    let resources = snapshot.backend("with").unwrap().resources.clone().unwrap();
    assert_eq!(resources.memory_bytes, Some(64 * MIB), "内存取整到 MiB");
    assert_eq!(resources.memory_limit_bytes, 512 * MIB);
    assert_eq!(resources.pids, 4);
    assert_eq!(resources.disk_bytes, Some(8 * MIB));
    assert_eq!(resources.cpu_percent, None, "刚连上还没有足够的窗口折算 CPU");

    let proto = snapshot.backend("with").unwrap().to_client_proto();
    let sent = proto.resources.expect("客户端协议带 resources");
    assert!(sent.has_memory && sent.has_disk && !sent.has_cpu);
    assert_eq!((sent.memory_bytes, sent.disk_bytes), (64 * MIB, 8 * MIB));

    // 没声明特性的后端不带,哪怕健康检查里有字段也被忽略。
    let without = snapshot.backend("without").unwrap();
    assert!(without.resources.is_none());
    assert!(without.to_client_proto().resources.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn call_traffic_is_measured_by_the_gateway_and_reaches_the_client_status() {
    let (_fake, address) =
        start_fake_any(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    let (_idle, idle_address) =
        start_fake_any(fake_config(&[EngineCapability::Speech], FakeHealth::Ready)).await;
    let gateway = start_gateway(&[("busy", address), ("idle", idle_address)]).await;

    // 还没有调用时没有统计:不报 0,不占位。
    let snapshot = gateway.snapshot();
    assert!(snapshot.backend("busy").unwrap().traffic.is_none());

    let handle = gateway.backend_for(Capability::Pinyin).expect("拼音应可用");
    for _ in 0..6 {
        let mut client = handle.client();
        call_bounded_units(&handle, 1, client.pinyin_key(key_request(0x4E)))
            .await
            .expect("拼音按键应返回");
    }

    // 统计每 5 秒才发布一次,等带齐 6 次调用的那次发布(中途的发布可能只有一部分)。后端不用声明任何特性:数据是 Gateway 自己量的。
    let snapshot = wait_for(&gateway, "有调用的后端带上调用统计", |snapshot| {
        snapshot.backend("busy").is_some_and(|b| b.traffic.as_ref().is_some_and(|t| t.total == 6))
    })
    .await;
    let traffic = snapshot.backend("busy").unwrap().traffic.clone().unwrap();
    assert_eq!((traffic.requests, traffic.errors, traffic.timeouts, traffic.abandoned), (6, 0, 0, 0));
    assert_eq!(traffic.total, 6);
    assert_eq!(traffic.in_flight, 0);
    assert!(traffic.rate_tenths > 0, "6 次调用应折算出大于 0 的吞吐");
    assert!(traffic.latency_ms.is_some_and(|(p50, p95)| p50 <= p95));
    assert!(traffic.per_key_micros.is_some(), "经 call_units 发的拼音按键应折算出每键耗时");
    assert_eq!(traffic.speech_segments, 0);

    let sent = snapshot.backend("busy").unwrap().to_client_proto().traffic.expect("客户端协议带 traffic");
    assert_eq!((sent.requests, sent.total_requests), (6, 6));
    assert!(sent.has_latency && sent.latency_p50_ms <= sent.latency_p95_ms);

    // 没被调用过的后端不带。
    let idle = snapshot.backend("idle").unwrap();
    assert!(idle.traffic.is_none() && idle.to_client_proto().traffic.is_none());
}

// ---------------------------------------------------------------------------
// 健康与降级
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_health_is_reflected_in_both_capabilities() {
    let (_fake, address) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Unavailable,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", address)]).await;

    let snapshot = wait_for(
        &gateway,
        "健康为不可用时两种能力都不可用",
        |s| {
            s.capabilities
                .iter()
                .all(|c| c.state == ServiceState::Unavailable)
        },
    )
    .await;
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.reason, StatusReason::Failed, "{capability}");
        assert!(
            status.detail.contains("测试注入"),
            "{capability}:{}",
            status.detail
        );
        assert!(!status.usable());
    }
    // 传输是通的,只是引擎报告不可用:句柄取不到。
    assert!(snapshot.backend("doubao").expect("有 doubao").connected);
    assert!(matches!(
        gateway.backend_for(Capability::Speech),
        Err(GatewayError::Unavailable { .. })
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn degraded_health_keeps_the_capability_usable() {
    let (_fake, address) = start_fake_any(fake_config(
        &[EngineCapability::Pinyin],
        FakeHealth::Degraded,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", address)]).await;

    let snapshot = wait_for(&gateway, "拼音降级", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Degraded
    })
    .await;
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.reason, StatusReason::SlowResponse);
    assert!(pinyin.usable(), "降级仍然可用");
    assert!(gateway.backend_for(Capability::Pinyin).is_ok());
}

// ---------------------------------------------------------------------------
// 超时
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_with_a_slow_backend_times_out_and_still_starts() {
    let (_slow, address) = start_fake_any(slow_fake_config(
        &[EngineCapability::Pinyin],
        Duration::from_millis(1500),
    ))
    .await;

    let started = Instant::now();
    let gateway = start_gateway(&[("slow", address)]).await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "启动不能因为后端慢而无限等待:用时 {:?}",
        started.elapsed()
    );

    let snapshot = gateway.snapshot();
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::Timeout);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_backend_after_restart_times_out_mid_session() {
    let (fast, port) =
        start_fake_any_port(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    let gateway = start_gateway(&[("doubao", tcp_addr(port))]).await;
    wait_for(&gateway, "首次可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;

    shutdown_fake(fast, "快的假后端").await;
    // 同一端口换成响应超过超时的后端:之后每次请求都超时,不能无限等。
    let slow = start_fake_tcp(
        port,
        slow_fake_config(&[EngineCapability::Pinyin], Duration::from_millis(1500)),
    )
    .await;

    let snapshot = wait_for(&gateway, "慢后端导致超时", |s| {
        status_of(s, Capability::Pinyin).reason == StatusReason::Timeout
    })
    .await;
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
    shutdown_fake(slow, "慢的假后端").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timed_out_call_marks_the_capability_unavailable() {
    let address = serve_stub(StubEngine {
        protocol_version: ENGINE_PROTOCOL_MAJOR,
        capabilities: vec![EngineCapability::Pinyin],
        extra_annotations: Vec::new(),
        pinyin_delay: Duration::from_secs(2),
        control: StubControl::ready(),
    })
    .await;
    // 重连等待设得足够长:调用超时后,能力应保持不可用,而不是立刻重连回到可用。
    let gateway = start_gateway_timed(
        &[("stub", address)],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 1500,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );

    let handle = gateway.backend_for(Capability::Pinyin).expect("拼音应可用");
    let mut client = handle.client();
    let started = Instant::now();
    let result = call_bounded(&handle, client.pinyin_key(key_request(0x4E))).await;
    assert!(
        matches!(result, Err(CallError::Timeout { .. })),
        "慢调用应超时,实际:{result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "超时应在配置的时限附近返回,不等后端的 2 秒:用时 {:?}",
        started.elapsed()
    );

    let pinyin = gateway.capability(Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::Timeout);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
}

// ---------------------------------------------------------------------------
// 故障注入与断开
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failure_after_n_calls_marks_unavailable_and_stays_up() {
    // 计数针对所有 RPC:第 1 次 GetCapabilities、第 2 次启动时的 GetHealth 和第 3 次的周期检查正常,
    // 之后每次返回 UNAVAILABLE。健康检查间隔放长,保证启动后的第一次观察是正常的。
    let config = FakeConfig {
        faults: Faults {
            fail_after_calls: Some(3),
            ..Faults::default()
        },
        ..fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        )
    };
    let (_fake, address) = start_fake_any(config).await;
    let gateway = start_gateway_timed(
        &[("flaky", address)],
        Timing {
            health_interval_ms: 300,
            retry_initial_ms: 50,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available,
        "前 3 次调用正常,启动后应可用"
    );

    let snapshot = wait_for(&gateway, "第 4 次调用失败后不可用", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Unavailable)
    })
    .await;
    for capability in [Capability::Pinyin, Capability::Speech] {
        assert_eq!(
            status_of(&snapshot, capability).reason,
            StatusReason::Unreachable,
            "{capability}"
        );
    }
    // 之后的重连都会失败,状态保持不可用,Gateway 不崩溃。
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Unavailable
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_marks_unavailable_and_recovers_when_backend_returns() {
    let (first, port) = start_fake_any_port(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    let gateway = start_gateway(&[("doubao", tcp_addr(port))]).await;
    wait_for(&gateway, "首次可用", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;

    shutdown_fake(first, "假后端(模拟断开)").await;
    let down = wait_for(&gateway, "断开后两种能力不可用", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Unavailable)
    })
    .await;
    for capability in [Capability::Pinyin, Capability::Speech] {
        assert_eq!(
            status_of(&down, capability).reason,
            StatusReason::Unreachable,
            "{capability}"
        );
    }
    assert!(!down.backend("doubao").expect("有 doubao").connected);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());

    // 后端回到同一地址:Gateway 自动重连、重新发现能力,回到可用。
    let second = start_fake_tcp(
        port,
        fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        ),
    )
    .await;
    let back = wait_for(&gateway, "后端恢复后两种能力可用", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;
    assert_eq!(
        status_of(&back, Capability::Pinyin).route.as_deref(),
        Some("doubao")
    );

    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("恢复后拼音应取得句柄");
    let mut client = handle.client();
    let reply = call_bounded(&handle, client.pinyin_key(key_request(0x4E)))
        .await
        .expect("恢复后的调用应成功")
        .into_inner();
    assert!(reply.outcome.is_some(), "恢复后应得到拼音回复");
    shutdown_fake(second, "恢复后的假后端").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backend_absent_at_startup_still_starts_and_recovers() {
    // 启动时没有任何人监听该端口:端口只预留(绑定、不监听),连接被拒绝。
    let reserved = reserve_port();
    let port = reserved.port();
    let gateway = start_gateway(&[("late", tcp_addr(port))]).await;

    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.state, ServiceState::Unavailable, "{capability}");
        assert_eq!(status.reason, StatusReason::Unreachable, "{capability}");
        assert!(!status.usable());
    }
    assert!(!snapshot.backend("late").expect("有 late").connected);

    // 后端上线后自动恢复。
    let port = reserved.release();
    let fake = start_fake_tcp(
        port,
        fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        ),
    )
    .await;
    wait_for(&gateway, "后端上线后两种能力可用", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;
    assert!(gateway.backend_for(Capability::Speech).is_ok());
    shutdown_fake(fake, "假后端").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conflict_appearing_at_runtime_blocks_both_backends() {
    let (_alpha, alpha) =
        start_fake_any(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    // 启动时 beta 不在线(端口只预留、不监听),所以没有冲突,alpha 正常路由。
    let beta_reserved = reserve_port();
    let beta_port = beta_reserved.port();
    let gateway = start_gateway(&[("alpha", alpha), ("beta", tcp_addr(beta_port))]).await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin)
            .route
            .as_deref(),
        Some("alpha")
    );

    // beta 上线后也声明拼音:两者都不路由,不静默选一个。
    let beta_port = beta_reserved.release();
    let beta = start_fake_tcp(
        beta_port,
        fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready),
    )
    .await;
    let snapshot = wait_for(&gateway, "运行中出现拼音冲突", |s| {
        status_of(s, Capability::Pinyin).reason == StatusReason::Conflict
    })
    .await;
    let pinyin = status_of(&snapshot, Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.route, None);
    assert!(pinyin.detail.contains("alpha") && pinyin.detail.contains("beta"));
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
    shutdown_fake(beta, "beta").await;
}

// ---------------------------------------------------------------------------
// 传输
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unix_socket_backend_is_discovered() {
    let dir = tempfile::tempdir().expect("创建临时目录");
    let socket = dir.path().join("fake.sock");
    let server = start_fake_bounded(
        FakeListen::Unix(socket.clone()),
        fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        ),
    )
    .await;

    let gateway = start_gateway(&[("sensevoice", format!("unix:{}", socket.display()))]).await;
    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.state, ServiceState::Available, "{capability}");
        assert_eq!(status.route.as_deref(), Some("sensevoice"), "{capability}");
    }
    shutdown_fake(server, "unix socket 假后端").await;
}

// ---------------------------------------------------------------------------
// 运行中的健康变化、调用时的传输错误、句柄的连接代数
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_health_changes_move_the_capability_state_with_reasons() {
    // 健康状态在运行时切换:周期检查应在上限内把能力状态带着原因变化;不产生任何调用失败。
    let control = StubControl::ready();
    let address = serve_stub(stub_with(control.clone())).await;
    let gateway = start_gateway(&[("stub", address)]).await;
    wait_for(&gateway, "初始为可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;

    control.set_health(
        HealthState::Degraded,
        HealthReason::SlowResponse,
        "测试注入:降级",
    );
    let degraded = wait_for(&gateway, "周期检查后变为降级", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Degraded
    })
    .await;
    let pinyin = status_of(&degraded, Capability::Pinyin);
    assert_eq!(pinyin.reason, StatusReason::SlowResponse);
    assert!(pinyin.detail.contains("测试注入:降级"), "{}", pinyin.detail);
    assert!(pinyin.usable(), "降级仍然可用");
    assert!(gateway.backend_for(Capability::Pinyin).is_ok());

    control.set_health(
        HealthState::Unavailable,
        HealthReason::Failed,
        "测试注入:不可用",
    );
    let down = wait_for(&gateway, "周期检查后变为不可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Unavailable
    })
    .await;
    let pinyin = status_of(&down, Capability::Pinyin);
    assert_eq!(pinyin.reason, StatusReason::Failed);
    assert!(
        pinyin.detail.contains("测试注入:不可用"),
        "{}",
        pinyin.detail
    );
    assert!(!pinyin.usable());
    assert!(
        down.backend("stub").expect("有 stub").connected,
        "健康变化不等于断开:传输仍然是通的"
    );
    assert!(gateway.backend_for(Capability::Pinyin).is_err());

    control.set_health(HealthState::Ready, HealthReason::None, "");
    let back = wait_for(&gateway, "切回就绪后恢复可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;
    assert_eq!(
        status_of(&back, Capability::Pinyin).reason,
        StatusReason::None
    );
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("恢复后拼音应取得句柄");
    let mut client = handle.client();
    call_bounded(&handle, client.pinyin_key(key_request(0x4E)))
        .await
        .expect("恢复后的调用应成功");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_error_on_a_call_marks_unreachable_at_once() {
    let (fake, port) =
        start_fake_any_port(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    // 周期检查间隔放到 60 秒:状态变化只能来自句柄调用本身,不是周期检查先发现的。
    let gateway = start_gateway_timed(
        &[("doubao", tcp_addr(port))],
        Timing {
            health_interval_ms: 60_000,
            retry_initial_ms: 50,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );

    let handle = gateway.backend_for(Capability::Pinyin).expect("拼音应可用");
    let mut client = handle.client();
    shutdown_fake(fake, "假后端(句柄调用前断开)").await;

    let result = call_bounded(&handle, client.pinyin_key(key_request(0x4E))).await;
    assert!(
        matches!(
            result,
            Err(CallError::Status { ref backend, code: tonic::Code::Unavailable }) if backend == "doubao"
        ),
        "传输错误应返回 Status(UNAVAILABLE),实际:{result:?}"
    );

    // 调用返回时能力已经不可用,原因是不可达,不需要等周期检查。
    let pinyin = gateway.capability(Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::Unreachable);
    assert!(gateway.backend_for(Capability::Pinyin).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_handle_failure_does_not_touch_the_reconnected_backend() {
    let (first, port) = start_fake_any_port(fake_config(
        &[EngineCapability::Pinyin, EngineCapability::Speech],
        FakeHealth::Ready,
    ))
    .await;
    // 重连等待设为 1 秒:在旧句柄制造失败之后,如果错误地标记了新连接,状态会保持不可用,被断言捕获。
    let gateway = start_gateway_timed(
        &[("doubao", tcp_addr(port))],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 1000,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    wait_for(&gateway, "首次全部可用", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;
    // 第一代连接上创建的句柄。
    let stale = gateway
        .backend_for(Capability::Pinyin)
        .expect("拼音应取得第一代句柄");

    shutdown_fake(first, "第一代假后端").await;
    wait_for(&gateway, "断开后全部不可用", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Unavailable)
    })
    .await;
    let second = start_fake_tcp(
        port,
        fake_config(
            &[EngineCapability::Pinyin, EngineCapability::Speech],
            FakeHealth::Ready,
        ),
    )
    .await;
    wait_for(&gateway, "重连后全部可用(第二代连接)", |s| {
        s.capabilities
            .iter()
            .all(|c| c.state == ServiceState::Available)
    })
    .await;

    // 旧句柄在第二代连接上制造一次传输失败。它只属于第一代,不能把第二代标为不可用。
    let result = call_bounded(&stale, async {
        Err::<(), Status>(Status::unavailable("测试注入:旧句柄的传输失败"))
    })
    .await;
    assert!(
        matches!(result, Err(CallError::Status { .. })),
        "旧句柄的调用应返回错误,实际:{result:?}"
    );

    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = status_of(&snapshot, capability);
        assert_eq!(status.state, ServiceState::Available, "{capability}");
        assert_eq!(status.reason, StatusReason::None, "{capability}");
        assert_eq!(status.route.as_deref(), Some("doubao"), "{capability}");
    }
    assert!(snapshot.backend("doubao").expect("有 doubao").connected);

    // 等一小段时间(超过多次健康检查间隔),新连接仍然可用,新句柄能正常调用。
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("新连接上应能取得句柄");
    let mut client = handle.client();
    call_bounded(&handle, client.pinyin_key(key_request(0x4E)))
        .await
        .expect("新连接上的调用应成功");
    shutdown_fake(second, "第二代假后端").await;
}

/// 异步等待条件成立,最多 `WAIT`。
async fn wait_until(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "{WAIT:?} 内未满足:{what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failure_reported_during_an_inflight_health_check_leaves_no_wake_behind() {
    // 健康检查进行中,旧句柄报告一次传输失败;这次健康检查随后失败,监控循环退出。
    // 这一路径留下的唤醒信号不能让下一次连接的健康检查立刻退出,否则会多出一次重连。
    //
    // 时序不靠睡眠:进行中的健康检查停在测试控制的闸门前,由测试放行。请求超时设为 5 秒,
    // 远大于测试中间各步的耗时,所以闸门不会因为超时而提前结束。
    let control = StubControl::ready();
    let (first, port) = serve_stub_any(stub_with(control.clone())).await;
    let gateway = start_gateway_timed(
        &[("stub", tcp_addr(port))],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 200,
            request_timeout_ms: 5000,
        },
    )
    .await;
    wait_for(&gateway, "首次可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("拼音应取得句柄");

    // 下一次健康检查停在闸门前。等它真的到达闸门后,再从句柄报告传输失败。
    control.hold_next_health();
    wait_until("健康检查已停在闸门前", || control.held_health()).await;
    let result = call_bounded(&handle, async {
        Err::<(), Status>(Status::unavailable("测试注入:健康检查进行中的句柄"))
    })
    .await;
    assert!(
        matches!(result, Err(CallError::Status { .. })),
        "句柄调用应返回错误,实际:{result:?}"
    );
    let pinyin = gateway.capability(Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(pinyin.reason, StatusReason::Unreachable);

    // 放行:进行中的健康检查返回失败,监控循环退出,之后重连(第二代连接)。
    control.fail_next_health();
    control.release_held_health();
    wait_until("第二代连接已发现能力", || {
        control.capability_calls() >= 2
    })
    .await;
    wait_for(&gateway, "重连后可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;

    // 第二代连接的健康检查应持续进行。若残留的唤醒让它再重连一次,能力发现次数会超过 2。
    let health_before = control.health_calls();
    wait_until("第二代连接的健康检查持续进行", || {
        control.health_calls() >= health_before + 3
    })
    .await;
    assert_eq!(
        control.capability_calls(),
        2,
        "残留的唤醒不应让新连接再重连一次"
    );
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );
    first.stop().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_failure_during_an_outage_does_not_disturb_the_next_connection() {
    // 断开期间,旧句柄再报一次失败。这次失败不应在下一次连接上留下唤醒信号,
    // 否则新连接的健康检查会立刻退出、再重连一次。
    let first_control = StubControl::ready();
    let (first, port) = serve_stub_any(stub_with(first_control)).await;
    let gateway = start_gateway_timed(
        &[("stub", tcp_addr(port))],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 200,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    wait_for(&gateway, "首次可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("拼音应取得句柄");

    first.stop().await;
    wait_for(&gateway, "断开后不可达", |s| {
        status_of(s, Capability::Pinyin).reason == StatusReason::Unreachable
    })
    .await;
    let _ = call_bounded(&handle, async {
        Err::<(), Status>(Status::unavailable("测试注入:断开期间的旧句柄"))
    })
    .await;

    let second_control = StubControl::ready();
    let second = serve_stub_on(port, stub_with(second_control.clone())).await;
    wait_for(&gateway, "后端上线后可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;

    // 超过多次重连等待(200 毫秒)。若残留唤醒,同一连接只会被发现两次。
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(
        second_control.capability_calls(),
        1,
        "同一条连接不应因为残留的唤醒而被重新发现"
    );
    assert!(
        second_control.health_calls() >= 3,
        "健康检查应持续进行,实际 {} 次",
        second_control.health_calls()
    );
    assert_eq!(
        status_of(&gateway.snapshot(), Capability::Pinyin).state,
        ServiceState::Available
    );
    second.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnected_handle_timeout_keeps_the_unreachable_reason() {
    // 断开之后,旧句柄的调用超时:超时不能把断开的原因从"不可达"改写成"超时"。
    let (fake, port) =
        start_fake_any_port(fake_config(&[EngineCapability::Pinyin], FakeHealth::Ready)).await;
    // 重连等待设为 1 秒:断开期间不会很快重连,状态停在断开时记录的原因上。
    let gateway = start_gateway_timed(
        &[("doubao", tcp_addr(port))],
        Timing {
            health_interval_ms: 50,
            retry_initial_ms: 1000,
            request_timeout_ms: REQUEST_TIMEOUT_MS,
        },
    )
    .await;
    wait_for(&gateway, "首次可用", |s| {
        status_of(s, Capability::Pinyin).state == ServiceState::Available
    })
    .await;
    let handle = gateway
        .backend_for(Capability::Pinyin)
        .expect("拼音应取得句柄");

    shutdown_fake(fake, "假后端(模拟断开)").await;
    wait_for(&gateway, "断开后不可达", |s| {
        status_of(s, Capability::Pinyin).reason == StatusReason::Unreachable
    })
    .await;

    // 旧句柄的请求永不返回,只会超时。
    let result = call_bounded(&handle, std::future::pending::<Result<(), Status>>()).await;
    assert!(
        matches!(result, Err(CallError::Timeout { .. })),
        "旧句柄的请求应超时,实际:{result:?}"
    );
    let pinyin = gateway.capability(Capability::Pinyin);
    assert_eq!(pinyin.state, ServiceState::Unavailable);
    assert_eq!(
        pinyin.reason,
        StatusReason::Unreachable,
        "断开期间的超时不能改写断开原因"
    );
}
