//! Gateway handle: starts background tasks, queries and subscribes to status, and obtains a backend handle for a capability.

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use tokio::sync::{oneshot, watch, Notify};
use tokio::task::JoinHandle;
use tonic::transport::Channel;

use crate::backend::{self, is_transport_code, Failure};
use crate::config::{BackendConfig, GatewayConfig};
use crate::discovery::{self, DiscoveryReport};
use crate::error::{CallError, GatewayError};
use crate::route::{self, Declaration, Mode, Observed, Scope, Slot};
use crate::status::{Capability, CapabilityStatus, ServiceState, Snapshot, StatusReason};
use crate::traffic::{Outcome, TrafficMeter};
use crate::restart;
use crate::vocabulary::{Corrected, VocabularySource};

/// The list of background tasks. The Gateway and the periodic rescan share it: when the rescan registers a new backend, it adds that backend's supervision task to the list; dropping the Gateway aborts them all.
pub(crate) type TaskList = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// A running Gateway. Dropping it stops all background tasks (including supervision tasks of backends registered later).
pub struct Gateway {
    inner: Arc<Inner>,
    rx: watch::Receiver<Snapshot>,
    tasks: TaskList,
    config: GatewayConfig,
    discovery: DiscoveryReport,
}

/// The backend connection currently routed to a capability: registration index, supervision generation and backend epoch.
///
/// - `generation`: the number of times the supervision task has established a connection for this backend. Incremented when reconnecting after a health check or a call finds a disconnect.
/// - `epoch`: the backend's epoch. Incremented each time a new transport connection (TCP or Unix socket) is established, by the connector (see `backend::connect`);
///   also incremented when a health check reports the backend unavailable (see `Inner::mark_unavailable`).
///   When tonic reconnects transparently between two calls, the supervision task does not notice (no disconnect is observed), but the transport connection is necessarily rebuilt and the epoch necessarily increments.
///   So it can detect by itself that "the backend restarted within a health-check interval", without relying on the health check seeing it unavailable, and without relying on the instance identifier in the contract.
///   Even if the backend did not reconnect and only reported unavailable, the epoch changes, so a composition does not continue on the backend after it recovers.
///
/// When the connection drops, reconnects, the backend becomes unavailable, or the capability becomes unavailable, it is no longer the same as a `Link` obtained earlier.
/// A session uses it to judge whether its pinyin composition still belongs to the current connection (see `frontend::pinyin::sync_link`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Link {
    index: usize,
    generation: u64,
    epoch: u64,
}

#[cfg(test)]
impl Link {
    /// Creates a connection identifier in unit tests (does not connect to any backend).
    pub(crate) fn for_test(index: usize) -> Self {
        Self {
            index,
            generation: 0,
            epoch: 0,
        }
    }
}

/// The two directories needed for scheduled restarts: the settings directory and the directory holding the control socket. If either is not configured, or the settings directory contains `off`, there are no scheduled restarts.
fn restart_dirs(config: &GatewayConfig) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let settings = config.gateway.settings_dir.as_deref().filter(|dir| !dir.is_empty() && *dir != "off")?;
    let run = config.gateway.discover.as_ref()?;
    Some((settings.into(), run.into()))
}

/// Registry table and status publication. Background tasks update backend status through it; external callers read through it.
pub(crate) struct Inner {
    slots: Mutex<Vec<Slot>>,
    tx: watch::Sender<Snapshot>,
    /// Config of each backend; the index is the same as the registration index. Registration only appends (decision 0035), so existing indexes do not change.
    configs: RwLock<Vec<BackendConfig>>,
    /// Engine list source of each backend (see [`Mode`]); status computation picks backends from it. Does not change after startup.
    scope: Scope,
    /// Epoch of each backend; the index is the same as the registration index. See [`Link::epoch`].
    epoch: RwLock<Vec<Arc<AtomicU64>>>,
    /// Call statistics of each backend; the index is the same as the registration index (decision 0034). Reconnection does not reset them.
    traffic: RwLock<Vec<Arc<TrafficMeter>>>,
    /// True while the Gateway is being dropped. Registering a new backend and adding a supervision task check it under the lock of [`TaskList`],
    /// so no new task can slip through after dropping.
    closing: AtomicBool,
    /// Vocabulary (hotwords and speech terms). Backend tasks send it to backends that declare the vocabulary capability; speech segments use it for local replacement.
    pub(crate) vocabulary: VocabularySource,
}

/// Even if the read-write lock is poisoned, the content is still taken out: these vectors are only appended during registration, so a panic midway does not invalidate the content.
fn read_vec<T>(lock: &RwLock<Vec<T>>) -> std::sync::RwLockReadGuard<'_, Vec<T>> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_vec_write<T>(lock: &RwLock<Vec<T>>) -> std::sync::RwLockWriteGuard<'_, Vec<T>> {
    lock.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Inner {
    /// Whether this backend is currently connected and its health check is available (scheduled restart uses it to judge "has it recovered"). An unregistered id counts as unavailable.
    pub(crate) fn engine_healthy(&self, id: &str) -> bool {
        self.lock()
            .iter()
            .find(|slot| slot.id == id)
            .is_some_and(|slot| slot.client.is_some() && slot.health.as_ref().is_some_and(|health| health.state.usable()))
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Vec<Slot>> {
        // Code holding the lock never panics; even if poisoned, the registry content is still valid, so take it out directly.
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn update(&self, index: usize, change: impl FnOnce(&mut Slot)) {
        let mut slots = self.lock();
        change(&mut slots[index]);
        let snapshot = route::compute(&slots, &self.scope);
        self.tx.send_replace(snapshot);
    }

    pub(crate) fn config(&self, index: usize) -> BackendConfig {
        read_vec(&self.configs)[index].clone()
    }

    /// The engine list of a capability right now (see [`Gateway::engine_list`]).
    pub(crate) fn engine_list(&self, capability: Capability) -> Vec<String> {
        let slots = self.lock();
        route::engine_list(capability, &slots, &self.scope)
    }

    /// Request timeout of a backend (used when calling).
    fn request_timeout(&self, index: usize) -> Duration {
        read_vec(&self.configs)[index].request_timeout()
    }

    /// Epoch counter of a backend. Handed to the connector, which increments it each time a new connection is established.
    pub(crate) fn epoch_counter(&self, index: usize) -> Arc<AtomicU64> {
        read_vec(&self.epoch)[index].clone()
    }

    /// Call statistics of a backend. The health-check loop takes and publishes them every 5 seconds.
    pub(crate) fn traffic_meter(&self, index: usize) -> Arc<TrafficMeter> {
        read_vec(&self.traffic)[index].clone()
    }

    fn epoch_now(&self, index: usize) -> u64 {
        read_vec(&self.epoch)[index].load(Ordering::SeqCst)
    }

    /// Incremented when a health check reports the backend unavailable. When the backend recovers on the same connection, the composition no longer belongs to it either.
    /// Disconnects, protocol incompatibility or call failures all make the supervision task re-establish the connection (the connector increments the epoch), so it is not counted again here.
    fn mark_unavailable(&self, index: usize) {
        read_vec(&self.epoch)[index].fetch_add(1, Ordering::SeqCst);
    }

    /// Registers a new backend (a socket found by the periodic rescan, decision 0035) and returns its index.
    ///
    /// If the same id is already registered, does nothing and returns `None`: the registry has only one slot per id.
    /// Append only: the indexes, connections and epochs of existing backends do not change, and [`Link`]s and handles obtained earlier still point at the same backend.
    /// The lock order is fixed: the registry lock comes first, then the locks on each vector.
    pub(crate) fn register(&self, config: BackendConfig) -> Option<usize> {
        let mut slots = self.lock();
        if slots.iter().any(|slot| slot.id == config.id) {
            return None;
        }
        let index = slots.len();
        read_vec_write(&self.configs).push(config.clone());
        read_vec_write(&self.epoch).push(Arc::new(AtomicU64::new(0)));
        read_vec_write(&self.traffic).push(TrafficMeter::new(&config.id, Instant::now()));
        slots.push(Slot::new(&config));
        self.tx.send_replace(route::compute(&slots, &self.scope));
        Some(index)
    }

    /// Records a new connection and increments the epoch. Returns the wake-up signal dedicated to this connection, for the health-check loop.
    pub(crate) fn set_connected(
        &self,
        index: usize,
        client: EngineServiceClient<Channel>,
        declaration: Declaration,
        health: Observed,
    ) -> Arc<Notify> {
        let wake = Arc::new(Notify::new());
        self.update(index, |slot| {
            slot.generation += 1;
            slot.wake = wake.clone();
            slot.client = Some(client);
            slot.declaration = Some(declaration);
            slot.health = Some(health);
        });
        wake
    }

    pub(crate) fn set_health(&self, index: usize, health: Observed) {
        self.update(index, |slot| {
            // Only accept the health result while still connected; a stale result after a disconnect does not overwrite the disconnect reason.
            if slot.client.is_some() {
                if health.state == ServiceState::Unavailable {
                    self.mark_unavailable(index);
                }
                slot.health = Some(health);
            }
        });
    }

    pub(crate) fn set_down(&self, index: usize, failure: Failure) {
        self.update(index, |slot| {
            slot.client = None;
            slot.health = None;
            slot.down = failure;
        });
    }

    pub(crate) fn set_incompatible(&self, index: usize, declaration: Declaration, detail: String) {
        self.update(index, |slot| {
            slot.client = None;
            slot.health = None;
            slot.declaration = Some(declaration);
            slot.down = Failure::new(StatusReason::ProtocolMismatch, detail);
        });
    }

    /// The caller found the backend disconnected or timed out during a request: marks it unavailable and wakes that connection's health-check loop to reconnect.
    ///
    /// Only takes effect for the connection generation at handle creation. A mismatched epoch means the backend has already reconnected, so this failure belongs to the old connection and is ignored;
    /// if the connection is already disconnected, the state is already unavailable, and it is also ignored: it does not overwrite the reason and wakes no task.
    pub(crate) fn report_failure(&self, index: usize, generation: u64, failure: Failure) {
        let mut slots = self.lock();
        let slot = &mut slots[index];
        if slot.generation != generation || slot.client.is_none() {
            return;
        }
        slot.client = None;
        slot.health = None;
        slot.down = failure;
        slot.wake.notify_one();
        self.tx
            .send_replace(route::compute(&slots, &self.scope));
    }
}

impl Gateway {
    /// Registers backends, starts background tasks, and waits for each backend's first attempt to finish (success or failure).
    ///
    /// If a backend is temporarily unavailable, startup still succeeds; that backend's capability shows as unavailable and recovers automatically when the backend comes online.
    /// If two backends declare the same capability, returns [`GatewayError::Conflict`].
    ///
    /// If the config has `gateway.discover`, it first scans the directory, probes backends, and fills in the registry and engine lists (decision 0029),
    /// then starts as usual with the filled-in config; [`Gateway::config`] returns the filled-in config.
    pub async fn start(config: GatewayConfig) -> Result<Gateway, GatewayError> {
        let (config, discovery) = discovery::expand(config).await?;
        let scope = scope_of(&config);
        let slots: Vec<Slot> = config.backend.iter().map(Slot::new).collect();
        let (tx, rx) = watch::channel(route::compute(&slots, &scope));
        let inner = Arc::new(Inner {
            slots: Mutex::new(slots),
            tx,
            configs: RwLock::new(config.backend.clone()),
            scope,
            epoch: RwLock::new(
                (0..config.backend.len())
                    .map(|_| Arc::new(AtomicU64::new(0)))
                    .collect(),
            ),
            traffic: RwLock::new(
                config
                    .backend
                    .iter()
                    .map(|backend| TrafficMeter::new(&backend.id, Instant::now()))
                    .collect(),
            ),
            closing: AtomicBool::new(false),
            vocabulary: VocabularySource::from_setting(config.gateway.vocabulary_dir.as_deref()),
        });

        let mut gateway = Gateway {
            inner: inner.clone(),
            rx,
            tasks: Arc::new(Mutex::new(Vec::new())),
            config,
            discovery,
        };
        let mut first_attempts = Vec::new();
        for index in 0..gateway.config.backend.len() {
            let (ready_tx, ready_rx) = oneshot::channel();
            gateway.spawn(backend::supervise(inner.clone(), index, ready_tx));
            first_attempts.push(ready_rx);
        }
        // Every attempt has a timeout, so there is no infinite wait here. If a task ends abnormally, the receiver gets an error, which is ignored.
        for attempt in first_attempts {
            let _ = attempt.await;
        }
        gateway.check_startup_conflicts()?;
        // When the list is derived by auto-registration, the report records the list as of startup (decision 0035 D6). When a list was written, this is `None`.
        gateway.discovery.speech_engines = gateway.auto_list(Capability::Speech);
        gateway.discovery.pinyin_engines = gateway.auto_list(Capability::Pinyin);
        // The periodic rescan starts only after the first attempt and the conflict check; results during startup are already reflected above.
        if let Some(settings) = discovery::rescan_settings(&gateway.config) {
            let tasks = gateway.tasks.clone();
            let loop_inner = inner.clone();
            gateway.spawn(discovery::rescan(loop_inner, tasks, settings));
        }
        // Scheduled engine restart (decision 0051): needs a settings directory, and the auto-registration directory that holds the control socket.
        if let Some((settings_dir, run_dir)) = restart_dirs(&gateway.config) {
            let probe = inner.clone();
            gateway.spawn(restart::run(settings_dir, run_dir, move |id| probe.engine_healthy(id)));
        }
        Ok(gateway)
    }

    /// Starts a background task in the Gateway's task list.
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        spawn_into(&self.inner, &self.tasks, task);
    }

    /// If a capability is derived from auto-registration, returns the current list; otherwise `None`.
    fn auto_list(&self, capability: Capability) -> Option<Vec<String>> {
        let auto = match capability {
            Capability::Speech => matches!(self.inner.scope.speech, Mode::Auto),
            Capability::Pinyin => matches!(self.inner.scope.pinyin, Mode::Auto),
        };
        auto.then(|| self.engine_list(capability))
    }

    fn check_startup_conflicts(&self) -> Result<(), GatewayError> {
        let slots = self.inner.lock();
        for capability in Capability::ALL {
            // When a list is written or derived from auto-registration, the list decides; conflicts are not judged by the declared count.
            if !route::engine_list(capability, &slots, &self.inner.scope).is_empty() {
                continue;
            }
            let ids: Vec<&str> = slots
                .iter()
                .filter(|slot| slot.declares_usable(capability))
                .map(|slot| slot.id.as_str())
                .collect();
            if ids.len() > 1 {
                let backends = ids.join("、");
                return Err(GatewayError::Conflict {
                    capability,
                    backends,
                });
            }
        }
        Ok(())
    }

    /// What auto-registration did (an empty report when auto-registration is off). `speech_engines` and `pinyin_engines` are the lists derived at startup,
    /// later registrations do not change them; for the current list use [`Gateway::engine_list`].
    pub fn discovery(&self) -> &DiscoveryReport {
        &self.discovery
    }

    /// The config used at startup. With auto-registration on, it does not contain the derived engine lists, nor backends registered later;
    /// for the current list use [`Gateway::engine_list`], and for which backends are registered use [`Gateway::registered_ids`].
    pub fn config(&self) -> &GatewayConfig {
        &self.config
    }

    /// The current engine list of a capability, in order (priority). If the list is written in config, it is the configured one; if auto-registration is on and it is not written,
    /// it is derived from the current registry (backends that declare the capability and are protocol-compatible). Recomputed on every call; reads the registry as of the call.
    pub fn engine_list(&self, capability: Capability) -> Vec<String> {
        self.inner.engine_list(capability)
    }

    /// Whether speech is multi-engine (two or more items in the list, decision 0007). Reads the list once.
    pub fn multi_speech(&self) -> bool {
        self.engine_list(Capability::Speech).len() >= 2
    }

    /// Whether pinyin is multi-backend (two or more items in the list, decision 0009). Reads the list once.
    pub fn multi_pinyin(&self) -> bool {
        self.engine_list(Capability::Pinyin).len() >= 2
    }

    /// All backend ids in the current registry, in registration order (those at startup first, later ones in the order they were registered).
    /// Whether this backend is currently connected and its health check is available (decision 0051; used by the management service's engine list).
    pub(crate) fn engine_healthy(&self, id: &str) -> bool {
        self.inner.engine_healthy(id)
    }

    /// Directory holding the engine container's control sockets: the directory auto-registration scans. None when auto-registration is off.
    pub(crate) fn control_dir(&self) -> Option<std::path::PathBuf> {
        self.config.gateway.discover.as_ref().map(std::path::PathBuf::from)
    }

    pub fn registered_ids(&self) -> Vec<String> {
        self.inner.lock().iter().map(|slot| slot.id.clone()).collect()
    }

    /// Snapshot of all current status.
    pub fn snapshot(&self) -> Snapshot {
        self.rx.borrow().clone()
    }

    /// Current status of one capability.
    pub fn capability(&self, capability: Capability) -> CapabilityStatus {
        // The snapshot always contains all capabilities, so this does not fail here.
        self.snapshot()
            .capability(capability)
            .cloned()
            .unwrap_or(CapabilityStatus {
                capability,
                state: crate::status::ServiceState::Unavailable,
                reason: StatusReason::NotConfigured,
                detail: "the status snapshot is missing this capability".to_string(),
                route: None,
            })
    }

    /// Subscribes to status changes. A receiver's `borrow` always gets the latest snapshot; `changed` returns when a new snapshot arrives.
    pub fn subscribe(&self) -> watch::Receiver<Snapshot> {
        self.rx.clone()
    }

    /// The handle of the backend `held` refers to, for an in-progress single-backend composition: usable even when that backend is not the current route (after a second backend is registered).
    /// Returns unavailable when the backend is not connected. Only reads the registry; issues no call.
    pub(crate) fn backend_at(&self, held: Link, capability: Capability) -> Result<BackendHandle, GatewayError> {
        let index = held.index;
        let slots = self.inner.lock();
        let unavailable = || GatewayError::Unavailable {
            capability,
            reason: StatusReason::Unreachable,
            detail: "the backend the composition belongs to is not connected".to_string(),
        };
        let slot = slots.get(index).ok_or_else(unavailable)?;
        let client = slot.client.clone().ok_or_else(unavailable)?;
        // As with routing: when the health state is unavailable, no handle is given, so calls cannot reach the backend.
        if !slot.health.as_ref().is_some_and(|observed| observed.state.usable()) {
            return Err(unavailable());
        }
        Ok(BackendHandle {
            index,
            generation: slot.generation,
            epoch: self.inner.epoch_now(index),
            id: slot.id.clone(),
            client,
            timeout: self.inner.request_timeout(index),
            meter: self.inner.traffic_meter(index),
            inner: self.inner.clone(),
        })
    }

    /// The current connection of the backend `held` refers to; `None` when not connected. Only looks at this one backend, not the capability's routing:
    /// a single-backend composition uses it to judge whether its connection still exists, and this stays true after a second backend is registered and routing becomes multi-backend.
    pub(crate) fn current_link_of(&self, held: Link) -> Option<Link> {
        let index = held.index;
        let slots = self.inner.lock();
        let slot = slots.get(index)?;
        slot.client.as_ref()?;
        // As with routing: an unavailable health state (connection still there) also counts as no connection, so the composition or segment ends.
        if !slot.health.as_ref().is_some_and(|observed| observed.state.usable()) {
            return None;
        }
        Some(Link {
            index,
            generation: slot.generation,
            epoch: self.inner.epoch_now(index),
        })
    }

    /// The backend connection a capability currently lives on. Returns `None` when the capability is unavailable, has no route, or has no connection.
    ///
    /// Only reads the registry; issues no calls.
    pub(crate) fn link_for(&self, capability: Capability) -> Option<Link> {
        let slots = self.inner.lock();
        let status = route::capability_status(capability, &slots, &self.inner.scope);
        if !status.usable() {
            return None;
        }
        let id = status.route?;
        let index = slots.iter().position(|slot| slot.id == id)?;
        let slot = &slots[index];
        slot.client.as_ref()?;
        Some(Link {
            index,
            generation: slot.generation,
            epoch: self.inner.epoch_now(index),
        })
    }

    /// Whether the speech backend declares an input level (SpeechLevel). No speech backend, no connection, or no declaration is false. Reads the registry only.
    pub(crate) fn speech_level_declared(&self) -> bool {
        let slots = self.inner.lock();
        let status =
            route::capability_status(Capability::Speech, &slots, &self.inner.scope);
        if !status.usable() {
            return false;
        }
        let Some(id) = status.route else {
            return false;
        };
        slots
            .iter()
            .find(|slot| slot.id == id)
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.speech_level)
    }

    /// Whether the speech backend declares audio input (`SpeechAudio`, decision 0045). No speech backend, no connection, or no declaration is false. Reads the registry only.
    pub(crate) fn audio_input_declared(&self) -> bool {
        let slots = self.inner.lock();
        let status =
            route::capability_status(Capability::Speech, &slots, &self.inner.scope);
        if !status.usable() {
            return false;
        }
        let Some(id) = status.route else {
            return false;
        };
        slots
            .iter()
            .find(|slot| slot.id == id)
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.audio_input)
    }

    /// Whether a backend declares audio input (`SpeechAudio`).
    pub(crate) fn audio_input_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .filter(|slot| slot.client.is_some())
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.audio_input)
    }

    /// The current connection of one engine in multi-engine speech. Returns `None` when there is no such backend, no connection, or it does not declare speech. Reads the registry only.
    pub(crate) fn link_of(&self, id: &str) -> Option<Link> {
        self.link_of_capability(id, Capability::Speech)
    }

    /// The current connection of one backend among the multi-pinyin backends. Returns `None` when there is no such backend, no connection, or it does not declare pinyin. Reads the registry only.
    pub(crate) fn pinyin_link_of(&self, id: &str) -> Option<Link> {
        self.link_of_capability(id, Capability::Pinyin)
    }

    fn link_of_capability(&self, id: &str, capability: Capability) -> Option<Link> {
        let slots = self.inner.lock();
        let index = slots.iter().position(|slot| slot.id == id)?;
        let slot = &slots[index];
        slot.client.as_ref()?;
        slot.declares_usable(capability).then(|| Link {
            index,
            generation: slot.generation,
            epoch: self.inner.epoch_now(index),
        })
    }

    /// Performs vocabulary replacement on one final recognition result and computes its score (when `voice_fuzzy_correction` is on, it also does pronunciation fuzzy matching of hotwords, decision 0036).
    /// When the vocabulary is off, `voice_correction = false`, or the vocabulary has no usable rules, the text is returned unchanged with score 0. Processed only in memory; not logged.
    /// Single engine uses this: there is no other channel to compare against, so fuzzy matching has no consensus protection.
    pub(crate) fn correct_speech(&self, raw: &str) -> Corrected {
        self.correct_speech_with(raw, self.config.gateway.voice_fuzzy_correction)
    }

    /// Only does exact replacement (0008), not pronunciation fuzzy matching. Multi-engine uses this when each path's final result arrives; fuzzy matching waits until all paths have arrived
    /// and can be compared with one another (consensus protection); see [`Gateway::fuzzy_speech`].
    pub(crate) fn correct_speech_exact(&self, raw: &str) -> Corrected {
        self.correct_speech_with(raw, false)
    }

    fn correct_speech_with(&self, raw: &str, fuzzy: bool) -> Corrected {
        if self.config.gateway.voice_correction {
            let (vocabulary, _) = self.inner.vocabulary.current();
            if !vocabulary.is_empty() {
                return vocabulary.correct(raw, fuzzy);
            }
        }
        Corrected {
            text: raw.to_string(),
            replaced: 0,
            score: 0,
        }
    }

    /// Multi-engine: performs pronunciation fuzzy matching on one path's text (already exact-replaced); `peers` is the text of the other channels (consensus protection, decision 0036).
    /// If either `voice_correction` or `voice_fuzzy_correction` is false, or the vocabulary is empty, returns unchanged; `score` is the increment of the sort score.
    pub(crate) fn fuzzy_speech(&self, text: &str, peers: &[&str]) -> Corrected {
        if self.config.gateway.voice_correction && self.config.gateway.voice_fuzzy_correction {
            let (vocabulary, _) = self.inner.vocabulary.current();
            if !vocabulary.is_empty() {
                return vocabulary.fuzzy_with_peers(text, peers);
            }
        }
        Corrected {
            text: text.to_string(),
            replaced: 0,
            score: 0,
        }
    }

    /// Whether a backend declares an input level (SpeechLevel).
    pub(crate) fn speech_level_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .filter(|slot| slot.client.is_some())
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.speech_level)
    }

    /// Whether a backend declares reading-deep (PinyinCandidates, decision 0018).
    pub(crate) fn pinyin_depth_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .filter(|slot| slot.client.is_some())
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.supports_candidate_depth)
    }

    /// Whether a backend declares batch keys (`key-batch`, decision 0033).
    pub(crate) fn pinyin_key_batch_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .filter(|slot| slot.client.is_some())
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.supports_key_batch)
    }

    /// Whether a backend declares that it learns by itself (`self-learning`, decision 0037). No connection or no declaration counts as not learning.
    pub(crate) fn pinyin_self_learning_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.self_learning)
    }

    /// Obtains the speech handle for a given backend (multi-engine speech gets each engine by id). Returns an error when the backend has no connection, does not declare speech, or the health check reports it unavailable.
    pub(crate) fn speech_backend(&self, id: &str) -> Result<BackendHandle, GatewayError> {
        self.backend_by_id(id, Capability::Speech)
    }

    /// Obtains the pinyin handle for a given backend (multi-backend pinyin gets each backend by id). Conditions as in [`Gateway::speech_backend`].
    pub(crate) fn pinyin_backend(&self, id: &str) -> Result<BackendHandle, GatewayError> {
        self.backend_by_id(id, Capability::Pinyin)
    }

    fn backend_by_id(
        &self,
        id: &str,
        capability: Capability,
    ) -> Result<BackendHandle, GatewayError> {
        let slots = self.inner.lock();
        let unavailable = |reason: StatusReason, detail: String| GatewayError::Unavailable {
            capability,
            reason,
            detail,
        };
        let index = slots.iter().position(|slot| slot.id == id).ok_or_else(|| {
            unavailable(StatusReason::NotConfigured, format!("no backend registered as {id}"))
        })?;
        let slot = &slots[index];
        let client = match (&slot.client, slot.declares_usable(capability)) {
            (Some(client), true) => client.clone(),
            (None, _) => return Err(unavailable(slot.down.reason, slot.down.detail.clone())),
            (Some(_), false) => {
                return Err(unavailable(
                    StatusReason::NotConfigured,
                    format!("backend {id} does not declare the {capability} capability"),
                ))
            }
        };
        if let Some(observed) = &slot.health {
            if observed.state == ServiceState::Unavailable {
                return Err(unavailable(observed.reason, observed.detail.clone()));
            }
        }
        Ok(BackendHandle {
            index,
            generation: slot.generation,
            epoch: self.inner.epoch_now(index),
            id: id.to_string(),
            client,
            timeout: self.inner.request_timeout(index),
            meter: self.inner.traffic_meter(index),
            inner: self.inner.clone(),
        })
    }

    /// Obtains the client handle for the backend of a capability. Returns an error when the capability is unavailable (any unavailability other than degradation).
    pub fn backend_for(&self, capability: Capability) -> Result<BackendHandle, GatewayError> {
        let slots = self.inner.lock();
        let status = route::capability_status(capability, &slots, &self.inner.scope);
        let unavailable = || GatewayError::Unavailable {
            capability,
            reason: status.reason,
            detail: status.detail.clone(),
        };
        if !status.usable() {
            return Err(unavailable());
        }
        let id = status.route.clone().ok_or_else(unavailable)?;
        let index = slots
            .iter()
            .position(|slot| slot.id == id)
            .ok_or_else(unavailable)?;
        let client = slots[index].client.clone().ok_or_else(unavailable)?;
        Ok(BackendHandle {
            index,
            generation: slots[index].generation,
            epoch: self.inner.epoch_now(index),
            id,
            client,
            timeout: self.inner.request_timeout(index),
            meter: self.inner.traffic_meter(index),
            inner: self.inner.clone(),
        })
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        // First set `closing` under the task list's lock, then abort: no new task can be added after this (see `spawn_into`).
        let tasks = self.tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.inner.closing.store(true, Ordering::SeqCst);
        for task in tasks.iter() {
            task.abort();
        }
    }
}

/// Starts a background task and records it in the task list. Once the Gateway is being dropped it no longer starts, so no new supervision task can leak after dropping.
pub(crate) fn spawn_into(
    inner: &Inner,
    tasks: &TaskList,
    task: impl Future<Output = ()> + Send + 'static,
) {
    let mut tasks = tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if inner.closing.load(Ordering::SeqCst) {
        return;
    }
    tasks.push(tokio::spawn(task));
}

/// Client handle for a backend. Calls go through [`BackendHandle::call`] with a timeout.
pub struct BackendHandle {
    index: usize,
    /// The connection generation at handle creation. If the backend reconnects later, failures of this handle no longer affect the new connection.
    generation: u64,
    /// The backend epoch at handle creation (see [`Link::epoch`]).
    epoch: u64,
    id: String,
    client: EngineServiceClient<Channel>,
    timeout: Duration,
    /// Call statistics of this backend; `call` records one entry each time.
    meter: Arc<TrafficMeter>,
    inner: Arc<Inner>,
}

impl BackendHandle {
    /// Backend identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Request timeout.
    pub fn request_timeout(&self) -> Duration {
        self.timeout
    }

    /// The connection this handle corresponds to. Compared with the result of [`Gateway::link_for`] to judge whether the connection has changed since the handle was obtained.
    pub(crate) fn link(&self) -> Link {
        Link {
            index: self.index,
            generation: self.generation,
            epoch: self.epoch,
        }
    }

    /// The generated gRPC client. You get a copy and can use it freely.
    pub fn client(&self) -> EngineServiceClient<Channel> {
        self.client.clone()
    }

    /// Records one speech segment (decision 0034): `audio` is the duration from press to release (audio does not pass through the Gateway, so the key press duration approximates it),
    /// `wait` is the duration from release until the final text arrives. Used only for statistics of real-time factor and waiting; contains no text.
    pub fn note_speech_segment(&self, audio: Duration, wait: Duration) {
        self.meter.record_segment(Instant::now(), audio, wait);
    }

    /// Executes one backend call with a timeout.
    ///
    /// - Timeout: returns [`CallError::Timeout`]; the backend's capability is marked unavailable (reason timeout), and the background task reconnects.
    /// - Transport failure (unavailable, connection interrupted, etc.): returns [`CallError::Status`]; the capability is marked unavailable, and the background task reconnects.
    /// - Other gRPC errors are only returned to the caller and do not change the capability state.
    ///
    /// Business errors (such as ENGINE_UNAVAILABLE returned by the engine) are in the response, interpreted by the caller; not handled here.
    pub async fn call<T, F>(&self, request: F) -> Result<T, CallError>
    where
        F: Future<Output = Result<T, tonic::Status>>,
    {
        self.call_units(0, request).await
    }

    /// Same as [`BackendHandle::call`], and tells the call statistics how many units this call carries (pinyin key presses pass 1).
    /// Successful calls with units are counted separately as "time per unit", so they are not mixed with the time of calls such as selecting words, resetting, or reading candidates (decision 0034).
    pub async fn call_units<T, F>(&self, units: u32, request: F) -> Result<T, CallError>
    where
        F: Future<Output = Result<T, tonic::Status>>,
    {
        // Count one call (decision 0034): record the outcome and duration at the end; if the caller drops this Future midway, it is recorded as abandoned.
        let metered = self.meter.begin(units);
        match tokio::time::timeout(self.timeout, request).await {
            Ok(Ok(value)) => {
                metered.finish(Outcome::Ok);
                Ok(value)
            }
            Ok(Err(status)) => {
                metered.finish(Outcome::Error);
                let code = status.code();
                if is_transport_code(code) {
                    self.inner.report_failure(
                        self.index,
                        self.generation,
                        Failure::from_status(&status),
                    );
                }
                Err(CallError::Status {
                    backend: self.id.clone(),
                    code,
                })
            }
            Err(_) => {
                metered.finish(Outcome::Timeout);
                self.inner.report_failure(
                    self.index,
                    self.generation,
                    Failure::timeout(self.timeout),
                );
                Err(CallError::Timeout {
                    backend: self.id.clone(),
                    after: self.timeout,
                })
            }
        }
    }
}

/// Engine list source for each capability: if a list is written, use it; if not written but auto-registration is on, it is derived from the registry; if neither, keep the original
/// "one declarer provides the capability, two means conflict" (decision 0035).
fn scope_of(config: &GatewayConfig) -> Scope {
    let mode = |list: &[String]| {
        if !list.is_empty() {
            Mode::Explicit(list.to_vec())
        } else if config.gateway.discover.is_some() {
            Mode::Auto
        } else {
            Mode::Unscoped
        }
    };
    Scope {
        speech: mode(&config.gateway.speech_engines),
        pinyin: mode(&config.gateway.pinyin_engines),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use pinshuo_backend_fake::{start as start_fake, FakeConfig, FakeServer, ListenAddr};
    use pinshuo_proto::Capability as Declared;

    use super::*;

    const WAIT: Duration = Duration::from_secs(10);

    /// Waits until the condition holds, at most `WAIT`.
    async fn until(what: &str, mut ok: impl FnMut() -> bool) {
        let poll = async {
            while !ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(WAIT, poll)
            .await
            .unwrap_or_else(|_| panic!("not satisfied within {WAIT:?}: {what}"));
    }

    async fn fake_pinyin(dir: &Path, id: &str) -> FakeServer {
        let config = FakeConfig {
            engine_id: id.to_string(),
            capabilities: vec![Declared::Pinyin],
            ..FakeConfig::default()
        };
        start_fake(ListenAddr::Unix(dir.join(format!("{id}.sock"))), config)
            .await
            .expect("fake backend should be able to start")
    }

    /// The periodic rescan runs every 50 milliseconds; the probe timeout is 400 milliseconds.
    fn gateway_config(dir: &Path) -> GatewayConfig {
        let text = format!(
            "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = {:?}\ndiscover_timeout_ms = 400\ndiscover_interval_ms = 50\n",
            dir.display().to_string()
        );
        GatewayConfig::from_toml_str(&text).expect("test config should be valid")
    }

    fn discovered(dir: &Path, id: &str) -> BackendConfig {
        BackendConfig::discovered(id.to_string(), PathBuf::from(dir.join(format!("{id}.sock"))), None)
    }

    #[tokio::test]
    async fn registering_an_id_twice_adds_one_slot_and_links_taken_before_stay_valid() {
        let dir = tempfile::tempdir().unwrap();
        let _alpha = fake_pinyin(dir.path(), "alpha").await;
        let gateway = Gateway::start(gateway_config(dir.path())).await.unwrap();
        until("alpha connected", || gateway.pinyin_link_of("alpha").is_some()).await;
        let link = gateway.pinyin_link_of("alpha").unwrap();

        let index = gateway.inner.register(discovered(dir.path(), "beta"));
        assert_eq!(index, Some(1), "a new id is appended at the end");
        assert_eq!(
            gateway.inner.register(discovered(dir.path(), "beta")),
            None,
            "registering the same id again does not add a slot"
        );
        assert_eq!(gateway.registered_ids(), ["alpha", "beta"]);
        assert_eq!(
            gateway.pinyin_link_of("alpha"),
            Some(link),
            "a connection obtained before registration is still the same after registration"
        );
    }

    #[tokio::test]
    async fn a_subscriber_receives_a_snapshot_that_contains_a_later_backend() {
        let dir = tempfile::tempdir().unwrap();
        let _alpha = fake_pinyin(dir.path(), "alpha").await;
        let gateway = Gateway::start(gateway_config(dir.path())).await.unwrap();
        let mut rx = gateway.subscribe();
        rx.borrow_and_update();

        gateway.inner.register(discovered(dir.path(), "beta"));

        assert!(rx.has_changed().unwrap(), "there should be a new snapshot after registration");
        let snapshot = rx.borrow_and_update().clone();
        assert!(snapshot.backends.iter().any(|b| b.id == "beta"), "{:?}", snapshot.backends);
    }

    #[tokio::test]
    async fn dropping_the_gateway_stops_the_supervisor_of_a_backend_registered_later() {
        let dir = tempfile::tempdir().unwrap();
        let _alpha = fake_pinyin(dir.path(), "alpha").await;
        let gateway = Gateway::start(gateway_config(dir.path())).await.unwrap();
        let tasks = gateway.tasks.clone();

        // A backend that appears only after startup is registered by the periodic rescan, and its supervision task is started.
        let _late = fake_pinyin(dir.path(), "late").await;
        until("late registered", || gateway.registered_ids().iter().any(|id| id == "late")).await;
        // alpha's supervision task, the periodic rescan, and late's supervision task.
        until("late's supervision task added to the task list", || tasks.lock().unwrap().len() >= 3).await;

        drop(gateway);

        until("after dropping the Gateway, all tasks end", || {
            tasks.lock().unwrap().iter().all(|task| task.is_finished())
        })
        .await;
    }
}
