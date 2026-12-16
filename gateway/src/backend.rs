//! 单个后端的连接、能力发现、健康检查和重连。每个后端一个后台任务。
//!
//! 每一步都有超时:连接、GetCapabilities、GetHealth 超时即视为失败,不无限等待。
//! 失败后按退避时间重连,直到后端恢复;恢复后重新发现能力并回到可用。

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{
    set_vocabulary_response, GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest,
    GetHealthResponse, HealthReason, HealthState, ResourceUsage, SetVocabularyRequest,
};
use pinshuo_proto::{feature, Level, ENGINE_PROTOCOL_MAJOR};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{oneshot, Notify};
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Code, Response, Status};
use tower::service_fn;

use crate::config::{BackendAddress, BackendConfig};
use crate::gateway::Inner;
use crate::resources::ResourceSampler;
use crate::route::{Declaration, Observed};
use crate::status::{Capability, ServiceState, StatusReason};
use crate::traffic::TrafficSampler;

/// 一次失败的原因和说明。说明不含识别文字或拼音内容。
#[derive(Debug, Clone)]
pub(crate) struct Failure {
    pub reason: StatusReason,
    pub detail: String,
}

impl Failure {
    pub(crate) fn new(reason: StatusReason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }

    pub(crate) fn timeout(limit: Duration) -> Self {
        Self::new(
            StatusReason::Timeout,
            format!("请求超过 {} 毫秒未返回", limit.as_millis()),
        )
    }

    /// 把 gRPC 状态转成失败。只记录状态码,不记录后端返回的文字。
    pub(crate) fn from_status(status: &Status) -> Self {
        match status.code() {
            Code::DeadlineExceeded => {
                Self::new(StatusReason::Timeout, "后端返回 DEADLINE_EXCEEDED")
            }
            code if is_transport_code(code) => Self::new(
                StatusReason::Unreachable,
                format!("后端连接中断(gRPC {code:?})"),
            ),
            code => Self::new(StatusReason::Failed, format!("后端返回错误(gRPC {code:?})")),
        }
    }
}

/// 这些状态码表示传输层失败:需要断开并重连。
pub(crate) fn is_transport_code(code: Code) -> bool {
    matches!(
        code,
        Code::Unavailable | Code::Unknown | Code::Cancelled | Code::DeadlineExceeded
    )
}

/// 发现并健康检查都通过后得到的结果。
pub(crate) struct Established {
    pub client: EngineServiceClient<Channel>,
    pub declaration: Declaration,
    pub health: Observed,
}

/// 后端任务主循环。`ready` 在第一次尝试结束时发出(成功或失败),Gateway 启动时等它。
pub(crate) async fn supervise(inner: Arc<Inner>, index: usize, ready: oneshot::Sender<()>) {
    let config = inner.config(index);
    let epoch = inner.epoch_counter(index);
    let mut ready = Some(ready);
    let mut backoff = Backoff::new(config.retry_initial(), config.retry_max());
    loop {
        match establish(&config, &epoch).await {
            Ok(established) if established.declaration.compatible() => {
                backoff.reset();
                log_declaration(&config.id, &established.declaration);
                let client = established.client.clone();
                let supports_vocabulary = established.declaration.supports_vocabulary;
                let supports_resource_usage = established.declaration.supports_resource_usage;
                let wake = inner.set_connected(
                    index,
                    established.client,
                    established.declaration,
                    established.health,
                );
                signal(&mut ready);
                // 健康检查循环:返回时已经记录了断开的原因。
                monitor(&inner, index, &config, client, &wake, supports_vocabulary, supports_resource_usage).await;
            }
            Ok(established) => {
                // 协议版本不兼容:记录声明和原因,不路由,稍后再试(后端可能被升级)。
                let detail = format!(
                    "后端 {} 使用引擎协议主版本 {},Gateway 只支持主版本 {}",
                    established.declaration.engine_id,
                    established.declaration.protocol_version,
                    ENGINE_PROTOCOL_MAJOR
                );
                inner.set_incompatible(index, established.declaration, detail);
            }
            Err(failure) => inner.set_down(index, failure),
        }
        signal(&mut ready);
        tokio::time::sleep(backoff.next_delay()).await;
    }
}

/// 连上后在日志里记下后端的声明:引擎、版本、协议、标签、特性,以及声明里不合规范或可疑的地方。
/// 只有标识、版本和键,没有识别文字和输入内容。Gateway 对声明宽松,有问题只记录,不拒绝后端。
fn log_declaration(id: &str, declaration: &Declaration) {
    let labels = join_pairs(declaration.labels.iter(), "=");
    let features = declaration
        .annotations
        .iter()
        .filter_map(|(key, value)| {
            key.strip_prefix("feature.pinshuo.dev/")
                .map(|name| format!("{name}={value}"))
        })
        .collect::<Vec<_>>()
        .join(",");
    eprintln!(
        "后端 {id} 已连接:引擎 {},版本 {},协议 {}.{},标签 [{labels}],特性 [{features}]",
        declaration.engine_id,
        if declaration.engine_version.is_empty() {
            "未报告"
        } else {
            &declaration.engine_version
        },
        declaration.protocol_version,
        declaration.protocol_minor,
    );
    for issue in declaration.issues() {
        let level = match issue.level {
            Level::Error => "不合规",
            Level::Warn => "可疑",
        };
        match &issue.key {
            Some(key) => eprintln!("后端 {id} 的声明{level}:{key}:{}", issue.message),
            None => eprintln!("后端 {id} 的声明{level}:{}", issue.message),
        }
    }
}

fn join_pairs<'a>(pairs: impl Iterator<Item = (&'a String, &'a String)>, sep: &str) -> String {
    pairs
        .map(|(key, value)| format!("{key}{sep}{value}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn signal(ready: &mut Option<oneshot::Sender<()>>) {
    if let Some(tx) = ready.take() {
        // 接收端已经放弃等待时发送失败是正常的,忽略。
        let _ = tx.send(());
    }
}

/// 周期性健康检查。返回表示连接已不可用(失败已记录),或被调用方报告的断开唤醒。
async fn monitor(
    inner: &Inner,
    index: usize,
    config: &BackendConfig,
    mut client: EngineServiceClient<Channel>,
    wake: &Notify,
    supports_vocabulary: bool,
    supports_resource_usage: bool,
) {
    let interval = config.health_interval();
    let limit = config.request_timeout();
    let mut vocabulary = VocabularyPush::new(supports_vocabulary);
    let mut sampler = ResourceSampler::new(supports_resource_usage);
    let mut traffic = TrafficSampler::new(inner.traffic_meter(index));
    loop {
        // 新连接上先下发一次;之后词表文件变了,下一轮检查时再发。失败不影响连接,稍后重试。
        vocabulary.sync(inner, &config.id, &mut client, limit).await;
        tokio::select! {
            // 调用方已经在请求中发现断开,并记录了原因;这里直接退出去重连。
            _ = wake.notified() => return,
            _ = tokio::time::sleep(interval) => {}
        }
        match check_health(&mut client, limit).await {
            Ok(checked) => {
                let mut observed = checked.observed;
                observed.resources = sampler.observe(checked.usage.as_ref());
                observed.traffic = traffic.observe(Instant::now());
                inner.set_health(index, observed)
            }
            Err(failure) => {
                inner.set_down(index, failure);
                return;
            }
        }
    }
}

/// 下发失败后,同一份词表再试的最短间隔。
const VOCABULARY_RETRY: Duration = Duration::from_secs(10);

/// 一条连接上的词表下发状态。连接重建就重新开始(新连接上的后端没有收到过词表)。
struct VocabularyPush {
    supported: bool,
    /// 已经下发成功的词表代号。
    pushed: Option<u64>,
    tried: Option<Instant>,
}

impl VocabularyPush {
    fn new(supported: bool) -> Self {
        Self {
            supported,
            pushed: None,
            tried: None,
        }
    }

    /// 词表有变化(或这条连接上还没发过)就整表下发。后端没有声明词表能力时什么也不做。
    /// 日志只记数量和状态,不记词表内容。
    async fn sync(
        &mut self,
        inner: &Inner,
        id: &str,
        client: &mut EngineServiceClient<Channel>,
        limit: Duration,
    ) {
        if !self.supported {
            return;
        }
        let (vocabulary, generation) = inner.vocabulary.current();
        if self.pushed == Some(generation) {
            return;
        }
        let phrases = vocabulary.phrases();
        // 新连接上的后端本来就没有词表:空表不用发。以后变成空表才需要发,让它清掉旧的。
        if phrases.is_empty() && self.pushed.is_none() {
            self.pushed = Some(generation);
            return;
        }
        if self.tried.is_some_and(|at| at.elapsed() < VOCABULARY_RETRY) {
            return;
        }
        self.tried = Some(Instant::now());
        let count = phrases.len();
        let reply = bounded(limit, client.set_vocabulary(SetVocabularyRequest { phrases })).await;
        match reply.map(|reply| reply.outcome) {
            Ok(Some(set_vocabulary_response::Outcome::Result(result))) => {
                self.pushed = Some(generation);
                // 成功了:下一次词表变化立刻再发。重试间隔只管失败之后。
                self.tried = None;
                eprintln!(
                    "后端 {id} 词表已下发:{count} 条,后端采用 {} 条",
                    result.accepted
                );
            }
            Ok(Some(set_vocabulary_response::Outcome::Error(error))) => {
                eprintln!("后端 {id} 拒绝了词表(错误码 {})", error.code);
            }
            Ok(None) => eprintln!("后端 {id} 词表下发没有返回结果"),
            Err(failure) => eprintln!("后端 {id} 词表下发失败:{}", failure.detail),
        }
    }
}

/// 只做一次能力发现:连上、读声明、断开。自动登记(`gateway.discover`,决策 0029)用它在启动时看一眼
/// 一个后端声明了什么。不做健康检查,不保留连接;连接和读取共用 `limit` 作为各自的超时。
pub(crate) async fn probe(
    address: &BackendAddress,
    limit: Duration,
) -> Result<GetCapabilitiesResponse, Failure> {
    // 探测用的连接不计入任何后端的代数。
    let epoch = Arc::new(AtomicU64::new(0));
    let channel = match tokio::time::timeout(limit, connect(address, epoch)).await {
        Ok(Ok(channel)) => channel,
        Ok(Err(detail)) => {
            return Err(Failure::new(
                StatusReason::Unreachable,
                format!("无法连接后端:{detail}"),
            ))
        }
        Err(_) => {
            return Err(Failure::new(
                StatusReason::Timeout,
                format!("连接后端超过 {} 毫秒", limit.as_millis()),
            ))
        }
    };
    let mut client = EngineServiceClient::new(channel);
    bounded(limit, client.get_capabilities(GetCapabilitiesRequest {})).await
}

/// 建立连接、发现能力、做一次健康检查。每一步都有超时。
async fn establish(config: &BackendConfig, epoch: &Arc<AtomicU64>) -> Result<Established, Failure> {
    let channel = match tokio::time::timeout(
        config.connect_timeout(),
        connect(&config.address, epoch.clone()),
    )
    .await
    {
        Ok(Ok(channel)) => channel,
        Ok(Err(detail)) => {
            return Err(Failure::new(
                StatusReason::Unreachable,
                format!("无法连接后端:{detail}"),
            ))
        }
        Err(_) => {
            return Err(Failure::new(
                StatusReason::Timeout,
                format!("连接后端超过 {} 毫秒", config.connect_timeout_ms),
            ))
        }
    };
    let mut client = EngineServiceClient::new(channel);
    let limit = config.request_timeout();
    let capabilities = bounded(limit, client.get_capabilities(GetCapabilitiesRequest {})).await?;
    let declaration = declaration_from(capabilities)?;
    let health = check_health(&mut client, limit).await?.observed;
    Ok(Established {
        client,
        declaration,
        health,
    })
}

/// 一次健康检查的结果:映射后的状态,加上后端带回的原始资源读数(没有就是 `None`)。
struct Checked {
    observed: Observed,
    usage: Option<ResourceUsage>,
}

async fn check_health(
    client: &mut EngineServiceClient<Channel>,
    limit: Duration,
) -> Result<Checked, Failure> {
    let mut response = bounded(limit, client.get_health(GetHealthRequest {})).await?;
    let usage = response.resources.take();
    Ok(Checked {
        observed: observe_health(response),
        usage,
    })
}

/// 等待一次 gRPC 调用,最多 `limit`。超时和状态错误都转成失败。
async fn bounded<T>(
    limit: Duration,
    call: impl Future<Output = Result<Response<T>, Status>>,
) -> Result<T, Failure> {
    match tokio::time::timeout(limit, call).await {
        Ok(Ok(response)) => Ok(response.into_inner()),
        Ok(Err(status)) => Err(Failure::from_status(&status)),
        Err(_) => Err(Failure::timeout(limit)),
    }
}

/// 从声明读出 Gateway 用得到的部分。宽松:不认识的键、不认识的修订号都忽略,
/// 只有协议主版本不同才会在之后被判为不兼容(见 `Declaration::compatible`)。
fn declaration_from(response: GetCapabilitiesResponse) -> Result<Declaration, Failure> {
    let capabilities = response
        .capabilities()
        .into_iter()
        .map(Capability::from_declared)
        .collect();
    Ok(Declaration {
        protocol_version: response.protocol_major(),
        protocol_minor: response.protocol_minor(),
        engine_version: response.engine_version.clone(),
        labels: response.labels.clone().into_iter().collect(),
        annotations: response.annotations.clone().into_iter().collect(),
        capabilities,
        engine_exclusive: response.feature_enabled(feature::EXCLUSIVE),
        speech_level: response.feature_enabled(feature::SPEECH_LEVEL),
        audio_input: response.feature_enabled(feature::AUDIO_INPUT),
        supports_vocabulary: response.feature_enabled(feature::VOCABULARY),
        supports_candidate_depth: response.feature_enabled(feature::CANDIDATE_DEPTH),
        supports_resource_usage: response.feature_enabled(feature::RESOURCE_USAGE),
        supports_key_batch: response.feature_enabled(feature::KEY_BATCH),
        self_learning: response.feature_enabled(feature::SELF_LEARNING),
        engine_id: response.engine_id,
    })
}

/// 把健康响应映射成对外状态。无法识别的取值按不可用处理,不假定就绪。
fn observe_health(response: GetHealthResponse) -> Observed {
    let reason = reason_of(response.reason);
    match HealthState::try_from(response.state) {
        Ok(HealthState::Ready) => Observed {
            state: ServiceState::Available,
            reason: StatusReason::None,
            detail: response.detail,
            resources: None,
            traffic: None,
        },
        Ok(HealthState::Degraded) => Observed {
            state: ServiceState::Degraded,
            reason,
            detail: response.detail,
            resources: None,
            traffic: None,
        },
        Ok(HealthState::Unavailable) => Observed {
            state: ServiceState::Unavailable,
            reason,
            detail: response.detail,
            resources: None,
            traffic: None,
        },
        _ => Observed {
            state: ServiceState::Unavailable,
            reason: StatusReason::Other,
            detail: "后端返回了未知的健康状态".to_string(),
            resources: None,
            traffic: None,
        },
    }
}

fn reason_of(raw: i32) -> StatusReason {
    match HealthReason::try_from(raw) {
        Ok(HealthReason::Starting) => StatusReason::Starting,
        Ok(HealthReason::Restarting) => StatusReason::Restarting,
        Ok(HealthReason::Failed) => StatusReason::Failed,
        Ok(HealthReason::DependencyMissing) => StatusReason::DependencyMissing,
        Ok(HealthReason::SlowResponse) => StatusReason::SlowResponse,
        _ => StatusReason::Other,
    }
}

/// 建立传输连接。错误信息只说明原因,不含后端返回的内容。
///
/// 连接器自己建立 TCP 或 Unix socket 连接(而不是交给 tonic 的默认连接器),每成功建立一条新连接,
/// `epoch` 加一(见 `Link::epoch`)。tonic 在连接断开后会再次调用连接器,所以每次透明重连都会被计数。
/// TCP 连接与 tonic 默认行为一致:关闭 Nagle(`TCP_NODELAY`)。
async fn connect(address: &BackendAddress, epoch: Arc<AtomicU64>) -> Result<Channel, String> {
    match address {
        BackendAddress::Tcp { host, port } => {
            let host = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.clone()
            };
            let target = format!("{host}:{port}");
            let endpoint =
                Endpoint::from_shared(format!("http://{target}")).map_err(|e| e.to_string())?;
            endpoint
                .connect_with_connector(service_fn(move |_: Uri| {
                    let target = target.clone();
                    let epoch = epoch.clone();
                    async move {
                        let stream = TcpStream::connect(target).await?;
                        stream.set_nodelay(true)?;
                        epoch.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, std::io::Error>(TokioIo::new(stream))
                    }
                }))
                .await
                .map_err(|e| e.to_string())
        }
        BackendAddress::Unix(path) => {
            let path = path.clone();
            Endpoint::from_static("http://pinshuo.backend")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let path = path.clone();
                    let epoch = epoch.clone();
                    async move {
                        let stream = UnixStream::connect(path).await?;
                        epoch.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, std::io::Error>(TokioIo::new(stream))
                    }
                }))
                .await
                .map_err(|e| e.to_string())
        }
    }
}

/// 指数退避:首次等待 `initial`,之后翻倍,上限 `max`。连接成功后重置。
struct Backoff {
    initial: Duration,
    max: Duration,
    next: Duration,
}

impl Backoff {
    fn new(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            max,
            next: initial,
        }
    }

    fn reset(&mut self) {
        self.next = self.initial;
    }

    fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = (self.next * 2).min(self.max);
        delay
    }
}
