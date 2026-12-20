//! Session: the session id allocated by the Gateway, the session table, its relation to frontend connections, and release.
//!
//! - The session id is 16 random bytes in hex (from `/dev/urandom`), not guessable. It is also used as the backend's session id,
//!   so backends can tell which session a pinyin composition or speech session belongs to; two frontend sessions are never equal or visible to each other.
//! - Each session has its own pinyin composition and event streams, isolated from each other.
//! - The only entry point for release is [`release`]. CloseSession, frontend connection drop (via [`connection_closed`]) and service shutdown
//!   all go through it: first move the session out of the session table (after which it can no longer be found), then reset its pinyin composition on the backend.
//! - If a reset or speech cancel fails (backend unavailable or timed out), the session id is recorded in `orphans` (marking whether pinyin, speech or both);
//!   before any later pinyin or speech call, it is retried first, so a backend does not keep a composition or speech of a closed session indefinitely
//!   (otherwise it would block other sessions and return ENGINE_BUSY).
//! - Speech (G3): on release, if a speech segment is in progress, or a backend cancel is pending a retry, the backend speech session is cancelled too.
//!
//! Connections and sessions: a session records the frontend connection that opened it. When that connection drops, all its sessions are released (the backend claims are released on frontend disconnect).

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

/// Number of one frontend connection. Assigned by the transport layer when the connection is accepted, starting from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ConnId(pub u64);

/// The service's shared state: the Gateway, the session table, resets pending retry, connection numbering.
pub(crate) struct Core {
    pub gateway: Arc<Gateway>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    orphans: Mutex<Vec<Orphan>>,
    next_connection: AtomicU64,
    /// Manual choice records of the multi-engine choice card (the selection-rate bar).
    pub history: SpeechHistory,
    /// Evaluation corpus (decision 0032): off by default; even when on, it records only choice cards a person confirmed, and writes only to a local file.
    pub corpus: SpeechCorpus,
    /// Settled and undone voice inputs reported by the frontend (decision 0064 step 8); filled by the outcome-statistics tap.
    pub(super) outcomes: super::taps::OutcomeCounters,
    /// The most recent choice shown, for `SpeechReopenChoice` to reopen. Cross-session: when the frontend loses focus the session is closed and the next recording opens a new one,
    /// so keeping it inside the session would not survive. Cleared when a new segment gives a consistent result; no-speech and failures leave it alone. Held briefly, never across an await.
    last_choice: Mutex<Option<super::speech_multi::LastChoice>>,
    /// Decision-event export buffer (decision 0049). `None`: no `export_listen` in the config, no events are recorded, and behavior is the same as without this feature.
    pub export: Option<Arc<ExportBuffer>>,
    /// Personal pinyin lexicon (decision 0037). `None`: `[gateway] lexicon` is off, so nothing is read, written or applied; behavior is the same as without this feature.
    pub lexicon: Option<Arc<Lexicon>>,
    /// Read-only view of the person's picture gallery and its settings (decision 0067).
    pub images: super::images::Images,
    /// Health records of each pinyin backend lane (decision 0021, item 10): across sessions and compositions; slow lanes are evicted from the queue.
    health: Mutex<LaneTracker>,
    /// Per-backend queues and snapshot numbers for streaming segmented input (decision 0021).
    pub(super) segments: SegmentHub,
    /// Set to true when the service shuts down, so the long-lived status watch stream (WatchStatus) ends.
    closing: tokio::sync::watch::Sender<bool>,
    /// The slow step before a final voice text is pushed (decision 0066). `None`: nothing is wired, and every final text is pushed synchronously under the session lock, as before. See `finalize`.
    pub(super) finalizer: Option<super::finalize::Finalizer>,
}

impl Core {
    pub fn with_finalizer(gateway: Arc<Gateway>, finalizer: Option<Arc<dyn super::finalize::VoiceFinalizer>>) -> Arc<Self> {
        let history = SpeechHistory::from_setting(gateway.config().gateway.speech_history.as_deref());
        let corpus = SpeechCorpus::from_setting(gateway.config().gateway.speech_corpus.as_deref());
        let section = &gateway.config().gateway;
        let health = LaneTracker::new(HealthConfig {
            // 0 turns eviction off: the threshold is set to a value that cannot be reached.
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
        let images = super::images::Images::from_env(section.settings_dir_path());
        Arc::new(Self {
            history,
            corpus,
            outcomes: Default::default(),
            export,
            lexicon,
            images,
            health: Mutex::new(health),
            last_choice: Mutex::new(None),
            segments: SegmentHub::default(),
            gateway,
            sessions: Mutex::new(HashMap::new()),
            orphans: Mutex::new(Vec::new()),
            next_connection: AtomicU64::new(1),
            closing: tokio::sync::watch::channel(false).0,
            finalizer: finalizer.map(super::finalize::Finalizer::new),
        })
    }

    /// Records one decision event (decision 0049). Does nothing when export is off, and does not even build the payload. Returns the assigned `seq`.
    /// Does not block and does not fail. The content is the user's input record: callers must not write it to logs.
    pub(super) fn record_decision(
        &self,
        payload: impl FnOnce() -> pinshuo_proto::ingest::decision_event::Payload,
    ) -> Option<u64> {
        self.export.as_ref().map(|buffer| buffer.record(payload()))
    }

    /// Health records of each pinyin backend lane (decision 0021, item 10).
    pub(super) fn health(&self) -> MutexGuard<'_, LaneTracker> {
        locked(&self.health)
    }

    /// The most recent choice shown (across sessions).
    pub(super) fn last_choice(&self) -> MutexGuard<'_, Option<super::speech_multi::LastChoice>> {
        locked(&self.last_choice)
    }

    /// Subscribes to "service is shutting down".
    pub fn closing(&self) -> tokio::sync::watch::Receiver<bool> {
        self.closing.subscribe()
    }

    /// The service starts shutting down: the status watch stream ends with it.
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

    /// Moves a session out of the session table. Any lookup afterwards cannot find it.
    pub fn remove(&self, id: &str) -> Option<Arc<Session>> {
        locked(&self.sessions).remove(id)
    }

    /// Moves out all sessions (used at service shutdown).
    pub fn take_all(&self) -> Vec<Arc<Session>> {
        locked(&self.sessions).drain().map(|(_, s)| s).collect()
    }

    /// Moves out all sessions belonging to one connection.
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

/// Sessions that may still remain on the backend: a pinyin reset or speech cancel failed at release. `pinyin` true: the pinyin composition still needs a reset;
/// `speech` true: the speech session still needs cancelling. Removed only once both are done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Orphan {
    pub id: String,
    pub pinyin: bool,
    /// Multi-pinyin-backend (decision 0009): backends whose reset has not succeeded yet. When `pinyin` is true and this is non-empty, reset per backend;
    /// when empty, reset as a single backend.
    pub pinyin_lanes: Vec<String>,
    pub speech: bool,
    /// Multi-engine speech: engines whose cancel has not succeeded yet. When `speech` is true and this is non-empty, cancel per engine; when empty, cancel as a single engine.
    pub lanes: Vec<String>,
}

/// One frontend session.
pub(crate) struct Session {
    /// Session id allocated by the Gateway; also the backend's session id.
    pub id: String,
    /// The connection that opened the session. The session is released when this connection drops.
    pub connection: ConnId,
    /// Session state. Pinyin and speech calls both run under this lock, so requests in the same session are processed in order.
    pub state: AsyncMutex<SessionState>,
}

pub(crate) struct SessionState {
    /// Released. Requests after release return UNKNOWN_SESSION.
    pub closed: bool,
    /// Pinyin composition. None means there is no composition.
    pub composition: Option<Composition>,
    /// Active picture-gallery prefix mode (`#`, `#3`, ...; decision 0067). Never sent to a backend.
    pub image_prefix: Option<super::images::PrefixState>,
    /// Multi-pinyin-backend (decision 0009): the composition's state on each backend and the merged result. Used only when two or more pinyin backends are configured;
    /// when present, `composition` is the merged candidate view (`link` is empty).
    pub multi: Option<Multi>,
    /// Multi-pinyin-backend: backends that may still hold this session's composition (call failed, timed out, or it was dropped from the composition); reset them before the next composition starts.
    pub lane_dirty: BTreeSet<String>,
    /// Multi-pinyin-backend: snapshot number of the merged candidates, incremented on each re-merge. Assigned by the Gateway itself, starting from 1.
    pub multi_snapshot: u64,
    /// Multi-pinyin-backend (decision 0018): the task that reads deeper and merges in the background after a pause in keystrokes. Aborted on a new keystroke, a selection, a reset or release.
    pub deepen: Option<tokio::task::AbortHandle>,
    /// Streaming segmented input (decision 0021): per-segment parse tasks in progress, keyed by segment number. All aborted on release.
    pub(super) segment_jobs: HashMap<u64, Job>,
    /// Input context of this composition (decision 0022). Brought by the first keystroke when the composition starts, then replaced by a new one or cleared; used only to rerank fused candidates.
    /// Not logged and not forwarded to the backend.
    pub context: Option<super::context::Context>,
    /// This composition does not learn (decision 0037): the input box type carried by the first keystroke is sensitive. No learning for the whole composition; the next composition decides again.
    pub no_learn: bool,
    /// Receipt of the most recent learning write, for backspace undo (`PinyinResetRequest.retract_last_commit`). The first letter key of a new composition clears it.
    pub last_write: Option<crate::lexicon::Receipt>,
    /// `seq` of the most recent pinyin decision event (decision 0049), for recording a correction on backspace undo. Every pinyin choice overwrites it (`None` if not recorded).
    pub last_decision_seq: Option<u64>,
    /// The pinyin backends this composition's frontend wants to use (`PinyinKeyRequest.pinyin_engines`). Brought by the first keystroke when the composition starts; replaced by a new one or cleared.
    /// Used only with multiple pinyin backends; see `pinyin_multi::choose_lanes`.
    pub pinyin_prefer: Vec<String>,
    /// True: a backend may still hold this session's composition (call failed, timed out, or the composition was discarded); reset before pinyin is used next.
    pub needs_reset: bool,
    /// True: the Gateway discarded a composition and the frontend has not been told. Delivered by the pinyin event stream (`PinyinEvents.composition_lost`) or
    /// by the result of the next keystroke or selection (`composition_lost`); cleared once delivered, so it is reported only once. Paging does not carry it;
    /// also cleared when the frontend resets on its own.
    pub lost_notice: bool,
    /// Sender of the event stream. Capability state is subscribed to directly from the Gateway by the event stream; speech events are sent into the same stream through here.
    /// Unbounded: sending does not wait, so speech can send events even while holding the state lock. Cleared or replaced when the stream is released or replaced; the old stream then ends.
    pub events: Option<mpsc::UnboundedSender<session_event::Event>>,
    /// Sender of the pinyin event stream (separate from speech's `events`). While it is open, composition discards are delivered only through it, and updates after candidate merging are pushed out through it too.
    /// When the frontend has not opened it (or the stream has disconnected) this is None or closed; composition discards are then delivered with the result of the next keystroke or selection.
    pub pinyin_events: Option<mpsc::UnboundedSender<pinyin_event::Event>>,
    /// The speech segment in progress (from press to end). None means no speech. See the `speech` module.
    pub speech: Option<Segment>,
    /// Count of speech segments, incremented each time one starts. The recognition task uses it to tell whether it has expired.
    pub speech_gen: u64,
    /// True: a backend may still hold this session's speech (call failed, timed out, segment lost, or final result unconfirmed).
    /// Before the next speech, cancel, release or pinyin call, the backend's speech session is cancelled first.
    pub speech_needs_cancel: bool,
    /// Multi-engine speech: engines (backend ids) that may still hold this session's speech. Cleanup and deferred cancel go through them one by one;
    /// when non-empty, `speech_needs_cancel` is true. Single-engine speech does not use it.
    pub lane_cancel: BTreeSet<String>,
    /// Count of multi-engine speech choices, incremented each time a choice appears (reopening the previous choice also counts).
    pub choice_seq: u64,
    /// Reopened choice card, waiting for `SpeechChoose`. Exists only when there is no speech segment; a new speech, cancel or confirm clears it.
    pub reopened: Option<super::speech_multi::Choice>,
    /// A confirm on a reopened choice card whose text is being finalized off the lock (decision 0066): the token the pending push must still hold when it comes back.
    /// A new press or a cancel clears it, and then the push is dropped. Exists only while there is no speech segment.
    pub reopen_emit: Option<u64>,
}

impl Session {
    pub fn new(id: String, connection: ConnId) -> Arc<Self> {
        Arc::new(Self {
            id,
            connection,
            state: AsyncMutex::new(SessionState {
                closed: false,
                composition: None,
                image_prefix: None,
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
                reopen_emit: None,
            }),
        })
    }
}

/// Generates a session id: 16 random bytes in hex. If the random source cannot be read, returns an internal error rather than falling back to a predictable id.
pub(crate) fn new_session_id() -> Result<String, Failure> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| Failure::internal("cannot read random source, session not opened"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Releases a session: ends the event stream, ends any speech segment in progress, and resets the pinyin composition and cancels the speech session on the backend.
/// The caller should already have removed it from the session table.
///
/// Holds the session's state lock, so requests in progress finish first (their backend calls have timeouts, so the wait is bounded).
/// A failed backend call is recorded in orphans and retried later. The speech recognition task exits on its own after seeing `closed`.
pub(crate) async fn release(core: &Core, session: &Session) {
    let mut st = session.state.lock().await;
    if st.closed {
        return;
    }
    st.closed = true;
    pinyin_segments::cancel_all(&mut st.segment_jobs);
    // Also release the segmented compositions this session holds on each backend (aborted tasks will never use them again).
    pinyin_segments::free_session(core, &session.id, None).await;
    st.events = None;
    st.pinyin_events = None;
    st.image_prefix = None;
    // Each of the two paths records, before clearing state, which one it took: after clearing, only the current list can be asked, which may already differ.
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
    // Shares the backend step with the cleanup (`speech::end_segment`); if the marker is still set, the cancel failed, so it is recorded in orphans.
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

/// Frontend connection dropped: releases all sessions opened on this connection. Release happens in the background and does not block closing the connection.
pub(crate) fn connection_closed(core: &Arc<Core>, conn: ConnId) {
    let sessions = core.take_connection(conn);
    if sessions.is_empty() {
        return;
    }
    // Connection closing happens inside the runtime; without a runtime (the process is exiting) release can only be abandoned, and the backend ends with the process.
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    for session in sessions {
        let core = core.clone();
        runtime.spawn(async move { release(&core, &session).await });
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Code holding the lock never panics; even if it were poisoned, the table's contents are still valid, so take them out directly.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
