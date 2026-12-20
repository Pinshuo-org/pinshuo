//! Event streams: each session has two mutually independent server-side streams.
//!
//! - SessionEvents (first half of this file): speech and capability state. Carries no pinyin events at all.
//! - PinyinEvents (second half of this file, `attach_pinyin`): pinyin's own pushes, i.e. updates after background candidate merging and composition-discard notices.
//!   A pinyin-only frontend opens only PinyinEvents; a speech-only frontend opens only SessionEvents.
//!
//! SessionEvents:
//! - When a stream opens, the state of all capabilities is pushed once first (one pinyin, one speech); afterwards only states that differ from the previous push are pushed.
//! - Every event carries a monotonically increasing `seq`, starting from 1 within the same stream.
//! - The stream ends when the session is released (CloseSession, frontend connection dropped, service shutdown).
//! - When SessionEvents is called again for the same session, the new stream replaces the old one, and the old one ends.
//! - Unknown or closed session: the stream pushes only one `speech_error` (UNKNOWN_SESSION), then ends (this stream has no general error branch).
//!
//! Speech (G3): speech phases, drafts, final results, no-speech and speech errors come in through the session's event channel (`SessionState.events`),
//! and are pushed out here with `seq` added unchanged. Connection loss of a speech segment is also checked here: on every capability-snapshot change, [`speech::sync_link`] is called;
//! if the segment has been lost, it ends the segment through its cleanup and sends speech_error and ENDED into the channel, which are then pushed out in order.
//! When the client disconnects the stream (not releasing the session), [`speech::stream_closed`] ends the segment in progress and cancels the backend session
//! (a segment with no receiver cannot be completed).
//!
//! PinyinEvents conventions: each event carries `seq`; no initial event is pushed on open; when the pinyin composition is discarded because the backend disconnected, changed generation or became unavailable, `composition_lost` is pushed
//! (the same loss is pushed only once, see the `pinyin` module); for an unknown session, one `error` is pushed and then the stream ends.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pinshuo_proto::client::{
    pinyin_event, session_event, CapabilityStatus, ExportStatus, PinyinEvent, SessionEvent, StatusOverview,
};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::ReceiverStream;
use tonic::Status;

use crate::export::ExportStats;
use crate::Snapshot;

use super::error::Failure;
use super::pinyin::{sync_link, take_notice};
use super::session::{Core, Session};
use super::speech;

/// Output buffer of the event stream.
const OUT_QUEUE: usize = 32;

/// Refresh interval for the export buffer's occupancy.
const EXPORT_REFRESH: Duration = Duration::from_secs(5);

pub(crate) type EventStream = ReceiverStream<Result<SessionEvent, Status>>;
pub(crate) type PinyinEventStream = ReceiverStream<Result<PinyinEvent, Status>>;
pub(crate) type StatusStream = ReceiverStream<Result<StatusOverview, Status>>;

/// Status watch stream (WatchStatus): needs no session. On open, a full status is pushed once first; afterwards a full status is pushed again each time it differs from the previous push.
/// Ends when the client leaves (the receiver was dropped) or the Gateway no longer exists. Changes in the snapshot may be merged by the watch, so only the final state is guaranteed consistent.
pub(crate) fn watch_status(core: &Arc<Core>) -> StatusStream {
    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    let mut watch = core.gateway.subscribe();
    let mut closing = core.closing();
    let core = core.clone();
    tokio::spawn(async move {
        let mut sent: Option<StatusOverview> = None;
        let section = &core.gateway.config().gateway;
        let retention_configured = section
            .speech_audio_retain_dir
            .as_deref()
            .is_some_and(|d| !d.trim().is_empty());
        // Periodic refresh: buffer occupancy (export), the file-based lifecycle hook toggles (settings_dir) and the outcome counters, which change without any capability changing. A tick sends only when something differs.
        let mut refresh = Some({
            let mut tick = tokio::time::interval(EXPORT_REFRESH);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick
        });
        loop {
            let mut overview = watch.borrow_and_update().to_overview();
            overview.export = core.export.as_ref().map(|buffer| export_status(&buffer.status(Instant::now())));
            overview.lifecycle_hooks = Some(core.gateway.config().gateway.lifecycle_hooks_status(
                core.export.is_some(),
                retention_configured,
                core.corpus.enabled(),
                core.outcomes.totals(),
                core.finalizer.as_ref().map(|finalizer| finalizer.counters.counts()),
            ));
            if sent.as_ref() != Some(&overview) {
                sent = Some(overview.clone());
                if out_tx.send(Ok(overview)).await.is_err() {
                    return;
                }
            }
            tokio::select! {
                changed = watch.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                _ = async { refresh.as_mut().expect("only reached when refresh is on").tick().await }, if refresh.is_some() => {}
                _ = closing.wait_for(|closing| *closing) => return,
                _ = out_tx.closed() => return,
            }
        }
    });
    ReceiverStream::new(out_rx)
}

/// Converts the export buffer's occupancy into `ExportStatus` in the status. Bytes are rounded up to 1 KiB so that every event does not change the status.
fn export_status(stats: &ExportStats) -> ExportStatus {
    let kib = |bytes: usize| (bytes as u64).div_ceil(1024) * 1024;
    ExportStatus {
        buffered_events: u32::try_from(stats.buffered_events).unwrap_or(u32::MAX),
        capacity_events: u32::try_from(stats.capacity_events).unwrap_or(u32::MAX),
        buffered_bytes: kib(stats.buffered_bytes),
        capacity_bytes: stats.capacity_bytes as u64,
        total_events: stats.total_events,
        dropped_total: stats.dropped_total,
        collector_seen: stats.collector_seen,
        collector_active: stats.collector_active,
    }
}

/// Opens an event stream for the session. The caller has confirmed that the session exists and is not released.
pub(crate) async fn attach(
    core: &Arc<Core>,
    session: &Arc<Session>,
) -> Result<EventStream, Failure> {
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    {
        let mut st = session.state.lock().await;
        if st.closed {
            return Err(Failure::unknown_session());
        }
        // Replace the old stream: the old sender is dropped, so the old stream's receiver gets None and ends.
        st.events = Some(event_tx);
    }
    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    tokio::spawn(pump(
        core.clone(),
        session.clone(),
        core.gateway.subscribe(),
        event_rx,
        out_tx,
    ));
    Ok(ReceiverStream::new(out_rx))
}

/// Unknown or closed session: pushes only one UNKNOWN_SESSION speech_error, then ends.
pub(crate) fn rejected(failure: Failure) -> EventStream {
    let (tx, rx) = mpsc::channel(1);
    let event = SessionEvent {
        seq: 1,
        event: Some(session_event::Event::SpeechError(failure.to_proto())),
    };
    // The buffer is 1 and only one message is sent, so it never fills; the sender is dropped afterwards and the stream ends.
    let _ = tx.try_send(Ok(event));
    ReceiverStream::new(rx)
}

/// Merges state changes and speech events into one ordered stream.
///
/// Each time the state snapshot changes (and when the stream opens), checks whether the speech segment no longer belongs to the current connection. Changes in the snapshot may be merged by the watch,
/// so what is compared here is the connection the speech segment recorded, not whether an intermediate state was seen.
///
/// When the client leaves (its receiver was dropped), the speech segment ends with it (see [`speech::stream_closed`]).
/// This is not done when the session is released or the event stream is replaced: the former has already released the speech, and the new stream takes over the segment.
async fn pump(
    core: Arc<Core>,
    session: Arc<Session>,
    watch: watch::Receiver<Snapshot>,
    events: mpsc::UnboundedReceiver<session_event::Event>,
    out: mpsc::Sender<Result<SessionEvent, Status>>,
) {
    let client_left = run(&core, &session, watch, events, &out).await;
    if client_left {
        speech::stream_closed(&core, &session).await;
    }
}

/// The stream's main loop. Returns true if the client has left. `events` is dropped on return, after which the session's `events` is no longer open.
async fn run(
    core: &Core,
    session: &Session,
    mut watch: watch::Receiver<Snapshot>,
    mut events: mpsc::UnboundedReceiver<session_event::Event>,
    out: &mpsc::Sender<Result<SessionEvent, Status>>,
) -> bool {
    let mut seq: u64 = 0;
    // The last pushed state of each capability. Starts empty, so every capability is pushed once when the stream opens.
    let mut sent: BTreeMap<i32, CapabilityStatus> = BTreeMap::new();

    let snapshot = watch.borrow_and_update().clone();
    if !send_changed_statuses(&snapshot, &mut sent, &mut seq, out).await {
        return true;
    }
    sync_speech(core, session).await;
    loop {
        tokio::select! {
            changed = watch.changed() => {
                // Sender dropped: the Gateway no longer exists, so the stream ends.
                if changed.is_err() {
                    return false;
                }
                let snapshot = watch.borrow_and_update().clone();
                if !send_changed_statuses(&snapshot, &mut sent, &mut seq, out).await {
                    return true;
                }
                sync_speech(core, session).await;
            }
            event = events.recv() => {
                // Session released (sender dropped) or replaced by a new stream: the stream ends; this is not the client leaving.
                let Some(event) = event else { return false };
                seq += 1;
                if out.send(Ok(SessionEvent { seq, event: Some(event) })).await.is_err() {
                    return true;
                }
            }
            // The client disconnected this stream (receiver dropped).
            _ = out.closed() => return true,
        }
    }
}

/// Checks whether the speech segment has been lost (inconsistent with the current connection). A lost segment is ended through cleanup, and its speech_error and ENDED
/// are sent through the event channel (the pump's event branch adds the sequence number). Does nothing if the session has been released. Loss of pinyin composition is not handled here; that belongs to PinyinEvents.
async fn sync_speech(core: &Core, session: &Session) {
    let mut st = session.state.lock().await;
    if st.closed {
        return;
    }
    let current = speech::current_link(core, &st);
    speech::sync_link(core, session, &mut st, current).await;
}

/// Pushes capability states that differ from the previous push. Returns false if the client has left.
async fn send_changed_statuses(
    snapshot: &Snapshot,
    sent: &mut BTreeMap<i32, CapabilityStatus>,
    seq: &mut u64,
    out: &mpsc::Sender<Result<SessionEvent, Status>>,
) -> bool {
    for status in &snapshot.capabilities {
        let proto = status.to_client_proto();
        if sent.get(&proto.capability) == Some(&proto) {
            continue;
        }
        sent.insert(proto.capability, proto.clone());
        *seq += 1;
        let event = SessionEvent {
            seq: *seq,
            event: Some(session_event::Event::Status(proto)),
        };
        if out.send(Ok(event)).await.is_err() {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Pinyin event stream PinyinEvents: kept separate from speech's SessionEvents
// ---------------------------------------------------------------------------

/// Opens a pinyin event stream for the session. The caller has confirmed that the session exists and is not released. The new stream replaces the old one.
///
/// The stream carries only pinyin pushes: composition discards (`composition_lost`) and updates after background candidate merging (`candidates_updated`).
/// It does not push capability states (that is the job of SessionEvents and WatchStatus) and does not involve speech, so a pinyin-only frontend need not open the speech stream.
pub(crate) async fn attach_pinyin(
    core: &Arc<Core>,
    session: &Arc<Session>,
) -> Result<PinyinEventStream, Failure> {
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    {
        let mut st = session.state.lock().await;
        if st.closed {
            return Err(Failure::unknown_session());
        }
        st.pinyin_events = Some(event_tx);
    }
    let (out_tx, out_rx) = mpsc::channel(OUT_QUEUE);
    tokio::spawn(pinyin_run(
        core.clone(),
        session.clone(),
        core.gateway.subscribe(),
        event_rx,
        out_tx,
    ));
    Ok(ReceiverStream::new(out_rx))
}

/// Unknown or closed session: pushes only one UNKNOWN_SESSION `error`, then ends.
pub(crate) fn rejected_pinyin(failure: Failure) -> PinyinEventStream {
    let (tx, rx) = mpsc::channel(1);
    let event = PinyinEvent {
        seq: 1,
        event: Some(pinyin_event::Event::Error(failure.to_proto())),
    };
    let _ = tx.try_send(Ok(event));
    ReceiverStream::new(rx)
}

/// The pinyin event stream's main loop: on open and on every state-snapshot change, checks whether the composition has been lost (same check as SessionEvents);
/// other events come in through the session's pinyin event channel and only get sequence numbers here.
async fn pinyin_run(
    core: Arc<Core>,
    session: Arc<Session>,
    mut watch: watch::Receiver<Snapshot>,
    mut events: mpsc::UnboundedReceiver<pinyin_event::Event>,
    out: mpsc::Sender<Result<PinyinEvent, Status>>,
) {
    let mut seq: u64 = 0;
    watch.borrow_and_update();
    if !send_pinyin_lost(&core, &session, &mut seq, &out).await {
        return;
    }
    loop {
        tokio::select! {
            changed = watch.changed() => {
                if changed.is_err() {
                    return;
                }
                watch.borrow_and_update();
                if !send_pinyin_lost(&core, &session, &mut seq, &out).await {
                    return;
                }
            }
            event = events.recv() => {
                // Session released or replaced by a new stream: the stream ends.
                let Some(event) = event else { return };
                seq += 1;
                if out.send(Ok(PinyinEvent { seq, event: Some(event) })).await.is_err() {
                    return;
                }
            }
            _ = out.closed() => return,
        }
    }
}

/// Checks whether the pinyin composition no longer belongs to the current connection; if it was discarded and not yet reported, pushes `composition_lost`.
/// Returns false if the client has left.
async fn send_pinyin_lost(
    core: &Core,
    session: &Session,
    seq: &mut u64,
    out: &mpsc::Sender<Result<PinyinEvent, Status>>,
) -> bool {
    let notice = {
        let mut st = session.state.lock().await;
        if st.closed {
            return true;
        }
        let current = super::pinyin::current_link(core, &st);
        sync_link(&mut st, current);
        take_notice(&mut st)
    };
    if !notice {
        return true;
    }
    *seq += 1;
    let event = PinyinEvent {
        seq: *seq,
        event: Some(pinyin_event::Event::CompositionLost(
            Failure::composition_lost().to_proto(),
        )),
    };
    out.send(Ok(event)).await.is_ok()
}
