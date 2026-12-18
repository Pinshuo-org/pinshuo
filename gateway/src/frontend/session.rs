//! 会话:Gateway 分配的会话 id、会话表、与前端连接的关系、释放。
//!
//! - 会话 id 是 16 字节随机数的十六进制(来自 `/dev/urandom`),不可猜测。它同时作为后端的会话 id,
//!   后端据此判断拼音组合和语音会话的归属,所以两个前端会话互不相同、互不可见。
//! - 每个会话有自己的拼音组合和事件流,互相隔离。
//! - 释放的唯一入口是 [`release`]。CloseSession、前端连接断开(经 [`connection_closed`])、服务关闭
//!   都走它:先把会话移出会话表(之后无法再查到),再在后端 reset 它的拼音组合。
//! - reset 或语音取消失败(后端不可用或超时)时,会话 id 记入 `orphans`(标明是拼音、语音或两者);
//!   之后任一拼音或语音调用前先重试,保证后端不会一直持有已经关闭的会话的组合或语音
//!   (否则会挡住其他会话,返回 ENGINE_BUSY)。
//! - 语音(G3):释放时若有进行中的语音段,或有待补做的后端取消,一并取消后端的语音会话。
//!
//! 连接与会话:会话记下打开它的前端连接。连接断开即释放它的全部会话(前端断开时释放后端占用)。

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::export::ExportBuffer;
use crate::lexicon::{path_from_setting, Lexicon, Settings};
use crate::Gateway;
use pinshuo_proto::client::{pinyin_event, session_event};
use tokio::sync::{mpsc, Mutex as AsyncMutex};

use super::error::Failure;
use super::lane_health::{HealthConfig, LaneTracker};
use super::pinyin::{self, Composition};
use super::pinyin_multi::{self, Multi};
use super::pinyin_segments::{self, Job, SegmentHub};
use super::speech::{self, Segment};
use super::speech_corpus::SpeechCorpus;
use super::speech_history::SpeechHistory;

/// 一个前端连接的编号。由传输层在接受连接时分配,从 1 开始。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ConnId(pub u64);

/// 服务的共享状态:Gateway、会话表、待重试的 reset、连接编号。
pub(crate) struct Core {
    pub gateway: Arc<Gateway>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    orphans: Mutex<Vec<Orphan>>,
    next_connection: AtomicU64,
    /// 多引擎选择卡的人工选择记录(选中率条)。
    pub history: SpeechHistory,
    /// 评测语料(决策 0032):默认关闭,开了也只记人确认过的选择卡,只写本机文件。
    pub corpus: SpeechCorpus,
    /// 最近一次出现的选择,供 `SpeechReopenChoice` 重新打开。跨会话:前端失去焦点就关会话、下一次录音开新会话,
    /// 放在会话里就留不住。新的一段得出一致的结果时清除;无语音和失败不动它。短持有,不跨 await。
    last_choice: Mutex<Option<super::speech_multi::LastChoice>>,
    /// 决策事件的导出缓冲(决策 0049)。`None`:配置里没有 `export_listen`,不记任何事件,行为与没有这个功能时相同。
    pub export: Option<Arc<ExportBuffer>>,
    /// 个人拼音词库(决策 0037)。`None`:`[gateway] lexicon` 没开,不读、不写、不应用,行为与没有这个功能时相同。
    pub lexicon: Option<Arc<Lexicon>>,
    /// 拼音后端各路的健康记录(决策 0021 第 10 条):跨会话、跨组合,慢路被淘汰出队。
    health: Mutex<LaneTracker>,
    /// 流式分段输入(决策 0021)的各后端队列和快照号。
    pub(super) segments: SegmentHub,
    /// 服务关闭时置为 true,让常驻的状态监视流(WatchStatus)结束。
    closing: tokio::sync::watch::Sender<bool>,
}

impl Core {
    pub fn new(gateway: Arc<Gateway>) -> Arc<Self> {
        let history = SpeechHistory::from_setting(gateway.config().gateway.speech_history.as_deref());
        let corpus = SpeechCorpus::from_setting(gateway.config().gateway.speech_corpus.as_deref());
        let section = &gateway.config().gateway;
        let health = LaneTracker::new(HealthConfig {
            // 0 为关闭淘汰:门槛设成取不到的值。
            evict_after_misses: if section.pinyin_evict_after_misses == 0 {
                u32::MAX
            } else {
                section.pinyin_evict_after_misses
            },
            base_cooldown: section.pinyin_evict_cooldown(),
            max_cooldown: section.pinyin_evict_cooldown_max(),
            ..HealthConfig::default()
        });
        let lexicon = section.lexicon.then(|| {
            let lexicon = Lexicon::open(
                Settings::from_config(section),
                path_from_setting(section.lexicon_path.as_deref()),
            );
            lexicon.spawn_flusher();
            lexicon
        });
        let export = section
            .export_listen
            .is_some()
            .then(|| Arc::new(ExportBuffer::new(section.export_buffer_events, section.export_buffer_bytes)));
        Arc::new(Self {
            history,
            corpus,
            export,
            lexicon,
            health: Mutex::new(health),
            last_choice: Mutex::new(None),
            segments: SegmentHub::default(),
            gateway,
            sessions: Mutex::new(HashMap::new()),
            orphans: Mutex::new(Vec::new()),
            next_connection: AtomicU64::new(1),
            closing: tokio::sync::watch::channel(false).0,
        })
    }

    /// 记一条决策事件(决策 0049)。没开导出时什么也不做,连载荷也不构造。返回分配的 `seq`。
    /// 不阻塞、不失败。内容是用户的输入记录:调用方不得把它写进日志。
    pub(super) fn record_decision(
        &self,
        payload: impl FnOnce() -> pinshuo_proto::ingest::decision_event::Payload,
    ) -> Option<u64> {
        self.export.as_ref().map(|buffer| buffer.record(payload()))
    }

    /// 拼音后端各路的健康记录(决策 0021 第 10 条)。
    pub(super) fn health(&self) -> MutexGuard<'_, LaneTracker> {
        locked(&self.health)
    }

    /// 最近一次出现的选择(跨会话)。
    pub(super) fn last_choice(&self) -> MutexGuard<'_, Option<super::speech_multi::LastChoice>> {
        locked(&self.last_choice)
    }

    /// 订阅"服务正在关闭"。
    pub fn closing(&self) -> tokio::sync::watch::Receiver<bool> {
        self.closing.subscribe()
    }

    /// 服务开始关闭:状态监视流随之结束。
    pub fn begin_close(&self) {
        self.closing.send_replace(true);
    }

    pub fn next_connection(&self) -> ConnId {
        ConnId(self.next_connection.fetch_add(1, Ordering::Relaxed))
    }

    pub fn insert(&self, session: Arc<Session>) {
        locked(&self.sessions).insert(session.id.clone(), session);
    }

    pub fn get(&self, id: &str) -> Option<Arc<Session>> {
        locked(&self.sessions).get(id).cloned()
    }

    /// 把会话移出会话表。之后任何查找都找不到它。
    pub fn remove(&self, id: &str) -> Option<Arc<Session>> {
        locked(&self.sessions).remove(id)
    }

    /// 移出全部会话(服务关闭时用)。
    pub fn take_all(&self) -> Vec<Arc<Session>> {
        locked(&self.sessions).drain().map(|(_, s)| s).collect()
    }

    /// 移出属于某个连接的全部会话。
    fn take_connection(&self, conn: ConnId) -> Vec<Arc<Session>> {
        let mut sessions = locked(&self.sessions);
        let ids: Vec<String> = sessions
            .values()
            .filter(|s| s.connection == conn)
            .map(|s| s.id.clone())
            .collect();
        ids.iter().filter_map(|id| sessions.remove(id)).collect()
    }

    pub fn push_orphan(&self, orphan: Orphan) {
        locked(&self.orphans).push(orphan);
    }

    pub fn take_orphans(&self) -> Vec<Orphan> {
        std::mem::take(&mut *locked(&self.orphans))
    }

    pub fn requeue_orphans(&self, orphans: Vec<Orphan>) {
        locked(&self.orphans).extend(orphans);
    }
}

/// 后端上可能仍残留的会话:释放时拼音重置或语音取消失败。`pinyin` 为真:还要重置拼音组合;
/// `speech` 为真:还要取消语音会话。两者都做完才移出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Orphan {
    pub id: String,
    pub pinyin: bool,
    /// 多拼音后端(决策 0009):还没有重置成功的拼音后端。`pinyin` 为真且它非空时按后端重置;
    /// 为空时按单后端重置。
    pub pinyin_lanes: Vec<String>,
    pub speech: bool,
    /// 多引擎语音:还没取消成功的引擎。`speech` 为真且它非空时按引擎取消,为空时按单引擎取消。
    pub lanes: Vec<String>,
}

/// 一个前端会话。
pub(crate) struct Session {
    /// Gateway 分配的会话 id,也是后端的会话 id。
    pub id: String,
    /// 打开会话的连接。该连接断开时释放会话。
    pub connection: ConnId,
    /// 会话状态。拼音和语音的调用都在这把锁下进行,所以同一会话的请求按顺序处理。
    pub state: AsyncMutex<SessionState>,
}

pub(crate) struct SessionState {
    /// 已释放。释放之后的请求返回 UNKNOWN_SESSION。
    pub closed: bool,
    /// 拼音组合。None 表示没有组合。
    pub composition: Option<Composition>,
    /// 多拼音后端(决策 0009):组合在各后端上的状态和合并结果。只在配置了两个以上拼音后端时使用;
    /// 有它时 `composition` 是合并后的候选视图(`link` 为空)。
    pub multi: Option<Multi>,
    /// 多拼音后端:可能仍持有本会话组合的后端(调用失败、超时或被丢出组合的),下次组合开始前先重置。
    pub lane_dirty: BTreeSet<String>,
    /// 多拼音后端:合并候选的快照号,每次重新合并加一。Gateway 自己分配,从 1 开始。
    pub multi_snapshot: u64,
    /// 多拼音后端(决策 0018):按键停顿后在后台读深并整合的任务。新按键、选词、重置或释放时中止它。
    pub deepen: Option<tokio::task::AbortHandle>,
    /// 流式分段输入(决策 0021):进行中的逐段解析任务,按段号。释放时全部中止。
    pub(super) segment_jobs: HashMap<u64, Job>,
    /// 这一次组合的输入上下文(决策 0022)。组合开始时由第一个按键带来,换成新的或清空;只用来给融合候选重排。
    /// 不写日志,不转发给后端。
    pub context: Option<super::context::Context>,
    /// 这一次组合不学习(决策 0037):第一个按键带来的输入框类型是敏感的。整段组合都不学,下一段组合重新判断。
    pub no_learn: bool,
    /// 最近一次学习写入的回执,给退格撤销用(`PinyinResetRequest.retract_last_commit`)。新一段组合的第一个字母键清掉它。
    pub last_write: Option<crate::lexicon::Receipt>,
    /// 最近一次拼音决策事件(决策 0049)的 `seq`,给退格撤销记更正用。每次拼音选词都覆盖它(没记的是 `None`)。
    pub last_decision_seq: Option<u64>,
    /// 这一次组合前端希望使用的拼音后端(`PinyinKeyRequest.pinyin_engines`)。组合开始时由第一个按键带来,换成新的或清空。
    /// 只在多拼音后端时用,见 `pinyin_multi::choose_lanes`。
    pub pinyin_prefer: Vec<String>,
    /// 为真:后端可能仍持有本会话的组合(调用失败、超时或组合被丢弃过),下次使用拼音前先 reset。
    pub needs_reset: bool,
    /// 为真:Gateway 丢弃过一个组合,前端还没有被告知。由拼音事件流(`PinyinEvents.composition_lost`)或
    /// 下一次按键、选词的结果(`composition_lost`)送达,送达后清零,所以只告知一次。翻页不带它;
    /// 前端主动重置时也清零。
    pub lost_notice: bool,
    /// 事件流的发送端。能力状态由事件流直接从 Gateway 订阅;语音事件经这里送入同一条流。
    /// 无界:发送不等待,语音在持有状态锁时也能送出事件。释放或替换流时清空或替换,旧流随之结束。
    pub events: Option<mpsc::UnboundedSender<session_event::Event>>,
    /// 拼音事件流的发送端(与语音的 `events` 分开)。开着它时,组合丢弃只经它送达,候选整合后的更新也经它推出。
    /// 前端没开它(或流已断开)时为 None 或已关闭,组合丢弃随下一次按键/选词的结果送达。
    pub pinyin_events: Option<mpsc::UnboundedSender<pinyin_event::Event>>,
    /// 进行中的语音段(按住到结束)。None 表示没有语音。见 `speech` 模块。
    pub speech: Option<Segment>,
    /// 语音段的计数,每开始一段加一。识别任务据此判断自己是否已过期。
    pub speech_gen: u64,
    /// 为真:后端可能仍持有本会话的语音(调用失败、超时、段丢失或最终结果未确认)。
    /// 下次语音、取消、释放或拼音调用前先取消后端的语音会话。
    pub speech_needs_cancel: bool,
    /// 多引擎语音:可能仍持有本会话语音的引擎(后端 id)。收尾和补做取消按它逐个取消;
    /// 非空时 `speech_needs_cancel` 为真。单引擎语音不用它。
    pub lane_cancel: BTreeSet<String>,
    /// 多引擎语音选择的计数,每出现一次选择加一(重新打开上一次的选择也算一次)。
    pub choice_seq: u64,
    /// 重新打开的选择卡,等 `SpeechChoose`。没有语音段时才有;新的语音、取消、确认都会清掉它。
    pub reopened: Option<super::speech_multi::Choice>,
}

impl Session {
    pub fn new(id: String, connection: ConnId) -> Arc<Self> {
        Arc::new(Self {
            id,
            connection,
            state: AsyncMutex::new(SessionState {
                closed: false,
                composition: None,
                multi: None,
                lane_dirty: BTreeSet::new(),
                multi_snapshot: 0,
                deepen: None,
                segment_jobs: HashMap::new(),
                context: None,
                no_learn: false,
                last_write: None,
                last_decision_seq: None,
                pinyin_prefer: Vec::new(),
                needs_reset: false,
                lost_notice: false,
                events: None,
                pinyin_events: None,
                speech: None,
                speech_gen: 0,
                speech_needs_cancel: false,
                lane_cancel: BTreeSet::new(),
                choice_seq: 0,
                reopened: None,
            }),
        })
    }
}

/// 生成会话 id:16 字节随机数的十六进制。读取随机源失败时返回内部错误,不退回到可预测的 id。
pub(crate) fn new_session_id() -> Result<String, Failure> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| Failure::internal("无法读取随机源,会话未打开"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// 释放一个会话:结束事件流,结束进行中的语音段,并在后端重置拼音组合、取消语音会话。
/// 调用方应已把它移出会话表。
///
/// 持有会话的状态锁,所以正在进行的请求会先完成(它们的后端调用都有超时,等待有上限)。
/// 后端调用失败时记入 orphans,之后重试。语音识别任务看到 `closed` 后自行退出。
pub(crate) async fn release(core: &Core, session: &Session) {
    let mut st = session.state.lock().await;
    if st.closed {
        return;
    }
    st.closed = true;
    pinyin_segments::cancel_all(&mut st.segment_jobs);
    // 这个会话在各后端里保留的分段组合一并放掉(中止的任务不会再用到它们)。
    pinyin_segments::free_session(core, &session.id, None).await;
    st.events = None;
    st.pinyin_events = None;
    // 两条路径各自在清掉状态之前取得它走的是哪一条:清掉之后只剩当前的列表可问,可能已经不同了。
    let pinyin_on_multi = pinyin::multi_path(core, &st);
    let speech_on_multi = speech::multi_path(core, &st);
    let speech_link = st.speech.as_ref().map(|segment| segment.link);
    let pinyin_held = st.composition.take().is_some() || st.needs_reset;
    let held_lanes = pinyin_multi::held_lanes(&st);
    st.multi = None;
    st.lane_dirty.clear();
    st.needs_reset = false;
    let speech_held = st.speech.take().is_some() || st.speech_needs_cancel;
    let (pinyin_failed, pinyin_lanes) = if !pinyin_held {
        (false, Vec::new())
    } else if pinyin_on_multi {
        let failed = pinyin_multi::release_lanes(core, &session.id, &held_lanes).await;
        (!failed.is_empty(), failed)
    } else {
        (pinyin::release_engine(core, &session.id).await.is_err(), Vec::new())
    };
    // 与收尾(`speech::end_segment`)共用同一个后端步骤;标记仍在,说明取消失败,记入 orphans。
    let speech_failed = if speech_held {
        speech::release_on_engine(core, &session.id, &mut st, speech_on_multi, speech_link).await;
        std::mem::take(&mut st.speech_needs_cancel)
    } else {
        false
    };
    if pinyin_failed || speech_failed {
        core.push_orphan(Orphan {
            id: session.id.clone(),
            pinyin: pinyin_failed,
            pinyin_lanes,
            speech: speech_failed,
            lanes: if speech_failed {
                super::speech_multi::take_pending(&mut st)
            } else {
                Vec::new()
            },
        });
    }
}

/// 前端连接断开:释放这个连接打开的全部会话。释放在后台进行,不阻塞连接的关闭。
pub(crate) fn connection_closed(core: &Arc<Core>, conn: ConnId) {
    let sessions = core.take_connection(conn);
    if sessions.is_empty() {
        return;
    }
    // 连接的关闭发生在运行时里;没有运行时时(进程正在退出)只能放弃释放,后端随进程一起结束。
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    for session in sessions {
        let core = core.clone();
        runtime.spawn(async move { release(&core, &session).await });
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // 持锁的代码都不会 panic;即使中毒,表的内容仍然有效,直接取出。
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
