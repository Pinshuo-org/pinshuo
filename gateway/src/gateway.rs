//! Gateway 句柄:启动后台任务、查询和订阅状态、取得某能力的后端句柄。

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use tokio::sync::{oneshot, watch, Notify};
use tokio::task::JoinHandle;
use tonic::transport::Channel;

use crate::backend::{self, is_transport_code, Failure};
use crate::config::{BackendConfig, GatewayConfig};
use crate::discovery::{self, DiscoveryReport};
use crate::error::{CallError, GatewayError};
use crate::route::{self, Declaration, Observed, Scope, Slot};
use crate::status::{Capability, CapabilityStatus, ServiceState, Snapshot, StatusReason};
use crate::traffic::{Outcome, TrafficMeter};
use crate::vocabulary::{Corrected, VocabularySource};

/// 运行中的 Gateway。丢弃它会停止全部后台任务。
pub struct Gateway {
    inner: Arc<Inner>,
    rx: watch::Receiver<Snapshot>,
    tasks: Vec<JoinHandle<()>>,
    config: GatewayConfig,
    discovery: DiscoveryReport,
}

/// 某能力当前路由到的后端连接:登记序号、监督代数与后端代数。
///
/// - `generation`:监督任务为该后端建立连接的次数。健康检查或调用发现断开后重连时加一。
/// - `epoch`:该后端的代数。每建立一条新的传输连接(TCP 或 Unix socket)加一,由连接器递增(见 `backend::connect`);
///   健康检查报告该后端不可用时也加一(见 `Inner::mark_unavailable`)。
///   tonic 在两次调用之间透明重连时,监督任务不知情(没有观察到断开),但传输连接一定重建、代数一定加一。
///   所以它能发现"后端在健康检查间隔内重启"这件事本身,不依赖健康检查看到不可用,也不依赖契约里的实例标识。
///   后端即使没有重连、只是报告过不可用,代数也会变,组合不会在恢复后的后端上继续。
///
/// 连接断开、重连、后端不可用或能力不可用时,它与之前取得的 `Link` 不再相同。
/// 会话用它判断自己的拼音组合是否还属于当前连接(见 `frontend::pinyin::sync_link`)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Link {
    index: usize,
    generation: u64,
    epoch: u64,
}

/// 登记表和状态发布。后台任务通过它更新后端状态,外部通过它读取。
pub(crate) struct Inner {
    slots: Mutex<Vec<Slot>>,
    tx: watch::Sender<Snapshot>,
    configs: Vec<BackendConfig>,
    /// 配置的语音引擎和拼音后端(见 `GatewaySection::speech_engines`、`pinyin_engines`),
    /// 状态计算只在它们里面选对应能力的后端。
    scope: Scope,
    /// 每个后端的代数,下标与登记序号相同。见 [`Link::epoch`]。
    epoch: Vec<Arc<AtomicU64>>,
    /// 每个后端的调用统计,下标与登记序号相同(决策 0034)。连接重建不清零。
    traffic: Vec<Arc<TrafficMeter>>,
    /// 词表(热词和语音术语)。后端任务把它下发给声明了词表能力的后端;语音段用它做本地替换。
    pub(crate) vocabulary: VocabularySource,
}

impl Inner {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Vec<Slot>> {
        // 持锁的代码都不会 panic;即使中毒,登记表内容仍然有效,直接取出。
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
        self.configs[index].clone()
    }

    /// 某后端的代数计数。交给连接器,每建立一条新连接加一。
    pub(crate) fn epoch_counter(&self, index: usize) -> Arc<AtomicU64> {
        self.epoch[index].clone()
    }

    /// 某后端的调用统计。健康检查循环按 5 秒一次取出发布。
    pub(crate) fn traffic_meter(&self, index: usize) -> Arc<TrafficMeter> {
        self.traffic[index].clone()
    }

    fn epoch_now(&self, index: usize) -> u64 {
        self.epoch[index].load(Ordering::SeqCst)
    }

    /// 健康检查报告后端不可用时加一。后端在同一条连接上恢复时,组合也已经不属于它。
    /// 断开、协议不兼容或调用失败都会让监督任务重新建立连接,由连接器加一,这里不重复计。
    fn mark_unavailable(&self, index: usize) {
        self.epoch[index].fetch_add(1, Ordering::SeqCst);
    }

    /// 记录一次新连接,代数加一。返回本次连接专用的唤醒信号,交给健康检查循环。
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
            // 只在仍然连着时接受健康结果;断开后的旧结果不覆盖断开原因。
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

    /// 调用方在请求中发现后端断开或超时:标为不可用,并唤醒该连接的健康检查循环去重连。
    ///
    /// 只对句柄创建时的那一代连接生效。代数不符说明后端已经重连,这次失败属于旧连接,忽略;
    /// 连接已经断开时状态已经是不可用,也忽略,不覆盖原因、不唤醒任何任务。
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
    /// 登记后端、启动后台任务,并等每个后端完成第一次尝试(成功或失败)。
    ///
    /// 某个后端暂时不可用时仍然启动成功,该后端的能力显示为不可用,后端上线后自动恢复。
    /// 两个后端声明了同一能力时返回 [`GatewayError::Conflict`]。
    ///
    /// 配置里写了 `gateway.discover` 时,先扫描目录、探测后端、补全登记表和引擎列表(决策 0029),
    /// 之后用补全的配置照常启动;[`Gateway::config`] 返回的是补全后的配置。
    pub async fn start(config: GatewayConfig) -> Result<Gateway, GatewayError> {
        let (config, discovery) = discovery::expand(config).await?;
        let slots: Vec<Slot> = config.backend.iter().map(Slot::new).collect();
        let (tx, rx) = watch::channel(route::compute(&slots, &scope_of(&config)));
        let epoch = (0..config.backend.len())
            .map(|_| Arc::new(AtomicU64::new(0)))
            .collect();
        let inner = Arc::new(Inner {
            slots: Mutex::new(slots),
            tx,
            configs: config.backend.clone(),
            scope: scope_of(&config),
            epoch,
            traffic: (0..config.backend.len())
                .map(|_| TrafficMeter::new(Instant::now()))
                .collect(),
            vocabulary: VocabularySource::from_setting(config.gateway.vocabulary_dir.as_deref()),
        });

        let mut gateway = Gateway {
            inner: inner.clone(),
            rx,
            tasks: Vec::new(),
            config,
            discovery,
        };
        let mut first_attempts = Vec::new();
        for index in 0..gateway.config.backend.len() {
            let (ready_tx, ready_rx) = oneshot::channel();
            gateway.tasks.push(tokio::spawn(backend::supervise(
                inner.clone(),
                index,
                ready_tx,
            )));
            first_attempts.push(ready_rx);
        }
        // 每次尝试都有超时,所以这里不会无限等待。任务异常结束时接收端会收到错误,忽略。
        for attempt in first_attempts {
            let _ = attempt.await;
        }
        gateway.check_startup_conflicts()?;
        Ok(gateway)
    }

    fn check_startup_conflicts(&self) -> Result<(), GatewayError> {
        let slots = self.inner.lock();
        for capability in Capability::ALL {
            // 配置了 speech_engines、pinyin_engines 时,对应能力由配置指定,不按声明数量判冲突。
            if !self.inner.scope.list(capability).is_empty() {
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

    /// 自动登记做了什么(没开自动登记时是空报告)。
    pub fn discovery(&self) -> &DiscoveryReport {
        &self.discovery
    }

    /// 启动时用的配置;开了自动登记时是补全之后的。
    pub fn config(&self) -> &GatewayConfig {
        &self.config
    }

    /// 当前全部状态的快照。
    pub fn snapshot(&self) -> Snapshot {
        self.rx.borrow().clone()
    }

    /// 某种能力的当前状态。
    pub fn capability(&self, capability: Capability) -> CapabilityStatus {
        // 快照总是包含全部能力,所以这里不会失败。
        self.snapshot()
            .capability(capability)
            .cloned()
            .unwrap_or(CapabilityStatus {
                capability,
                state: crate::status::ServiceState::Unavailable,
                reason: StatusReason::NotConfigured,
                detail: "状态快照缺少该能力".to_string(),
                route: None,
            })
    }

    /// 订阅状态变化。接收端的 `borrow` 总是得到最新快照;`changed` 在有新快照时返回。
    pub fn subscribe(&self) -> watch::Receiver<Snapshot> {
        self.rx.clone()
    }

    /// 某能力当前所在的后端连接。能力不可用、没有路由或没有连接时返回 `None`。
    ///
    /// 只读登记表,不发起任何调用。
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

    /// 语音后端是否声明了输入电平(SpeechLevel)。没有语音后端、没有连接或没有声明都是假。只读登记表。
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

    /// 多引擎语音里某个引擎当前的连接。没有这个后端、没有连接或它没有声明语音时返回 `None`。只读登记表。
    pub(crate) fn link_of(&self, id: &str) -> Option<Link> {
        self.link_of_capability(id, Capability::Speech)
    }

    /// 多拼音后端里某个后端当前的连接。没有这个后端、没有连接或它没有声明拼音时返回 `None`。只读登记表。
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

    /// 对一路最终识别结果做词表替换并算分。词表关闭、`voice_correction = false` 或词表里没有可用规则时,
    /// 文字原样返回、分数为 0。只在内存里处理,不写日志。
    pub(crate) fn correct_speech(&self, raw: &str) -> Corrected {
        if self.config.gateway.voice_correction {
            let (vocabulary, _) = self.inner.vocabulary.current();
            if !vocabulary.is_empty() {
                return vocabulary.correct(raw);
            }
        }
        Corrected {
            text: raw.to_string(),
            replaced: 0,
            score: 0,
        }
    }

    /// 某个后端是否声明了输入电平(SpeechLevel)。
    pub(crate) fn speech_level_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .filter(|slot| slot.client.is_some())
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.speech_level)
    }

    /// 某个后端是否声明了读深(PinyinCandidates,决策 0018)。
    pub(crate) fn pinyin_depth_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .filter(|slot| slot.client.is_some())
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.supports_candidate_depth)
    }

    /// 取得指定后端的语音句柄(多引擎语音按 id 取每个引擎)。后端没有连接、没有声明语音或健康检查报告不可用时返回错误。
    pub(crate) fn speech_backend(&self, id: &str) -> Result<BackendHandle, GatewayError> {
        self.backend_by_id(id, Capability::Speech)
    }

    /// 取得指定后端的拼音句柄(多拼音后端按 id 取每个后端)。条件同 [`Gateway::speech_backend`]。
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
            unavailable(StatusReason::NotConfigured, format!("没有登记后端 {id}"))
        })?;
        let slot = &slots[index];
        let client = match (&slot.client, slot.declares_usable(capability)) {
            (Some(client), true) => client.clone(),
            (None, _) => return Err(unavailable(slot.down.reason, slot.down.detail.clone())),
            (Some(_), false) => {
                return Err(unavailable(
                    StatusReason::NotConfigured,
                    format!("后端 {id} 没有声明{capability}能力"),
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
            timeout: self.inner.configs[index].request_timeout(),
            meter: self.inner.traffic_meter(index),
            inner: self.inner.clone(),
        })
    }

    /// 取得某能力对应后端的客户端句柄。能力不可用(含降级以外的任何不可用)时返回错误。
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
            timeout: self.inner.configs[index].request_timeout(),
            meter: self.inner.traffic_meter(index),
            inner: self.inner.clone(),
        })
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// 某个后端的客户端句柄。调用经 [`BackendHandle::call`] 带超时执行。
pub struct BackendHandle {
    index: usize,
    /// 创建句柄时的连接代数。之后后端重连,这个句柄的失败不再影响新连接。
    generation: u64,
    /// 创建句柄时的后端代数(见 [`Link::epoch`])。
    epoch: u64,
    id: String,
    client: EngineServiceClient<Channel>,
    timeout: Duration,
    /// 这个后端的调用统计;`call` 每次都记一笔。
    meter: Arc<TrafficMeter>,
    inner: Arc<Inner>,
}

impl BackendHandle {
    /// 后端标识。
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 请求超时。
    pub fn request_timeout(&self) -> Duration {
        self.timeout
    }

    /// 句柄所对应的连接。与 [`Gateway::link_for`] 的结果比较,判断句柄取得之后连接是否已经变化。
    pub(crate) fn link(&self) -> Link {
        Link {
            index: self.index,
            generation: self.generation,
            epoch: self.epoch,
        }
    }

    /// 生成的 gRPC 客户端。拿到的是副本,可以随意使用。
    pub fn client(&self) -> EngineServiceClient<Channel> {
        self.client.clone()
    }

    /// 记一段语音(决策 0034):`audio` 是按下到松开的时长(音频不经过 Gateway,按键时长是它的近似),
    /// `wait` 是松开到拿到最终文字的时长。只用于统计实时率和等待,不含任何文字。
    pub fn note_speech_segment(&self, audio: Duration, wait: Duration) {
        self.meter.record_segment(Instant::now(), audio, wait);
    }

    /// 带超时执行一次后端调用。
    ///
    /// - 超时:返回 [`CallError::Timeout`],该后端的能力标为不可用(原因超时),后台任务重连。
    /// - 传输层失败(不可用、连接中断等):返回 [`CallError::Status`],该能力标为不可用,后台任务重连。
    /// - 其他 gRPC 错误只返回给调用方,不改变能力状态。
    ///
    /// 业务错误(例如引擎返回的 ENGINE_UNAVAILABLE)在响应里,由调用方解释,这里不处理。
    pub async fn call<T, F>(&self, request: F) -> Result<T, CallError>
    where
        F: Future<Output = Result<T, tonic::Status>>,
    {
        self.call_units(0, request).await
    }

    /// 同 [`BackendHandle::call`],并告诉调用统计这次调用承载了几个单位(拼音按键传 1)。
    /// 有单位的成功调用另算"每单位耗时",不和选词、重置、读候选这些调用的耗时混在一起(决策 0034)。
    pub async fn call_units<T, F>(&self, units: u32, request: F) -> Result<T, CallError>
    where
        F: Future<Output = Result<T, tonic::Status>>,
    {
        // 计一次调用(决策 0034):结束时记结果和耗时;调用方中途丢掉这个 Future 则记为放弃。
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

/// 配置里的语音引擎和拼音后端列表。
fn scope_of(config: &GatewayConfig) -> Scope {
    Scope {
        speech: config.gateway.speech_engines.clone(),
        pinyin: config.gateway.pinyin_engines.clone(),
    }
}
