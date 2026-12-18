//! 决策事件的导出缓冲(决策 0049,契约 `protocol/ingest/ingest.proto`)。
//!
//! Gateway 把"一次决策"(拼音选词、语音选定)记进一个内存里的有界环形缓冲,下游的收集服务自己来拉。
//! - **写入永不阻塞、不失败**:一把短持有的互斥锁加一次 `VecDeque` 追加;写满了(条数或字节数任一超限)就从最旧的一端覆盖,
//!   累计覆盖数记在 `dropped`。没人来拉、拉得慢,都只是多覆盖几条,不影响输入。
//! - **读取非破坏性**:`pull` 不删除事件,Gateway 不等确认;收集服务自己保存游标(`boot_id` 加 `seq`)。
//! - **boot_id 加 seq 是事件的唯一键**:`boot_id` 每次进程启动随机生成,`seq` 在其内从 1 起单调递增。
//!   请求带来的 `boot_id` 与当前不同,说明 Gateway 重启过,从缓冲最旧的一条开始给并标记 `boot_changed`。
//! - 缓冲里的内容是用户的输入记录:不写日志。日志(调用方)只记条数和状态。

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pinshuo_proto::ingest::{decision_event::Payload, DecisionEvent, PullResult};
use pinshuo_proto::INGEST_PROTOCOL_VERSION;
use prost::Message;
use tokio::sync::Notify;

/// 一次 `Pull` 最多返回的事件条数。
pub(crate) const MAX_PULL_EVENTS: u32 = 1000;
/// `Pull` 最多等待多久(毫秒)。
pub(crate) const MAX_PULL_WAIT_MS: u32 = 30_000;

struct Entry {
    event: DecisionEvent,
    size: usize,
}

struct Inner {
    events: VecDeque<Entry>,
    bytes: usize,
    next_seq: u64,
    dropped: u64,
}

/// 距离上一次 `Pull` 不超过这么久,状态里算"收集服务在线"。收集服务长轮询最多等 30 秒就会再来,留三倍余量。
pub(crate) const COLLECTOR_ACTIVE_WITHIN: Duration = Duration::from_secs(90);

/// 缓冲的占用情况,给状态面板用(`ExportStatus`)。不含事件内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExportStats {
    pub buffered_events: usize,
    pub capacity_events: usize,
    pub buffered_bytes: usize,
    pub capacity_bytes: usize,
    /// 自 Gateway 启动记过的事件总数(含已被覆盖的)。
    pub total_events: u64,
    pub dropped_total: u64,
    /// 启动以来有没有收到过 `Pull`。
    pub collector_seen: bool,
    /// 最近 [`COLLECTOR_ACTIVE_WITHIN`] 内收到过 `Pull`。
    pub collector_active: bool,
}

pub(crate) struct ExportBuffer {
    boot_id: String,
    max_events: usize,
    max_bytes: usize,
    inner: Mutex<Inner>,
    arrived: Notify,
    /// 最近一次收到 `Pull` 的时刻。
    last_pull: Mutex<Option<Instant>>,
}

impl ExportBuffer {
    pub fn new(max_events: u32, max_bytes: u64) -> Self {
        Self::with_boot_id(new_boot_id(), max_events, max_bytes)
    }

    fn with_boot_id(boot_id: String, max_events: u32, max_bytes: u64) -> Self {
        Self {
            boot_id,
            max_events: max_events as usize,
            max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            inner: Mutex::new(Inner {
                events: VecDeque::new(),
                bytes: 0,
                next_seq: 1,
                dropped: 0,
            }),
            arrived: Notify::new(),
            last_pull: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn boot_id(&self) -> &str {
        &self.boot_id
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // 持锁时没有会 panic 的代码;万一中毒,缓冲里的数据仍然一致,继续用。
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 记一条决策,返回分配的 `seq`。不阻塞,不失败:放不下就覆盖最旧的。
    pub fn record(&self, payload: Payload) -> u64 {
        self.record_at(payload, unix_ms())
    }

    fn record_at(&self, payload: Payload, time_unix_ms: u64) -> u64 {
        let seq;
        {
            let mut inner = self.lock();
            seq = inner.next_seq;
            inner.next_seq += 1;
            let event = DecisionEvent {
                seq,
                time_unix_ms,
                payload: Some(payload),
            };
            let size = event.encoded_len();
            inner.bytes += size;
            inner.events.push_back(Entry { event, size });
            // 一条事件自己就超过字节上限时,它也会被覆盖掉(算作丢弃),缓冲不会为它破例。
            while inner.events.len() > self.max_events || inner.bytes > self.max_bytes {
                let Some(old) = inner.events.pop_front() else { break };
                inner.bytes -= old.size;
                inner.dropped += 1;
            }
        }
        self.arrived.notify_waiters();
        seq
    }

    /// 占用情况,状态面板用。`now` 由调用方给,测试里可以控制。
    pub fn status(&self, now: Instant) -> ExportStats {
        let (buffered_events, buffered_bytes, dropped_total, total_events) = {
            let inner = self.lock();
            (inner.events.len(), inner.bytes, inner.dropped, inner.next_seq - 1)
        };
        let last = *self.last_pull.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        ExportStats {
            buffered_events,
            capacity_events: self.max_events,
            buffered_bytes,
            capacity_bytes: self.max_bytes,
            total_events,
            dropped_total,
            collector_seen: last.is_some(),
            collector_active: last.is_some_and(|t| now.saturating_duration_since(t) <= COLLECTOR_ACTIVE_WITHIN),
        }
    }

    fn touch_pull(&self) {
        *self.last_pull.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
    }

    /// 缓冲当前的状态:(现存条数, 现存字节, 累计覆盖数)。
    #[cfg(test)]
    pub fn stats(&self) -> (usize, usize, u64) {
        let inner = self.lock();
        (inner.events.len(), inner.bytes, inner.dropped)
    }

    /// 拉取。`after_seq` 之后最多 `max_events` 条;没有新事件时最多等 `wait`。
    /// 请求的 `boot_id` 与当前不同时立即按"重启过"返回(即使缓冲是空的),让收集服务尽快拿到新的 `boot_id`。
    pub async fn pull(&self, boot_id: &str, after_seq: u64, max_events: u32, wait: Duration) -> PullResult {
        self.touch_pull();
        let deadline = Instant::now() + wait;
        loop {
            // 先登记"有新事件"的通知,再看缓冲:登记之后到达的事件不会被漏掉。
            let notified = self.arrived.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let result = self.snapshot(boot_id, after_seq, max_events);
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !result.events.is_empty() || result.boot_changed || remaining.is_zero() {
                return result;
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                self.touch_pull(); // 长轮询等满了:这段时间收集服务一直在连着
                return self.snapshot(boot_id, after_seq, max_events);
            }
        }
    }

    fn snapshot(&self, boot_id: &str, after_seq: u64, max_events: u32) -> PullResult {
        let inner = self.lock();
        let oldest_seq = inner.events.front().map_or(inner.next_seq, |e| e.event.seq);
        let boot_changed = boot_id != self.boot_id;
        let (start, gap) = if boot_changed {
            (oldest_seq, 0)
        } else {
            let wanted = after_seq.saturating_add(1);
            if wanted < oldest_seq {
                (oldest_seq, oldest_seq - wanted)
            } else {
                (wanted, 0)
            }
        };
        // 缓冲里的 seq 是连续的:第 i 个的 seq 是 oldest_seq + i。
        let skip = start.saturating_sub(oldest_seq) as usize;
        let events = inner
            .events
            .iter()
            .skip(skip)
            .take(max_events as usize)
            .map(|e| e.event.clone())
            .collect();
        PullResult {
            boot_id: self.boot_id.clone(),
            boot_changed,
            events,
            oldest_seq,
            next_seq: inner.next_seq,
            dropped_total: inner.dropped,
            gap,
            gateway_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: INGEST_PROTOCOL_VERSION,
        }
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 16 字节随机数的十六进制。随机源读不到时退回"启动时刻加进程号",只要求不同的启动得到不同的值。
fn new_boot_id() -> String {
    let mut bytes = [0u8; 16];
    let ok = File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).is_ok();
    if !ok {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        bytes[..8].copy_from_slice(&(nanos as u64).to_le_bytes());
        bytes[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_proto::ingest::{Correction, CorrectionKind};

    fn payload(n: u64) -> Payload {
        Payload::Correction(Correction {
            target_seq: n,
            kind: CorrectionKind::UndoneByBackspace as i32,
            ..Default::default()
        })
    }

    fn seqs(result: &PullResult) -> Vec<u64> {
        result.events.iter().map(|e| e.seq).collect()
    }

    const NO_WAIT: Duration = Duration::ZERO;

    #[tokio::test]
    async fn events_get_consecutive_seqs_and_pulling_does_not_remove_them() {
        let buffer = ExportBuffer::new(100, 1 << 20);
        for n in 0..5 {
            assert_eq!(buffer.record(payload(n)), n + 1);
        }
        let first = buffer.pull(buffer.boot_id(), 0, 10, NO_WAIT).await;
        assert!(!first.boot_changed);
        assert_eq!(seqs(&first), [1, 2, 3, 4, 5]);
        assert_eq!((first.oldest_seq, first.next_seq, first.dropped_total, first.gap), (1, 6, 0, 0));
        // 读不删:同一游标再读,内容一样。
        assert_eq!(seqs(&buffer.pull(buffer.boot_id(), 0, 10, NO_WAIT).await), [1, 2, 3, 4, 5]);
        // 从游标之后读,并受 max_events 限制。
        let page = buffer.pull(buffer.boot_id(), 2, 2, NO_WAIT).await;
        assert_eq!(seqs(&page), [3, 4]);
        // 追平:没有新事件,返回空。
        let caught_up = buffer.pull(buffer.boot_id(), 5, 10, NO_WAIT).await;
        assert!(caught_up.events.is_empty());
        assert_eq!(caught_up.next_seq, 6);
    }

    #[tokio::test]
    async fn a_different_boot_id_restarts_from_the_oldest_and_is_flagged() {
        let buffer = ExportBuffer::new(100, 1 << 20);
        buffer.record(payload(1));
        buffer.record(payload(2));
        // 第一次拉取(boot_id 空)也算 boot_changed,after_seq 被忽略。
        let first = buffer.pull("", 99, 10, NO_WAIT).await;
        assert!(first.boot_changed);
        assert_eq!(seqs(&first), [1, 2]);
        assert_eq!(first.gap, 0);
        // 缓冲为空时也立即返回,让收集服务拿到新的 boot_id。
        let empty = ExportBuffer::new(100, 1 << 20);
        let result = empty.pull("old-boot", 7, 10, Duration::from_secs(5)).await;
        assert!(result.boot_changed && result.events.is_empty());
        assert_eq!(result.boot_id, empty.boot_id());
    }

    #[tokio::test]
    async fn a_full_buffer_overwrites_the_oldest_and_reports_the_gap() {
        let buffer = ExportBuffer::new(100, 1 << 20);
        for n in 0..130 {
            buffer.record(payload(n));
        }
        let (len, _, dropped) = buffer.stats();
        assert_eq!((len, dropped), (100, 30));
        // 游标停在 10,缓冲最旧是 31:漏了 11..=30 共 20 条。
        let result = buffer.pull(buffer.boot_id(), 10, 5, NO_WAIT).await;
        assert_eq!(seqs(&result), [31, 32, 33, 34, 35]);
        assert_eq!((result.oldest_seq, result.next_seq, result.dropped_total, result.gap), (31, 131, 30, 20));
        // 游标正好在最旧的前一条:没有漏。
        let exact = buffer.pull(buffer.boot_id(), 30, 1, NO_WAIT).await;
        assert_eq!((seqs(&exact), exact.gap), (vec![31], 0));
    }

    #[tokio::test]
    async fn the_byte_limit_also_overwrites() {
        // 每条约十几个字节;上限只够放几条。
        let buffer = ExportBuffer::new(1000, 64);
        for n in 0..50 {
            buffer.record(payload(n));
        }
        let (len, bytes, dropped) = buffer.stats();
        assert!(bytes <= 64, "字节数 {bytes} 不应超过上限");
        assert!(len < 50 && dropped == 50 - len as u64, "len={len} dropped={dropped}");
        let result = buffer.pull(buffer.boot_id(), 0, 1000, NO_WAIT).await;
        assert_eq!(result.events.len(), len);
        assert_eq!(result.events.last().map(|e| e.seq), Some(50));
    }

    #[tokio::test]
    async fn an_event_larger_than_the_byte_limit_is_dropped_not_kept() {
        let buffer = ExportBuffer::new(100, 1);
        buffer.record(payload(1));
        let (len, bytes, dropped) = buffer.stats();
        assert_eq!((len, bytes, dropped), (0, 0, 1));
        let result = buffer.pull(buffer.boot_id(), 0, 10, NO_WAIT).await;
        assert_eq!((result.oldest_seq, result.next_seq), (2, 2));
    }

    #[tokio::test]
    async fn a_waiting_pull_returns_as_soon_as_an_event_arrives() {
        let buffer = std::sync::Arc::new(ExportBuffer::new(100, 1 << 20));
        let boot = buffer.boot_id().to_string();
        let waiter = {
            let buffer = buffer.clone();
            tokio::spawn(async move { buffer.pull(&boot, 0, 10, Duration::from_secs(10)).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = Instant::now();
        buffer.record(payload(1));
        let result = tokio::time::timeout(Duration::from_secs(2), waiter).await.expect("没有超时").unwrap();
        assert_eq!(seqs(&result), [1]);
        assert!(started.elapsed() < Duration::from_secs(2), "不用等满 10 秒");
    }

    #[tokio::test]
    async fn a_waiting_pull_gives_up_after_its_wait_with_no_events() {
        let buffer = ExportBuffer::new(100, 1 << 20);
        let started = Instant::now();
        let result = buffer.pull(buffer.boot_id(), 0, 10, Duration::from_millis(80)).await;
        assert!(result.events.is_empty() && !result.boot_changed);
        assert!(started.elapsed() >= Duration::from_millis(70));
    }

    #[tokio::test]
    async fn status_reports_occupancy_drops_and_whether_a_collector_is_pulling() {
        let buffer = ExportBuffer::new(2, 1 << 20);
        let idle = buffer.status(Instant::now());
        assert_eq!((idle.buffered_events, idle.capacity_events, idle.total_events), (0, 2, 0));
        assert!(!idle.collector_seen && !idle.collector_active);

        for n in 1..=3 {
            buffer.record(payload(n));
        }
        let full = buffer.status(Instant::now());
        assert_eq!((full.buffered_events, full.total_events, full.dropped_total), (2, 3, 1));
        assert!(full.buffered_bytes > 0 && full.capacity_bytes == 1 << 20);
        assert!(!full.collector_seen, "还没有人来拉");

        buffer.pull(buffer.boot_id(), 0, 10, NO_WAIT).await;
        let pulled = buffer.status(Instant::now());
        assert!(pulled.collector_seen && pulled.collector_active);
        // 很久没来拉:见过,但不再算在线。
        let later = Instant::now() + COLLECTOR_ACTIVE_WITHIN + Duration::from_secs(1);
        let stale = buffer.status(later);
        assert!(stale.collector_seen && !stale.collector_active);
    }

    #[test]
    fn boot_ids_differ_between_buffers() {
        assert_ne!(ExportBuffer::new(100, 1 << 20).boot_id(), ExportBuffer::new(100, 1 << 20).boot_id());
        assert_eq!(ExportBuffer::new(100, 1 << 20).boot_id().len(), 32);
    }
}
