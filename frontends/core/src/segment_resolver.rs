//! 流式分段输入的解析器:把 [`SegmentedInput`](crate::segment_input::SegmentedInput) 的解析请求发给 Gateway
//! (`PinyinResolve`、`PinyinResolveCancel`,决策 0021 第 9 条)。结果不经这里:它们是 `PinyinEvents` 里的
//! `segment_resolved` 事件,由拼音控制器收到后交给 `SegmentedInput::resolved`。
//!
//! 按键不等任何往返(决策 0021 第 1 条):`resolve`、`cancel` 只把请求放进队列就返回,由运行时上的一个后台任务
//! 按放入的顺序逐个发出(顺序保证同一段的新修订总在旧修订之后到达)。发送失败不影响输入,只记数([`ResolverStats`]),
//! 那一段会一直显示字母,直到用户再编辑它。
//!
//! 一个特例:Gateway 在会话的 `PinyinEvents` 流还没登记好时拒绝请求(`INVALID_REQUEST`)。流是第一个字母时才在后台开的,
//! 登记晚几毫秒是常态,所以对这个错误稍等再试几次(最多约 1 秒),其余错误不重试。
//!
//! 线程:`SegmentResolver` 的方法在主线程上调用;后台任务跑在 [`runtime`](crate::connection::runtime) 上。

use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::client as pb;
use tokio::sync::mpsc;

use crate::connection::{runtime, Connection};
use crate::segment_input::SegmentResolver;
use crate::segments::SegmentId;
use crate::session::GatewaySession;

/// Gateway 一段最多接受的字母数(`gateway/src/frontend/pinyin_segments.rs` 的 `MAX_LETTERS`,协议文档写 1 到 64)。
/// 更长的段 Gateway 一定回 `INVALID_REQUEST`,而下面的重试把这个错误当成"流还没登记好",
/// 一个请求会白白堵住后台队列约 1 秒,所以超长的段不发请求:它保持显示字母,字母一个不少,删回上限以内会重新解析。
pub const MAX_RESOLVE_LETTERS: usize = 64;

/// 流还没登记好时的重试:次数和间隔。
const NOT_READY_RETRIES: u32 = 20;
const NOT_READY_WAIT: Duration = Duration::from_millis(50);

enum Command {
    Resolve(pb::PinyinResolveRequest),
    Cancel(pb::PinyinResolveCancelRequest),
}

/// 发送情况的计数(测试和诊断用)。
#[derive(Default)]
pub struct ResolverStats {
    sent: AtomicUsize,
    failed: AtomicUsize,
}

impl ResolverStats {
    /// Gateway 已确认收到的请求数(解析和取消)。
    pub fn sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }

    /// 没有送达或被拒绝的请求数。
    pub fn failed(&self) -> usize {
        self.failed.load(Ordering::SeqCst)
    }
}

pub struct GatewayResolver {
    session: Rc<GatewaySession>,
    queue: mpsc::UnboundedSender<Command>,
    stats: Arc<ResolverStats>,
}

impl GatewayResolver {
    pub fn new(session: Rc<GatewaySession>) -> Self {
        let connection = session.client().connection().clone();
        let timeout = session.client().timeout();
        let (queue, commands) = mpsc::unbounded_channel();
        let stats = Arc::new(ResolverStats::default());
        runtime().spawn(worker(connection, timeout, commands, stats.clone()));
        Self {
            session,
            queue,
            stats,
        }
    }

    pub fn stats(&self) -> Arc<ResolverStats> {
        self.stats.clone()
    }
}

impl SegmentResolver for GatewayResolver {
    fn resolve(&self, id: SegmentId, revision: u64, letters: &str, supersedes: Option<u64>) {
        let session_id = self.session.id();
        if session_id.is_empty() {
            self.stats.failed.fetch_add(1, Ordering::SeqCst);
            return; // 没有会话:控制器应当先打开它,这里不猜
        }
        if letters.len() > MAX_RESOLVE_LETTERS {
            self.stats.failed.fetch_add(1, Ordering::SeqCst);
            return; // 超长:见 MAX_RESOLVE_LETTERS
        }
        let _ = self.queue.send(Command::Resolve(pb::PinyinResolveRequest {
            session_id,
            segment_id: id,
            revision,
            letters: letters.to_string(),
            supersedes: supersedes.unwrap_or(0),
            pinyin_engines: crate::pinyin_engines::read_pinyin_engine_preference(),
        }));
    }

    fn cancel(&self, id: SegmentId, revision: u64) {
        let session_id = self.session.id();
        if session_id.is_empty() {
            return;
        }
        let _ = self.queue.send(Command::Cancel(pb::PinyinResolveCancelRequest {
            session_id,
            segment_id: id,
            revision,
        }));
    }
}

async fn worker(
    connection: Connection,
    timeout: Duration,
    mut commands: mpsc::UnboundedReceiver<Command>,
    stats: Arc<ResolverStats>,
) {
    let mut stub = connection.stub();
    while let Some(command) = commands.recv().await {
        let ok = match command {
            Command::Resolve(request) => {
                let mut accepted = false;
                for attempt in 0..=NOT_READY_RETRIES {
                    let reply =
                        tokio::time::timeout(timeout, stub.pinyin_resolve(request.clone())).await;
                    match reply {
                        Ok(Ok(response)) => match response.into_inner().outcome {
                            Some(pb::pinyin_resolve_response::Outcome::Accepted(())) => {
                                accepted = true;
                                break;
                            }
                            Some(pb::pinyin_resolve_response::Outcome::Error(error))
                                if error.code == pb::ClientErrorCode::InvalidRequest as i32
                                    && attempt < NOT_READY_RETRIES =>
                            {
                                tokio::time::sleep(NOT_READY_WAIT).await;
                            }
                            _ => break,
                        },
                        _ => break,
                    }
                }
                accepted
            }
            Command::Cancel(request) => matches!(
                tokio::time::timeout(timeout, stub.pinyin_resolve_cancel(request)).await,
                Ok(Ok(_))
            ),
        };
        let counter = if ok { &stats.sent } else { &stats.failed };
        counter.fetch_add(1, Ordering::SeqCst);
    }
}
