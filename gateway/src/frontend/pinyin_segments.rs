//! //! Per-segment parsing of streaming segmented input (decision 0021, items 7, 9 and 10): the frontend sends the letters of one pinyin segment, and the Gateway asks each pinyin backend for the candidates of that segment.
//! //! Answers that arrive first are pushed to the frontend; the rest are merged into a better result when their backends reply.
//!
//! //! Independent of the synchronous composition (`pinyin.rs`, `pinyin_multi.rs`): it does not touch the session's composition state, and one session does not mix the two.
//!
//! //! - **Request returns immediately.** After [`resolve`] validates the request and registers the task, it returns; the result is delivered over the pinyin event stream (`segment_resolved`), so the frontend must open the event stream first.
//! //! - **One queue per backend.** A backend holds only one composition at a time (single-instance Sogou, iFlytek and doubao especially), so tasks for the same backend queue and run one at a time. Different backends run in parallel.
//!   //!   The queues live in `Core` and are shared across sessions.
//! //! - **Full replay.** The default: reset, send the segment's letters one by one, and read the candidates of the last send. The result matches exactly what the user would get typing this segment from scratch,
//!   //!   at the cost of time proportional to the segment length; each extra letter means replaying the whole segment again.
//! //! - **Incremental append.** After a task finishes it does not reset; the composition stays in the backend, and the queue records whom the backend currently holds, which segment and which letters ([`Held`]).
//!   //!   If the next request is for the same session and segment, and its letters are exactly the letters already sent plus one suffix, only the suffix is sent (the most common case: appending at the end while typing), so the time is proportional to the number of new letters.
//!   //!   Everything else (an insertion or deletion in the middle, a different segment, a different session, or a previous task that was aborted or failed so its state is uncertain) falls back to full replay, with the same result.
//! //! - **Kept compositions must be released promptly.** A backend held by a kept composition blocks other sessions and speech (`ENGINE_BUSY`), so keeping applies only while typing: released after [`IDLE_RELEASE`] of idleness and reset;
//!   //!   reset when the segment is cancelled or the session is released; when another session's task needs the same backend, the previous owner is reset first; and before a synchronous pinyin key, selection, reset or speech press,
//!   //!   `service.rs` first calls [`free_all`] to release everything.
//! //! - **A new request supersedes the old one.** A later revision of the same segment, or an old revision named by `supersedes`, aborts the old task if it is still queued or running;
//!   //!   `PinyinResolveCancel` does the same. Aborting happens at an await point of the task; a composition left on the backend is cleared by the reset at the start of the next task.
//! //! - **Slow-lane eviction.** Secondary backends are limited to `pinyin_segment_deadline_ms` (including queueing), and [`LaneTracker`](super::lane_health::LaneTracker)
//!   //!   predicts: a lane expected to miss the deadline, or one in cooldown, is not asked this time. The anchor backend (the first one with a connection) is always asked and waits for its own request timeout.
//! //! - **Snapshot numbers.** Monotonically increasing across the whole Gateway (across sessions, segments and revisions); the frontend only adopts a snapshot newer than the one it already has (the convention of decision 0018).
//! //! - Logs contain no pinyin and no candidate text.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};
use pinshuo_proto::client::{self as pb, pinyin_event};
use tokio::sync::Mutex as AsyncMutex;

use super::error::Failure;
use super::lane_health::Miss;
use super::pinyin_merge::{merge, normalize_consumed, LaneList};
use super::pinyin_multi::{choose_lanes, drawn_mask, call_key, call_reset, ids, letters, letters_before, within};
use super::session::{Core, Session};

/// /// Maximum number of letters in one segment.
pub(super) const MAX_LETTERS: usize = 64;
/// /// Maximum number of candidates carried in one push.
const MAX_TEXTS: usize = 60;

/// /// A backend's task queue: one task runs at a time.
struct LaneQueue {
    turn: AsyncMutex<()>,
    hold: Mutex<HoldState>,
}

/// /// The composition kept in a backend: whose it is, which segment, and which letters have been sent into it.
struct Held {
    session_id: String,
    segment_id: u64,
    ///     /// Letters confirmed as sent into the backend (counted only after the key's call returns).
    letters: String,
    ///     /// False: the state is uncertain (a key was aborted in flight, a call failed, or the result did not match); the next task must reset and replay the whole segment.
    trusted: bool,
}

struct HoldState {
    held: Option<Held>,
    ///     /// When it was last touched, used for the idle timer.
    last: Instant,
    ///     /// Whether the idle-timer task is running (at most one per backend).
    timer: bool,
}

/// /// How one request is handled on one backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    ///     /// Reset, then replay the whole segment.
    Replay,
    ///     /// The backend already holds the first `from` letters of this segment; only the rest are sent.
    Append { from: usize },
}

impl Plan {
    ///     /// How many keys to send.
    fn keys(self, text: &str) -> usize {
        match self {
            Plan::Replay => text.len(),
            Plan::Append { from } => text.len() - from,
        }
    }
}

/// /// Whether a kept composition can be reused: same session, same segment, state trusted, and the new letters are the letters already sent plus a non-empty suffix.
fn plan_for(held: Option<&Held>, session_id: &str, segment_id: u64, text: &str) -> Plan {
    match held {
        Some(h)
            if h.trusted
                && h.session_id == session_id
                && h.segment_id == segment_id
                && !h.letters.is_empty()
                && text.len() > h.letters.len()
                && text.starts_with(&h.letters) =>
        {
            Plan::Append { from: h.letters.len() }
        }
        _ => Plan::Replay,
    }
}

/// /// How long a kept composition may sit idle before it is released.
const IDLE_RELEASE: Duration = Duration::from_millis(2000);

/// /// Per-backend queues and snapshot numbers. Kept in `Core` and shared across sessions.
#[derive(Default)]
pub(crate) struct SegmentHub {
    queues: Mutex<HashMap<String, Arc<LaneQueue>>>,
    snapshot: AtomicU64,
    ///     /// How many backends currently hold a kept composition. When 0, [`free_all`] does nothing, so the synchronous key path has almost no overhead.
    holds: AtomicUsize,
}

impl SegmentHub {
    fn queue(&self, id: &str) -> Arc<LaneQueue> {
        let mut queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        queues
            .entry(id.to_string())
            .or_insert_with(|| {
                Arc::new(LaneQueue {
                    turn: AsyncMutex::new(()),
                    hold: Mutex::new(HoldState {
                        held: None,
                        last: Instant::now(),
                        timer: false,
                    }),
                })
            })
            .clone()
    }

    fn next_snapshot(&self) -> u64 {
        self.snapshot.fetch_add(1, Ordering::SeqCst) + 1
    }

    ///     /// Change the held state, and keep the `holds` count in step.
    fn update_hold<R>(&self, queue: &LaneQueue, f: impl FnOnce(&mut HoldState) -> R) -> R {
        let mut state = queue.hold.lock().unwrap_or_else(|e| e.into_inner());
        let before = state.held.is_some();
        let out = f(&mut state);
        match (before, state.held.is_some()) {
            (false, true) => {
                self.holds.fetch_add(1, Ordering::SeqCst);
            }
            (true, false) => {
                self.holds.fetch_sub(1, Ordering::SeqCst);
            }
            _ => {}
        }
        out
    }

    ///     /// What this request intends to do on this backend (a look only; it does not take a queue slot).
    fn plan(&self, id: &str, session_id: &str, segment_id: u64, text: &str) -> Plan {
        let queue = self.queue(id);
        let state = queue.hold.lock().unwrap_or_else(|e| e.into_inner());
        plan_for(state.held.as_ref(), session_id, segment_id, text)
    }

    fn queues_snapshot(&self) -> Vec<(String, Arc<LaneQueue>)> {
        let queues = self.queues.lock().unwrap_or_else(|e| e.into_inner());
        queues.iter().map(|(id, q)| (id.clone(), q.clone())).collect()
    }
}

/// /// Release kept compositions: on the matching backends, wait for their queue turn (letting the running task finish), reset the previous owner's session, and clear the records.
/// /// `session` empty means all; a non-empty `segment` releases only that segment. A backend that fails to reset still has its record cleared (the next task's start resets it again).
async fn free_where(core: &Core, session: Option<&str>, segment: Option<u64>) {
    for (id, queue) in core.segments.queues_snapshot() {
        let matches = |held: &Held| {
            session.is_none_or(|s| held.session_id == s) && segment.is_none_or(|g| held.segment_id == g)
        };
        let wanted = {
            let state = queue.hold.lock().unwrap_or_else(|e| e.into_inner());
            state.held.as_ref().is_some_and(matches)
        };
        if !wanted {
            continue;
        }
        let _turn = queue.turn.lock().await;
        let taken = core.segments.update_hold(&queue, |state| {
            if state.held.as_ref().is_some_and(matches) {
                state.held.take()
            } else {
                None
            }
        });
        if let Some(held) = taken {
            call_reset(core, &id, &held.session_id).await;
        }
    }
}

/// /// Release the kept compositions on all backends. Called before a synchronous pinyin key, selection, reset, or a speech press: they need the backends and must not be blocked by kept compositions.
pub(super) async fn free_all(core: &Core) {
    if core.segments.holds.load(Ordering::SeqCst) == 0 {
        return;
    }
    free_where(core, None, None).await;
}

/// /// Release one session's compositions (or only one segment's): when a segment is cancelled or the session is released.
pub(super) async fn free_session(core: &Core, session_id: &str, segment: Option<u64>) {
    if core.segments.holds.load(Ordering::SeqCst) == 0 {
        return;
    }
    free_where(core, Some(session_id), segment).await;
}

/// /// Start the idle timer (at most one per backend): when the backend has been idle for [`IDLE_RELEASE`], release its kept composition.
fn arm_idle_timer(core: &Arc<Core>, id: &str, queue: &Arc<LaneQueue>) {
    let start = core.segments.update_hold(queue, |state| {
        if state.timer || state.held.is_none() {
            false
        } else {
            state.timer = true;
            true
        }
    });
    if !start {
        return;
    }
    let core = core.clone();
    let queue = queue.clone();
    let id = id.to_string();
    tokio::spawn(async move {
        loop {
            let wait = {
                let mut state = queue.hold.lock().unwrap_or_else(|e| e.into_inner());
                if state.held.is_none() {
                    state.timer = false;
                    return;
                }
                IDLE_RELEASE.saturating_sub(state.last.elapsed())
            };
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
                continue;
            }
            let _turn = queue.turn.lock().await;
            let taken = core.segments.update_hold(&queue, |state| {
                if state.last.elapsed() < IDLE_RELEASE {
                    return None; //                     return None; // another task used it while this one was waiting for its turn
                }
                state.timer = false;
                state.held.take()
            });
            match taken {
                Some(held) => {
                    call_reset(&core, &id, &held.session_id).await;
                    return;
                }
                None => {
                    let still = queue.hold.lock().unwrap_or_else(|e| e.into_inner()).held.is_some();
                    if !still {
                        queue.hold.lock().unwrap_or_else(|e| e.into_inner()).timer = false;
                        return;
                    }
                }
            }
        }
    });
}

/// /// One in-flight resolve task.
pub(crate) struct Job {
    revision: u64,
    handle: tokio::task::AbortHandle,
}

/// /// Abort all in-flight resolve tasks in the session (on reset or release).
pub(super) fn cancel_all(jobs: &mut HashMap<u64, Job>) {
    for (_, job) in jobs.drain() {
        job.handle.abort();
    }
}

/// /// Request resolution of a segment. Validates, registers the task, and returns.
pub(super) async fn resolve(
    core: &Arc<Core>,
    session: &Arc<Session>,
    segment_id: u64,
    revision: u64,
    letters_in: &str,
    supersedes: u64,
    prefer: Vec<String>,
) -> Result<(), Failure> {
    if letters_in.is_empty()
        || letters_in.len() > MAX_LETTERS
        || !letters_in.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return Err(Failure::invalid_request(
            "段的字母只能是 a 到 z,长度 1 到 64",
        ));
    }
    if revision == 0 {
        return Err(Failure::invalid_request("修订号从 1 开始"));
    }
    if ids(core).is_empty() {
        return Err(Failure::unavailable());
    }
    let letters_in = letters_in.to_ascii_lowercase();

    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    let Some(events) = st.pinyin_events.clone().filter(|tx| !tx.is_closed()) else {
        return Err(Failure::invalid_request("分段输入需要先打开拼音事件流"));
    };
    if let Some(job) = st.segment_jobs.get(&segment_id) {
        if job.revision >= revision {
            return Ok(()); //             return Ok(()); // the newer (or the same) request is already being handled
        }
        job.handle.abort();
    }
    if supersedes != 0 {
        if let Some(job) = st.segment_jobs.get(&segment_id) {
            if job.revision == supersedes {
                job.handle.abort();
            }
        }
    }
    let handle = tokio::spawn(run_job(
        core.clone(),
        session.clone(),
        events,
        segment_id,
        revision,
        letters_in,
        prefer,
    ))
    .abort_handle();
    st.segment_jobs.insert(segment_id, Job { revision, handle });
    Ok(())
}

/// /// Cancel the request for one revision of a segment (abort it if still in progress). Succeeds if there is no such request.
pub(super) async fn cancel(
    core: &Arc<Core>,
    session: &Session,
    segment_id: u64,
    revision: u64,
) -> Result<(), Failure> {
    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    //     // A newer revision is running; this cancel does not touch it. Otherwise abort the running one (if any) and release the composition this segment holds in each backend:
    //     // a segment task that has already finished is no longer in the table, but its composition may still be held, so release even when there is no task.
    if st.segment_jobs.get(&segment_id).is_some_and(|job| job.revision > revision) {
        return Ok(());
    }
    if let Some(job) = st.segment_jobs.remove(&segment_id) {
        job.handle.abort();
    }
    //     // Releasing waits for each backend's queue, so do it in the background and do not make the cancel wait.
    let core = core.clone();
    let session_id = session.id.clone();
    tokio::spawn(async move { free_session(&core, &session_id, Some(segment_id)).await });
    Ok(())
}

/// /// The result of one lane: the full-table candidate texts, the number of letters each candidate consumes, and the time the backend was occupied (excluding queueing).
struct LaneAnswer {
    texts: Vec<String>,
    consumed: Vec<u32>,
    worked: Duration,
    ///     /// How many keys this lane actually sent (fewer than the segment length when incremental).
    keys: usize,
}

/// /// Body of the task: lanes run in parallel; the answers that arrive first are pushed first, and the last lane to answer (or give up) gets the final push.
async fn run_job(
    core: Arc<Core>,
    session: Arc<Session>,
    events: tokio::sync::mpsc::UnboundedSender<pinyin_event::Event>,
    segment_id: u64,
    revision: u64,
    text: String,
    prefer: Vec<String>,
) {
    let all = ids(&core);
    let deadline = core.gateway.config().gateway.pinyin_segment_deadline();
    let total = text.len() as u32;
    let linked: Vec<usize> = choose_lanes(&all, &prefer, |id| core.gateway.pinyin_link_of(id).is_some());
    let anchor = linked.first().copied();
    //     // Backends turned off in preferences are not drawn to the frontend (`drawn_mask`); indices align with `all`.
    let drawn = drawn_mask(&all, &prefer, &linked);

    //     // How many keys each lane sends: a backend holding this segment's prefix sends only the new letters, the rest replay the whole segment. Prediction and timing are both computed from this.
    let keys: Vec<usize> = all
        .iter()
        .map(|id| {
            core.segments
                .plan(id, &session.id, segment_id, &text)
                .keys(&text)
        })
        .collect();

    let now = Instant::now();
    let asked: Vec<usize> = {
        let mut health = core.health();
        linked
            .iter()
            .copied()
            .filter(|&i| {
                Some(i) == anchor || health.admit(&all[i], now, keys[i], deadline, false).sends()
            })
            .collect()
    };
    let mut lanes: Vec<pb::PinyinLane> = all
        .iter()
        .map(|id| pb::PinyinLane {
            engine_id: id.clone(),
            state: pb::PinyinLaneState::Dropped as i32,
        })
        .collect();

    let all_list: &[String] = &all;
    let mut running: FuturesUnordered<_> = asked
        .iter()
        .map(|&i| {
            let core = &core;
            let session_id = session.id.as_str();
            let text = text.as_str();
            async move {
                let started = Instant::now();
                let limit = (Some(i) != anchor).then_some(deadline);
                let answer =
                    within(limit, lane_work(core, &all_list[i], session_id, segment_id, text)).await;
                (i, answer, started.elapsed())
            }
        })
        .collect();

    let mut lists: Vec<LaneList> = Vec::new();
    let mut sent = false;
    while let Some((i, answer, elapsed)) = running.next().await {
        record(
            &core,
            &all_list[i],
            answer.as_ref().map_or(keys[i], |a| a.keys),
            deadline,
            answer.as_ref(),
            elapsed,
            Some(i) == anchor,
        );
        if let Some(answer) = answer {
            lanes[i].state = pb::PinyinLaneState::Active as i32;
            lists.push(LaneList {
                lane: i,
                weight: 1.0,
                texts: answer.texts,
                consumed: answer.consumed,
            });
        }
        let done = running.is_empty();
        //         // Do not push an intermediate state with no new candidates; the last push always happens (texts is empty when there are no candidates).
        if done || lanes[i].state == pb::PinyinLaneState::Active as i32 {
            emit(
                &core, &events, segment_id, revision, &lists, &lanes, &drawn, total, done,
            );
            sent = true;
        }
    }
    if !sent {
        emit(
            &core, &events, segment_id, revision, &lists, &lanes, &drawn, total, true,
        );
    }

    let mut st = session.state.lock().await;
    if st
        .segment_jobs
        .get(&segment_id)
        .is_some_and(|job| job.revision == revision)
    {
        st.segment_jobs.remove(&segment_id);
    }
}

/// /// Ask one backend for this segment's candidates: queue, then incrementally append or fully replay, and read the candidates of the last send.
/// /// Keep only candidates that match the whole segment. If any step fails (including when the pre-edit and letters do not match), return `None`; the backend's state is marked uncertain and the next task resets.
/// /// Nothing is reset when done: the composition stays in the backend for the next append. It is released by [`free_where`] when idle, cancelled, released, or when someone else needs the backend.
async fn lane_work(
    core: &Arc<Core>,
    id: &str,
    session_id: &str,
    segment_id: u64,
    text: &str,
) -> Option<LaneAnswer> {
    let queue = core.segments.queue(id);
    let _turn = queue.turn.lock().await;
    let started = Instant::now();

    //     // Decide again within the turn: the previous task may have changed the held state while this one was queued.
    let plan = core.segments.update_hold(&queue, |state| {
        state.last = Instant::now();
        plan_for(state.held.as_ref(), session_id, segment_id, text)
    });
    let sent_from = match plan {
        Plan::Append { from } => from,
        Plan::Replay => {
            //             // Release compositions other sessions left in the backend first (reset only recognises its own session id), then clear our own.
            let previous = core.segments.update_hold(&queue, |state| {
                let previous = state.held.take();
                state.held = Some(Held {
                    session_id: session_id.to_string(),
                    segment_id,
                    letters: String::new(),
                    trusted: false,
                });
                previous
            });
            if let Some(previous) = previous.filter(|p| p.session_id != session_id) {
                call_reset(core, id, &previous.session_id).await;
            }
            if !call_reset(core, id, session_id).await {
                return None;
            }
            0
        }
    };
    let keys = text.len() - sent_from;
    //     // From here the backend may hold a composition: whatever happens later, release it when idle.
    arm_idle_timer(core, id, &queue);

    let mut last = None;
    for c in text[sent_from..].chars() {
        //         // Key in flight: state is uncertain. The letter is recorded as sent only after the call returns.
        core.segments.update_hold(&queue, |state| {
            if let Some(held) = state.held.as_mut() {
                held.trusted = false;
            }
        });
        let (_, result) = call_key(core, id, session_id, c.to_ascii_uppercase() as u32).await?;
        core.segments.update_hold(&queue, |state| {
            state.last = Instant::now();
            if let Some(held) = state.held.as_mut() {
                held.letters.push(c);
                held.trusted = true;
            }
        });
        last = Some(result);
    }
    let result = last?;
    if letters(&result.preedit) != text {
        //         // The backend silently dropped letters (past its own limit) or the pre-edit is wrong: stop trusting this state.
        core.segments.update_hold(&queue, |state| {
            if let Some(held) = state.held.as_mut() {
                held.trusted = false;
            }
        });
        return None;
    }
    let list = result.candidates?;
    let plen = result.preedit.len() as u32;
    let consumed: Vec<u32> = normalize_consumed(&list.consumed_lens, list.texts.len(), plen)
        .into_iter()
        .map(|n| letters_before(&result.preedit, n))
        .collect();
    let worked = started.elapsed();
    //     // Keep prefix-only candidates too, handing them to the frontend with their consumed letter count (decision 0047); when merging, whole-segment candidates come first.
    let (texts, consumed): (Vec<String>, Vec<u32>) = list
        .texts
        .into_iter()
        .zip(consumed)
        .filter(|(text, n)| !text.is_empty() && *n >= 1)
        .unzip();
    Some(LaneAnswer {
        texts,
        consumed,
        worked,
        keys,
    })
}

/// /// Record one lane's result in the health record. A lane that gave no answer: counts as a timeout if its deadline ran out, otherwise as an error. The anchor backend is never evicted.
fn record(
    core: &Core,
    id: &str,
    letters: usize,
    deadline: Duration,
    answer: Option<&LaneAnswer>,
    elapsed: Duration,
    protected: bool,
) {
    let now = Instant::now();
    let mut health = core.health();
    match answer {
        Some(answer) => health.record_ok(id, now, letters, answer.worked),
        None => {
            let miss = if elapsed >= deadline.mul_f32(0.9) {
                Miss::Timeout { waited: elapsed }
            } else {
                Miss::Error
            };
            health.record_miss(id, now, letters, miss, protected);
        }
    }
}

/// /// Merge the current lanes' candidates and push once.
#[allow(clippy::too_many_arguments)]
fn emit(
    core: &Core,
    events: &tokio::sync::mpsc::UnboundedSender<pinyin_event::Event>,
    segment_id: u64,
    revision: u64,
    lists: &[LaneList],
    lanes: &[pb::PinyinLane],
    drawn: &[bool],
    total: u32,
    done: bool,
) {
    let mut ordered: Vec<LaneList> = lists.to_vec();
    ordered.sort_by_key(|list| list.lane);
    let merged = merge(&ordered, total, MAX_TEXTS);
    let consumed: Vec<u32> = merged.iter().map(|m| m.consumed).collect();
    let texts: Vec<String> = merged.into_iter().map(|m| m.text).collect();
    let _ = events.send(pinyin_event::Event::SegmentResolved(
        pb::PinyinSegmentResolved {
            segment_id,
            revision,
            snapshot: core.segments.next_snapshot(),
            texts,
            consumed,
            lanes: lanes
                .iter()
                .zip(drawn)
                .filter(|(_, drawn)| **drawn)
                .map(|(lane, _)| lane.clone())
                .collect(),
            done,
        },
    ));
}

/// Limits of [`report_selections`] (decision 0054); the same numbers are in `client.proto`.
const REPORT_MAX_SEGMENTS: usize = 64;
const REPORT_MAX_TEXT: usize = 256;
const REPORT_MAX_SHOWN: usize = 10;

/// Panel input (decision 0054): the frontend reports the segments the person picked when it committed the composition. Each becomes one decision event.
/// The request is checked as a whole and rejected if anything breaks the limits, so a half-recorded sentence never appears. It changes nothing in the session and touches no backend.
pub(super) async fn report_selections(
    core: &Core,
    session: &Session,
    segments: &[pb::SelectedSegment],
) -> Result<(), Failure> {
    if segments.len() > REPORT_MAX_SEGMENTS {
        return Err(Failure::invalid_request("一次最多报告 64 段"));
    }
    for segment in segments {
        let letters_ok = !segment.letters.is_empty()
            && segment.letters.len() <= MAX_LETTERS
            && segment.letters.bytes().all(|b| b.is_ascii_alphabetic());
        let text_ok = !segment.text.is_empty() && segment.text.len() <= REPORT_MAX_TEXT;
        let shown_ok = segment.shown.len() <= REPORT_MAX_SHOWN && segment.shown.iter().all(|c| c.text.len() <= REPORT_MAX_TEXT);
        if !(letters_ok && text_ok && shown_ok) {
            return Err(Failure::invalid_request("段的字母、文字或候选超出限制"));
        }
    }
    let st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    super::decision_log::pinyin_segments(core, &st, segments);
    Ok(())
}
