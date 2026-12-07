//! 会话:Gateway 分配的会话 id、会话表、与前端连接的关系、释放。
//!
//! - 会话 id 是 16 字节随机数的十六进制(来自 `/dev/urandom`),不可猜测。它同时作为后端的会话 id,
//!   后端据此判断拼音组合和语音会话的归属,所以两个前端会话互不相同、互不可见。
//! - 每个会话有自己的拼音组合和事件流,互相隔离。
//! - 释放的唯一入口是 [`release`]。CloseSession、前端连接断开(经 [`connection_closed`])、服务关闭
//!   都走它:先把会话移出会话表(之后无法再查到),再在后端 reset 它的拼音组合。
//! - reset 失败(后端不可用或超时)时,会话 id 记入 `orphans`;之后任一拼音调用前先重试,
//!   保证后端不会一直持有已经关闭的会话的组合(否则会挡住其他会话,返回 ENGINE_BUSY)。
//!
//! 连接与会话:会话记下打开它的前端连接。连接断开即释放它的全部会话(前端断开时释放后端占用)。

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::Gateway;
use pinshuo_proto::client::session_event;
use tokio::sync::{mpsc, Mutex as AsyncMutex};

use super::error::Failure;
use super::pinyin::{self, Composition};

/// 一个前端连接的编号。由传输层在接受连接时分配,从 1 开始。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ConnId(pub u64);

/// 服务的共享状态:Gateway、会话表、待重试的 reset、连接编号。
pub(crate) struct Core {
    pub gateway: Arc<Gateway>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    orphans: Mutex<Vec<String>>,
    next_connection: AtomicU64,
}

impl Core {
    pub fn new(gateway: Arc<Gateway>) -> Arc<Self> {
        Arc::new(Self {
            gateway,
            sessions: Mutex::new(HashMap::new()),
            orphans: Mutex::new(Vec::new()),
            next_connection: AtomicU64::new(1),
        })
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

    pub fn push_orphan(&self, id: String) {
        locked(&self.orphans).push(id);
    }

    pub fn take_orphans(&self) -> Vec<String> {
        std::mem::take(&mut *locked(&self.orphans))
    }

    pub fn requeue_orphans(&self, ids: Vec<String>) {
        locked(&self.orphans).extend(ids);
    }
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
    /// 为真:后端可能仍持有本会话的组合(调用失败、超时或组合被丢弃过),下次使用拼音前先 reset。
    pub needs_reset: bool,
    /// 为真:Gateway 丢弃过一个组合,前端还没有被告知。由事件流(`pinyin_composition_lost`)或
    /// 下一次按键、选词的结果(`composition_lost`)送达,送达后清零,所以只告知一次。翻页不带它;
    /// 前端主动重置时也清零。
    pub lost_notice: bool,
    /// 事件流的发送端。能力状态由事件流直接从 Gateway 订阅;语音事件(G3)经这里送入同一条流。
    /// 释放时清空,事件流随之结束。
    pub events: Option<mpsc::Sender<session_event::Event>>,
}

impl Session {
    pub fn new(id: String, connection: ConnId) -> Arc<Self> {
        Arc::new(Self {
            id,
            connection,
            state: AsyncMutex::new(SessionState {
                closed: false,
                composition: None,
                needs_reset: false,
                lost_notice: false,
                events: None,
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

/// 释放一个会话:结束事件流,并在后端 reset 它的拼音组合。调用方应已把它移出会话表。
///
/// 持有会话的状态锁,所以正在进行的请求会先完成(它们的后端调用都有超时,等待有上限)。
/// reset 失败时记入 orphans,之后重试。
pub(crate) async fn release(core: &Core, session: &Session) {
    let mut st = session.state.lock().await;
    if st.closed {
        return;
    }
    st.closed = true;
    st.events = None;
    let held = st.composition.take().is_some() || st.needs_reset;
    st.needs_reset = false;
    if held && pinyin::release_engine(core, &session.id).await.is_err() {
        core.push_orphan(session.id.clone());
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
