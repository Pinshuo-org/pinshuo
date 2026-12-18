//! 对外的状态模型:能力、后端和快照。
//!
//! 能力状态按能力分开报告(拼音、语音各一条)。取值与 `protocol/client/client.proto` 的
//! `ServiceState` 一致:可用、降级、不可用;降级和不可用都带原因。
//! [`CapabilityStatus::to_client_proto`] 把它转成前端协议的消息,G2 用它回答 GetCapabilities 和推送状态。

use std::collections::BTreeMap;
use std::fmt;

use pinshuo_proto::client as pb;

/// 能力。与引擎协议和客户端协议的能力一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// 拼音输入。
    Pinyin,
    /// 语音输入(按住说话)。
    Speech,
}

impl Capability {
    /// 全部能力,固定顺序。
    pub const ALL: [Capability; 2] = [Capability::Pinyin, Capability::Speech];

    /// 把引擎声明里的核心能力转成 Gateway 的能力。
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
            Capability::Pinyin => "拼音",
            Capability::Speech => "语音",
        })
    }
}

/// 服务状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    /// 可用。
    Available,
    /// 降级:仍可用,但变慢或部分受限,见原因。
    Degraded,
    /// 不可用:暂时不接收该能力的请求,见原因。
    Unavailable,
}

impl ServiceState {
    /// 前端可以发送该能力的请求(可用或降级)。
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
            ServiceState::Available => "可用",
            ServiceState::Degraded => "降级",
            ServiceState::Unavailable => "不可用",
        })
    }
}

/// 后端的托管方式。只来自配置里的声明;没声明就是 `Unknown`(从地址推不出来)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hosting {
    /// 没声明。配置里不能写这个值。
    #[serde(skip)]
    #[default]
    Unknown,
    /// 容器。
    Container,
    /// 进程(宿主机上直接运行)。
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
            Hosting::Unknown => "未知",
            Hosting::Container => "容器",
            Hosting::Process => "进程",
        })
    }
}

/// 后端相对 Gateway 所在机器的位置。同一台机器上的容器算本地。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Location {
    /// 没声明,地址也推不出来。配置里不能写这个值。
    #[serde(skip)]
    #[default]
    Unknown,
    /// 本地。
    Local,
    /// 远程。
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
            Location::Unknown => "未知",
            Location::Local => "本地",
            Location::Remote => "远程",
        })
    }
}

/// 状态原因。
///
/// 对外协议只有有限的几种原因;这里多出的 `Timeout`、`Conflict`、`ProtocolMismatch`
/// 在转成协议消息时归为 `OTHER`,具体说明放在 `detail` 里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusReason {
    /// 可用时没有原因。
    None,
    /// 后端启动中,或尚未完成首次连接。
    Starting,
    /// 后端重启中。
    Restarting,
    /// 后端失败,需要修复或重启服务。
    Failed,
    /// 缺少依赖,`detail` 说明缺什么。
    DependencyMissing,
    /// 响应变慢。
    SlowResponse,
    /// Gateway 连不上后端,或连接中断。
    Unreachable,
    /// 请求超时:超过配置的超时仍未返回,按失败处理。
    Timeout,
    /// 没有后端登记声明该能力。
    NotConfigured,
    /// 两个以上后端声明了同一能力。
    Conflict,
    /// 后端的引擎协议版本与 Gateway 不兼容。
    ProtocolMismatch,
    /// 其他原因,见 `detail`。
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

/// 一种能力的当前状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityStatus {
    pub capability: Capability,
    pub state: ServiceState,
    pub reason: StatusReason,
    /// 给人看的简短说明。不含识别文字或拼音内容。
    pub detail: String,
    /// 路由到的后端标识。没有可用路由(未登记、冲突、后端未连上)时为 `None`。
    pub route: Option<String>,
}

impl CapabilityStatus {
    /// 前端可以发送该能力的请求。
    pub fn usable(&self) -> bool {
        self.state.usable()
    }

    /// 转成客户端协议的 `CapabilityStatus` 消息。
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

/// 登记表里一个后端的当前情况。
///
/// 声明(`capabilities`、`engine_exclusive` 等)是最近一次成功发现的结果,后端断开后仍保留,
/// 供 G2 和 G3 使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendStatus {
    pub id: String,
    pub address: String,
    /// 托管方式(容器或进程),来自配置声明。
    pub hosting: Hosting,
    /// 位置(本地或远程):配置声明优先,没声明时从地址推出本地,否则未知。
    pub location: Location,
    /// 传输是否已连上且完成能力发现。
    pub connected: bool,
    pub engine_id: Option<String>,
    pub protocol_version: Option<u32>,
    pub protocol_minor: Option<u32>,
    /// 后端自报的版本(自由格式),只用于显示和排查。
    pub engine_version: Option<String>,
    /// 后端声明的标签和注解,原样保留,没连上过时为空。Gateway 不认识的键也在里面。
    pub labels: BTreeMap<String, String>,
    pub annotations: BTreeMap<String, String>,
    /// 后端声明的能力。
    pub capabilities: Vec<Capability>,
    /// 后端声明的 `engine_exclusive`:为真时拼音与语音共用一个引擎,同一时间只允许一个会话占用。
    pub engine_exclusive: Option<bool>,
    pub state: ServiceState,
    pub reason: StatusReason,
    pub detail: String,
    /// 后端自报并折算后的资源占用。没声明特性 `resource-usage`、没连上或还没有读数时为 `None`。
    pub resources: Option<Resources>,
    /// Gateway 对这个后端的调用统计(决策 0034)。从没调用过时为 `None`。
    pub traffic: Option<Traffic>,
}

/// Gateway 对一个后端的调用统计(展示用)。量法和限频见 `traffic.rs`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Traffic {
    /// 统计窗口长度(秒)。
    pub window_secs: u32,
    /// 窗口内结束的调用数(成功、出错、超时)。
    pub requests: u32,
    /// 吞吐:每秒调用数的十倍。
    pub rate_tenths: u32,
    pub errors: u32,
    pub timeouts: u32,
    /// 被调用方中途放弃的调用数,不计入 `requests`。
    pub abandoned: u32,
    /// 成功调用耗时的中位数和第 95 百分位(毫秒);窗口内没有成功的调用时为 `None`。
    pub latency_ms: Option<(u32, u32)>,
    /// 此刻还没返回的调用数。
    pub in_flight: u32,
    /// 自 Gateway 启动累计的调用数。
    pub total: u64,
    /// 拼音每个按键的平均耗时(微秒);窗口内没有成功的按键调用时为 `None`。
    pub per_key_micros: Option<u32>,
    /// 最近 10 分钟内完成的语音段数。
    pub speech_segments: u32,
    /// 语音实时率的一千倍(等待总和 ÷ 按下到松开的总时长);没有语音段或音频总时长为 0 时为 `None`。
    pub realtime_factor_milli: Option<u32>,
    /// 松开到拿到最终文字的等待中位数(毫秒);没有语音段时为 `None`。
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

/// 后端的资源占用(展示用)。折算和限频见 `resources.rs`。读不到的项是 `None`(或上限为 0)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources {
    /// CPU 占用百分比,以单个核为 100。需要两次读数才能折算。
    pub cpu_percent: Option<u32>,
    pub memory_bytes: Option<u64>,
    /// 内存上限(字节),0 表示没有上限。
    pub memory_limit_bytes: u64,
    /// 进程和线程数,0 表示未知。
    pub pids: u32,
    /// 后端自己数据目录的大小(字节),不含镜像。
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
    /// 转成客户端协议的 `BackendStatus` 消息(只用于展示)。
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

/// 某一时刻的全部状态:每种能力一条、每个后端一条。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub capabilities: Vec<CapabilityStatus>,
    pub backends: Vec<BackendStatus>,
}

impl Snapshot {
    /// 转成客户端协议的 `StatusOverview`:全部能力和全部后端,供 WatchStatus 推送。
    pub fn to_overview(&self) -> pb::StatusOverview {
        pb::StatusOverview {
            protocol_version: pinshuo_proto::CLIENT_PROTOCOL_VERSION,
            capabilities: self.capabilities.iter().map(CapabilityStatus::to_client_proto).collect(),
            backends: self.backends.iter().map(BackendStatus::to_client_proto).collect(),
            export: None,
        }
    }

    /// 某种能力的状态。快照总是包含全部能力,所以只在没有该能力时返回 `None`。
    pub fn capability(&self, capability: Capability) -> Option<&CapabilityStatus> {
        self.capabilities
            .iter()
            .find(|status| status.capability == capability)
    }

    /// 某个后端的状态。
    pub fn backend(&self, id: &str) -> Option<&BackendStatus> {
        self.backends.iter().find(|backend| backend.id == id)
    }
}
