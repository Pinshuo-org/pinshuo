//! 路由表与能力状态的计算。
//!
//! [`compute`] 和 [`capability_status`] 是纯函数:输入是每个后端最近一次的登记和观测,
//! 输出是对外的状态。规则如下:
//! - 某能力恰好有一个后端声明它,且协议版本兼容:路由到它。状态取该后端的健康;
//!   传输未连上时为不可用,原因是断开的原因。
//! - 两个以上后端声明了同一能力:两者都不路由,状态为不可用(声明冲突)。不静默选一个。
//! - 配置了 `speech_engines` 时,语音只看列表里的后端:一项就路由到它;两项以上是多引擎语音,
//!   没有单一路由(`route` 为空),状态按各引擎汇总:都可用为可用,部分可用为降级,都不可用为不可用。
//! - 拼音同理(`pinyin_engines`,决策 0009):一项就路由到它;两项以上是多拼音后端,没有单一路由,
//!   状态按各后端汇总(规则与多引擎语音相同)。
//! - 没有后端声明它:若有协议版本不兼容的后端声明了它,原因是协议不兼容;若还有后端未确认能力,
//!   原因取那个后端的连接情况;否则为未登记。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{GetCapabilitiesResponse, ProtocolVersion};
use pinshuo_proto::{Issue, ENGINE_PROTOCOL_MAJOR};
use tokio::sync::Notify;
use tonic::transport::Channel;

use crate::backend::Failure;
use crate::config::BackendConfig;
use crate::status::{
    BackendStatus, Capability, CapabilityStatus, Hosting, Location, Resources, ServiceState, Snapshot,
    StatusReason, Traffic,
};

/// 配置指定的引擎范围:语音和拼音各自只看列表里的后端(列表为空时看全部声明了它的后端)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Scope {
    pub speech: Vec<String>,
    pub pinyin: Vec<String>,
}

impl Scope {
    /// 某种能力的配置列表。
    pub fn list(&self, capability: Capability) -> &[String] {
        match capability {
            Capability::Speech => &self.speech,
            Capability::Pinyin => &self.pinyin,
        }
    }
}

/// 后端在能力发现时声明的内容。
#[derive(Debug, Clone)]
pub(crate) struct Declaration {
    pub engine_id: String,
    /// 后端自报的版本(自由格式),只用于显示和排查。
    pub engine_version: String,
    pub protocol_version: u32,
    pub protocol_minor: u32,
    /// 后端声明的标签和注解,原样保留(包括 Gateway 不认识的键)。
    pub labels: BTreeMap<String, String>,
    pub annotations: BTreeMap<String, String>,
    pub capabilities: BTreeSet<Capability>,
    pub engine_exclusive: bool,
    /// 后端声明能在录音中报告输入电平(SpeechLevel)。
    pub speech_level: bool,
    /// 后端声明接受词表(SetVocabulary)。
    pub supports_vocabulary: bool,
    /// 后端声明接受读深(PinyinCandidates,决策 0018)。
    pub supports_candidate_depth: bool,
    /// 后端声明在健康检查里带资源占用(`GetHealthResponse.resources`,决策 0026)。
    pub supports_resource_usage: bool,
}

impl Declaration {
    /// 按规范检查声明,返回问题(只用于日志)。
    pub fn issues(&self) -> Vec<Issue> {
        let mut response = GetCapabilitiesResponse::new(self.engine_id.clone());
        response.protocol = Some(ProtocolVersion {
            major: self.protocol_version,
            minor: self.protocol_minor,
        });
        response.engine_version = self.engine_version.clone();
        response.labels = self.labels.clone().into_iter().collect();
        response.annotations = self.annotations.clone().into_iter().collect();
        response.validate()
    }

    pub fn compatible(&self) -> bool {
        self.protocol_version == ENGINE_PROTOCOL_MAJOR
    }

    pub fn declares(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// 后端最近一次健康检查的结果(已映射成对外的状态)。
#[derive(Debug, Clone)]
pub(crate) struct Observed {
    pub state: ServiceState,
    pub reason: StatusReason,
    pub detail: String,
    /// 折算后的资源占用(见 `resources.rs`)。没声明特性或没有读数时为 `None`。
    pub resources: Option<Resources>,
    /// Gateway 自己量的调用统计(见 `traffic.rs`),由健康检查循环按 5 秒一次填入。从没调用过时为 `None`。
    pub traffic: Option<Traffic>,
}

/// 登记表里的一个后端。
pub(crate) struct Slot {
    pub id: String,
    pub address: String,
    pub hosting: Hosting,
    pub location: Location,
    /// 已连上并完成能力发现时为 `Some`;断开后为 `None`。
    pub client: Option<EngineServiceClient<Channel>>,
    /// 连接代数:每建立一次新连接加一。句柄只对创建时的那一代生效,
    /// 避免旧句柄的失败误伤已经重连的后端。
    pub generation: u64,
    /// 本次连接专用的唤醒信号。断开后换新的,旧连接遗留的唤醒不会影响下一次连接。
    pub wake: Arc<Notify>,
    /// 最近一次成功发现的声明。断开后保留。
    pub declaration: Option<Declaration>,
    /// 连上后最近一次健康检查的结果。
    pub health: Option<Observed>,
    /// 没有连上时的原因。
    pub down: Failure,
}

impl Slot {
    pub fn new(config: &BackendConfig) -> Self {
        Self {
            id: config.id.clone(),
            address: config.address.to_string(),
            hosting: config.hosting(),
            location: config.location(),
            client: None,
            generation: 0,
            wake: Arc::new(Notify::new()),
            declaration: None,
            health: None,
            down: Failure::new(StatusReason::Starting, "正在连接后端"),
        }
    }

    /// 声明了该能力、协议版本兼容:参与路由和冲突判断。
    pub fn declares_usable(&self, capability: Capability) -> bool {
        self.declaration
            .as_ref()
            .is_some_and(|d| d.compatible() && d.declares(capability))
    }

    fn incompatible_declares(&self, capability: Capability) -> bool {
        self.declaration
            .as_ref()
            .is_some_and(|d| !d.compatible() && d.declares(capability))
    }
}

/// 计算全部状态。
pub(crate) fn compute(slots: &[Slot], scope: &Scope) -> Snapshot {
    Snapshot {
        capabilities: Capability::ALL
            .into_iter()
            .map(|capability| capability_status(capability, slots, scope))
            .collect(),
        backends: slots.iter().map(backend_status).collect(),
    }
}

/// 计算某一种能力的状态和路由。
pub(crate) fn capability_status(
    capability: Capability,
    slots: &[Slot],
    scope: &Scope,
) -> CapabilityStatus {
    // 语音只看 speech_engines、拼音只看 pinyin_engines 里的后端(列表为空时看全部)。
    let configured_list = scope.list(capability);
    let in_scope = |slot: &&Slot| configured_list.is_empty() || configured_list.contains(&slot.id);
    let scoped: Vec<&Slot> = slots.iter().filter(in_scope).collect();
    let declarers: Vec<&Slot> = scoped
        .iter()
        .copied()
        .filter(|slot| slot.declares_usable(capability))
        .collect();

    if configured_list.len() >= 2 && !declarers.is_empty() {
        return multi_status(capability, &declarers, configured_list.len());
    }

    let (state, reason, detail, route) = match declarers.as_slice() {
        [] => {
            if let Some(slot) = scoped
                .iter()
                .find(|slot| slot.incompatible_declares(capability))
            {
                (
                    ServiceState::Unavailable,
                    StatusReason::ProtocolMismatch,
                    slot.down.detail.clone(),
                    None,
                )
            } else if let Some(slot) = scoped.iter().find(|slot| slot.declaration.is_none()) {
                (
                    ServiceState::Unavailable,
                    slot.down.reason,
                    format!("后端 {} 尚未确认能力:{}", slot.id, slot.down.detail),
                    None,
                )
            } else {
                (
                    ServiceState::Unavailable,
                    StatusReason::NotConfigured,
                    "没有登记声明该能力的后端".to_string(),
                    None,
                )
            }
        }
        [slot] => {
            let (state, reason, detail) = if slot.client.is_none() {
                (
                    ServiceState::Unavailable,
                    slot.down.reason,
                    slot.down.detail.clone(),
                )
            } else {
                observed_or_starting(&slot.health)
            };
            (state, reason, detail, Some(slot.id.clone()))
        }
        many => {
            let ids: Vec<&str> = many.iter().map(|slot| slot.id.as_str()).collect();
            (
                ServiceState::Unavailable,
                StatusReason::Conflict,
                format!(
                    "后端 {} 都声明了该能力,每种能力只能由一个后端提供",
                    ids.join("、")
                ),
                None,
            )
        }
    };

    CapabilityStatus {
        capability,
        state,
        reason,
        detail,
        route,
    }
}

/// 多引擎(语音或拼音)的汇总状态:没有单一路由。`configured` 是配置列表的项数。
fn multi_status(capability: Capability, declarers: &[&Slot], configured: usize) -> CapabilityStatus {
    let what = match capability {
        Capability::Speech => "多引擎语音",
        Capability::Pinyin => "多拼音后端",
    };
    let health = |slot: &Slot| {
        if slot.client.is_none() {
            (
                ServiceState::Unavailable,
                slot.down.reason,
                slot.down.detail.clone(),
            )
        } else {
            observed_or_starting(&slot.health)
        }
    };
    let healths: Vec<_> = declarers
        .iter()
        .map(|slot| (slot.id.as_str(), health(slot)))
        .collect();
    let usable = healths
        .iter()
        .filter(|(_, (state, _, _))| *state != ServiceState::Unavailable)
        .count();
    let all_available = usable == configured
        && healths
            .iter()
            .all(|(_, (state, _, _))| *state == ServiceState::Available);
    let (state, reason, detail) = if usable == 0 {
        let (_, (_, reason, detail)) = &healths[0];
        (ServiceState::Unavailable, *reason, detail.clone())
    } else if all_available {
        (ServiceState::Available, StatusReason::None, String::new())
    } else {
        let down: Vec<&str> = healths
            .iter()
            .filter(|(_, (state, _, _))| *state != ServiceState::Available)
            .map(|(id, _)| *id)
            .collect();
        let missing = configured - declarers.len();
        (
            ServiceState::Degraded,
            StatusReason::Other,
            format!(
                "{what}:{}/{} 路可用(不可用或降级:{}{})",
                usable,
                configured,
                down.join("、"),
                if missing > 0 {
                    format!(";另有 {missing} 路尚未确认能力")
                } else {
                    String::new()
                }
            ),
        )
    };
    CapabilityStatus {
        capability,
        state,
        reason,
        detail,
        route: None,
    }
}

fn backend_status(slot: &Slot) -> BackendStatus {
    let (state, reason, detail) = if slot.client.is_none() {
        (
            ServiceState::Unavailable,
            slot.down.reason,
            slot.down.detail.clone(),
        )
    } else {
        observed_or_starting(&slot.health)
    };
    let declaration = slot.declaration.as_ref();
    BackendStatus {
        id: slot.id.clone(),
        address: slot.address.clone(),
        hosting: slot.hosting,
        location: slot.location,
        connected: slot.client.is_some(),
        engine_id: declaration.map(|d| d.engine_id.clone()),
        protocol_version: declaration.map(|d| d.protocol_version),
        protocol_minor: declaration.map(|d| d.protocol_minor),
        engine_version: declaration.map(|d| d.engine_version.clone()),
        labels: declaration.map(|d| d.labels.clone()).unwrap_or_default(),
        annotations: declaration.map(|d| d.annotations.clone()).unwrap_or_default(),
        capabilities: declaration
            .map(|d| d.capabilities.iter().copied().collect())
            .unwrap_or_default(),
        engine_exclusive: declaration.map(|d| d.engine_exclusive),
        state,
        reason,
        detail,
        resources: slot
            .health
            .as_ref()
            .filter(|_| slot.client.is_some())
            .and_then(|observed| observed.resources.clone()),
        traffic: slot
            .health
            .as_ref()
            .filter(|_| slot.client.is_some())
            .and_then(|observed| observed.traffic.clone()),
    }
}

fn observed_or_starting(health: &Option<Observed>) -> (ServiceState, StatusReason, String) {
    match health {
        Some(observed) => (observed.state, observed.reason, observed.detail.clone()),
        None => (
            ServiceState::Unavailable,
            StatusReason::Starting,
            "正在检查健康状态".to_string(),
        ),
    }
}
