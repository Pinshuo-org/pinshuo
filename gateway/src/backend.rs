//! Connection, capability discovery, health checks and reconnection for a single backend. One background task per backend.
//!
//! Every step has a timeout: connect, GetCapabilities and GetHealth are treated as failed when they time out, and never wait indefinitely.
//! After a failure, reconnects with a backoff until the backend recovers; after recovery, capabilities are rediscovered and it returns to available.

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

/// The reason for one failure, and its explanation. The explanation contains no recognized text or pinyin content.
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
            format!("request did not return within {} ms", limit.as_millis()),
        )
    }

    /// Converts a gRPC status into a failure. Records only the status code, not the text the backend returned.
    pub(crate) fn from_status(status: &Status) -> Self {
        match status.code() {
            Code::DeadlineExceeded => {
                Self::new(StatusReason::Timeout, "backend returned DEADLINE_EXCEEDED")
            }
            code if is_transport_code(code) => Self::new(
                StatusReason::Unreachable,
                format!("backend connection lost (gRPC {code:?})"),
            ),
            code => Self::new(StatusReason::Failed, format!("backend returned error (gRPC {code:?})")),
        }
    }
}

/// These status codes mean a transport-layer failure: the connection must be dropped and reconnected.
pub(crate) fn is_transport_code(code: Code) -> bool {
    matches!(
        code,
        Code::Unavailable | Code::Unknown | Code::Cancelled | Code::DeadlineExceeded
    )
}

/// The result of successful discovery and health check.
pub(crate) struct Established {
    pub client: EngineServiceClient<Channel>,
    pub declaration: Declaration,
    pub health: Observed,
}

/// Main loop of the backend task. `ready` is sent when the first attempt ends (success or failure); the Gateway waits for it at startup.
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
                // Health-check loop: when it returns, the reason for the disconnect has already been recorded.
                monitor(&inner, index, &config, client, &wake, supports_vocabulary, supports_resource_usage).await;
            }
            Ok(established) => {
                // Protocol version incompatible: record the declaration and the reason, do not route, and try again later (the backend may have been upgraded).
                let detail = format!(
                    "backend {} uses engine protocol major version {}, the Gateway only supports major version {}",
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

/// After connecting, records the backend's declaration in the log: engine, version, protocol, labels, features, and anything in the declaration that is non-compliant or suspicious.
/// Only identifiers, versions and keys; no recognized text or input content. The Gateway is lenient about declarations: problems are only logged, and the backend is not rejected.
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
        "backend {id} connected: engine {}, version {}, protocol {}.{}, labels [{labels}], features [{features}]",
        declaration.engine_id,
        if declaration.engine_version.is_empty() {
            "not reported"
        } else {
            &declaration.engine_version
        },
        declaration.protocol_version,
        declaration.protocol_minor,
    );
    for issue in declaration.issues() {
        let level = match issue.level {
            Level::Error => "non-compliant",
            Level::Warn => "suspicious",
        };
        match &issue.key {
            Some(key) => eprintln!("backend {id} declaration {level}: {key}: {}", issue.message),
            None => eprintln!("backend {id} declaration {level}: {}", issue.message),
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
        // The receiver has already given up waiting, so a failed send is normal; ignore it.
        let _ = tx.send(());
    }
}

/// Periodic health check. Returns when the connection is no longer available (the failure has been recorded), or when woken by a disconnect reported by the caller.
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
        // On a new connection, push once first; if the vocabulary file changes later, it is pushed at the next check round. A failure does not affect the connection; try again later.
        vocabulary.sync(inner, &config.id, &mut client, limit).await;
        tokio::select! {
            // The caller already found the disconnect during a request and recorded the reason; exit here to reconnect.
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

/// Minimum interval before the same vocabulary is retried after a failed push.
const VOCABULARY_RETRY: Duration = Duration::from_secs(10);

/// Vocabulary push state on one connection. Restarts when the connection is rebuilt (a backend on a new connection has not received the vocabulary yet).
struct VocabularyPush {
    supported: bool,
    /// Code of the vocabulary that was pushed successfully.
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

    /// If the vocabulary changed (or was never pushed on this connection), pushes the whole table. Does nothing if the backend did not declare vocabulary support.
    /// The log records only counts and status, never the vocabulary content.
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
        // A backend on a new connection has no vocabulary anyway, so an empty table need not be pushed. It only needs pushing when it becomes empty later, so that it clears the old one.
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
                // Succeeded: the next vocabulary change is pushed right away. The retry interval applies only after failures.
                self.tried = None;
                eprintln!(
                    "backend {id} vocabulary pushed: {count} entries, backend adopted {}",
                    result.accepted
                );
            }
            Ok(Some(set_vocabulary_response::Outcome::Error(error))) => {
                eprintln!("backend {id} rejected the vocabulary (error code {})", error.code);
            }
            Ok(None) => eprintln!("backend {id} vocabulary push returned no result"),
            Err(failure) => eprintln!("backend {id} vocabulary push failed: {}", failure.detail),
        }
    }
}

/// Discovery only, once: connect, read the declaration, disconnect. Automatic registration (`gateway.discover`, decision 0029) uses it at startup to look at
/// what a backend declares. No health check, and no connection is kept; connecting and reading share `limit` as each one's timeout.
pub(crate) async fn probe(
    address: &BackendAddress,
    limit: Duration,
) -> Result<GetCapabilitiesResponse, Failure> {
    // Connections used for probing are not counted in any backend's generation.
    let epoch = Arc::new(AtomicU64::new(0));
    let channel = match tokio::time::timeout(limit, connect(address, epoch)).await {
        Ok(Ok(channel)) => channel,
        Ok(Err(detail)) => {
            return Err(Failure::new(
                StatusReason::Unreachable,
                format!("cannot connect to backend: {detail}"),
            ))
        }
        Err(_) => {
            return Err(Failure::new(
                StatusReason::Timeout,
                format!("connecting to backend took over {} ms", limit.as_millis()),
            ))
        }
    };
    let mut client = EngineServiceClient::new(channel);
    bounded(limit, client.get_capabilities(GetCapabilitiesRequest {})).await
}

/// Establishes the connection, discovers capabilities, and does one health check. Every step has a timeout.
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
                format!("cannot connect to backend: {detail}"),
            ))
        }
        Err(_) => {
            return Err(Failure::new(
                StatusReason::Timeout,
                format!("connecting to backend took over {} ms", config.connect_timeout_ms),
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

/// The result of one health check: the mapped state, plus the raw resource reading the backend returned (`None` if there is none).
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

/// Waits for one gRPC call, up to `limit`. Timeouts and status errors are both converted into failures.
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

/// Reads out the parts the Gateway needs from a declaration. Lenient: unknown keys and unknown revision numbers are ignored,
/// and only a different protocol major version makes it later judged incompatible (see `Declaration::compatible`).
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

/// Maps a health response into the status shown externally. Unrecognized values are treated as unavailable, not assumed ready.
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
            detail: "backend returned an unknown health state".to_string(),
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

/// Establishes the transport connection. Error messages state only the cause, not content returned by the backend.
///
/// The connector itself establishes the TCP or Unix socket connection (rather than handing it to tonic's default connector); each time a new connection is successfully established,
/// `epoch` increases by one (see `Link::epoch`). tonic calls the connector again after a connection drops, so every transparent reconnect is counted.
/// TCP connections behave the same as tonic's default: Nagle is turned off (`TCP_NODELAY`).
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

/// Exponential backoff: the first wait is `initial`, then it doubles, capped at `max`. Reset after a successful connection.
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
