//! Resolver for streaming segmented input: sends the [`SegmentedInput`](crate::segment_input::SegmentedInput) resolve requests to the Gateway
//! (`PinyinResolve`, `PinyinResolveCancel`; decision 0021 / ADR 0021, item 9). Results do not pass through here: they are the `segment_resolved` events in `PinyinEvents`, which the pinyin controller receives and hands to
//! `SegmentedInput::resolved`.
//!
//! Key presses wait for no round trip (decision 0021 / ADR 0021, item 1): `resolve` and `cancel` only put the request in a queue and return; a background task on the runtime sends them one by one
//! in the order they were queued (this guarantees that a new revision of a segment always arrives after the old one). A send failure does not affect input; it is only counted ([`ResolverStats`]),
//! and that segment keeps showing letters until the user edits it again.
//!
//! One special case: the Gateway rejects requests (`INVALID_REQUEST`) while the session's `PinyinEvents` stream is not yet registered. The stream is opened in the background on the first letter,
//! so registering a few milliseconds late is normal. For this error the resolver waits briefly and retries a few times (about 1 second at most); other errors are not retried.
//!
//! Threading: `SegmentResolver`'s methods are called on the main thread; the background task runs on [`runtime`](crate::connection::runtime).

use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::client as pb;
use tokio::sync::mpsc;

use crate::connection::{runtime, Connection};
use crate::segment_input::SegmentResolver;
use crate::segments::{SegmentId, SegmentReport};
use crate::session::GatewaySession;

/// Maximum number of letters the Gateway accepts for one segment (`MAX_LETTERS` in `gateway/src/frontend/pinyin_segments.rs`; the protocol document says 1 to 64).
/// For a longer segment the Gateway always returns `INVALID_REQUEST`, and the retry below treats that error as "the stream is not registered yet";
/// one request would then block the background queue for about 1 second for nothing. So an over-long segment sends no request: it keeps showing letters (none lost), and is resolved again when deleted back within the limit.
pub const MAX_RESOLVE_LETTERS: usize = 64;

/// Retry for when the stream is not yet registered: count and interval.
const NOT_READY_RETRIES: u32 = 20;
const NOT_READY_WAIT: Duration = Duration::from_millis(50);

enum Command {
    Resolve(pb::PinyinResolveRequest),
    Cancel(pb::PinyinResolveCancelRequest),
    /// Decision 0054: the segments that were committed, reported when they are committed. Sent once, never retried: a decision event is a statistic, and typing does not wait for it.
    Report(pb::PinyinReportSelectionsRequest),
}

/// Send counts (for tests and diagnostics).
#[derive(Default)]
pub struct ResolverStats {
    sent: AtomicUsize,
    failed: AtomicUsize,
}

impl ResolverStats {
    /// Number of requests the Gateway has confirmed received (resolve and cancel).
    pub fn sent(&self) -> usize {
        self.sent.load(Ordering::SeqCst)
    }

    /// Number of requests not delivered or rejected.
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
            return; // No session: the controller should open it first; nothing is guessed here
        }
        if letters.len() > MAX_RESOLVE_LETTERS {
            self.stats.failed.fetch_add(1, Ordering::SeqCst);
            return; // Too long: see MAX_RESOLVE_LETTERS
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

    fn report(&self, segments: Vec<SegmentReport>) {
        let session_id = self.session.id();
        if session_id.is_empty() || segments.is_empty() {
            return;
        }
        let segments = segments
            .into_iter()
            .map(|segment| pb::SelectedSegment {
                letters: segment.letters,
                text: segment.text,
                consumed: segment.consumed,
                rank: segment.rank,
                shown: segment
                    .shown
                    .into_iter()
                    .map(|(text, consumed)| pb::SegmentCandidate { text, consumed })
                    .collect(),
            })
            .collect();
        let _ = self
            .queue
            .send(Command::Report(pb::PinyinReportSelectionsRequest { session_id, segments }));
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
            // A Gateway that does not know the call answers UNIMPLEMENTED: that is a failure to count, nothing more. The reply's own outcome (an INVALID_REQUEST) is also only counted.
            Command::Report(request) => match tokio::time::timeout(timeout, stub.pinyin_report_selections(request)).await {
                Ok(Ok(response)) => matches!(
                    response.into_inner().outcome,
                    Some(pb::pinyin_report_selections_response::Outcome::Result(()))
                ),
                _ => false,
            },
        };
        let counter = if ok { &stats.sent } else { &stats.failed };
        counter.fetch_add(1, Ordering::SeqCst);
    }
}
