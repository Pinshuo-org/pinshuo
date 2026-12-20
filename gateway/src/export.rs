//! Decision-event export buffer (decision 0049, contract `protocol/ingest/ingest.proto`).
//!
//! The Gateway records each "decision" (pinyin choice, speech selection) into a bounded in-memory ring buffer; the downstream collection service pulls them itself.
//! - **Writes never block or fail**: one briefly held mutex plus one `VecDeque` append. When full (either the count or the byte limit exceeded), the oldest end is overwritten,
//!   and the cumulative overwrite count is recorded in `dropped`. If nobody pulls, or pulls slowly, it only overwrites more entries and does not affect input.
//! - **Reads are non-destructive**: `pull` does not delete events, and the Gateway does not wait for acknowledgement; the collection service keeps its own cursor (`boot_id` plus `seq`).
//! - **boot_id plus seq is the unique key of an event**: `boot_id` is randomly generated at each process start, and `seq` increases monotonically from 1 within it.
//!   If a request's `boot_id` differs from the current one, the Gateway has restarted: it starts from the oldest entry in the buffer and sets `boot_changed`.
//! - The buffer's content is the user's input record: never logged. Logs (at the caller) record only counts and status.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pinshuo_proto::ingest::{decision_event::Payload, DecisionEvent, PullResult};
use pinshuo_proto::INGEST_PROTOCOL_VERSION;
use prost::Message;
use tokio::sync::Notify;

/// Maximum number of events one `Pull` returns.
pub(crate) const MAX_PULL_EVENTS: u32 = 1000;
/// Maximum time `Pull` waits (milliseconds).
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

/// If the last `Pull` was no more than this long ago, the status counts the collection service as online. The collection service long-polls and comes back within 30 seconds at most, so this leaves a threefold margin.
pub(crate) const COLLECTOR_ACTIVE_WITHIN: Duration = Duration::from_secs(90);

/// Occupancy of the buffer, for the status panel (`ExportStatus`). Contains no event content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExportStats {
    pub buffered_events: usize,
    pub capacity_events: usize,
    pub buffered_bytes: usize,
    pub capacity_bytes: usize,
    /// Total number of events recorded since the Gateway started (including those already overwritten).
    pub total_events: u64,
    pub dropped_total: u64,
    /// Whether any `Pull` has been received since startup.
    pub collector_seen: bool,
    /// A `Pull` was received within the last [`COLLECTOR_ACTIVE_WITHIN`].
    pub collector_active: bool,
}

pub(crate) struct ExportBuffer {
    boot_id: String,
    max_events: usize,
    max_bytes: usize,
    inner: Mutex<Inner>,
    arrived: Notify,
    /// The time of the most recent `Pull`.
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
        // No code that can panic runs while holding the lock; even if it were poisoned, the buffer's data is still consistent, so keep using it.
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Records one decision, returns the assigned `seq`. Does not block and does not fail: if it does not fit, the oldest is overwritten.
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
            // If a single event is itself over the byte limit, it is overwritten too (counted as dropped); the buffer makes no exception for it.
            while inner.events.len() > self.max_events || inner.bytes > self.max_bytes {
                let Some(old) = inner.events.pop_front() else { break };
                inner.bytes -= old.size;
                inner.dropped += 1;
            }
        }
        self.arrived.notify_waiters();
        seq
    }

    /// Occupancy, for the status panel. `now` is supplied by the caller, so tests can control it.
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

    /// Whether the buffer still holds the event `seq` and it is a speech decision. A correction for a voice undo points at one; asking first keeps a number from an earlier run of the Gateway, or one that
    /// belongs to something else, from being exported as an undo of a decision it never was.
    pub fn is_speech_decision(&self, seq: u64) -> bool {
        let inner = self.lock();
        let Some(first) = inner.events.front().map(|e| e.event.seq) else { return false };
        let Some(index) = seq.checked_sub(first).and_then(|i| usize::try_from(i).ok()) else { return false };
        inner
            .events
            .get(index)
            .is_some_and(|e| e.event.seq == seq && matches!(e.event.payload, Some(Payload::Speech(_))))
    }

    fn touch_pull(&self) {
        *self.last_pull.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
    }

    /// The buffer's current state: (entries present, bytes present, cumulative overwrite count).
    #[cfg(test)]
    pub fn stats(&self) -> (usize, usize, u64) {
        let inner = self.lock();
        (inner.events.len(), inner.bytes, inner.dropped)
    }

    /// Pull. Up to `max_events` after `after_seq`; when there are no new events, waits at most `wait`.
    /// If the requested `boot_id` differs from the current one, returns immediately as "restarted" (even if the buffer is empty), so the collection service gets the new `boot_id` as soon as possible.
    pub async fn pull(&self, boot_id: &str, after_seq: u64, max_events: u32, wait: Duration) -> PullResult {
        self.touch_pull();
        let deadline = Instant::now() + wait;
        loop {
            // Register the "new event" notification first, then look at the buffer: events arriving after registration are not missed.
            let notified = self.arrived.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let result = self.snapshot(boot_id, after_seq, max_events);
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !result.events.is_empty() || result.boot_changed || remaining.is_zero() {
                return result;
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                self.touch_pull(); // The long poll ran its full course: the collection service has been connected all this time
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
        // The seq values in the buffer are contiguous: the seq of the i-th is oldest_seq + i.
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

/// 16 random bytes in hex. If the random source cannot be read, falls back to "start time plus process id"; it only needs different starts to get different values.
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

    #[test]
    fn only_a_retained_speech_decision_counts_as_one() {
        use pinshuo_proto::ingest::SpeechDecision;
        let buffer = ExportBuffer::new(3, 1 << 20);
        assert!(!buffer.is_speech_decision(1), "empty buffer");
        let speech = buffer.record(Payload::Speech(SpeechDecision::default()));
        let correction = buffer.record(payload(speech));
        assert!(buffer.is_speech_decision(speech));
        assert!(!buffer.is_speech_decision(correction), "a correction is not a speech decision");
        assert!(!buffer.is_speech_decision(0) && !buffer.is_speech_decision(99), "numbers never given out");
        // Overwritten by newer events: it is gone, and so is the claim.
        for n in 0..3 {
            buffer.record(payload(n));
        }
        assert!(!buffer.is_speech_decision(speech));
    }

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
        // Read without deleting: reading the same cursor again gives the same content.
        assert_eq!(seqs(&buffer.pull(buffer.boot_id(), 0, 10, NO_WAIT).await), [1, 2, 3, 4, 5]);
        // Read after the cursor, limited by max_events.
        let page = buffer.pull(buffer.boot_id(), 2, 2, NO_WAIT).await;
        assert_eq!(seqs(&page), [3, 4]);
        // Caught up: no new events, return empty.
        let caught_up = buffer.pull(buffer.boot_id(), 5, 10, NO_WAIT).await;
        assert!(caught_up.events.is_empty());
        assert_eq!(caught_up.next_seq, 6);
    }

    #[tokio::test]
    async fn a_different_boot_id_restarts_from_the_oldest_and_is_flagged() {
        let buffer = ExportBuffer::new(100, 1 << 20);
        buffer.record(payload(1));
        buffer.record(payload(2));
        // The first pull (empty boot_id) also counts as boot_changed, and after_seq is ignored.
        let first = buffer.pull("", 99, 10, NO_WAIT).await;
        assert!(first.boot_changed);
        assert_eq!(seqs(&first), [1, 2]);
        assert_eq!(first.gap, 0);
        // Also returns immediately when the buffer is empty, so the collection service gets the new boot_id.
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
        // The cursor stopped at 10 while the oldest in the buffer is 31: entries 11..=30, 20 in all, were missed.
        let result = buffer.pull(buffer.boot_id(), 10, 5, NO_WAIT).await;
        assert_eq!(seqs(&result), [31, 32, 33, 34, 35]);
        assert_eq!((result.oldest_seq, result.next_seq, result.dropped_total, result.gap), (31, 131, 30, 20));
        // The cursor is exactly at the entry before the oldest: nothing was missed.
        let exact = buffer.pull(buffer.boot_id(), 30, 1, NO_WAIT).await;
        assert_eq!((seqs(&exact), exact.gap), (vec![31], 0));
    }

    #[tokio::test]
    async fn the_byte_limit_also_overwrites() {
        // Each entry is about a dozen bytes; the limit fits only a few.
        let buffer = ExportBuffer::new(1000, 64);
        for n in 0..50 {
            buffer.record(payload(n));
        }
        let (len, bytes, dropped) = buffer.stats();
        assert!(bytes <= 64, "byte count {bytes} must not exceed the limit");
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
        let result = tokio::time::timeout(Duration::from_secs(2), waiter).await.expect("did not time out").unwrap();
        assert_eq!(seqs(&result), [1]);
        assert!(started.elapsed() < Duration::from_secs(2), "should not wait the full 10 seconds");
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
        assert!(!full.collector_seen, "nobody has pulled yet");

        buffer.pull(buffer.boot_id(), 0, 10, NO_WAIT).await;
        let pulled = buffer.status(Instant::now());
        assert!(pulled.collector_seen && pulled.collector_active);
        // Has not pulled for a long time: seen before, but no longer counted as online.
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
