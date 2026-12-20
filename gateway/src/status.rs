//! The externally visible status model: capabilities, backends and snapshots.
//!
//! Capability states are reported per capability (one each for pinyin and speech). The values match `ServiceState` in `protocol/client/client.proto`:
//! available, degraded, unavailable; degraded and unavailable both carry a reason.
//! [`CapabilityStatus::to_client_proto`] converts it into the frontend protocol's message; G2 uses it to answer GetCapabilities and to push status.

use std::collections::BTreeMap;
use std::fmt;

use pinshuo_proto::client as pb;

/// Capability. One-to-one with the capabilities of the engine protocol and the client protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// Pinyin input.
    Pinyin,
    /// Speech input (push-to-talk).
    Speech,
}

impl Capability {
    /// All capabilities, in fixed order.
    pub const ALL: [Capability; 2] = [Capability::Pinyin, Capability::Speech];

    /// Converts a core capability declared by an engine into the Gateway's capability.
    pub(crate) fn from_declared(value: pinshuo_proto::Capability) -> Self {
        match value {
            pinshuo_proto::Capability::Pinyin => Capability::Pinyin,
            pinshuo_proto::Capability::Speech => Capability::Speech,
        }
    }

    fn to_client(self) -> pb::Capability {
        match self {
            Capability::Pinyin => pb::Capability::Pinyin,
            Capability::Speech => pb::Capability::Speech,
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Capability::Pinyin => "pinyin",
            Capability::Speech => "speech",
        })
    }
}

/// Service state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    /// Available.
    Available,
    /// Degraded: still available, but slower or partly limited; see the reason.
    Degraded,
    /// Unavailable: temporarily not accepting requests for this capability; see the reason.
    Unavailable,
}

impl ServiceState {
    /// The frontend may send requests for this capability (available or degraded).
    pub fn usable(self) -> bool {
        matches!(self, ServiceState::Available | ServiceState::Degraded)
    }

    fn to_client(self) -> pb::ServiceState {
        match self {
            ServiceState::Available => pb::ServiceState::Available,
            ServiceState::Degraded => pb::ServiceState::Degraded,
            ServiceState::Unavailable => pb::ServiceState::Unavailable,
        }
    }
}

impl fmt::Display for ServiceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ServiceState::Available => "available",
            ServiceState::Degraded => "degraded",
            ServiceState::Unavailable => "unavailable",
        })
    }
}

/// How the backend is hosted. Only from the declaration in the config; if not declared it is `Unknown` (it cannot be inferred from the address).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hosting {
    /// Not declared. This value cannot be written in the config.
    #[serde(skip)]
    #[default]
    Unknown,
    /// Container.
    Container,
    /// Process (run directly on the host).
    Process,
}

impl Hosting {
    fn to_client(self) -> pb::HostingMode {
        match self {
            Hosting::Unknown => pb::HostingMode::Unspecified,
            Hosting::Container => pb::HostingMode::Container,
            Hosting::Process => pb::HostingMode::Process,
        }
    }
}

impl fmt::Display for Hosting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Hosting::Unknown => "unknown",
            Hosting::Container => "container",
            Hosting::Process => "process",
        })
    }
}

/// Where the backend is relative to the machine the Gateway runs on. A container on the same machine counts as local.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Location {
    /// Not declared, and the address cannot infer it. This value cannot be written in the config.
    #[serde(skip)]
    #[default]
    Unknown,
    /// Local.
    Local,
    /// Remote.
    Remote,
}

impl Location {
    fn to_client(self) -> pb::HostLocation {
        match self {
            Location::Unknown => pb::HostLocation::Unspecified,
            Location::Local => pb::HostLocation::Local,
            Location::Remote => pb::HostLocation::Remote,
        }
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Location::Unknown => "unknown",
            Location::Local => "local",
            Location::Remote => "remote",
        })
    }
}

/// Status reason.
///
/// The external protocol has only a limited set of reasons; the extra `Timeout`, `Conflict` and `ProtocolMismatch` here
/// are mapped to `OTHER` when converted to protocol messages, with the specifics in `detail`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusReason {
    /// No reason when available.
    None,
    /// The backend is starting, or has not yet completed its first connection.
    Starting,
    /// The backend is restarting.
    Restarting,
    /// The backend failed; it needs repair or a service restart.
    Failed,
    /// A dependency is missing; `detail` says what is missing.
    DependencyMissing,
    /// Responses are slowing down.
    SlowResponse,
    /// The Gateway cannot reach the backend, or the connection dropped.
    Unreachable,
    /// Request timed out: it did not return within the configured timeout; treated as a failure.
    Timeout,
    /// No registered backend declares this capability.
    NotConfigured,
    /// Two or more backends declare the same capability.
    Conflict,
    /// The backend's engine protocol version is incompatible with the Gateway's.
    ProtocolMismatch,
    /// Other reasons; see `detail`.
    Other,
}

impl StatusReason {
    fn to_client(self) -> pb::StatusReason {
        match self {
            StatusReason::None => pb::StatusReason::None,
            StatusReason::Starting => pb::StatusReason::Starting,
            StatusReason::Restarting => pb::StatusReason::Restarting,
            StatusReason::Failed => pb::StatusReason::Failed,
            StatusReason::DependencyMissing => pb::StatusReason::DependencyMissing,
            StatusReason::SlowResponse => pb::StatusReason::SlowResponse,
            StatusReason::Unreachable => pb::StatusReason::Unreachable,
            StatusReason::NotConfigured => pb::StatusReason::NotConfigured,
            StatusReason::Timeout | StatusReason::Conflict | StatusReason::ProtocolMismatch => {
                pb::StatusReason::Other
            }
            StatusReason::Other => pb::StatusReason::Other,
        }
    }
}

/// The current state of one capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityStatus {
    pub capability: Capability,
    pub state: ServiceState,
    pub reason: StatusReason,
    /// A short explanation for people. Contains no recognized text or pinyin content.
    pub detail: String,
    /// The backend id routed to. `None` when there is no usable route (not registered, conflict, or backend not connected).
    pub route: Option<String>,
}

impl CapabilityStatus {
    /// The frontend may send requests for this capability.
    pub fn usable(&self) -> bool {
        self.state.usable()
    }

    /// Converts into the client protocol's `CapabilityStatus` message.
    pub fn to_client_proto(&self) -> pb::CapabilityStatus {
        pb::CapabilityStatus {
            capability: self.capability.to_client() as i32,
            state: self.state.to_client() as i32,
            reason: self.reason.to_client() as i32,
            detail: self.detail.clone(),
            usable: self.usable(),
        }
    }
}

/// The current state of one backend in the registry.
///
/// The declaration (`capabilities`, `engine_exclusive`, etc.) is the result of the most recent successful discovery; it is kept after the backend disconnects,
/// for use by G2 and G3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendStatus {
    pub id: String,
    pub address: String,
    /// How it is hosted (container or process), from the config declaration.
    pub hosting: Hosting,
    /// Location (local or remote): the config declaration takes precedence; if not declared, local is inferred from the address, otherwise unknown.
    pub location: Location,
    /// Whether the transport is connected and capability discovery is complete.
    pub connected: bool,
    pub engine_id: Option<String>,
    pub protocol_version: Option<u32>,
    pub protocol_minor: Option<u32>,
    /// The backend's self-reported version (free format), used only for display and troubleshooting.
    pub engine_version: Option<String>,
    /// The backend's declared labels and annotations, kept as is; empty if it was never connected. Keys the Gateway does not recognize are included.
    pub labels: BTreeMap<String, String>,
    pub annotations: BTreeMap<String, String>,
    /// The capabilities the backend declares.
    pub capabilities: Vec<Capability>,
    /// The backend's declared `engine_exclusive`: when true, pinyin and speech share one engine, and only one session may occupy it at a time.
    pub engine_exclusive: Option<bool>,
    pub state: ServiceState,
    pub reason: StatusReason,
    pub detail: String,
    /// Self-reported resource usage from the backend, folded. None if the feature `resource-usage` is not declared, not connected, or there is no reading yet.
    pub resources: Option<Resources>,
    /// The Gateway's call statistics for this backend (decision 0034). None if never called.
    pub traffic: Option<Traffic>,
}

/// The Gateway's call statistics for one backend (for display). Measurement and rate limiting: see `traffic.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Traffic {
    /// Length of the statistics window (seconds).
    pub window_secs: u32,
    /// Number of calls finished within the window (successful, errored, timed out).
    pub requests: u32,
    /// Throughput: ten times the calls per second.
    pub rate_tenths: u32,
    pub errors: u32,
    pub timeouts: u32,
    /// Calls the caller abandoned partway through; not counted in `requests`.
    pub abandoned: u32,
    /// Median and 95th-percentile latency of successful calls (milliseconds); None when there are no successful calls in the window.
    pub latency_ms: Option<(u32, u32)>,
    /// Number of calls not yet returned at this moment.
    pub in_flight: u32,
    /// Calls, cumulative since the Gateway started.
    pub total: u64,
    /// Average latency per pinyin keystroke (microseconds); None when there are no successful keystroke calls in the window.
    pub per_key_micros: Option<u32>,
    /// Number of speech segments finished in the last 10 minutes.
    pub speech_segments: u32,
    /// Ten times the speech real-time factor (total wait / total press-to-release duration); None when there are no speech segments or the total audio duration is 0.
    pub realtime_factor_milli: Option<u32>,
    /// Median wait from release until the final text is received (milliseconds); None when there are no speech segments.
    pub final_wait_p50_ms: Option<u32>,
}

impl Traffic {
    pub fn to_client_proto(&self) -> pb::BackendTraffic {
        pb::BackendTraffic {
            window_seconds: self.window_secs,
            requests: self.requests,
            requests_per_second_tenths: self.rate_tenths,
            errors: self.errors,
            timeouts: self.timeouts,
            has_latency: self.latency_ms.is_some(),
            latency_p50_ms: self.latency_ms.map_or(0, |(p50, _)| p50),
            latency_p95_ms: self.latency_ms.map_or(0, |(_, p95)| p95),
            in_flight: self.in_flight,
            total_requests: self.total,
            abandoned: self.abandoned,
            has_per_key: self.per_key_micros.is_some(),
            per_key_micros: self.per_key_micros.unwrap_or(0),
            speech_segments: self.speech_segments,
            has_realtime_factor: self.realtime_factor_milli.is_some(),
            realtime_factor_milli: self.realtime_factor_milli.unwrap_or(0),
            final_wait_p50_ms: self.final_wait_p50_ms.unwrap_or(0),
        }
    }
}

/// Resource usage of a backend (for display). Folding and rate limiting: see `resources.rs`. Items that cannot be read are `None` (or the limit is 0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources {
    /// CPU usage percentage, with one core = 100. Two readings are needed to compute it.
    pub cpu_percent: Option<u32>,
    pub memory_bytes: Option<u64>,
    /// Memory limit (bytes); 0 means no limit.
    pub memory_limit_bytes: u64,
    /// Process and thread count; 0 means unknown.
    pub pids: u32,
    /// Size of the backend's own data directory (bytes), not including the image.
    pub disk_bytes: Option<u64>,
}

impl Resources {
    pub fn to_client_proto(&self) -> pb::BackendResources {
        pb::BackendResources {
            has_cpu: self.cpu_percent.is_some(),
            cpu_percent: self.cpu_percent.unwrap_or(0),
            has_memory: self.memory_bytes.is_some(),
            memory_bytes: self.memory_bytes.unwrap_or(0),
            memory_limit_bytes: self.memory_limit_bytes,
            pids: self.pids,
            has_disk: self.disk_bytes.is_some(),
            disk_bytes: self.disk_bytes.unwrap_or(0),
        }
    }
}

impl BackendStatus {
    /// Converts into the client protocol's `BackendStatus` message (for display only).
    pub fn to_client_proto(&self) -> pb::BackendStatus {
        pb::BackendStatus {
            backend_id: self.id.clone(),
            engine_id: self.engine_id.clone().unwrap_or_default(),
            capabilities: self
                .capabilities
                .iter()
                .map(|capability| capability.to_client() as i32)
                .collect(),
            connected: self.connected,
            state: self.state.to_client() as i32,
            reason: self.reason.to_client() as i32,
            detail: self.detail.clone(),
            hosting: self.hosting.to_client() as i32,
            location: self.location.to_client() as i32,
            resources: self.resources.as_ref().map(Resources::to_client_proto),
            traffic: self.traffic.as_ref().map(Traffic::to_client_proto),
        }
    }
}

/// The full state at one moment: one entry per capability, one per backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub capabilities: Vec<CapabilityStatus>,
    pub backends: Vec<BackendStatus>,
}

impl Snapshot {
    /// Converts into the client protocol's `StatusOverview`: all capabilities and all backends, for WatchStatus to push.
    pub fn to_overview(&self) -> pb::StatusOverview {
        pb::StatusOverview {
            protocol_version: pinshuo_proto::CLIENT_PROTOCOL_VERSION,
            capabilities: self.capabilities.iter().map(CapabilityStatus::to_client_proto).collect(),
            backends: self.backends.iter().map(BackendStatus::to_client_proto).collect(),
            export: None,
            lifecycle_hooks: None,
        }
    }

    /// The state of one capability. The snapshot always contains all capabilities, so this returns `None` only when the capability is absent.
    pub fn capability(&self, capability: Capability) -> Option<&CapabilityStatus> {
        self.capabilities
            .iter()
            .find(|status| status.capability == capability)
    }

    /// The state of one backend.
    pub fn backend(&self, id: &str) -> Option<&BackendStatus> {
        self.backends.iter().find(|backend| backend.id == id)
    }
}
