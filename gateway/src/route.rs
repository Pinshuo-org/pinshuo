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
//! - 没有写列表、开了自动登记(`gateway.discover`)时,列表由当前登记表推导([`engine_list`],决策 0035):
//!   声明了该能力、协议兼容的后端,按优先级排。推导出的列表随登记变化,所以两个以上声明者是多引擎,不是冲突。
//! - 没有后端声明它:若有协议版本不兼容的后端声明了它,原因是协议不兼容;若还有后端未确认能力,
//!   原因取那个后端的连接情况;否则为未登记。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{GetCapabilitiesResponse, ProtocolVersion};
use pinshuo_proto::{param, Issue, ENGINE_PROTOCOL_MAJOR};
use tokio::sync::Notify;
use tonic::transport::Channel;

use crate::backend::Failure;
use crate::config::BackendConfig;
use crate::status::{
    BackendStatus, Capability, CapabilityStatus, Hosting, Location, Resources, ServiceState, Snapshot,
    StatusReason, Traffic,
};

/// 某种能力的引擎列表从哪里来(决策 0035)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    /// 配置里写了列表:原样使用,之后的登记不改变它。
    Explicit(Vec<String>),
    /// 没写列表且开了自动登记:由当前登记表推导,每次读取都重算。
    Auto,
    /// 没写列表且没开自动登记:列表为空,沿用原来的语义(一个声明者提供能力,两个就冲突)。
    #[default]
    Unscoped,
}

/// 配置指定的引擎范围:语音和拼音各自的 [`Mode`]。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Scope {
    pub speech: Mode,
    pub pinyin: Mode,
}

impl Scope {
    /// 某种能力的列表来源。
    pub fn mode(&self, capability: Capability) -> &Mode {
        match capability {
            Capability::Speech => &self.speech,
            Capability::Pinyin => &self.pinyin,
        }
    }
}

/// 某种能力当前的引擎列表(有序的后端 id)。
///
/// 只读 `slots` 和 `scope`,不看到达顺序,所以同一批后端不论以什么顺序登记,结果都一样:
/// - `Explicit`:配置里的列表,原样返回。
/// - `Auto`:声明了该能力、协议兼容的后端,按 [`ordered`] 排(优先级小的在前,并列按 id)。
/// - `Unscoped`:空。
pub(crate) fn engine_list(capability: Capability, slots: &[Slot], scope: &Scope) -> Vec<String> {
    match scope.mode(capability) {
        Mode::Explicit(list) => list.clone(),
        Mode::Unscoped => Vec::new(),
        Mode::Auto => ordered(
            slots
                .iter()
                .filter(|slot| slot.declares_usable(capability))
                .map(|slot| {
                    let priority = slot
                        .declaration
                        .as_ref()
                        .and_then(|declaration| declaration.priority(capability));
                    (slot.id.clone(), priority)
                })
                .collect(),
        ),
    }
}

/// 按优先级排:数值小的在前,没写按 [`param::DEFAULT_PRIORITY`],并列按 id 的字母序。
pub(crate) fn ordered(mut candidates: Vec<(String, Option<u32>)>) -> Vec<String> {
    candidates.sort_by(|(a_id, a), (b_id, b)| {
        let a = a.unwrap_or(param::DEFAULT_PRIORITY);
        let b = b.unwrap_or(param::DEFAULT_PRIORITY);
        a.cmp(&b).then_with(|| a_id.cmp(b_id))
    });
    candidates.into_iter().map(|(id, _)| id).collect()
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
    /// 后端声明接收 Gateway 推来的音频(`SpeechAudio`,决策 0045),自己不再读麦克风。
    pub audio_input: bool,
    /// 后端声明接受词表(SetVocabulary)。
    pub supports_vocabulary: bool,
    /// 后端声明接受读深(PinyinCandidates,决策 0018)。
    pub supports_candidate_depth: bool,
    /// 后端声明在健康检查里带资源占用(`GetHealthResponse.resources`,决策 0026)。
    pub supports_resource_usage: bool,
    /// 后端声明接受批量按键(`PinyinKeyRequest.more_keys`,决策 0033)。
    pub supports_key_batch: bool,
    /// 后端声明自己会从用户的选词里学习(决策 0037)。
    pub self_learning: bool,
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

    /// 声明的优先级(越小越优先),规则与 `GetCapabilitiesResponse::priority` 相同:没写、不是 0 到
    /// [`param::MAX_PRIORITY`] 的整数都是 `None`,读的一方按 [`param::DEFAULT_PRIORITY`] 处理。
    pub fn priority(&self, capability: Capability) -> Option<u32> {
        let key = match capability {
            Capability::Pinyin => param::PINYIN_PRIORITY,
            Capability::Speech => param::SPEECH_PRIORITY,
        };
        let value: u32 = self.annotations.get(key)?.parse().ok()?;
        (value <= param::MAX_PRIORITY).then_some(value)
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
    // 写了列表时语音只看 speech_engines、拼音只看 pinyin_engines 里的后端;否则看全部。
    // 自动推导的列表就是全部声明者,所以两个以上是多引擎,不会走到下面的冲突分支。
    let list = engine_list(capability, slots, scope);
    let explicit = matches!(scope.mode(capability), Mode::Explicit(_));
    let in_scope = |slot: &&Slot| !explicit || list.contains(&slot.id);
    let scoped: Vec<&Slot> = slots.iter().filter(in_scope).collect();
    let declarers: Vec<&Slot> = scoped
        .iter()
        .copied()
        .filter(|slot| slot.declares_usable(capability))
        .collect();

    if list.len() >= 2 && !declarers.is_empty() {
        return multi_status(capability, &declarers, list.len());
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use super::*;

    /// 一个只有声明、没有连接的登记项。`priority` 是 `(能力, 注解里的值)`。
    fn declared(id: &str, capabilities: &[Capability], priority: Option<(Capability, &str)>) -> Slot {
        let config = BackendConfig::discovered(
            id.to_string(),
            PathBuf::from(format!("/run/pinshuo/{id}.sock")),
            None,
        );
        let mut slot = Slot::new(&config);
        let mut annotations = BTreeMap::new();
        if let Some((capability, value)) = priority {
            let key = match capability {
                Capability::Pinyin => param::PINYIN_PRIORITY,
                Capability::Speech => param::SPEECH_PRIORITY,
            };
            annotations.insert(key.to_string(), value.to_string());
        }
        slot.declaration = Some(Declaration {
            engine_id: id.to_string(),
            engine_version: String::new(),
            protocol_version: ENGINE_PROTOCOL_MAJOR,
            protocol_minor: 0,
            labels: BTreeMap::new(),
            annotations,
            capabilities: capabilities.iter().copied().collect::<BTreeSet<_>>(),
            engine_exclusive: false,
            speech_level: false,
            audio_input: false,
            supports_vocabulary: false,
            supports_candidate_depth: false,
            supports_resource_usage: false,
            supports_key_batch: false,
            self_learning: false,
        });
        slot
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn auto() -> Scope {
        Scope {
            speech: Mode::Auto,
            pinyin: Mode::Auto,
        }
    }

    #[test]
    fn smaller_priority_comes_first_and_ties_follow_the_id() {
        assert_eq!(
            ordered(vec![
                ("b".into(), Some(10)),
                ("a".into(), Some(20)),
                ("c".into(), Some(10)),
            ]),
            ids(&["b", "c", "a"])
        );
    }

    #[test]
    fn a_missing_priority_counts_as_the_default() {
        // 默认 100:比它小的排前面,比它大的排后面,恰好 100 的和没写的并列,按 id。
        assert_eq!(
            ordered(vec![
                ("z".into(), None),
                ("a".into(), Some(101)),
                ("m".into(), Some(5)),
                ("b".into(), Some(100)),
            ]),
            ids(&["m", "b", "z", "a"])
        );
    }

    #[test]
    fn the_declared_priority_is_read_from_the_stored_annotation() {
        let slot = declared("x", &[Capability::Pinyin], Some((Capability::Pinyin, "7")));
        let declaration = slot.declaration.as_ref().unwrap();
        assert_eq!(declaration.priority(Capability::Pinyin), Some(7));
        assert_eq!(declaration.priority(Capability::Speech), None);
        let bad = declared("y", &[Capability::Pinyin], Some((Capability::Pinyin, "70000")));
        assert_eq!(bad.declaration.unwrap().priority(Capability::Pinyin), None, "超过上限按没写");
    }

    #[test]
    fn the_list_is_the_same_for_every_arrival_order() {
        // 优先级 10、30、没写(默认 100):不论登记顺序,列表都一样。
        let backends: [(&str, Option<&str>); 3] = [("doubao", Some("10")), ("sogou", Some("30")), ("qqpinyin", None)];
        let expected = ids(&["doubao", "sogou", "qqpinyin"]);
        let permutations = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        for perm in permutations {
            let slots: Vec<Slot> = perm
                .iter()
                .map(|&i| {
                    let (id, priority) = backends[i];
                    declared(id, &[Capability::Pinyin], priority.map(|v| (Capability::Pinyin, v)))
                })
                .collect();
            assert_eq!(engine_list(Capability::Pinyin, &slots, &auto()), expected, "{perm:?}");
        }
    }

    #[test]
    fn auto_with_no_declarer_is_not_configured_and_not_a_conflict() {
        let slots = vec![declared("a", &[Capability::Speech], None)];
        let status = capability_status(Capability::Pinyin, &slots, &auto());
        assert_eq!(status.route, None);
        assert!(!status.usable());
        assert!(matches!(status.reason, StatusReason::NotConfigured), "{status:?}");
    }

    #[test]
    fn auto_with_one_declarer_routes_to_it() {
        let slots = vec![declared("a", &[Capability::Pinyin], None)];
        let status = capability_status(Capability::Pinyin, &slots, &auto());
        assert_eq!(status.route.as_deref(), Some("a"));
        assert!(!matches!(status.reason, StatusReason::Conflict));
    }

    #[test]
    fn auto_with_two_declarers_is_multi_not_a_conflict() {
        let slots = vec![
            declared("a", &[Capability::Pinyin], None),
            declared("b", &[Capability::Pinyin], None),
        ];
        let status = capability_status(Capability::Pinyin, &slots, &auto());
        assert_eq!(status.route, None, "多后端没有单一路由");
        assert!(!matches!(status.reason, StatusReason::Conflict), "{status:?}");
        assert_eq!(engine_list(Capability::Pinyin, &slots, &auto()), ids(&["a", "b"]));
    }

    #[test]
    fn explicit_list_ignores_a_late_declarer() {
        let scope = Scope {
            speech: Mode::Unscoped,
            pinyin: Mode::Explicit(ids(&["a", "b"])),
        };
        let slots = vec![
            declared("a", &[Capability::Pinyin], None),
            declared("b", &[Capability::Pinyin], None),
            declared("late", &[Capability::Pinyin], Some((Capability::Pinyin, "1"))),
        ];
        assert_eq!(engine_list(Capability::Pinyin, &slots, &scope), ids(&["a", "b"]));
        let status = capability_status(Capability::Pinyin, &slots, &scope);
        assert_eq!(status.route, None, "两项列表是多后端");
        assert!(!matches!(status.reason, StatusReason::Conflict));
    }

    #[test]
    fn unscoped_keeps_the_conflict_for_two_declarers() {
        let scope = Scope::default();
        let slots = vec![
            declared("a", &[Capability::Pinyin], None),
            declared("b", &[Capability::Pinyin], None),
        ];
        assert_eq!(engine_list(Capability::Pinyin, &slots, &scope), Vec::<String>::new());
        let status = capability_status(Capability::Pinyin, &slots, &scope);
        assert!(matches!(status.reason, StatusReason::Conflict), "{status:?}");
        assert_eq!(status.route, None);
    }

    #[test]
    fn unscoped_with_one_declarer_routes_to_it() {
        let scope = Scope::default();
        let slots = vec![declared("a", &[Capability::Pinyin], None)];
        assert_eq!(capability_status(Capability::Pinyin, &slots, &scope).route.as_deref(), Some("a"));
    }
}
