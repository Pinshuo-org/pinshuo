//! Gateway 句柄:启动后台任务、查询和订阅状态、取得某能力的后端句柄。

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

/// 后台任务的列表。Gateway 和周期重扫共用它:重扫登记新后端时把新的监督任务加进来,丢弃 Gateway 时全部中止。
pub(crate) type TaskList = Arc<Mutex<Vec<JoinHandle<()>>>>;

/// 运行中的 Gateway。丢弃它会停止全部后台任务(包括之后登记的后端的监督任务)。
pub struct Gateway {
    inner: Arc<Inner>,
    rx: watch::Receiver<Snapshot>,
    tasks: TaskList,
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

#[cfg(test)]
impl Link {
    /// 单元测试里造一个连接标识(不连任何后端)。
    pub(crate) fn for_test(index: usize) -> Self {
        Self {
            index,
            generation: 0,
            epoch: 0,
        }
    }
}

/// 定时重启要用的两个目录:设置目录和控制 socket 所在目录。任何一个没配、或设置目录写了 `off`,就没有定时重启。
fn restart_dirs(config: &GatewayConfig) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let settings = config.gateway.settings_dir.as_deref().filter(|dir| !dir.is_empty() && *dir != "off")?;
    let run = config.gateway.discover.as_ref()?;
    Some((settings.into(), run.into()))
}

/// 登记表和状态发布。后台任务通过它更新后端状态,外部通过它读取。
pub(crate) struct Inner {
    slots: Mutex<Vec<Slot>>,
    tx: watch::Sender<Snapshot>,
    /// 每个后端的配置,下标与登记序号相同。登记只追加(决策 0035),已有下标不变。
    configs: RwLock<Vec<BackendConfig>>,
    /// 每个后端的引擎列表来源(见 [`Mode`]),状态计算据此选后端。启动后不变。
    scope: Scope,
    /// 每个后端的代数,下标与登记序号相同。见 [`Link::epoch`]。
    epoch: RwLock<Vec<Arc<AtomicU64>>>,
    /// 每个后端的调用统计,下标与登记序号相同(决策 0034)。连接重建不清零。
    traffic: RwLock<Vec<Arc<TrafficMeter>>>,
    /// Gateway 正在丢弃时为真。登记新后端与加入监督任务在 [`TaskList`] 的锁下检查它,
    /// 所以丢弃之后不会再有新任务漏出去。
    closing: AtomicBool,
    /// 词表(热词和语音术语)。后端任务把它下发给声明了词表能力的后端;语音段用它做本地替换。
    pub(crate) vocabulary: VocabularySource,
}

/// 读写锁取得失败(中毒)时仍然取出内容:这些向量只在登记时追加,中途 panic 不会让内容失效。
fn read_vec<T>(lock: &RwLock<Vec<T>>) -> std::sync::RwLockReadGuard<'_, Vec<T>> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_vec_write<T>(lock: &RwLock<Vec<T>>) -> std::sync::RwLockWriteGuard<'_, Vec<T>> {
    lock.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Inner {
    /// 这个后端现在是否连着且健康检查可用(定时重启用它判断"恢复了没有")。没登记的 id 算不可用。
    pub(crate) fn engine_healthy(&self, id: &str) -> bool {
        self.lock()
            .iter()
            .find(|slot| slot.id == id)
            .is_some_and(|slot| slot.client.is_some() && slot.health.as_ref().is_some_and(|health| health.state.usable()))
    }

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
        read_vec(&self.configs)[index].clone()
    }

    /// 某能力当前的引擎列表(见 [`Gateway::engine_list`])。
    pub(crate) fn engine_list(&self, capability: Capability) -> Vec<String> {
        let slots = self.lock();
        route::engine_list(capability, &slots, &self.scope)
    }

    /// 某后端的请求超时(调用时用)。
    fn request_timeout(&self, index: usize) -> Duration {
        read_vec(&self.configs)[index].request_timeout()
    }

    /// 某后端的代数计数。交给连接器,每建立一条新连接加一。
    pub(crate) fn epoch_counter(&self, index: usize) -> Arc<AtomicU64> {
        read_vec(&self.epoch)[index].clone()
    }

    /// 某后端的调用统计。健康检查循环按 5 秒一次取出发布。
    pub(crate) fn traffic_meter(&self, index: usize) -> Arc<TrafficMeter> {
        read_vec(&self.traffic)[index].clone()
    }

    fn epoch_now(&self, index: usize) -> u64 {
        read_vec(&self.epoch)[index].load(Ordering::SeqCst)
    }

    /// 健康检查报告后端不可用时加一。后端在同一条连接上恢复时,组合也已经不属于它。
    /// 断开、协议不兼容或调用失败都会让监督任务重新建立连接,由连接器加一,这里不重复计。
    fn mark_unavailable(&self, index: usize) {
        read_vec(&self.epoch)[index].fetch_add(1, Ordering::SeqCst);
    }

    /// 登记一个新后端(周期重扫发现的套接字,决策 0035),返回它的下标。
    ///
    /// 同 id 已经登记时什么也不做,返回 `None`:登记表里每个 id 只有一个槽位。
    /// 只追加:已有后端的下标、连接和代数都不变,之前取得的 [`Link`] 和句柄仍然指向同一个后端。
    /// 锁顺序固定为登记表锁在先,之后才取各个向量的锁。
    pub(crate) fn register(&self, config: BackendConfig) -> Option<usize> {
        let mut slots = self.lock();
        if slots.iter().any(|slot| slot.id == config.id) {
            return None;
        }
        let index = slots.len();
        read_vec_write(&self.configs).push(config.clone());
        read_vec_write(&self.epoch).push(Arc::new(AtomicU64::new(0)));
        read_vec_write(&self.traffic).push(TrafficMeter::new(Instant::now()));
        slots.push(Slot::new(&config));
        self.tx.send_replace(route::compute(&slots, &self.scope));
        Some(index)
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
                (0..config.backend.len())
                    .map(|_| TrafficMeter::new(Instant::now()))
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
        // 每次尝试都有超时,所以这里不会无限等待。任务异常结束时接收端会收到错误,忽略。
        for attempt in first_attempts {
            let _ = attempt.await;
        }
        gateway.check_startup_conflicts()?;
        // 列表由自动登记推导时,报告里记下启动那一刻的列表(决策 0035 D6)。写了列表的为 `None`。
        gateway.discovery.speech_engines = gateway.auto_list(Capability::Speech);
        gateway.discovery.pinyin_engines = gateway.auto_list(Capability::Pinyin);
        // 周期重扫在首次尝试和冲突检查之后才开始,启动期间的结果已经体现在上面。
        if let Some(settings) = discovery::rescan_settings(&gateway.config) {
            let tasks = gateway.tasks.clone();
            let loop_inner = inner.clone();
            gateway.spawn(discovery::rescan(loop_inner, tasks, settings));
        }
        // 定时重启引擎(决策 0051):要有设置目录,和放控制 socket 的自动登记目录。
        if let Some((settings_dir, run_dir)) = restart_dirs(&gateway.config) {
            let probe = inner.clone();
            gateway.spawn(restart::run(settings_dir, run_dir, move |id| probe.engine_healthy(id)));
        }
        Ok(gateway)
    }

    /// 在 Gateway 的任务列表里启动一个后台任务。
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        spawn_into(&self.inner, &self.tasks, task);
    }

    /// 某能力若由自动登记推导则返回当前列表,否则 `None`。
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
            // 列表写了或由自动登记推导出来时,由列表决定,不按声明数量判冲突。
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

    /// 自动登记做了什么(没开自动登记时是空报告)。`speech_engines`、`pinyin_engines` 是启动那一刻推导出的列表,
    /// 之后的登记不改它;此刻的列表用 [`Gateway::engine_list`]。
    pub fn discovery(&self) -> &DiscoveryReport {
        &self.discovery
    }

    /// 启动时用的配置。开了自动登记时,它不含推导出的引擎列表,也不含之后登记的后端;
    /// 要看当前的列表用 [`Gateway::engine_list`],要看登记了哪些后端用 [`Gateway::registered_ids`]。
    pub fn config(&self) -> &GatewayConfig {
        &self.config
    }

    /// 某能力当前的引擎列表,按顺序(优先级)。写了列表的是配置里的;开了自动登记且没写的,
    /// 由当前登记表推导(声明了该能力、协议兼容的后端)。每次调用都重新计算,读的是调用那一刻的登记表。
    pub fn engine_list(&self, capability: Capability) -> Vec<String> {
        self.inner.engine_list(capability)
    }

    /// 语音是否多引擎(列表里有两项以上,决策 0007)。读一次列表。
    pub fn multi_speech(&self) -> bool {
        self.engine_list(Capability::Speech).len() >= 2
    }

    /// 拼音是否多后端(列表里有两项以上,决策 0009)。读一次列表。
    pub fn multi_pinyin(&self) -> bool {
        self.engine_list(Capability::Pinyin).len() >= 2
    }

    /// 当前登记表里的全部后端 id,按登记顺序(启动时的在前,之后登记的按登记先后)。
    /// 这个后端现在是否连着且健康检查可用(决策 0051,管理服务的引擎列表用)。
    pub(crate) fn engine_healthy(&self, id: &str) -> bool {
        self.inner.engine_healthy(id)
    }

    /// 引擎容器的控制 socket 所在目录:自动登记扫的那个目录。没开自动登记时没有。
    pub(crate) fn control_dir(&self) -> Option<std::path::PathBuf> {
        self.config.gateway.discover.as_ref().map(std::path::PathBuf::from)
    }

    pub fn registered_ids(&self) -> Vec<String> {
        self.inner.lock().iter().map(|slot| slot.id.clone()).collect()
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

    /// `held` 所指的后端的句柄,用于进行中的单后端组合:它的后端不是当前路由时(登记了第二个后端之后)也能用。
    /// 后端没有连上时返回不可用。只读登记表,不发起调用。
    pub(crate) fn backend_at(&self, held: Link, capability: Capability) -> Result<BackendHandle, GatewayError> {
        let index = held.index;
        let slots = self.inner.lock();
        let unavailable = || GatewayError::Unavailable {
            capability,
            reason: StatusReason::Unreachable,
            detail: "组合所在的后端没有连上".to_string(),
        };
        let slot = slots.get(index).ok_or_else(unavailable)?;
        let client = slot.client.clone().ok_or_else(unavailable)?;
        // 和路由一样:健康状态不可用时不给句柄,调用到不了后端。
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

    /// `held` 所指后端当前的连接,没有连上时为 `None`。只看这一个后端,不看能力的路由:
    /// 单后端的组合用它判断自己的连接还在不在,登记了第二个后端、路由变成多后端之后也一样。
    pub(crate) fn current_link_of(&self, held: Link) -> Option<Link> {
        let index = held.index;
        let slots = self.inner.lock();
        let slot = slots.get(index)?;
        slot.client.as_ref()?;
        // 和路由一样:健康状态不可用(连接还在)也算没有连接,组合或段随之结束。
        if !slot.health.as_ref().is_some_and(|observed| observed.state.usable()) {
            return None;
        }
        Some(Link {
            index,
            generation: slot.generation,
            epoch: self.inner.epoch_now(index),
        })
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

    /// 语音后端是否声明了音频输入(`SpeechAudio`,决策 0045)。没有语音后端、没有连接或没有声明都是假。只读登记表。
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

    /// 某个后端是否声明了音频输入(`SpeechAudio`)。
    pub(crate) fn audio_input_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .filter(|slot| slot.client.is_some())
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.audio_input)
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

    /// 对一路最终识别结果做词表替换并算分(`voice_fuzzy_correction` 打开时再按读音模糊匹配热词,决策 0036)。
    /// 词表关闭、`voice_correction = false` 或词表里没有可用规则时,文字原样返回、分数为 0。只在内存里处理,不写日志。
    /// 单引擎用它:没有别的通道可以对照,模糊匹配不带共识保护。
    pub(crate) fn correct_speech(&self, raw: &str) -> Corrected {
        self.correct_speech_with(raw, self.config.gateway.voice_fuzzy_correction)
    }

    /// 只做精确替换(0008),不做读音模糊匹配。多引擎每路最终结果到达时用它;模糊匹配要等各路都到了、
    /// 能互相对照(共识保护)再做,见 [`Gateway::fuzzy_speech`]。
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

    /// 多引擎:对一路(已做过精确替换的)文字做读音模糊匹配,`peers` 是其他通道的文字(共识保护,决策 0036)。
    /// `voice_correction`、`voice_fuzzy_correction` 任一为 false 或词表为空时原样返回,`score` 是排序分的增量。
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

    /// 某个后端是否声明了批量按键(`key-batch`,决策 0033)。
    pub(crate) fn pinyin_key_batch_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .filter(|slot| slot.client.is_some())
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.supports_key_batch)
    }

    /// 某个后端是否声明了自己会学习(`self-learning`,决策 0037)。没有连接或没有声明都算不学习。
    pub(crate) fn pinyin_self_learning_declared_by(&self, id: &str) -> bool {
        let slots = self.inner.lock();
        slots
            .iter()
            .find(|slot| slot.id == id)
            .and_then(|slot| slot.declaration.as_ref())
            .is_some_and(|declaration| declaration.self_learning)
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
            timeout: self.inner.request_timeout(index),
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
            timeout: self.inner.request_timeout(index),
            meter: self.inner.traffic_meter(index),
            inner: self.inner.clone(),
        })
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        // 先在任务列表的锁下置位 closing,再中止:之后不会再有新任务加进来(见 `spawn_into`)。
        let tasks = self.tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.inner.closing.store(true, Ordering::SeqCst);
        for task in tasks.iter() {
            task.abort();
        }
    }
}

/// 启动一个后台任务并记入任务列表。Gateway 正在丢弃时不再启动,所以丢弃之后不会漏出新的监督任务。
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

/// 每种能力的引擎列表来源:写了列表就用它;没写而开了自动登记则由登记表推导;都没有则沿用原来的
/// "一个声明者提供能力、两个就冲突"(决策 0035)。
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

    /// 等条件成立,最多 `WAIT`。
    async fn until(what: &str, mut ok: impl FnMut() -> bool) {
        let poll = async {
            while !ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(WAIT, poll)
            .await
            .unwrap_or_else(|_| panic!("{WAIT:?} 内未满足:{what}"));
    }

    async fn fake_pinyin(dir: &Path, id: &str) -> FakeServer {
        let config = FakeConfig {
            engine_id: id.to_string(),
            capabilities: vec![Declared::Pinyin],
            ..FakeConfig::default()
        };
        start_fake(ListenAddr::Unix(dir.join(format!("{id}.sock"))), config)
            .await
            .expect("假后端应能启动")
    }

    /// 周期重扫每 50 毫秒一次,探测超时 400 毫秒。
    fn gateway_config(dir: &Path) -> GatewayConfig {
        let text = format!(
            "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = {:?}\ndiscover_timeout_ms = 400\ndiscover_interval_ms = 50\n",
            dir.display().to_string()
        );
        GatewayConfig::from_toml_str(&text).expect("测试配置应有效")
    }

    fn discovered(dir: &Path, id: &str) -> BackendConfig {
        BackendConfig::discovered(id.to_string(), PathBuf::from(dir.join(format!("{id}.sock"))), None)
    }

    #[tokio::test]
    async fn registering_an_id_twice_adds_one_slot_and_links_taken_before_stay_valid() {
        let dir = tempfile::tempdir().unwrap();
        let _alpha = fake_pinyin(dir.path(), "alpha").await;
        let gateway = Gateway::start(gateway_config(dir.path())).await.unwrap();
        until("alpha 连上", || gateway.pinyin_link_of("alpha").is_some()).await;
        let link = gateway.pinyin_link_of("alpha").unwrap();

        let index = gateway.inner.register(discovered(dir.path(), "beta"));
        assert_eq!(index, Some(1), "新 id 追加在末尾");
        assert_eq!(
            gateway.inner.register(discovered(dir.path(), "beta")),
            None,
            "同一个 id 再登记一次不增加槽位"
        );
        assert_eq!(gateway.registered_ids(), ["alpha", "beta"]);
        assert_eq!(
            gateway.pinyin_link_of("alpha"),
            Some(link),
            "登记之前取得的连接,登记之后仍然相同"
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

        assert!(rx.has_changed().unwrap(), "登记之后应有新快照");
        let snapshot = rx.borrow_and_update().clone();
        assert!(snapshot.backends.iter().any(|b| b.id == "beta"), "{:?}", snapshot.backends);
    }

    #[tokio::test]
    async fn dropping_the_gateway_stops_the_supervisor_of_a_backend_registered_later() {
        let dir = tempfile::tempdir().unwrap();
        let _alpha = fake_pinyin(dir.path(), "alpha").await;
        let gateway = Gateway::start(gateway_config(dir.path())).await.unwrap();
        let tasks = gateway.tasks.clone();

        // 启动之后才出现的后端,由周期重扫登记并启动监督任务。
        let _late = fake_pinyin(dir.path(), "late").await;
        until("late 被登记", || gateway.registered_ids().iter().any(|id| id == "late")).await;
        // alpha 的监督任务、周期重扫、late 的监督任务。
        until("late 的监督任务已加入任务列表", || tasks.lock().unwrap().len() >= 3).await;

        drop(gateway);

        until("丢弃 Gateway 之后,全部任务都结束", || {
            tasks.lock().unwrap().iter().all(|task| task.is_finished())
        })
        .await;
    }
}
