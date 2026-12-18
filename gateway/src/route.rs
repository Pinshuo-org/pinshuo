//! Calculation of the routing table and capability states.
//!
//! [`compute`] and [`capability_status`] are pure functions: the input is each backend's most recent registration and observation,
//! and the output is the externally visible status. Rules:
//! - If exactly one backend declares a capability and its protocol version is compatible: route to it. The state is that backend's health;
//!   when the transport is not connected, it is unavailable, and the reason is the disconnect reason.
//! - If two or more backends declare the same capability: neither is routed, and the state is unavailable (declaration conflict). It never silently picks one.
//! - When `speech_engines` is configured, speech looks only at the backends in the list: one item routes to it; two or more is multi-engine speech,
//!   with no single route (`route` is empty), and the state is summarized over the engines: all available is available, some available is degraded, none available is unavailable.
//! - Pinyin is the same (`pinyin_engines`, decision 0009): one item routes to it; two or more is multi-pinyin-backend, with no single route,
//!   and the state is summarized over the backends (same rules as multi-engine speech).
//! - When no list is written and automatic registration (`gateway.discover`) is on, the list is derived from the current registry ([`engine_list`], decision 0035):
//!   protocol-compatible backends that declare the capability, ordered by priority. Since the derived list changes with registrations, two or more declarers mean multi-engine, not a conflict.
//! - If no backend declares it: if a protocol-incompatible backend declares it, the reason is protocol incompatibility; if some backend has not yet confirmed its capabilities,
//!   the reason is that backend's connection state; otherwise it is "not registered".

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

/// Where a capability's engine list comes from (decision 0035).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A list is written in the config: used as is, and later registrations do not change it.
    Explicit(Vec<String>),
    /// No list written and automatic registration on: derived from the current registry, recomputed on each read.
    Auto,
    /// No list written and automatic registration off: the list is empty, keeping the original semantics (one declarer provides the capability; two conflict).
    #[default]
    Unscoped,
}

/// Engine scope set by the config: the [`Mode`] for speech and for pinyin, each separately.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Scope {
    pub speech: Mode,
    pub pinyin: Mode,
}

impl Scope {
    /// The list source of a capability.
    pub fn mode(&self, capability: Capability) -> &Mode {
        match capability {
            Capability::Speech => &self.speech,
            Capability::Pinyin => &self.pinyin,
        }
    }
}

/// The current engine list of a capability (ordered backend ids).
///
/// Reads only `slots` and `scope`, not the arrival order, so the same set of backends yields the same result whatever order they registered in:
/// - `Explicit`: the list from the config, returned as is.
/// - `Auto`: protocol-compatible backends that declare the capability, ordered by [`ordered`] (lower priority value first; ties by id).
/// - `Unscoped`: empty.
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

/// Orders by priority: smaller values first; unset uses [`param::DEFAULT_PRIORITY`]; ties by id in alphabetical order.
pub(crate) fn ordered(mut candidates: Vec<(String, Option<u32>)>) -> Vec<String> {
    candidates.sort_by(|(a_id, a), (b_id, b)| {
        let a = a.unwrap_or(param::DEFAULT_PRIORITY);
        let b = b.unwrap_or(param::DEFAULT_PRIORITY);
        a.cmp(&b).then_with(|| a_id.cmp(b_id))
    });
    candidates.into_iter().map(|(id, _)| id).collect()
}

/// What a backend declares at capability discovery.
#[derive(Debug, Clone)]
pub(crate) struct Declaration {
    pub engine_id: String,
    /// The backend's self-reported version (free format), used only for display and troubleshooting.
    pub engine_version: String,
    pub protocol_version: u32,
    pub protocol_minor: u32,
    /// The backend's declared labels and annotations, kept as is (including keys the Gateway does not recognize).
    pub labels: BTreeMap<String, String>,
    pub annotations: BTreeMap<String, String>,
    pub capabilities: BTreeSet<Capability>,
    pub engine_exclusive: bool,
    /// The backend declares it can report the input level during recording (SpeechLevel).
    pub speech_level: bool,
    /// The backend declares it accepts audio pushed by the Gateway (`SpeechAudio`, decision 0045), and no longer reads the microphone itself.
    pub audio_input: bool,
    /// The backend declares it accepts vocabulary (SetVocabulary).
    pub supports_vocabulary: bool,
    /// The backend declares it accepts a whole-buffer read (PinyinCandidates, decision 0018).
    pub supports_candidate_depth: bool,
    /// The backend declares it reports resource usage in its health check (`GetHealthResponse.resources`, decision 0026).
    pub supports_resource_usage: bool,
    /// The backend declares it accepts batched keystrokes (`PinyinKeyRequest.more_keys`, decision 0033).
    pub supports_key_batch: bool,
    /// The backend declares it learns from the user's candidate choices itself (decision 0037).
    pub self_learning: bool,
}

impl Declaration {
    /// Checks the declaration against the spec and returns the problems (for logs only).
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

    /// The declared priority (lower is higher priority), with the same rule as `GetCapabilitiesResponse::priority`: unset, or not an integer from 0 to
    /// [`param::MAX_PRIORITY`], is `None`, and the reader treats it as [`param::DEFAULT_PRIORITY`].
    pub fn priority(&self, capability: Capability) -> Option<u32> {
        let key = match capability {
            Capability::Pinyin => param::PINYIN_PRIORITY,
            Capability::Speech => param::SPEECH_PRIORITY,
        };
        let value: u32 = self.annotations.get(key)?.parse().ok()?;
        (value <= param::MAX_PRIORITY).then_some(value)
    }
}

/// The backend's most recent health-check result (already mapped to the external state).
#[derive(Debug, Clone)]
pub(crate) struct Observed {
    pub state: ServiceState,
    pub reason: StatusReason,
    pub detail: String,
    /// Folded resource usage (see `resources.rs`). None if the feature is not declared or there is no reading.
    pub resources: Option<Resources>,
    /// Call statistics the Gateway itself measures (see `traffic.rs`), filled in by the health-check loop every 5 seconds. None if never called.
    pub traffic: Option<Traffic>,
}

/// One backend in the registry.
pub(crate) struct Slot {
    pub id: String,
    pub address: String,
    pub hosting: Hosting,
    pub location: Location,
    /// `Some` once connected and capability discovery is complete; `None` after disconnecting.
    pub client: Option<EngineServiceClient<Channel>>,
    /// Connection generation: incremented each time a new connection is made. A handle only applies to the generation it was created for,
    /// so a failure of an old handle does not hurt a backend that has already reconnected.
    pub generation: u64,
    /// Wake-up signal dedicated to this connection. Replaced with a new one after a disconnect, so wake-ups left over from the old connection do not affect the next one.
    pub wake: Arc<Notify>,
    /// The declaration from the most recent successful discovery. Kept after a disconnect.
    pub declaration: Option<Declaration>,
    /// The result of the most recent health check after connecting.
    pub health: Option<Observed>,
    /// The reason for not being connected.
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
            down: Failure::new(StatusReason::Starting, "connecting to backend"),
        }
    }

    /// Declares the capability with a compatible protocol version: takes part in routing and conflict checks.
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

/// Computes all states.
pub(crate) fn compute(slots: &[Slot], scope: &Scope) -> Snapshot {
    Snapshot {
        capabilities: Capability::ALL
            .into_iter()
            .map(|capability| capability_status(capability, slots, scope))
            .collect(),
        backends: slots.iter().map(backend_status).collect(),
    }
}

/// Computes the state and route of one capability.
pub(crate) fn capability_status(
    capability: Capability,
    slots: &[Slot],
    scope: &Scope,
) -> CapabilityStatus {
    // When a list is written, speech looks only at the backends in speech_engines and pinyin only at those in pinyin_engines; otherwise all of them.
    // The automatically derived list is all declarers, so two or more is multi-engine and never reaches the conflict branch below.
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
                    format!("backend {} has not yet confirmed capabilities: {}", slot.id, slot.down.detail),
                    None,
                )
            } else {
                (
                    ServiceState::Unavailable,
                    StatusReason::NotConfigured,
                    "no registered backend declares this capability".to_string(),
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
                    "backends {} all declare this capability; each capability can be provided by only one backend",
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

/// Summary state of a multi-engine capability (speech or pinyin): no single route. `configured` is the number of items in the configured list.
fn multi_status(capability: Capability, declarers: &[&Slot], configured: usize) -> CapabilityStatus {
    let what = match capability {
        Capability::Speech => "multi-engine speech",
        Capability::Pinyin => "multi-pinyin backends",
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
                "{what}: {}/{} lanes available (unavailable or degraded: {}{})",
                usable,
                configured,
                down.join("、"),
                if missing > 0 {
                    format!(";{missing} more lanes have not yet confirmed capabilities")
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
            "checking health".to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use super::*;

    /// A registry entry with a declaration only, no connection. `priority` is `(capability, value from annotation)`.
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
        // Default 100: lower ones sort first, higher ones after; exactly 100 ties with unset ones and sorts by id.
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
        assert_eq!(bad.declaration.unwrap().priority(Capability::Pinyin), None, "above the limit counts as unset");
    }

    #[test]
    fn the_list_is_the_same_for_every_arrival_order() {
        // Priorities 10, 30, and unset (default 100): the list is the same regardless of registration order.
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
        assert_eq!(status.route, None, "multiple backends have no single route");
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
        assert_eq!(status.route, None, "a two-item list is multiple backends");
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
