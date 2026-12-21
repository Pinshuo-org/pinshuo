//! Multi-pinyin backend (decision 0009): each keypress is sent to every pinyin backend at once, and the candidates are merged by rank before going to the frontend.
//!
//! The single-backend path (`pinyin.rs`) is unchanged; when two or more `gateway.pinyin_engines` are configured, the entry points in `pinyin.rs` hand over to this module.
//!
//! State:
//! - Each backend holds this session's composition (pre-edit, candidate snapshot) on its own side. The Gateway records each lane's connection, snapshot and full-table candidates
//!   (`Lane`), plus the merged candidates (`Multi::merged`). The frontend sees the merged candidates; `Composition` is their view
//!   (`link` is empty; snapshot numbers are assigned by the Gateway).
//! - Merging is in `pinyin_merge.rs` (RRF plus first-place anchoring). The anchor backend is the first in the configured order that is still in the composition.
//!
//! Keys:
//! - Letters, backspace, Esc and other keys that are forwarded to the engine are sent to every lane in the composition at once. The anchor backend waits until its own request timeout;
//!   any other backend that has not answered within `pinyin_lane_wait_ms` drops out of this segment's composition (its state is no longer trusted, and it is marked "to reset"),
//!   and is reset and rejoins before the next segment's composition starts. A lane whose result code or pre-edit disagrees with the anchor backend drops out in the same way.
//! - Space, digits, paging and the arrow keys are handled only in the Gateway, with the same rules as the single-backend path.
//!
//! Selection (space, digit keys, PinyinSelect):
//! - Selection is made on the source backend of the merged candidate (highest priority first), and also on other backends that give the same candidate (same characters, same consumed length),
//!   so that their engines learn the choice too.
//! - Backends that do not have this candidate, and backends whose selection result disagrees with the source backend, are reset and have the remaining pinyin replayed letter by letter,
//!   so the pre-edits of all lanes stay consistent after a partial selection. A backend whose replay fails or times out drops out of this segment's composition; a backend whose own time estimate says
//!   it cannot finish the replay within `pinyin_lane_wait_ms` is not replayed and drops out directly.
//! - If the source backend is slower than `pinyin_lane_wait_ms` while another backend has already selected the same candidate, the fastest lane is used as the source instead,
//!   and the slow one is not waited for (it drops out of this segment's composition and is not replayed). The frontend's wait for selection has a limit; waiting longer would lose the committed text.
//! - When a selection takes more than 250 milliseconds, one line of per-stage timing is logged (source selection, each lane's selection, replay), with only the backend id, letter count and milliseconds.
//!
//! Failures:
//! - When only one lane has a problem (disconnect, timeout, inconsistency): that lane drops out, the composition continues on the remaining backends, the candidates are merged again from the remaining backends,
//!   and the snapshot number goes up by one (a selection on an old snapshot in the frontend returns STALE_CANDIDATES).
//! - When no lane is left: as with a single backend, the composition is discarded, CAPABILITY_UNAVAILABLE is returned, and the frontend is told the composition was lost.
//! - A backend restarts between two keypresses: each call first makes one `GetHealth` probe on every lane in the composition, then compares connections,
//!   so it does not depend on the health-check period. The event stream does not check multi-pinyin connections; a lost composition is noticed on the next call.

use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use futures_util::stream::{FuturesUnordered, StreamExt};
use pinshuo_proto::client::{self as pb, pinyin_event, PinyinOutcome};
use pinshuo_proto::engine::{
    self as eng, pinyin_candidates_response, pinyin_key_response, pinyin_reset_response,
    pinyin_select_response, SelectKey,
};

use crate::gateway::Link;

use super::error::Failure;
use super::lane_health::{Admission, LaneStatus, Miss};
use super::pinyin::{
    self, composing, composition, composition_mut, result_of, unhandled, Composition, PAGE_SIZE,
    VK_DIGIT_1, VK_DIGIT_5, VK_DOWN, VK_LETTER_A, VK_LETTER_Z, VK_NEXT, VK_PRIOR, VK_SPACE, VK_UP,
};
use super::context::{rerank_with, Context};
use super::pinyin_merge::{normalize_consumed, LaneList, Merged, Source};
use crate::config::{InjectMode, PinyinShaping};
use crate::lexicon::{bonus_of, Lexicon, Personal, PersonalView};
use super::pinyin::MultiNote;
use super::session::{Core, Orphan, Session, SessionState};

/// How many pages the merged result keeps (decision 0018). After the deeper candidates read by the engines are merged, only the first few pages are kept.
pub(super) const MERGED_PAGES: usize = 3;

/// One lane in the composition: a pinyin backend and its state for this segment's composition.
#[derive(Debug, Clone)]
pub(crate) struct Lane {
    /// Index in `pinyin_engines`, which is also its priority.
    pub index: usize,
    pub id: String,
    /// The connection this lane's composition belongs to. When the connection changes, this lane drops out.
    pub link: Link,
    /// This lane's engine candidate snapshot number. Echoed back on selection.
    pub snapshot: u64,
    /// This lane's engine full-table candidates and the number of pinyin letters each candidate consumes.
    pub texts: Vec<String>,
    pub consumed: Vec<u32>,
    /// This lane's own pre-edit (its notation may include apostrophes). The `consumed_lens` from a deep read are converted to letter counts using it.
    pub preedit: String,
}

/// Composition state of the multi-pinyin backend.
#[derive(Debug, Clone)]
pub(crate) struct Multi {
    /// All configured pinyin backends (`pinyin_engines`), in priority order; those not in `lanes` have already dropped out of this segment's composition.
    pub all_ids: Vec<String>,
    /// Same length as `all_ids`: whether this lane is drawn to the frontend (see `drawn_mask`). Backends turned off in preferences are not drawn.
    pub drawn: Vec<bool>,
    pub lanes: Vec<Lane>,
    /// Merged candidates, one-to-one with `Composition::texts`.
    pub merged: Vec<Merged>,
    /// Personal lexicon (decision 0037). `None` when the lexicon is not enabled; taken from `Core` when the composition starts.
    pub lexicon: Option<Arc<Lexicon>>,
    /// By `pinyin_engines` index: whether this lane's backend learns on its own (from the configured list or the `self-learning` feature).
    pub learning: Vec<bool>,
    /// The fusion strategy and the shaping switches, read from the settings when this composition started and kept until it ends (decision 0072 item 6).
    pub shaping: PinyinShaping,
}

/// The pinyin list (written or derived automatically) has two or more backends.
pub(super) fn enabled(core: &Core) -> bool {
    core.gateway.multi_pinyin()
}

/// Indices of the backends taking part in a composition (indices into `configured`, keeping configuration order): those in both the configuration and the preference `prefer` that are connected (`usable`).
/// The rules are the same as for speech (`speech_multi::select`): with no preference, use all connected backends; if the preference does not intersect the configuration, ignore it;
/// if none of the intersecting backends can be connected, ignore the preference too and use all connected backends (input must not fail because of a preference).
pub(super) fn choose_lanes(
    configured: &[String],
    prefer: &[String],
    usable: impl Fn(&str) -> bool,
) -> Vec<usize> {
    let (chosen, _) = super::speech_multi::select(configured, prefer);
    let pick = |allowed: &[String]| -> Vec<usize> {
        (0..configured.len())
            .filter(|&i| allowed.contains(&configured[i]) && usable(&configured[i]))
            .collect()
    };
    let picked = pick(&chosen);
    if picked.is_empty() && chosen.len() < configured.len() {
        pick(configured)
    } else {
        picked
    }
}

/// Lanes the frontend draws, same length as `configured`: the backends chosen by the preference (`speech_multi::select`; all of them if there is no intersection),
/// plus those actually taking part in this segment (when the preference was ignored and a backend outside it was used). A backend turned off by preference and not taking part is not drawn, so it does not take up a column or chip;
/// a backend chosen by preference is drawn even if it cannot connect or drops out midway, shown as "exited". Speech channels also contain only the selected engines, so this is consistent with it.
pub(super) fn drawn_mask(configured: &[String], prefer: &[String], participants: &[usize]) -> Vec<bool> {
    let (chosen, _) = super::speech_multi::select(configured, prefer);
    configured
        .iter()
        .enumerate()
        .map(|(i, id)| chosen.contains(id) || participants.contains(&i))
        .collect()
}

/// The anchor backend of a new composition: the one that comes first in the configuration among those preferred (same rule as `choose_lanes`, but health status is not considered).
/// The real anchoring is decided only once the reset results are in, so `clean_dirty` uses this to decide which lane's reset failure is not counted toward eviction.
pub(super) fn anchor_candidate(configured: &[String], prefer: &[String]) -> Option<String> {
    choose_lanes(configured, prefer, |_| true)
        .first()
        .map(|&i| configured[i].clone())
}

/// The current pinyin backend list, in priority order. It reads the registry on every call, so when using it several times in one function, store it in a local variable first.
pub(super) fn ids(core: &Core) -> Vec<String> {
    core.gateway.engine_list(crate::status::Capability::Pinyin)
}

/// Backends to reset when the session is released: those in the composition and those marked to reset.
pub(super) fn held_lanes(st: &SessionState) -> Vec<String> {
    let mut held: BTreeSet<String> = st.lane_dirty.clone();
    if let Some(multi) = &st.multi {
        held.extend(multi.lanes.iter().map(|lane| lane.id.clone()));
    }
    held.into_iter().collect()
}

// ---------------------------------------------------------------------------
// Public entry point (handed over from pinyin.rs when there are multiple backends)
// ---------------------------------------------------------------------------

/// Body of the key handler, executed under the session's state lock. The rules are the same as `pinyin::key_locked`; the difference is in the steps that send to the engine.
pub(super) async fn key_locked(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    key: pb::KeyEvent,
) -> Result<pb::PinyinResult, Failure> {
    let vk = key.virtual_key;
    let m = key.modifiers.unwrap_or_default();
    if m.shift || m.control || m.alt || m.meta {
        return Ok(unhandled(st));
    }
    // A new key: any background deep-read task is void (it reads the candidates of the previous key).
    cancel_deepen(st);

    if st.composition.is_none() {
        if (VK_LETTER_A..=VK_LETTER_Z).contains(&vk) {
            return engine_key(core, session, st, vk).await;
        }
        return Ok(unhandled(st));
    }

    match vk {
        VK_SPACE => {
            prepare(core, session, st).await?;
            let index = composition(st)?.highlight;
            select_on_lanes(core, session, st, index, SelectKey::Space).await
        }
        VK_DIGIT_1..=VK_DIGIT_5 => {
            let row = (vk - VK_DIGIT_1) as usize;
            if let Some(id) = super::images::picture_at_row(st, row) {
                reset_locked(core, session, st).await;
                return Ok(super::images::committed(id));
            }
            prepare(core, session, st).await?;
            match composition(st)?.index_in_page(row) {
                Some(index) => select_on_lanes(core, session, st, index, SelectKey::Digit).await,
                None => composing(st),
            }
        }
        0x36..=0x39 => {
            let row = (vk - VK_DIGIT_1) as usize;
            if let Some(id) = super::images::picture_at_row(st, row) {
                reset_locked(core, session, st).await;
                return Ok(super::images::committed(id));
            }
            Ok(unhandled(st))
        }
        0x30 => Ok(unhandled(st)),
        VK_UP => navigate(core, session, st, Composition::move_up).await,
        VK_DOWN => navigate(core, session, st, Composition::move_down).await,
        VK_PRIOR => navigate(core, session, st, Composition::page_up).await,
        VK_NEXT => navigate(core, session, st, Composition::page_down).await,
        _ => engine_key(core, session, st, vk).await,
    }
}

/// Body of selection: by in-page index. When the snapshot is non-zero it must match the current merged snapshot.
pub(super) async fn select_locked(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    index_in_page: u32,
    snapshot: u64,
) -> Result<pb::PinyinResult, Failure> {
    cancel_deepen(st);
    if !snapshot_accepted(composition(st)?, snapshot) {
        return Err(Failure::stale_candidates());
    }
    if let Some(id) = super::images::picture_at_row(st, index_in_page as usize) {
        reset_locked(core, session, st).await;
        return Ok(super::images::committed(id));
    }
    if index_in_page as usize >= PAGE_SIZE {
        return Err(Failure::invalid_candidate());
    }
    composition(st)?
        .index_in_page(index_in_page as usize)
        .ok_or_else(Failure::invalid_candidate)?;
    // During preparation a lane may have dropped out; the candidates are merged again and the snapshot number goes up by one: check once more.
    prepare(core, session, st).await?;
    let comp = composition(st)?;
    if !snapshot_accepted(comp, snapshot) {
        return Err(Failure::stale_candidates());
    }
    let index = comp
        .index_in_page(index_in_page as usize)
        .ok_or_else(Failure::invalid_candidate)?;
    select_on_lanes(core, session, st, index, SelectKey::Digit).await
}

/// Reset: clear the composition, and reset every lane in the composition and every lane marked to reset. Failures stay marked to reset and are retried before the next composition starts.
pub(super) async fn reset_locked(core: &Core, session: &Session, st: &mut SessionState) {
    cancel_deepen(st);
    let mut held = held_lanes(st);
    held.retain(|id| ids(core).contains(id));
    st.composition = None;
    st.multi = None;
    st.lane_dirty.extend(held.iter().cloned());
    let results = join_all(held.iter().map(|id| call_reset(core, id, &session.id))).await;
    for (id, ok) in held.iter().zip(results) {
        if ok {
            st.lane_dirty.remove(id);
        }
    }
    sync_needs_reset(st);
}

/// Reset these backends when the session is released (when `lanes` is empty, reset all configured pinyin backends). Returns the ids of backends that did not succeed.
pub(super) async fn release_lanes(core: &Core, session_id: &str, lanes: &[String]) -> Vec<String> {
    let targets: Vec<String> = if lanes.is_empty() {
        ids(core).to_vec()
    } else {
        lanes.to_vec()
    };
    let results = join_all(targets.iter().map(|id| call_reset(core, id, session_id))).await;
    targets
        .into_iter()
        .zip(results)
        .filter_map(|(id, ok)| (!ok).then_some(id))
        .collect()
}

/// Retry the reset of records still not successful in a record. Successful backends are removed from the record; when all succeed, `pinyin` is cleared.
pub(super) async fn retry_orphan(core: &Core, orphan: &mut Orphan) {
    let pending = release_lanes(core, &orphan.id, &orphan.pinyin_lanes).await;
    orphan.pinyin_lanes = pending;
    orphan.pinyin = !orphan.pinyin_lanes.is_empty();
}

/// Preparation before each call: retry orphans; while a composition exists, probe and check each lane's connection, and drop out any lane that no longer belongs to the current connection.
pub(super) async fn prepare(
    core: &Core,
    _session: &Session,
    st: &mut SessionState,
) -> Result<(), Failure> {
    pinyin::retry_orphans(core).await;
    if st.multi.is_none() {
        return Ok(());
    }
    // Probe: let the transport connection finish rebuilding before the comparison (if the backend restarted between two calls, tonic reconnects transparently here and the generation goes up by one).
    let wait = core.gateway.config().gateway.pinyin_lane_wait();
    let lane_ids: Vec<String> = st
        .multi
        .iter()
        .flat_map(|multi| multi.lanes.iter().map(|lane| lane.id.clone()))
        .collect();
    join_all(
        lane_ids
            .iter()
            .map(|id| within(Some(wait), probe(core, id))),
    )
    .await;
    sync_lanes(core, st)
}

// ---------------------------------------------------------------------------
// Keys and selection
// ---------------------------------------------------------------------------

/// Only moves the highlight or pages within the composition; does not call the engine.
async fn navigate(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    step: fn(&mut Composition) -> bool,
) -> Result<pb::PinyinResult, Failure> {
    prepare(core, session, st).await?;
    step(composition_mut(st)?);
    composing(st)
}

/// Sends a key that is to be forwarded to the engine to every lane in the composition at once, then merges.
async fn engine_key(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    vk: u32,
) -> Result<pb::PinyinResult, Failure> {
    prepare(core, session, st).await?;
    // While a composition is in progress, the index and `Lane.index` both point to the list at the time the composition started (`Multi::all_ids`); changes to the registry after that do not affect them.
    // Only a new composition reads the current list.
    let ids = composition_ids(core, st);
    let wait = core.gateway.config().gateway.pinyin_lane_wait();

    let (participants, in_composition): (Vec<usize>, bool) = match &st.multi {
        Some(multi) => (multi.lanes.iter().map(|lane| lane.index).collect(), true),
        None => {
            // A new segment of composition: first reset the backends marked to reset; the ones that reset successfully are added.
            clean_dirty(core, session, st, wait).await;
            // The frontend's preference for this composition (backends turned off in the settings panel do not take part): when there is no preference, no intersection, or none of the chosen ones can be connected, use all of them.
            let fresh = choose_lanes(&ids, &st.pinyin_prefer, |id| {
                !st.lane_dirty.contains(id) && core.gateway.pinyin_link_of(id).is_some()
            });
            (fresh, false)
        }
    };
    if participants.is_empty() {
        return Err(fail(st, Failure::unavailable()));
    }
    let anchor = participants[0];

    // Slow-lane eviction (decision 0021, item 10): a secondary lane expected to miss the deadline, or one in eviction cooldown, is not asked this time.
    // The anchor backend is always asked. A lane already in the composition that is not asked this time would fall behind the following keys, so it drops out of this segment's composition (and stays marked to reset).
    let now = Instant::now();
    let asked: Vec<usize> = {
        let mut health = core.health();
        participants
            .iter()
            .copied()
            .filter(|&i| {
                if i == anchor {
                    return true;
                }
                let admission = health.admit(&ids[i], now, 1, wait, false);
                let est = health.per_letter_ms(&ids[i]);
                match admission {
                    Admission::SkipTooSlow => note_lane(
                        &ids[i],
                        "skip: expected to miss the deadline",
                        &format!("estimated {} ms per letter, deadline {} ms", est.unwrap_or(0), ms(wait)),
                    ),
                    Admission::SkipBenched => note_lane(&ids[i], "skip: evicted, in cooldown", ""),
                    Admission::Probe => note_lane(&ids[i], "probe", "cooldown over, sending one request"),
                    Admission::Send => {}
                }
                admission.sends()
            })
            .collect()
    };
    // Lanes taking part are first marked to reset, and cleared only after the result is handled: if the frontend cancels the request before a backend answers (the future is dropped),
    // the backend may already have started a composition; keeping the mark lets the next cleanup handle it (same reasoning as needs_reset in the single-backend path).
    // A lane that is in the composition but was not asked this time has fallen behind, and is likewise marked to reset.
    let marked = if in_composition { &participants } else { &asked };
    for &i in marked {
        st.lane_dirty.insert(ids[i].clone());
    }
    sync_needs_reset(st);

    let timed = join_all(asked.iter().map(|&i| {
        let id = &ids[i];
        async move {
            let limit = (i != anchor).then_some(wait);
            let started = Instant::now();
            let reply = within(limit, call_key(core, id, &session.id, vk)).await;
            (i, reply, started.elapsed())
        }
    }))
    .await;
    record_health(core, &ids, anchor, wait, &timed);
    let replies = timed.into_iter().map(|(i, reply, _)| (i, reply)).collect();
    apply_key_replies(core, st, &ids, replies)
}

/// The pinyin backend list for this operation (what the indices mean): during a composition, the composition's own snapshot; otherwise the registry's current list.
/// The caller calls this once per function and uses this copy afterwards, so the list seen within a function is consistent.
fn composition_ids(core: &Core, st: &SessionState) -> Vec<String> {
    match &st.multi {
        Some(multi) => multi.all_ids.clone(),
        None => ids(core),
    }
}

/// Select on one lane and time it. `limit` empty means wait indefinitely (source backend).
async fn timed_select(
    core: &Core,
    lane: &Lane,
    session_id: &str,
    index_in_lane: u32,
    select_key: SelectKey,
    limit: Option<Duration>,
) -> (usize, Option<(Link, eng::PinyinResult)>, Duration) {
    let started = Instant::now();
    let reply = within(
        limit,
        call_select(core, &lane.id, session_id, lane.snapshot, index_in_lane, select_key),
    )
    .await;
    (lane.index, reply, started.elapsed())
}

/// When a selection takes longer than this, one line of per-stage timing is logged (only the backend id, letter count and milliseconds, no text at all).
const SLOW_SELECT_LOG: Duration = Duration::from_millis(250);

/// When a selection is slow, log one line of per-stage timing: how long source selection, each lane's selection and the replay of remaining pinyin took. The frontend's call deadline is only 700 milliseconds,
/// and when the total selection time approaches it the frontend gives up waiting and drops the committed text, so this log shows where the time goes.
fn log_slow_select(
    ids: &[String],
    origin: usize,
    remaining_letters: usize,
    total: Duration,
    promoted: bool,
    select: (Duration, &[(usize, Duration)]),
    realign: (Duration, &[(usize, Duration, bool)]),
    skipped: &[usize],
) {
    if total < SLOW_SELECT_LOG {
        return;
    }
    let ms = |d: Duration| d.as_millis();
    let selects: Vec<String> = select
        .1
        .iter()
        .map(|(i, took)| format!("{}{}={}ms", ids[*i], if *i == origin { "(source)" } else { "" }, ms(*took)))
        .collect();
    let mut realigns: Vec<String> = realign
        .1
        .iter()
        .map(|(i, took, ok)| {
            format!(
                "{}{}={}ms{}",
                ids[*i],
                if *i == origin { "(source)" } else { "" },
                ms(*took),
                if *ok { "" } else { "(unfinished)" }
            )
        })
        .collect();
    realigns.extend(skipped.iter().map(|i| format!("{}=skipped (estimated not to finish)", ids[*i])));
    eprintln!(
        "multi-pinyin selection slow: {} ms total, {}{} letters left; select {} ms [{}]; replay {} ms [{}]",
        ms(total),
        if promoted { "the source backend is too slow, using the fastest lane instead;" } else { "" },
        remaining_letters,
        ms(select.0),
        selects.join(" "),
        ms(realign.0),
        realigns.join(" ")
    );
}

/// One lane's result for this round: backend index, the answer (`None` if no answer), and the time taken.
type TimedReply = (usize, Option<(Link, eng::PinyinResult)>, Duration);

/// Record each lane's result for this round in the health record. A secondary lane that did not answer: if it ran out its deadline, count it as a timeout (so it was at least this slow), otherwise as an error.
/// The anchor backend only has its count recorded and is never evicted. When a lane has just been evicted, log one line (backend id only).
fn record_health(
    core: &Core,
    ids: &[String],
    anchor: usize,
    wait: Duration,
    timed: &[TimedReply],
) {
    let now = Instant::now();
    let mut health = core.health();
    for (i, reply, elapsed) in timed {
        let id = &ids[*i];
        let protected = *i == anchor;
        match reply {
            Some(_) => health.record_ok(id, now, 1, *elapsed),
            None => {
                let before = health.status(id);
                let miss = if *elapsed >= wait.mul_f32(0.9) {
                    Miss::Timeout { waited: *elapsed }
                } else {
                    Miss::Error
                };
                health.record_miss(id, now, 1, miss, protected);
                let kind = match miss {
                    Miss::Timeout { .. } => "key timed out",
                    Miss::Error => "key error",
                };
                note_lane(
                    id,
                    kind,
                    &format!(
                        "took {} ms, wait limit {} ms{}",
                        ms(*elapsed),
                        ms(wait),
                        if protected { ", anchor backend is never evicted" } else { "" }
                    ),
                );
                if matches!(before, LaneStatus::Active | LaneStatus::Probing)
                    && matches!(health.status(id), LaneStatus::Benched { .. })
                {
                    eprintln!("multi-pinyin backend: {id} missed its deadline repeatedly, evicted from the queue (count {})", health.evictions(id));
                }
            }
        }
    }
}

fn ms(d: Duration) -> u128 {
    d.as_millis()
}

/// Log for a lane that did not take part in this keypress. Only the backend id, the reason and the time are written, with no pinyin and no candidates.
/// While typing, the same reason comes up on every key, so the same (backend, reason) is written at most once per `NOTE_EVERY`; the counts in between are merged into the next line.
fn note_lane(id: &str, kind: &'static str, detail: &str) {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    const NOTE_EVERY: Duration = Duration::from_secs(10);
    type Seen = HashMap<(String, &'static str), (Instant, u32)>;
    static LAST: OnceLock<Mutex<Seen>> = OnceLock::new();
    let now = Instant::now();
    let mut last = LAST
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let entry = last.entry((id.to_string(), kind)).or_insert((now - NOTE_EVERY, 0));
    if now.saturating_duration_since(entry.0) < NOTE_EVERY {
        entry.1 += 1;
        return;
    }
    let merged = std::mem::take(&mut entry.1);
    entry.0 = now;
    drop(last);
    let sep = if detail.is_empty() { "" } else { "," };
    if merged > 0 {
        eprintln!("multi-pinyin backend: {id} {kind}{sep}{detail} (another {merged} in the last 10 s)");
    } else {
        eprintln!("multi-pinyin backend: {id} {kind}{sep}{detail}");
    }
}

/// Turn each lane's key result into session state and the frontend result.
fn apply_key_replies(
    core: &Core,
    st: &mut SessionState,
    ids: &[String],
    replies: Vec<(usize, Option<(Link, eng::PinyinResult)>)>,
) -> Result<pb::PinyinResult, Failure> {
    let Some(first) = replies.iter().position(|(_, reply)| reply.is_some()) else {
        return Err(fail(st, Failure::unavailable()));
    };
    let (anchor_code, anchor_preedit) = {
        let (_, Some((_, result))) = &replies[first] else {
            unreachable!("confirmed above that this lane has a result")
        };
        (result.code, result.preedit.clone())
    };
    let code = eng::PinyinCode::try_from(anchor_code).unwrap_or(eng::PinyinCode::Unspecified);
    if code == eng::PinyinCode::Unspecified {
        return Err(fail(st, Failure::internal("后端返回了未指定的拼音结果")));
    }

    // Only results whose result code and pinyin letters both agree with the anchor backend count; the rest stay "to reset" and drop out of this segment's composition.
    // Only the letters are compared: each backend's pre-edit notation may differ (some use apostrophes to separate syllables, some do not).
    let anchor_letters = letters(&anchor_preedit);
    let mut good: Vec<(usize, Link, eng::PinyinResult)> = Vec::new();
    for (i, reply) in replies {
        if let Some((link, result)) = reply {
            if result.code == anchor_code && letters(&result.preedit) == anchor_letters {
                st.lane_dirty.remove(&ids[i]);
                good.push((i, link, result));
            } else {
                note_lane(&ids[i], "result differs from the anchor backend; leaving this segment's composition", "");
            }
        }
    }
    let commit_text = if code == eng::PinyinCode::Committed {
        good[0].2.commit_text.clone()
    } else {
        String::new()
    };

    match code {
        eng::PinyinCode::Composing | eng::PinyinCode::Committed => {
            if anchor_preedit.is_empty() {
                clear_composition(st);
            } else {
                install(core, st, ids, good)?;
            }
        }
        eng::PinyinCode::Cancelled => clear_composition(st),
        // The engine did not handle this key: the composition is unchanged. (Only the key path reaches here.)
        eng::PinyinCode::Unhandled | eng::PinyinCode::Unspecified => {}
    }
    sync_needs_reset(st);
    let outcome = match code {
        eng::PinyinCode::Composing => PinyinOutcome::Composing,
        eng::PinyinCode::Committed => PinyinOutcome::Committed,
        eng::PinyinCode::Cancelled => PinyinOutcome::Cancelled,
        _ => PinyinOutcome::Unhandled,
    };
    Ok(result_of(outcome, commit_text, st.composition.as_ref()))
}

/// Select on the source backend of the merged candidate, and align the other lanes' pre-edits to the remaining pinyin after the selection. `index` is the full-table index of the merged candidate.
async fn select_on_lanes(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    index: usize,
    select_key: SelectKey,
) -> Result<pb::PinyinResult, Failure> {
    // Decision event export (decision 0049): take a snapshot before selection and record one after the commit succeeds. When export is off the snapshot is None and nothing is done.
    let snapshot = st.multi.as_ref().zip(st.composition.as_ref()).and_then(|(multi, comp)| {
        super::decision_log::PinyinSnapshot::multi(
            core,
            st,
            &letters(&comp.preedit),
            &multi.merged,
            index,
            &composition_ids(core, st),
            multi.lanes.len(),
        )
    });
    let result = select_on_lanes_inner(core, session, st, index, select_key).await?;
    if let Some(snapshot) = snapshot {
        st.last_decision_seq = super::taps::emit_pinyin_chosen(core, &snapshot, &result);
    }
    Ok(result)
}

async fn select_on_lanes_inner(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    index: usize,
    select_key: SelectKey,
) -> Result<pb::PinyinResult, Failure> {
    let ids = composition_ids(core, st);
    let wait = core.gateway.config().gateway.pinyin_lane_wait();
    let (merged, lanes) = {
        let multi = st.multi.as_ref().ok_or_else(Failure::stale_candidates)?;
        let merged = multi
            .merged
            .get(index)
            .cloned()
            .ok_or_else(Failure::invalid_candidate)?;
        (merged, multi.lanes.clone())
    };
    // The pre-edit letters before selection: learning uses them to cut out the part this candidate consumes.
    let preedit_letters = st
        .composition
        .as_ref()
        .map(|comp| letters(&comp.preedit))
        .unwrap_or_default();

    // First mark each lane in the composition as to reset (as for the key).
    for lane in &lanes {
        st.lane_dirty.insert(lane.id.clone());
    }
    sync_needs_reset(st);

    // A candidate added from the personal lexicon has no engine source, so no engine can select it (decision 0037): it takes its own branch.
    let Some(primary) = merged.primary() else {
        return select_injected(core, session, st, &merged, &preedit_letters, &ids, &lanes).await;
    };
    let origin = primary.lane;

    // Step one: select on each lane that gives this candidate. The source backend (highest priority) may wait indefinitely; the others are limited to `wait`.
    // But when the source backend is slower than `wait` while other backends have already selected the same candidate (the committed text matches, see the alignment check below),
    // the source backend is not waited for: the frontend's call deadline is only a few hundred milliseconds, and waiting longer would lose the committed text when the frontend gives up (measured: Sogou takes
    // 0.3 to 1 second for a single selection when the remaining pinyin is long). The source lane, not aligned, drops out of this segment's composition by the rules below; the next segment's composition adds it back.
    let select_started = Instant::now();
    let mut origin_call = None;
    let mut secondary_calls = Vec::new();
    for source in &merged.sources {
        let Some(lane) = lanes.iter().find(|lane| lane.index == source.lane) else {
            continue;
        };
        let index_in_lane = source.index as u32;
        if source.lane == origin {
            origin_call = Some(Box::pin(timed_select(
                core, lane, &session.id, index_in_lane, select_key, None,
            )));
        } else {
            secondary_calls.push(timed_select(
                core, lane, &session.id, index_in_lane, select_key, Some(wait),
            ));
        }
    }
    let mut selected_timed: Vec<(usize, Option<(Link, eng::PinyinResult)>, Duration)> = Vec::new();
    let mut origin = origin;
    let mut promoted = false;
    match origin_call.as_mut() {
        None => selected_timed.extend(join_all(secondary_calls).await),
        Some(call) => {
            let (secondary, first) = futures_util::future::join(
                join_all(secondary_calls),
                tokio::time::timeout(wait, &mut *call),
            )
            .await;
            selected_timed.extend(secondary);
            match first {
                Ok(reply) => selected_timed.push(reply),
                Err(_) => {
                    // The source backend has not answered after `wait`: if another backend has already selected the same candidate, use the fastest one instead; otherwise keep waiting for it.
                    let fastest = selected_timed
                        .iter()
                        .filter(|(_, reply, _)| {
                            matches!(reply, Some((_, result))
                                if result.code == eng::PinyinCode::Committed as i32)
                        })
                        .min_by_key(|(i, _, took)| (*took, *i))
                        .map(|(i, _, _)| *i);
                    match fastest {
                        Some(i) => {
                            origin = i;
                            promoted = true;
                        }
                        None => selected_timed.push(call.await),
                    }
                }
            }
        }
    }
    drop(origin_call);
    let select_elapsed = select_started.elapsed();
    let select_times: Vec<(usize, Duration)> = selected_timed
        .iter()
        .map(|(i, _, took)| (*i, *took))
        .collect();
    let selected: Vec<(usize, Option<(Link, eng::PinyinResult)>)> = selected_timed
        .into_iter()
        .map(|(i, reply, _)| (i, reply))
        .collect();

    let origin_result = selected
        .iter()
        .find(|(i, _)| *i == origin)
        .and_then(|(_, reply)| reply.as_ref())
        .map(|(_, result)| result.clone());
    let Some(origin_result) = origin_result else {
        return Err(fail(st, Failure::unavailable()));
    };
    if origin_result.code != eng::PinyinCode::Committed as i32 {
        return Err(fail(st, Failure::internal("后端选词没有上屏")));
    }
    let commit_text = origin_result.commit_text.clone();
    let remaining = origin_result.preedit.clone();
    let remaining_letters = letters(&remaining);

    // Lanes whose result matches the source backend's (same commit, same remaining pinyin) are aligned; the others must be replayed.
    let mut good: Vec<(usize, Link, eng::PinyinResult)> = Vec::new();
    let mut realign: Vec<usize> = Vec::new();
    for lane in &lanes {
        let aligned = selected
            .iter()
            .find(|(i, _)| *i == lane.index)
            .and_then(|(_, reply)| {
                reply.as_ref().filter(|(_, result)| {
                    result.code == eng::PinyinCode::Committed as i32
                        && result.commit_text == commit_text
                        && letters(&result.preedit) == remaining_letters
                })
            });
        match aligned {
            Some((link, result)) => good.push((lane.index, *link, result.clone())),
            None => realign.push(lane.index),
        }
    }
    // A secondary backend replays the remaining pinyin one letter per request. By its own time estimate, if it certainly cannot finish within `wait`, do not waste the full `wait`:
    // this lane drops out of this segment's composition directly (it stays marked to reset), and rejoins with the next segment's composition. The source backend never gets here: it is always aligned.
    // When a faster lane was promoted (`promoted`), no lane is replayed: the abandoned source backend is still processing its selection, and replaying into the same session now
    // would interleave with it; in testing, a lane replayed this way returns "composing words" instead of committing on the next selection.
    let skipped: Vec<usize> = {
        let health = core.health();
        realign
            .iter()
            .copied()
            .filter(|&i| {
                i != origin
                    && (promoted
                        || health
                            .max_letters(&ids[i], wait)
                            .is_some_and(|max| max < remaining_letters.len()))
            })
            .collect()
    };
    realign.retain(|i| !skipped.contains(i));
    let realign_started = Instant::now();
    let realigned = join_all(realign.iter().map(|&i| {
        let id = &ids[i];
        let remaining = &remaining;
        async move {
            let limit = (i != origin).then_some(wait);
            let started = Instant::now();
            let outcome = within(limit, call_realign(core, id, &session.id, remaining, false)).await;
            (i, outcome, started.elapsed())
        }
    }))
    .await;
    let realign_elapsed = realign_started.elapsed();
    let realign_times: Vec<(usize, Duration, bool)> = realigned
        .iter()
        .map(|(i, outcome, took)| (*i, *took, outcome.is_some()))
        .collect();
    log_slow_select(
        &ids,
        origin,
        remaining_letters.len(),
        select_started.elapsed(),
        promoted,
        (select_elapsed, &select_times),
        (realign_elapsed, &realign_times),
        &skipped,
    );
    for (i, outcome, _) in realigned {
        match outcome {
            Some(Aligned::Composing(link, result))
                if letters(&result.preedit) == remaining_letters =>
            {
                good.push((i, link, result));
            }
            // Remaining pinyin is empty: a successful reset counts as aligned, and there are no candidates to merge.
            Some(Aligned::Clean) if remaining_letters.is_empty() => {
                st.lane_dirty.remove(&ids[i]);
            }
            _ => {}
        }
    }
    good.sort_by_key(|(i, _, _)| *i);
    for (i, _, _) in &good {
        st.lane_dirty.remove(&ids[*i]);
    }

    if remaining_letters.is_empty() {
        clear_composition(st);
    } else if good.is_empty() {
        return Err(fail(st, Failure::unavailable()));
    } else {
        install(core, st, &ids, good)?;
    }
    sync_needs_reset(st);
    // The engine candidate's selection is confirmed: learn this time (decision 0037). Any early failure return above never reaches here, so a selection that was not committed is not learned.
    learn(core, st, &preedit_letters, merged.consumed, &commit_text);
    Ok(result_of(
        PinyinOutcome::Committed,
        commit_text,
        st.composition.as_ref(),
    ))
}

/// Learn one selection that has been confirmed as committed, and record its receipt (kept for the next backspace undo). When the lexicon is off, does nothing.
/// A selection rejected by the learning gate also clears the receipt: backspace undo only recognises "the most recent write", so it must not undo an earlier one.
fn learn(core: &Core, st: &mut SessionState, preedit_letters: &str, consumed: u32, text: &str) {
    let Some(lexicon) = core.lexicon.as_ref() else {
        return;
    };
    // The `pinyin-lexicon` switch (decision 0072): off stops the writing at once, even in a composition that started while it was on. The receipt is cleared like a rejected selection,
    // because a backspace undo only knows "the most recent write".
    if !core.gateway.config().gateway.pinyin_lexicon_now() {
        st.last_write = None;
        return;
    }
    let end = (consumed as usize).min(preedit_letters.len());
    st.last_write = lexicon.consider(&preedit_letters[..end], text, st.no_learn);
}

/// Selection of a candidate added by the lexicon (decision 0037 D6): no lane has this candidate, so the Gateway commits it itself, and then each lane is aligned to the remaining pinyin.
///
/// The caller has already marked each lane in the composition as to reset. A lane is taken out of the to-reset set only after its state is confirmed:
/// - Whole-pre-edit candidate: each lane is reset; the ones that reset successfully are removed, and the composition ends.
/// - Prefix candidate: each lane is reset and the remaining pinyin is replayed (sent as one batch if the backend declares `key-batch`, otherwise letter by letter); only those whose pre-edit matches the remaining pinyin are loaded into the new composition,
///   the rest stay marked to reset and rejoin under the next segment's rules. A lane that the health record estimates cannot finish within `pinyin_lane_wait_ms` is not replayed.
/// - No lane aligned: the committed text is kept, the composition ends and the loss is reported (the frontend clears its own pre-edit), and the lanes stay marked to reset.
///   Only the letters that were not committed are lost.
async fn select_injected(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    merged: &Merged,
    preedit_letters: &str,
    ids: &[String],
    lanes: &[Lane],
) -> Result<pb::PinyinResult, Failure> {
    let wait = core.gateway.config().gateway.pinyin_lane_wait();
    let cut = (merged.consumed as usize).min(preedit_letters.len());
    let remaining = preedit_letters[cut..].to_string();
    let commit_text = merged.text.clone();

    let skipped: Vec<usize> = {
        let health = core.health();
        lanes
            .iter()
            .map(|lane| lane.index)
            .filter(|&i| {
                !remaining.is_empty()
                    && health
                        .max_letters(&ids[i], wait)
                        .is_some_and(|max| max < remaining.len())
            })
            .collect()
    };
    let realigned = join_all(
        lanes
            .iter()
            .map(|lane| lane.index)
            .filter(|i| !skipped.contains(i))
            .map(|i| {
                let id = &ids[i];
                let remaining = &remaining;
                async move {
                    let batch = core.gateway.pinyin_key_batch_declared_by(id);
                    let outcome =
                        within(Some(wait), call_realign(core, id, &session.id, remaining, batch)).await;
                    (i, outcome)
                }
            }),
    )
    .await;
    let mut good: Vec<(usize, Link, eng::PinyinResult)> = Vec::new();
    for (i, outcome) in realigned {
        match outcome {
            Some(Aligned::Composing(link, result)) if letters(&result.preedit) == remaining => {
                good.push((i, link, result));
            }
            Some(Aligned::Clean) if remaining.is_empty() => {
                st.lane_dirty.remove(&ids[i]);
            }
            _ => {}
        }
    }
    good.sort_by_key(|(i, _, _)| *i);
    for (i, _, _) in &good {
        st.lane_dirty.remove(&ids[*i]);
    }

    if remaining.is_empty() {
        clear_composition(st);
    } else if good.is_empty() {
        // No lane could align: the text is committed as usual and the composition ends. The frontend clears the remaining pinyin along with the loss notice.
        note_lane("lexicon-added candidate", "no lane could align to the remaining pinyin; the composition ends", "");
        pinyin::discard(st); //         pinyin::discard(st); // Call this while the composition still exists: it records a "notice pending", and the frontend uses it to clear the pre-edit
    } else {
        install(core, st, ids, good)?;
    }
    sync_needs_reset(st);
    learn(core, st, preedit_letters, merged.consumed, &commit_text);
    Ok(result_of(
        PinyinOutcome::Committed,
        commit_text,
        st.composition.as_ref(),
    ))
}

// ---------------------------------------------------------------------------
// Composition state
// ---------------------------------------------------------------------------

/// Build (or replace) the composition from each lane's result. Every lane must carry candidates and the same page size, otherwise that lane drops out; no lanes left is an internal error.
/// The pre-edit and cursor are taken from the first lane (the anchor backend).
fn install(
    core: &Core,
    st: &mut SessionState,
    ids: &[String],
    good: Vec<(usize, Link, eng::PinyinResult)>,
) -> Result<(), Failure> {
    let mut preedit = None;
    let mut lanes = Vec::new();
    for (i, link, result) in good {
        let Some(list) = result.candidates else {
            note_lane(&ids[i], "has a pre-edit but no candidates; leaving this segment's composition", "");
            st.lane_dirty.insert(ids[i].clone());
            continue;
        };
        if list.page_size as usize != PAGE_SIZE {
            note_lane(&ids[i], "candidate page size mismatch; leaving this segment's composition", &format!("page size {}", list.page_size));
            st.lane_dirty.insert(ids[i].clone());
            continue;
        }
        // The engine's consumed length is counted against its own pre-edit (including apostrophes); converted to letter counts so the backends can be compared.
        let plen = result.preedit.len() as u32;
        let consumed: Vec<u32> = normalize_consumed(&list.consumed_lens, list.texts.len(), plen)
            .into_iter()
            .map(|n| letters_before(&result.preedit, n))
            .collect();
        preedit.get_or_insert((result.preedit.clone(), result.cursor));
        lanes.push(Lane {
            index: i,
            id: ids[i].clone(),
            link,
            snapshot: list.snapshot,
            texts: list.texts,
            consumed,
            preedit: result.preedit.clone(),
        });
    }
    let Some((preedit, cursor)) = preedit else {
        return Err(fail(st, Failure::internal("后端有预编辑却没有候选")));
    };
    let drawn = drawn_mask(ids, &st.pinyin_prefer, &lanes.iter().map(|l| l.index).collect::<Vec<_>>());
    // Decision 0072 item 6: the strategy and the switches are read when a composition starts and kept until it ends. `install` runs after every key, so a composition in progress
    // (`st.multi` is still there; every way a composition ends clears it) keeps the shaping it started with, and only the first install of a composition reads the settings.
    // The lexicon master switch only decides whether this composition reads and applies the lexicon; it never opens or closes it.
    let shaping = match st.multi.as_ref() {
        Some(running) => running.shaping.clone(),
        None => core.gateway.config().gateway.pinyin_shaping_now(),
    };
    st.multi = Some(Multi {
        all_ids: ids.to_vec(),
        drawn,
        lanes,
        merged: Vec::new(),
        lexicon: core.lexicon.clone().filter(|_| shaping.lexicon),
        learning: self_learning_of(core, ids),
        shaping,
    });
    rebuild(st, preedit, cursor);
    Ok(())
}

/// Merge the existing candidates of each lane in the composition again, with a new snapshot number and the highlight back on the first item.
fn rebuild(st: &mut SessionState, preedit: String, cursor: u32) {
    let Some(multi) = st.multi.as_mut() else {
        return;
    };
    multi.merged = fuse(multi, &preedit, st.context.as_ref());
    let note = note_of(multi);
    let texts: Vec<String> = multi.merged.iter().map(|m| m.text.clone()).collect();
    st.multi_snapshot += 1;
    st.composition = Some(Composition {
        snapshot: st.multi_snapshot,
        preedit,
        cursor,
        texts,
        highlight: 0,
        link: None,
        note: Some(note),
        earlier: Vec::new(),
        images: Vec::new(),
    });
}

/// Merge the existing candidates of the lanes in the composition, keeping only the first `MERGED_PAGES` pages. `preedit` gives the letter count as the length of the whole segment.
fn fuse(multi: &Multi, preedit: &str, context: Option<&Context>) -> Vec<Merged> {
    fuse_with(multi, preedit, context, &mut |_| {})
}

/// The weight of an engine in the `weighted` strategy: the one listed for its id, else 1. Other strategies do not read it.
fn lane_weight(weights: &[(String, f64)], id: &str) -> f64 {
    weights.iter().find(|(engine, _)| engine == id).map_or(1.0, |(_, weight)| *weight)
}

/// The steps of the candidate pipeline (decision 0072), in the order they run. `fuse_with` reports each step that actually runs, so a test can pin the order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// S1: the fusion strategy.
    Fuse,
    /// S2: the personal view (scores and injected words); runs only with the lexicon on and open.
    Personal,
    /// S3: reranking by the context signal and the personal signal; runs when either exists.
    Rerank,
    /// S4: in-sentence correction; runs only with the lexicon on and the switch on.
    Correct,
    /// S5: the cap that keeps injected candidates.
    Truncate,
}

/// [`fuse`] with a report of each step as it runs. The order of the steps is fixed; a switch can skip a step and never moves one.
fn fuse_with(multi: &Multi, preedit: &str, context: Option<&Context>, step: &mut dyn FnMut(Step)) -> Vec<Merged> {
    let lists: Vec<LaneList> = multi
        .lanes
        .iter()
        .map(|lane| LaneList {
            lane: lane.index,
            weight: lane_weight(&multi.shaping.weights, &lane.id),
            texts: lane.texts.clone(),
            consumed: lane.consumed.clone(),
        })
        .collect();
    let total = preedit.chars().filter(|c| is_pinyin_letter(*c)).count() as u32;
    let limit = MERGED_PAGES * PAGE_SIZE;
    // S1 of the candidate pipeline (decision 0072): the fusion strategy chosen when this composition started. The steps after it keep their order whatever the strategy.
    let mut merged = multi.shaping.strategy.merge(&lists, total, limit);
    step(Step::Fuse);
    // Personal lexicon (decision 0037): after merging and before reranking, add words the engines did not give, and work out each candidate's personal signal.
    let personal = personal_view(multi, preedit, &mut merged);
    if multi.lexicon.is_some() {
        step(Step::Personal);
    }
    // Input context (decision 0022) and personal signal: they only reorder within the same group; when neither is present, the result is exactly as before.
    if context.is_some() || personal.is_some() {
        rerank_with(&mut merged, context, personal.as_ref());
        step(Step::Rerank);
    }
    // In-sentence correction (decision 0044): after reranking and before truncation, add the lexicon-spelling version of the whole-sentence candidates on page 1.
    if let Some(lexicon) = multi.lexicon.as_ref().filter(|_| multi.shaping.correct) {
        super::lexicon_correct::apply(lexicon, true, preedit, &mut merged, crate::lexicon::unix_now());
        step(Step::Correct);
    }
    truncate_keeping_injected(&mut merged, limit);
    step(Step::Truncate);
    merged
}

/// Truncate to `limit` items, but do not drop the candidates added or corrected by the lexicon (decision 0044): when engine candidates fill the list (most real backends do not report
/// `consumed_lens`, so every candidate is counted as the whole pre-edit), the added words sit at the end of their group and fall just beyond the truncation line.
/// Here the lexicon candidates beyond the line are kept, at the cost of dropping the last few engine candidates inside the line (the first item is not touched); the rest of the order is unchanged.
fn truncate_keeping_injected(merged: &mut Vec<Merged>, limit: usize) {
    if merged.len() <= limit {
        return;
    }
    let outside: Vec<usize> = (limit..merged.len())
        .filter(|&i| merged[i].is_injected())
        .collect();
    let mut keep: Vec<bool> = (0..merged.len()).map(|i| i < limit).collect();
    let mut dropped = 0;
    for i in (1..limit).rev() {
        if dropped == outside.len() {
            break;
        }
        if !merged[i].is_injected() {
            keep[i] = false;
            dropped += 1;
        }
    }
    // If the inside of the line is all lexicon candidates there is no room; keep only as many as fit.
    for &i in outside.iter().take(dropped) {
        keep[i] = true;
    }
    let mut at = 0;
    merged.retain(|_| {
        at += 1;
        keep[at - 1]
    });
}

/// Whether each lane's backend learns on its own, by index into `ids`. It counts if `lexicon_self_learning` in the configuration or the backend's declared `self-learning` feature
/// holds; if neither, it does not learn. It is not inferred from the backend id.
fn self_learning_of(core: &Core, ids: &[String]) -> Vec<bool> {
    if core.lexicon.is_none() {
        return Vec::new();
    }
    let listed = &core.gateway.config().gateway.lexicon_self_learning;
    ids.iter()
        .map(|id| listed.contains(id) || core.gateway.pinyin_self_learning_declared_by(id))
        .collect()
}

/// Compute personal signals for merged candidates from the personal lexicon, and add words the engines did not give according to the mode. Returns `None` when there is no lexicon or no matching entry.
///
/// Engine candidate scores are scaled by whether the backend learns: when every source backend of a candidate learns on its own, it is multiplied by `self_learning_factor`;
/// if any source does not learn, the original value is used. Added candidates have no engine source and are not scaled (the engines will not learn them).
fn personal_view(multi: &Multi, preedit: &str, merged: &mut Vec<Merged>) -> Option<PersonalView> {
    personal_view_with(multi.lexicon.as_ref()?, multi.shaping.inject, &multi.learning, preedit, merged, crate::lexicon::unix_now())
}

/// The body of [`personal_view`]: the lexicon, whether each lane learns on its own, and "now" are all supplied by the caller (offline replay uses simulated time).
pub(super) fn personal_view_with(
    lexicon: &Lexicon,
    inject: InjectMode,
    learning: &[bool],
    preedit: &str,
    merged: &mut Vec<Merged>,
    now: u64,
) -> Option<PersonalView> {
    let wanted = letters(preedit);
    let found = lexicon.matches_at(&wanted, now);
    if found.is_empty() {
        return None;
    }
    let settings = lexicon.settings();
    let scale = |sources: &[Source]| -> f64 {
        let all_learn = !sources.is_empty()
            && sources
                .iter()
                .all(|s| learning.get(s.lane).copied().unwrap_or(false));
        if all_learn {
            settings.self_learning_factor
        } else {
            1.0
        }
    };
    let mut view = PersonalView::new(settings.first_threshold);
    for m in merged.iter() {
        if let Some(hit) = found.iter().find(|f| f.consumed == m.consumed && f.text == m.text) {
            let score = hit.score * scale(&m.sources);
            view.insert(
                m.consumed,
                &m.text,
                Personal {
                    score,
                    bonus: bonus_of(score),
                    injected: false,
                },
            );
        }
    }
    let total = wanted.len() as u32;
    let mut injected = 0;
    for hit in &found {
        if injected >= settings.inject_limit || inject == InjectMode::Off {
            break;
        }
        if inject == InjectMode::Full && hit.consumed != total {
            continue;
        }
        if merged
            .iter()
            .any(|m| m.consumed == hit.consumed && m.text == hit.text)
        {
            continue;
        }
        // Old words whose boost has decayed to nothing are not added: adding one has no effect and only adds a candidate.
        let bonus = bonus_of(hit.score);
        if bonus <= 0.0 {
            continue;
        }
        view.insert(
            hit.consumed,
            &hit.text,
            Personal {
                score: hit.score,
                bonus,
                injected: true,
            },
        );
        place_injected(merged, Merged::lexicon(hit.text.clone(), hit.consumed, hit.score));
        injected += 1;
    }
    (!view.is_empty()).then_some(view)
}

/// Put the added candidates into the merged list.
///
/// If there are already candidates of the same group (same consumed letter count, both non-ASCII): the group that comes first is placed in the last slot of page 1 (position `PAGE_SIZE`, decision 0044); if the group is not long enough it goes to the end of the group; other groups go to the end of their group.
/// Words the user has picked repeatedly therefore show up at a glance, without pushing out the first few items the engines voted for. Words already added in the same group come before it (higher score is added first).
/// Placement is not by "majority agreement": real backends mostly do not report consumed letter counts, and single-character candidates from a dozen-odd engines are also more than half, so the majority block would always sort to the end.
/// With no same-group candidate, it goes before the first candidate that consumes fewer letters, or consumes the same count but is ASCII (searching from the second item; the first item is governed by the first-place rules); if none, it goes last.
/// Reaching first place is possible only through the first-place rules of `rerank_with`.
fn place_injected(merged: &mut Vec<Merged>, candidate: Merged) {
    let same_group = |m: &Merged| m.consumed == candidate.consumed && !m.text.is_ascii();
    let at = match (
        merged.iter().position(same_group),
        merged.iter().rposition(same_group),
    ) {
        (Some(first), Some(last)) => {
            // Only the first group in the list (the whole-segment one) uses the last slot of page 1; other groups (consuming only a prefix) go to the end of their group.
            let mut at = if first == 0 { (PAGE_SIZE - 1).clamp(1, last + 1) } else { last + 1 };
            while merged.get(at).is_some_and(|m| same_group(m) && m.is_injected()) {
                at += 1;
            }
            at
        }
        _ => merged
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, m)| {
                m.consumed < candidate.consumed
                    || (m.consumed == candidate.consumed && m.text.is_ascii())
            })
            .map_or(merged.len(), |(at, _)| at),
    };
    merged.insert(at, candidate);
}

/// Source information for the merged result: which engines gave each candidate, whether each lane still takes part, and why the first item is what it is.
fn note_of(multi: &Multi) -> MultiNote {
    let name = |lane: usize| {
        multi
            .all_ids
            .get(lane)
            .cloned()
            .unwrap_or_default()
    };
    let sources = multi
        .merged
        .iter()
        // Added candidates have no engine source: the source list is empty, and the protocol is unchanged.
        .map(|m| m.sources.iter().map(|s| name(s.lane)).collect())
        .collect();
    let lanes = multi
        .all_ids
        .iter()
        .zip(&multi.drawn)
        .filter(|(_, drawn)| **drawn)
        .map(|(id, _)| (id.clone(), multi.lanes.iter().any(|l| &l.id == id)))
        .collect();
    MultiNote {
        sources,
        lanes,
        preferred: preferred_reason(multi),
    }
}

/// The reason for the first item. When only one lane is left there is no "preferred" to speak of: unspecified.
/// The first item is ANCHOR when it is the anchor engine's (the highest-priority lane in the composition's own first item); otherwise CONSENSUS when the engines giving it are strictly more than half (majority agreement);
/// otherwise coverage-first replaced the anchor engine's first item, and nothing is marked.
fn preferred_reason(multi: &Multi) -> pb::PreferredReason {
    let (Some(first), Some(anchor)) = (multi.merged.first(), multi.lanes.iter().min_by_key(|l| l.index)) else {
        return pb::PreferredReason::Unspecified;
    };
    if multi.lanes.len() < 2 || first.is_injected() {
        return pb::PreferredReason::Unspecified;
    }
    let anchors_own = anchor.texts.first().is_some_and(|t| *t == first.text)
        && anchor.consumed.first() == Some(&first.consumed);
    if anchors_own {
        pb::PreferredReason::Anchor
    } else if first.sources.len() * 2 > multi.lanes.len() {
        pb::PreferredReason::Consensus
    } else {
        // Coverage first (decision 0018): the anchor engine's first item only covers the first few characters, and the first item is a whole sentence given by another engine.
        // The protocol has no matching reason for this yet, so nothing is marked.
        pb::PreferredReason::Unspecified
    }
}

/// Check each lane in the composition: a lane whose connection is no longer the one it started on, or that is marked to reset, drops out. If a lane drops out, merge again; if none is left, discard the composition.
fn sync_lanes(core: &Core, st: &mut SessionState) -> Result<(), Failure> {
    let Some(multi) = st.multi.as_mut() else {
        return Ok(());
    };
    let mut removed = Vec::new();
    multi.lanes.retain(|lane| {
        let ok = core.gateway.pinyin_link_of(&lane.id) == Some(lane.link)
            && !st.lane_dirty.contains(&lane.id);
        if !ok {
            removed.push(lane.id.clone());
        }
        ok
    });
    if removed.is_empty() {
        return Ok(());
    }
    st.lane_dirty.extend(removed);
    sync_needs_reset(st);
    if st
        .multi
        .as_ref()
        .is_some_and(|multi| multi.lanes.is_empty())
    {
        return Err(fail(st, Failure::unavailable()));
    }
    let (preedit, cursor) = match &st.composition {
        Some(comp) => (comp.preedit.clone(), comp.cursor),
        None => return Ok(()),
    };
    rebuild(st, preedit, cursor);
    Ok(())
}

/// Composition ends (committed, cancelled, or cleared): no composition and no per-lane state.
fn clear_composition(st: &mut SessionState) {
    st.composition = None;
    st.multi = None;
}

/// Handling state on failure: a failure that invalidates the composition discards it and marks every lane in it as to reset.
fn fail(st: &mut SessionState, failure: Failure) -> Failure {
    if failure.invalidates {
        if let Some(multi) = st.multi.take() {
            st.lane_dirty
                .extend(multi.lanes.into_iter().map(|lane| lane.id));
        }
        pinyin::discard(st);
    }
    failure
}

/// The meaning of `needs_reset` with multiple backends: some backend may still hold this session's composition.
fn sync_needs_reset(st: &mut SessionState) {
    st.needs_reset = !st.lane_dirty.is_empty();
}

/// Before a new segment of composition starts, reset the backends marked to reset. Successful ones are removed from the to-reset set; unavailable ones stay.
async fn clean_dirty(core: &Core, session: &Session, st: &mut SessionState, wait: Duration) {
    // A lane in eviction cooldown is not reset: it is probably slow, and a reset would be one more wait; it is reset and probed only once the cooldown ends.
    // Called only before a new composition starts (see `engine_key`), so the list here is the one the new composition will use; read once.
    let all = ids(core);
    let anchor = anchor_candidate(&all, &st.pinyin_prefer);
    let now = Instant::now();
    let dirty: Vec<String> = {
        let health = core.health();
        st.lane_dirty
            .iter()
            .filter(|id| all.contains(id))
            .filter(|id| !matches!(health.status(id), LaneStatus::Benched { until } if now < until))
            .cloned()
            .collect()
    };
    let results = join_all(dirty.iter().map(|id| async move {
        let started = Instant::now();
        let ok = within(Some(wait), async {
            call_reset(core, id, &session.id).await.then_some(())
        })
        .await;
        (ok, started.elapsed())
    }))
    .await;
    // The reset also occupies the wait at the start of the new composition: a lane that cannot even keep up with a reset is recorded just like a missed key, otherwise it would never be evicted
    // and would wait a full deadline at the start of every composition. The anchor (first) backend and the only remaining lane are never evicted.
    let now = Instant::now();
    let mut health = core.health();
    for (id, (ok, elapsed)) in dirty.iter().zip(results) {
        if ok.is_some() {
            st.lane_dirty.remove(id);
            continue;
        }
        let miss = if elapsed >= wait.mul_f32(0.9) {
            Miss::Timeout { waited: elapsed }
        } else {
            Miss::Error
        };
        // The anchor is the new composition's first backend (the one that comes first in the preference, see `anchor_candidate`); a sole remaining lane is never evicted.
        let protected = all.len() == 1 || anchor.as_deref() == Some(id.as_str());
        let before = health.status(id);
        health.record_miss(id, now, 1, miss, protected);
        note_lane(
            id,
            "reset before the new composition was not in time",
            &format!("took {} ms, wait limit {} ms", ms(elapsed), ms(wait)),
        );
        if matches!(before, LaneStatus::Active | LaneStatus::Probing)
            && matches!(health.status(id), LaneStatus::Benched { .. })
        {
            eprintln!("multi-pinyin backend: {id} missed its deadline repeatedly, evicted from the queue (count {})", health.evictions(id));
        }
    }
    drop(health);
    sync_needs_reset(st);
}

// ---------------------------------------------------------------------------
// Calls to a single backend. A failure (including timeout, connection change, or business error) always returns `None` / `false`, and the caller marks the lane as to reset.
// ---------------------------------------------------------------------------

/// Wait for one call with a time limit. When `limit` is `None` it is bounded only by the call's own request timeout.
pub(super) async fn within<T>(limit: Option<Duration>, call: impl Future<Output = Option<T>>) -> Option<T> {
    match limit {
        None => call.await,
        Some(limit) => tokio::time::timeout(limit, call).await.ok().flatten(),
    }
}

pub(super) async fn call_key(
    core: &Core,
    id: &str,
    session_id: &str,
    vk: u32,
) -> Option<(Link, eng::PinyinResult)> {
    call_keys(core, id, session_id, vk, &[]).await
}

/// First `vk`, then each of `more` in turn (batch keys, decision 0033; only a backend that declares `key-batch` may be given a non-empty `more`).
async fn call_keys(
    core: &Core,
    id: &str,
    session_id: &str,
    vk: u32,
    more: &[u32],
) -> Option<(Link, eng::PinyinResult)> {
    let handle = core.gateway.pinyin_backend(id).ok()?;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinKeyRequest {
        session_id: session_id.to_string(),
        key: Some(eng::KeyEvent {
            virtual_key: vk,
            modifiers: None,
        }),
        candidate_page_size: PAGE_SIZE as u32,
        more_keys: more
            .iter()
            .map(|&virtual_key| eng::KeyEvent {
                virtual_key,
                modifiers: None,
            })
            .collect(),
    };
    let reply = handle
        .call_units(1 + more.len() as u32, client.pinyin_key(request))
        .await
        .ok()?
        .into_inner();
    if core.gateway.pinyin_link_of(id) != Some(link) {
        return None;
    }
    match reply.outcome {
        Some(pinyin_key_response::Outcome::Result(result)) => Some((link, result)),
        _ => None,
    }
}

async fn call_select(
    core: &Core,
    id: &str,
    session_id: &str,
    snapshot: u64,
    index: u32,
    select_key: SelectKey,
) -> Option<(Link, eng::PinyinResult)> {
    let handle = core.gateway.pinyin_backend(id).ok()?;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinSelectRequest {
        session_id: session_id.to_string(),
        snapshot,
        index,
        select_key: select_key as i32,
    };
    let reply = handle
        .call(client.pinyin_select(request))
        .await
        .ok()?
        .into_inner();
    if core.gateway.pinyin_link_of(id) != Some(link) {
        return None;
    }
    match reply.outcome {
        Some(pinyin_select_response::Outcome::Result(result)) => Some((link, result)),
        _ => None,
    }
}

pub(super) async fn call_reset(core: &Core, id: &str, session_id: &str) -> bool {
    let Ok(handle) = core.gateway.pinyin_backend(id) else {
        return false;
    };
    let mut client = handle.client();
    let request = eng::PinyinResetRequest {
        session_id: session_id.to_string(),
    };
    match handle.call(client.pinyin_reset(request)).await {
        Ok(reply) => matches!(
            reply.into_inner().outcome,
            Some(pinyin_reset_response::Outcome::Result(_))
        ),
        Err(_) => false,
    }
}

/// Probe a lane's connection (GetHealth). The result is not used; its purpose is described at [`prepare`].
async fn probe(core: &Core, id: &str) -> Option<()> {
    let handle = core.gateway.pinyin_backend(id).ok()?;
    let mut client = handle.client();
    handle
        .call(client.get_health(eng::GetHealthRequest {}))
        .await
        .ok()?;
    Some(())
}

/// Result of a replay.
enum Aligned {
    /// Reset, with no composition (the remaining pinyin is empty).
    Clean,
    /// Reset and the remaining pinyin replayed.
    Composing(Link, eng::PinyinResult),
}

/// Whether a character in the pre-edit is a pinyin letter. `ü` counts as a letter (the key `v`): libime and other backends write "女, 律" as `nü`, `lü`,
/// and an ASCII-only check would make the letter count smaller than the input, so this lane would be treated as having lost letters.
pub(crate) fn is_pinyin_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, 'ü' | 'Ü')
}

/// The pinyin letters (lowercase) in the pre-edit. Apostrophes are syllable separators added by the engine itself, not letters; each backend's separator notation differs, so they are removed for comparison.
/// `ü` is restored to the key `v` it was typed as, so that it can be compared with the letters the user typed.
pub(crate) fn letters(preedit: &str) -> String {
    preedit
        .chars()
        .filter(|c| is_pinyin_letter(*c))
        .map(|c| if matches!(c, 'ü' | 'Ü') { 'v' } else { c.to_ascii_lowercase() })
        .collect()
}

/// The number of pinyin letters in the first `len` bytes of the pre-edit (`ü` takes two bytes and counts as one letter).
pub(super) fn letters_before(preedit: &str, len: u32) -> u32 {
    preedit
        .char_indices()
        .take_while(|(at, _)| (*at as u32) < len)
        .filter(|(_, c)| is_pinyin_letter(*c))
        .count() as u32
}

/// Align a lane to the remaining pinyin: reset, then send the remaining pinyin's letters one by one (apostrophes are separators and are not sent; the engine re-splits syllables itself).
/// When the pinyin contains characters other than letters and apostrophes (for example a Chinese character already chosen), it cannot be replayed, and `None` is returned.
///
/// When `batch` is true (the backend declares `key-batch`), the remaining pinyin is sent as one batch; otherwise letter by letter.
async fn call_realign(
    core: &Core,
    id: &str,
    session_id: &str,
    remaining: &str,
    batch: bool,
) -> Option<Aligned> {
    if !remaining
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || b == b'\'')
    {
        return None;
    }
    let remaining = letters(remaining);
    if !call_reset(core, id, session_id).await {
        return None;
    }
    let keys: Vec<u32> = remaining
        .bytes()
        .map(|letter| letter.to_ascii_uppercase() as u32)
        .collect();
    let mut last = None;
    if batch && keys.len() > 1 {
        last = Some(call_keys(core, id, session_id, keys[0], &keys[1..]).await?);
    } else {
        for vk in keys {
            last = Some(call_key(core, id, session_id, vk).await?);
        }
    }
    Some(match last {
        None => Aligned::Clean,
        Some((link, result)) => Aligned::Composing(link, result),
    })
}

// ---------------------------------------------------------------------------
// Deep read: after a pause in typing, each lane is consolidated in the background (decision 0018)
// ---------------------------------------------------------------------------

/// Whether the snapshot number used for selection is valid: equal to the current one; or an earlier snapshot of the same candidate run, while the current one is on page 1 (a deep-read consolidation does not change page 1). 0 is not checked.
fn snapshot_accepted(comp: &Composition, snapshot: u64) -> bool {
    snapshot == 0
        || snapshot == comp.snapshot
        || (comp.page_index() == 0 && comp.earlier.contains(&snapshot))
}

/// Abort the background deep-read task that is running, if any.
pub(super) fn cancel_deepen(st: &mut SessionState) {
    if let Some(task) = st.deepen.take() {
        task.abort();
    }
}

/// Called after a successful key or selection: if there is a composition and a backend in it declares deep read, schedule one deep read in the background. A key, selection, reset or release aborts it.
pub(super) fn schedule_deepen(core: &Arc<Core>, session: &Arc<Session>, st: &mut SessionState) {
    cancel_deepen(st);
    if core.gateway.config().gateway.pinyin_depth_pages < 2 {
        return;
    }
    let (Some(comp), Some(multi)) = (&st.composition, &st.multi) else {
        return;
    };
    if !multi
        .lanes
        .iter()
        .any(|lane| core.gateway.pinyin_depth_declared_by(&lane.id))
    {
        return;
    }
    let task = tokio::spawn(deepen(core.clone(), session.clone(), comp.snapshot));
    st.deepen = Some(task.abort_handle());
}

/// After the user stops typing, ask each backend that declares deep read for deeper candidates. The ones that answer first are consolidated first (fastest first), without waiting for the others.
/// A lane whose deep read fails, times out or expires keeps its earlier, shallower candidates and does not drop out of the composition.
async fn deepen(core: Arc<Core>, session: Arc<Session>, snapshot: u64) {
    let gateway = &core.gateway.config().gateway;
    tokio::time::sleep(gateway.pinyin_settle_delay()).await;
    let pages = gateway.pinyin_depth_pages;
    let wait = gateway.pinyin_depth_wait();

    let targets: Vec<(usize, String, Link, u64)> = {
        let st = session.state.lock().await;
        if st.closed {
            return;
        }
        let (Some(comp), Some(multi)) = (&st.composition, &st.multi) else {
            return;
        };
        if comp.snapshot != snapshot {
            return;
        }
        multi
            .lanes
            .iter()
            .filter(|lane| core.gateway.pinyin_depth_declared_by(&lane.id))
            .map(|lane| (lane.index, lane.id.clone(), lane.link, lane.snapshot))
            .collect()
    };

    let core_ref: &Core = &core;
    let session_id = session.id.as_str();
    let mut calls: FuturesUnordered<_> = targets
        .into_iter()
        .map(|(index, id, link, lane_snapshot)| async move {
            let reply = within(
                Some(wait),
                call_candidates(core_ref, &id, session_id, lane_snapshot, pages),
            )
            .await;
            (index, link, reply)
        })
        .collect();
    while let Some((index, link, reply)) = calls.next().await {
        let Some((reply_link, list)) = reply else {
            continue;
        };
        if reply_link != link {
            continue;
        }
        let mut st = session.state.lock().await;
        if st.closed {
            return;
        }
        integrate_deeper(&mut st, snapshot, index, list);
    }
}

/// Merge one lane's deep-read result into the merged candidates: page 1 stays the same (the user may have already seen it and be about to select), and from page 2 onward it is reordered under the new merge order.
/// The snapshot number goes up by one; the earlier snapshot is recorded in `earlier`, and selections on page 1 remain valid.
/// If the user has already paged (the highlight is not on page 1), the composition has changed, or this lane's candidate table is no longer the original prefix, nothing is done.
fn integrate_deeper(st: &mut SessionState, guard: u64, lane_index: usize, list: eng::CandidateList) {
    let Some(comp) = st.composition.as_ref() else {
        return;
    };
    if (comp.snapshot != guard && !comp.earlier.contains(&guard)) || comp.highlight >= PAGE_SIZE {
        return;
    }
    let preedit = comp.preedit.clone();
    let Some(multi) = st.multi.as_mut() else {
        return;
    };
    let Some(lane) = multi.lanes.iter_mut().find(|lane| lane.index == lane_index) else {
        return;
    };
    // Same table, deeper: the earlier candidates must match exactly and the new ones are only appended.
    let shallow = lane.texts.len();
    if list.snapshot != lane.snapshot
        || list.texts.len() <= shallow
        || list.texts[..shallow] != lane.texts[..]
    {
        return;
    }
    let plen = lane.preedit.len() as u32;
    lane.consumed = normalize_consumed(&list.consumed_lens, list.texts.len(), plen)
        .into_iter()
        .map(|n| letters_before(&lane.preedit, n))
        .collect();
    lane.texts = list.texts;

    let fresh = fuse(multi, &preedit, st.context.as_ref());
    let old = std::mem::take(&mut multi.merged);
    let same = |a: &Merged, b: &Merged| a.text == b.text && a.consumed == b.consumed;
    // Page 1: the original order, with sources replaced by the new merge's (it may now include engines from deeper pages).
    let mut merged: Vec<Merged> = old
        .iter()
        .take(PAGE_SIZE)
        .map(|o| fresh.iter().find(|f| same(f, o)).cloned().unwrap_or_else(|| o.clone()))
        .collect();
    for f in fresh {
        if !merged.iter().any(|m| same(m, &f)) {
            merged.push(f);
        }
    }
    merged.truncate(MERGED_PAGES * PAGE_SIZE);
    multi.merged = merged;

    let note = note_of(multi);
    let texts: Vec<String> = multi.merged.iter().map(|m| m.text.clone()).collect();
    st.multi_snapshot += 1;
    let snapshot = st.multi_snapshot;
    if let Some(comp) = st.composition.as_mut() {
        let previous = comp.snapshot;
        comp.earlier.push(previous);
        comp.snapshot = snapshot;
        comp.texts = texts;
        comp.note = Some(note);
    }
    // When the frontend has the pinyin event stream open, push the updated current page to it (page 1 contents are unchanged; the page count, total and snapshot number change).
    if let (Some(tx), Some(comp)) = (&st.pinyin_events, &st.composition) {
        let _ = tx.send(pinyin_event::Event::CandidatesUpdated(
            pb::PinyinCandidatesUpdated {
                page: Some(comp.candidate_page()),
            },
        ));
    }
}

async fn call_candidates(
    core: &Core,
    id: &str,
    session_id: &str,
    snapshot: u64,
    pages: u32,
) -> Option<(Link, eng::CandidateList)> {
    let handle = core.gateway.pinyin_backend(id).ok()?;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinCandidatesRequest {
        session_id: session_id.to_string(),
        snapshot,
        pages,
    };
    let reply = handle
        .call(client.pinyin_candidates(request))
        .await
        .ok()?
        .into_inner();
    if core.gateway.pinyin_link_of(id) != Some(link) {
        return None;
    }
    match reply.outcome {
        Some(pinyin_candidates_response::Outcome::Candidates(list)) => Some((link, list)),
        _ => None,
    }
}

#[cfg(test)]
mod prefer_tests {
    use super::{anchor_candidate, choose_lanes};

    fn names(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_anchor_is_the_first_preferred_backend_in_configured_order() {
        let configured = names(&["a", "b", "c"]);
        assert_eq!(anchor_candidate(&configured, &[]).as_deref(), Some("a"));
        // The order of the preference does not affect anchoring; the configured order does: b comes before c.
        assert_eq!(anchor_candidate(&configured, &names(&["c", "b"])).as_deref(), Some("b"));
        assert_eq!(anchor_candidate(&[], &[]), None);
    }

    #[test]
    fn no_preference_uses_every_usable_backend() {
        let configured = names(&["a", "b", "c"]);
        assert_eq!(choose_lanes(&configured, &[], |id| id != "b"), [0, 2]);
    }

    #[test]
    fn preference_keeps_configured_order_and_drops_the_others() {
        let configured = names(&["a", "b", "c"]);
        assert_eq!(choose_lanes(&configured, &names(&["c", "a"]), |_| true), [0, 2]);
        assert_eq!(choose_lanes(&configured, &names(&["b"]), |_| true), [1]);
    }

    #[test]
    fn unknown_or_disjoint_preference_is_ignored() {
        let configured = names(&["a", "b"]);
        assert_eq!(choose_lanes(&configured, &names(&["ghost"]), |_| true), [0, 1]);
    }

    #[test]
    fn preferred_backends_all_down_falls_back_to_the_rest() {
        let configured = names(&["a", "b", "c"]);
        assert_eq!(choose_lanes(&configured, &names(&["a"]), |id| id != "a"), [1, 2]);
        assert!(choose_lanes(&configured, &names(&["a"]), |_| false).is_empty());
    }
}

#[cfg(test)]
mod letter_tests {
    use super::{is_pinyin_letter, letters, letters_before};

    #[test]
    fn umlaut_counts_as_a_letter_and_maps_back_to_v() {
        assert!(is_pinyin_letter('ü') && is_pinyin_letter('Ü'));
        assert!(!is_pinyin_letter('\'') && !is_pinyin_letter('女'));
        // User typed `nvzi`; libime's pre-edit is `nü'zi`.
        assert_eq!(letters("nü'zi"), "nvzi");
        assert_eq!(letters("lü'shi"), "lvshi");
        assert_eq!(letters("xian'zai"), "xianzai");
    }

    #[test]
    fn letters_before_counts_umlaut_as_one_letter_despite_two_bytes() {
        // `nü'zi`: n (1 byte), ü (2 bytes), ' (1), z, i; the first 4 bytes are `nü'`, which has 2 letters.
        assert_eq!(letters_before("nü'zi", 4), 2);
        assert_eq!(letters_before("nü'zi", 7), 4);
        assert_eq!(letters_before("nü'zi", 0), 0);
    }
}

#[cfg(test)]
mod personal_tests {
    //! Behaviour of the personal lexicon (decision 0037) in merging: additions, position, and self-learning scaling. Does not connect to backends; builds `Multi` directly.
    use std::sync::Arc;

    use super::*;
    use crate::frontend::pinyin_merge::FusionStrategy;
    use crate::lexicon::{Lexicon, Settings, DEFAULT_INJECT_LIMIT};

    fn settings(inject: InjectMode, factor: f64) -> Settings {
        Settings {
            capacity: 100,
            half_life_days: 30.0,
            max_chars: 8,
            first_threshold: 5.0,
            inject,
            inject_limit: DEFAULT_INJECT_LIMIT,
            self_learning_factor: factor,
            correct: true,
        }
    }

    /// Each lane: (candidate text, letters consumed by each candidate).
    fn multi(
        lanes: &[(&[&str], &[u32])],
        lexicon: Option<Arc<Lexicon>>,
        learning: Vec<bool>,
    ) -> Multi {
        Multi {
            all_ids: (0..lanes.len()).map(|i| format!("lane{i}")).collect(),
            drawn: vec![true; lanes.len()],
            lanes: lanes
                .iter()
                .enumerate()
                .map(|(i, (texts, consumed))| Lane {
                    index: i,
                    id: format!("lane{i}"),
                    link: Link::for_test(i),
                    snapshot: 1,
                    texts: texts.iter().map(|t| t.to_string()).collect(),
                    consumed: consumed.to_vec(),
                    preedit: String::new(),
                })
                .collect(),
            merged: Vec::new(),
            shaping: PinyinShaping {
                strategy: FusionStrategy::default(),
                weights: Vec::new(),
                lexicon: true,
                inject: lexicon.as_ref().map(|l| l.settings().inject).unwrap_or_default(),
                correct: lexicon.as_ref().map(|l| l.settings().correct).unwrap_or(true),
                context: true,
            },
            lexicon,
            learning,
        }
    }

    fn learn(lex: &Lexicon, letters: &str, text: &str, times: usize) {
        for _ in 0..times {
            lex.consider(letters, text, false).expect("should learn");
        }
    }

    fn texts(merged: &[Merged]) -> Vec<&str> {
        merged.iter().map(|m| m.text.as_str()).collect()
    }

    const XIYOU: [&str; 4] = ["西游", "喜悠", "细游", "洗油"];

    const DONGBEI: &str = "dongbeihuanyingni";
    const DONGBEI_LEN: u32 = 17;

    fn sentence_lanes() -> [(&'static [&'static str], &'static [u32]); 1] {
        [(&["冬北欢迎你", "动北欢迎你"], &[DONGBEI_LEN, DONGBEI_LEN])]
    }

    fn texts_of(merged: &[Merged]) -> Vec<String> {
        merged.iter().map(|m| m.text.clone()).collect()
    }

    #[test]
    fn a_correction_follows_the_voted_sentence_and_does_not_replace_it() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "dongbei", "东北", 3);
        let merged = fuse(&multi(&sentence_lanes(), Some(lex), vec![false]), DONGBEI, None);
        assert_eq!(&texts_of(&merged)[..3], ["冬北欢迎你", "东北欢迎你", "动北欢迎你"]);
        assert!(!merged[0].is_injected());
        assert!(merged[1].is_injected());
        assert_eq!(merged[1].consumed, DONGBEI_LEN);
        assert!(merged[1].sources.is_empty());
    }

    #[test]
    fn a_correction_takes_the_first_place_only_at_the_first_threshold() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "dongbei", "东北", 6);
        let merged = fuse(&multi(&sentence_lanes(), Some(lex), vec![false]), DONGBEI, None);
        assert_eq!(&texts_of(&merged)[..3], ["东北欢迎你", "冬北欢迎你", "动北欢迎你"]);
        assert!(merged[0].is_injected());
    }

    #[test]
    fn a_count_of_one_gives_no_correction() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "dongbei", "东北", 1);
        let merged = fuse(&multi(&sentence_lanes(), Some(lex), vec![false]), DONGBEI, None);
        assert_eq!(texts_of(&merged), ["冬北欢迎你", "动北欢迎你"]);
    }

    #[test]
    fn corrections_can_be_switched_off() {
        let mut off = settings(InjectMode::Full, 0.0);
        off.correct = false;
        let lex = Lexicon::in_memory(off);
        learn(&lex, "dongbei", "东北", 6);
        let merged = fuse(&multi(&sentence_lanes(), Some(lex), vec![false]), DONGBEI, None);
        assert_eq!(texts_of(&merged), ["冬北欢迎你", "动北欢迎你"]);
    }

    #[test]
    fn an_engine_candidate_with_the_same_text_is_not_duplicated() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "dongbei", "东北", 3);
        let lanes: [(&[&str], &[u32]); 1] = [(
            &["冬北欢迎你", "东北欢迎你"],
            &[DONGBEI_LEN, DONGBEI_LEN],
        )];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), DONGBEI, None);
        assert_eq!(texts_of(&merged), ["冬北欢迎你", "东北欢迎你"]);
        assert!(merged.iter().all(|m| !m.is_injected()));
    }

    #[test]
    fn a_correction_survives_when_the_list_is_already_full() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "dongbei", "东北", 3);
        // The same whole-sentence group has 20 candidates: the list is full at the truncation line.
        let many: Vec<String> = std::iter::once("冬北欢迎你".to_string())
            .chain("动栋洞冻懂董抖斗陡豆逗都兜蔸痘窦读堵赌".chars().map(|c| format!("{c}北欢迎你")))
            .collect();
        assert_eq!(many.len(), 20);
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let consumed = vec![DONGBEI_LEN; refs.len()];
        let lanes: [(&[&str], &[u32]); 1] = [(&refs, &consumed)];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), DONGBEI, None);
        assert_eq!(merged.len(), MERGED_PAGES * PAGE_SIZE, "still truncated to the limit");
        assert_eq!(merged[1].text, "东北欢迎你", "{:?}", texts_of(&merged));
    }

    const MANY_CHARS: &str = "西喜细洗习系戏稀吸析锡溪膝熙牺夕昔惜晰犀";

    /// Gives `n` candidates of the same length (consuming the whole pre-edit, letters `xiyou`), filling the merged list.
    fn full_xiyou_lane(n: usize) -> Vec<String> {
        MANY_CHARS.chars().take(n).map(|c| format!("{c}游")).collect()
    }

    #[test]
    fn an_injected_word_survives_when_engines_fill_the_list() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "西游记", 3);
        let many = full_xiyou_lane(MERGED_PAGES * PAGE_SIZE + 3);
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let consumed = vec![5; refs.len()];
        let lanes: [(&[&str], &[u32]); 1] = [(&refs, &consumed)];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        assert_eq!(merged.len(), MERGED_PAGES * PAGE_SIZE);
        assert_eq!(merged[0].text, many[0], "first item unchanged");
        let at = merged.iter().position(|m| m.text == "西游记").expect("the added word is in the list");
        assert!(merged[at].is_injected());
        // The relative order of engine candidates is unchanged; the ones removed are the last few inside the line.
        let engine: Vec<&str> = merged.iter().filter(|m| !m.is_injected()).map(|m| m.text.as_str()).collect();
        let expect: Vec<&str> = many.iter().take(engine.len()).map(String::as_str).collect();
        assert_eq!(engine, expect);
    }

    #[test]
    fn a_full_list_without_injected_words_is_cut_as_before() {
        let many = full_xiyou_lane(MERGED_PAGES * PAGE_SIZE + 3);
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let consumed = vec![5; refs.len()];
        let lanes: [(&[&str], &[u32]); 1] = [(&refs, &consumed)];
        let merged = fuse(&multi(&lanes, None, vec![]), "xiyou", None);
        assert_eq!(texts(&merged), many.iter().take(MERGED_PAGES * PAGE_SIZE).map(String::as_str).collect::<Vec<_>>());
    }

    #[test]
    fn injected_words_beyond_the_line_never_displace_the_first_item() {
        let mut merged: Vec<Merged> = (0..4).map(|i| Merged::lexicon(format!("词{i}"), 5, 3.0)).collect();
        merged.extend((0..4).map(|i| Merged::lexicon(format!("补{i}"), 5, 3.0)));
        truncate_keeping_injected(&mut merged, 3);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].text, "词0");
    }

    #[test]
    fn a_sentence_with_other_letters_is_not_corrected() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "dongbei", "东北", 3);
        let lanes: [(&[&str], &[u32]); 1] = [(&["北京欢迎你"], &[13])];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "beijinghuanyingni", None);
        assert_eq!(texts_of(&merged), ["北京欢迎你"]);
    }

    #[test]
    fn no_lexicon_or_no_matching_entry_is_the_same_as_before() {
        let lanes: [(&[&str], &[u32]); 1] = [(&XIYOU, &[5, 5, 5, 5])];
        let plain = fuse(&multi(&lanes, None, vec![]), "xiyou", None);
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "other", "别的词", 5);
        let with = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        assert_eq!(texts(&plain), texts(&with));
        assert!(with.iter().all(|m| !m.is_injected()));
    }

    #[test]
    fn count_one_is_not_injected() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "西游记", 1);
        let lanes: [(&[&str], &[u32]); 1] = [(&XIYOU, &[5, 5, 5, 5])];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        assert!(merged.iter().all(|m| !m.is_injected()), "{:?}", texts(&merged));
    }

    #[test]
    fn injects_what_the_engines_missed() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "西游记", 3);
        let lanes: [(&[&str], &[u32]); 1] = [(&XIYOU, &[5, 5, 5, 5])];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        let injected: Vec<&Merged> = merged.iter().filter(|m| m.is_injected()).collect();
        assert_eq!(injected.len(), 1, "{:?}", texts(&merged));
        assert_eq!(injected[0].text, "西游记");
        assert_eq!(injected[0].consumed, 5);
        assert!(injected[0].sources.is_empty());
        assert_eq!(injected[0].primary(), None);
    }

    #[test]
    fn does_not_duplicate_an_engine_candidate() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "洗油", 3);
        let lanes: [(&[&str], &[u32]); 1] = [(&XIYOU, &[5, 5, 5, 5])];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        assert_eq!(merged.iter().filter(|m| m.text == "洗油").count(), 1);
        assert!(merged.iter().all(|m| !m.is_injected()));
        // An engine candidate with a source got a personal boost: it ranks after the first item.
        assert_eq!(texts(&merged)[..2], ["西游", "洗油"]);
    }

    #[test]
    fn injected_candidates_sit_at_the_end_of_their_group() {
        let lex = Lexicon::in_memory(settings(InjectMode::Prefix, 0.0));
        learn(&lex, "xiyou", "西游记", 3); // whole pre-edit, 5 letters
        learn(&lex, "xi", "西门", 3); // prefix, 2 letters
        // Given by the engine: the 2 whole-pre-edit (4 letters) and prefix (2 letters) candidates; the last one is an ASCII echo.
        let lanes: [(&[&str], &[u32]); 1] = [(
            &["西游", "喜悠", "细游", "洗油", "习", "细", "xiyou"],
            &[5, 5, 5, 5, 2, 2, 5],
        )];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        // The end of the whole-pre-edit group and the end of the prefix group. (Merging puts ASCII echoes after all Chinese candidates; the added one does not move it.)
        assert_eq!(
            texts(&merged),
            ["西游", "喜悠", "细游", "洗油", "西游记", "习", "细", "西门", "xiyou"]
        );
    }

    #[test]
    fn an_injected_word_takes_the_last_slot_of_the_first_page() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "西游记", 3);
        learn(&lex, "xiyou", "西游团", 3);
        let many = full_xiyou_lane(12);
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let consumed = vec![5; refs.len()];
        let lanes: [(&[&str], &[u32]); 1] = [(&refs, &consumed)];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        // The first four items are the engine's; the added ones are fifth and sixth (tied on score, sorted by text), followed by the engine's other candidates.
        assert_eq!(texts(&merged)[..4], many[..4].iter().map(String::as_str).collect::<Vec<_>>()[..]);
        assert!(merged[4].is_injected() && merged[5].is_injected(), "{:?}", texts(&merged));
        assert_eq!(texts(&merged)[6], many[4]);
        assert_eq!(merged.len(), 14);
    }

    #[test]
    fn a_short_group_gets_the_injected_word_at_its_end() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "西游记", 3);
        let lanes: [(&[&str], &[u32]); 1] = [(&["西游", "喜悠"], &[5, 5])];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        assert_eq!(texts(&merged), ["西游", "喜悠", "西游记"]);
    }

    #[test]
    fn injected_head_needs_the_threshold() {
        let lanes: [(&[&str], &[u32]); 1] = [(&XIYOU, &[5, 5, 5, 5])];
        // Score 3: added, but the first item is unchanged.
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "西游记", 3);
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        assert_eq!(merged[0].text, "西游");
        assert_eq!(merged.last().unwrap().text, "西游记");
        // Score 5: replaces the first item.
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "西游记", 5);
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        assert_eq!(merged[0].text, "西游记");
        assert!(merged[0].is_injected());
    }

    #[test]
    fn injection_is_bounded() {
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        for (i, word) in ["词甲", "词乙", "词丙", "词丁", "词戊"].iter().enumerate() {
            learn(&lex, "xiyou", word, 3 + i);
        }
        let lanes: [(&[&str], &[u32]); 1] = [(&XIYOU, &[5, 5, 5, 5])];
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        let injected: Vec<&str> = merged.iter().filter(|m| m.is_injected()).map(|m| m.text.as_str()).collect();
        assert_eq!(injected.len(), DEFAULT_INJECT_LIMIT);
        // Take the three highest scores; the highest (词戊, 7 times) is above the first-place threshold, so it takes first place.
        assert!(injected.contains(&"词戊") && injected.contains(&"词丁") && injected.contains(&"词丙"), "{injected:?}");
    }

    #[test]
    fn injection_modes_limit_what_is_injected() {
        let lanes: [(&[&str], &[u32]); 1] = [(&XIYOU, &[5, 5, 5, 5])];
        let build = |mode| {
            let lex = Lexicon::in_memory(settings(mode, 0.0));
            learn(&lex, "xiyou", "西游记", 3);
            learn(&lex, "xi", "西门", 3);
            fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None)
        };
        let injected = |m: &[Merged]| -> Vec<String> {
            m.iter().filter(|m| m.is_injected()).map(|m| m.text.clone()).collect()
        };
        assert!(injected(&build(InjectMode::Off)).is_empty(), "off adds nothing");
        assert_eq!(injected(&build(InjectMode::Full)), ["西游记"], "full adds only the whole-pre-edit word");
        let both = injected(&build(InjectMode::Prefix));
        assert!(both.contains(&"西游记".to_string()) && both.contains(&"西门".to_string()), "{both:?}");
        // With off, personal boost still applies to engine candidates; it only does not add words.
        let lex = Lexicon::in_memory(settings(InjectMode::Off, 0.0));
        learn(&lex, "xiyou", "洗油", 3);
        let merged = fuse(&multi(&lanes, Some(lex), vec![false]), "xiyou", None);
        assert_eq!(texts(&merged)[..2], ["西游", "洗油"]);
    }

    #[test]
    fn self_learning_factor_applies_only_when_every_source_learns() {
        let lanes: [(&[&str], &[u32]); 2] = [(&XIYOU, &[5, 5, 5, 5]), (&XIYOU, &[5, 5, 5, 5])];
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "洗油", 4);
        // Both lanes learn on their own, coefficient 0: no boost, order unchanged.
        let merged = fuse(&multi(&lanes, Some(lex.clone()), vec![true, true]), "xiyou", None);
        assert_eq!(texts(&merged), ["西游", "喜悠", "细游", "洗油"]);
        // Coefficient 0.5: score 4 × 0.5 = 2, just enough for the minimum boost, so it goes after the first item.
        let half = Lexicon::in_memory(settings(InjectMode::Full, 0.5));
        learn(&half, "xiyou", "洗油", 4);
        let merged = fuse(&multi(&lanes, Some(half), vec![true, true]), "xiyou", None);
        assert_eq!(texts(&merged)[..2], ["西游", "洗油"]);
    }

    #[test]
    fn mixed_sources_get_the_full_bonus() {
        let lanes: [(&[&str], &[u32]); 2] = [(&XIYOU, &[5, 5, 5, 5]), (&XIYOU, &[5, 5, 5, 5])];
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "洗油", 4);
        // Only the first lane learns on its own: this candidate still has a source that does not learn, so it gets the full boost.
        let merged = fuse(&multi(&lanes, Some(lex), vec![true, false]), "xiyou", None);
        assert_eq!(texts(&merged)[..2], ["西游", "洗油"]);
    }

    #[test]
    fn unknown_backend_is_non_learning() {
        // `learning` has fewer entries than the backends (backends registered after the composition started, or the table is empty): a lane with no record is treated as not learning.
        let lanes: [(&[&str], &[u32]); 1] = [(&XIYOU, &[5, 5, 5, 5])];
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "xiyou", "洗油", 4);
        let merged = fuse(&multi(&lanes, Some(lex), vec![]), "xiyou", None);
        assert_eq!(texts(&merged)[..2], ["西游", "洗油"]);
    }

    // ---- Decision 0072: the shaping stage across steps (F1, F4, F5) ----

    use crate::frontend::context::{Context, MIN_BONUS};

    /// A scenario: a pre-edit, what the lanes gave, and the (letters, text) pairs a lexicon may hold for it.
    struct Scenario {
        preedit: &'static str,
        lanes: Vec<(Vec<&'static str>, Vec<u32>)>,
        /// Words to try in the lexicon: some the engines gave, one they did not, one that makes a sentence correction.
        entries: Vec<(&'static str, &'static str)>,
        /// Text before the cursor that gives the context signal to some candidates.
        before: &'static str,
    }

    fn scenarios() -> Vec<Scenario> {
        vec![
            Scenario {
                preedit: "nihao",
                lanes: vec![
                    (vec!["你好", "尼好", "拟好"], vec![5, 5, 5]),
                    (vec!["尼好", "你好", "泥好"], vec![5, 5, 5]),
                    (vec!["你好", "呢好"], vec![5, 5]),
                ],
                entries: vec![("nihao", "你好"), ("nihao", "尼好"), ("nihao", "拟好"), ("nihao", "泥好"), ("nihao", "呢好"), ("nihao", "旎好")],
                before: "他说尼好尼好",
            },
            Scenario {
                preedit: DONGBEI,
                lanes: vec![
                    (vec!["冬北欢迎你", "动北欢迎你"], vec![DONGBEI_LEN, DONGBEI_LEN]),
                    (vec!["冬北欢迎你", "栋北欢迎你"], vec![DONGBEI_LEN, DONGBEI_LEN]),
                ],
                entries: vec![("dongbei", "东北"), (DONGBEI, "东北欢迎你"), (DONGBEI, "栋北欢迎你")],
                before: "我们欢迎栋北欢迎你",
            },
        ]
    }

    fn lanes_of(s: &Scenario) -> Vec<(&[&str], &[u32])> {
        s.lanes.iter().map(|(t, c)| (t.as_slice(), c.as_slice())).collect()
    }

    fn context_of(s: &Scenario) -> Context {
        Context { before: s.before.chars().collect(), ..Context::default() }
    }

    /// F12: the weights of the setting reach the fusion by engine id, and only the `weighted` strategy uses them.
    #[test]
    fn engine_weights_are_looked_up_by_id_and_used_only_by_the_weighted_strategy() {
        assert_eq!(lane_weight(&[("lane1".to_string(), 3.0)], "lane1"), 3.0);
        assert_eq!(lane_weight(&[("lane1".to_string(), 3.0)], "lane0"), 1.0, "an engine not listed weighs 1");
        assert_eq!(lane_weight(&[], "lane0"), 1.0);
        let lanes: [(&[&str], &[u32]); 3] = [(&["甲", "乙"], &[5, 5]), (&["丙", "甲"], &[5, 5]), (&["丁", "戊"], &[5, 5])];
        let mut m = multi(&lanes, None, vec![false; 3]);
        m.shaping.strategy = FusionStrategy::Weighted;
        assert_eq!(fuse(&m, "abcde", None)[0].text, "甲", "no weights: a tie on score goes to the higher-priority engine");
        m.shaping.weights = vec![("lane2".to_string(), 5.0)];
        let merged = fuse(&m, "abcde", None);
        assert_eq!((merged[0].text.as_str(), merged[1].text.as_str()), ("丁", "戊"), "the heavy engine leads");
        m.shaping.strategy = FusionStrategy::Rrf;
        assert_eq!(fuse(&m, "abcde", None)[0].text, "甲", "rrf ignores the weights");
    }

    /// F1: for every strategy and every combination of the switches, the candidate S1 puts first is replaced at the first place only by a candidate that has a context bonus of
    /// at least `MIN_BONUS`, or that comes from a lexicon entry whose score reaches the first-place threshold (5.0 here). Weak entries (counts 2 to 4) never change the first place,
    /// whatever else is on. Both places that enforce it are reached: reordering (`rerank_with`) and the correction that replaces its original (`lexicon_correct::apply`).
    #[test]
    fn first_place_across_steps_changes_only_with_a_strong_enough_signal() {
        let (mut weak_checked, mut strong_changes, mut context_changes, mut correction_changes) = (0, 0, 0, 0);
        for scenario in scenarios() {
            let ctx = context_of(&scenario);
            let lanes = lanes_of(&scenario);
            for &(letters, text) in &scenario.entries {
                for count in [2usize, 4, 6] {
                    let strong = count >= 6;
                    for strategy in FusionStrategy::ALL {
                        for lexicon_on in [true, false] {
                            for inject in [InjectMode::Off, InjectMode::Full, InjectMode::Prefix] {
                                for correct in [true, false] {
                                    for with_context in [true, false] {
                                        let lex = Lexicon::in_memory(settings(inject, 0.0));
                                        learn(&lex, letters, text, count);
                                        let learning = vec![false; lanes.len()];
                                        let mut m = multi(&lanes, lexicon_on.then(|| lex), learning);
                                        m.shaping.strategy = *strategy;
                                        m.shaping.inject = inject;
                                        m.shaping.correct = correct;
                                        let ctx = with_context.then_some(&ctx);
                                        let lists: Vec<LaneList> = m
                                            .lanes
                                            .iter()
                                            .map(|l| LaneList { lane: l.index, weight: 1.0, texts: l.texts.clone(), consumed: l.consumed.clone() })
                                            .collect();
                                        let total = scenario.preedit.len() as u32;
                                        let base = strategy.merge(&lists, total, 0);
                                        let result = fuse(&m, scenario.preedit, ctx);
                                        let (was, now) = (&base[0], &result[0]);
                                        let tag = format!("{} {strategy:?} {letters}/{text}x{count} lexicon={lexicon_on} inject={inject:?} correct={correct} ctx={with_context}", scenario.preedit);
                                        if was.text == now.text && was.consumed == now.consumed {
                                            if lexicon_on && !strong {
                                                weak_checked += 1;
                                            }
                                            continue;
                                        }
                                        let by_context = with_context && ctx.is_some_and(|c| c.bonus(&now.text) >= MIN_BONUS);
                                        let by_lexicon = lexicon_on && strong && now.text.contains(text);
                                        assert!(by_context || by_lexicon, "the first place changed without a strong enough signal: {tag}: {} -> {}", was.text, now.text);
                                        if by_lexicon && !by_context {
                                            strong_changes += 1;
                                            if now.is_injected() && now.text != text {
                                                correction_changes += 1;
                                            }
                                        }
                                        if by_context {
                                            context_changes += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        // The test must reach the branches it is about, or it would pass while checking nothing.
        assert!(weak_checked > 200, "weak entries were checked only {weak_checked} times");
        assert!(strong_changes > 0, "no strong lexicon entry ever replaced the first place");
        assert!(correction_changes > 0, "no sentence correction ever replaced its original");
        assert!(context_changes > 0, "the context signal never replaced the first place");
    }

    /// F4: the order of the steps is fixed. A switch skips a step and never moves one.
    #[test]
    fn the_steps_run_in_a_fixed_order_and_a_switch_only_skips_one() {
        let scenario = &scenarios()[1];
        let lanes = lanes_of(scenario);
        let ctx = context_of(scenario);
        let run = |lexicon_on: bool, correct: bool, with_context: bool| {
            let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
            learn(&lex, "dongbei", "东北", 3);
            let mut m = multi(&lanes, lexicon_on.then(|| lex), vec![false; lanes.len()]);
            m.shaping.correct = correct;
            let mut seen = Vec::new();
            fuse_with(&m, scenario.preedit, with_context.then_some(&ctx), &mut |s| seen.push(s));
            seen
        };
        use Step::*;
        assert_eq!(run(true, true, true), [Fuse, Personal, Rerank, Correct, Truncate]);
        assert_eq!(run(true, false, true), [Fuse, Personal, Rerank, Truncate]);
        assert_eq!(run(false, true, true), [Fuse, Rerank, Truncate], "the lexicon master switch takes S2 and S4 out together");
        // The entry "dongbei" gives no personal score to a whole-sentence candidate, so without a context there is nothing to rerank: S3 is skipped, the others still run in order.
        assert_eq!(run(true, true, false), [Fuse, Personal, Correct, Truncate]);
        assert_eq!(run(false, true, false), [Fuse, Truncate]);
        // With a personal score and no context, the personal signal still goes through the same rerank step.
        let first = &scenarios()[0];
        let lanes = lanes_of(first);
        let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
        learn(&lex, "nihao", "拟好", 3);
        let m = multi(&lanes, Some(lex), vec![false; lanes.len()]);
        let mut seen = Vec::new();
        fuse_with(&m, first.preedit, None, &mut |s| seen.push(s));
        assert_eq!(seen, [Fuse, Personal, Rerank, Correct, Truncate]);
    }

    /// F5: switches never enable a step whose input another switch removed, and with everything off the result is the S1 output cut to three pages.
    #[test]
    fn switches_do_not_enable_a_step_whose_input_is_gone() {
        let scenario = &scenarios()[0];
        let lanes = lanes_of(scenario);
        let ctx = context_of(scenario);
        for strategy in FusionStrategy::ALL {
            let lists = |m: &Multi| -> Vec<LaneList> {
                m.lanes.iter().map(|l| LaneList { lane: l.index, weight: 1.0, texts: l.texts.clone(), consumed: l.consumed.clone() }).collect()
            };
            // Lexicon off: whatever inject and correct say, nothing is injected or corrected, and the personal signal does not exist.
            for inject in [InjectMode::Off, InjectMode::Full, InjectMode::Prefix] {
                for correct in [true, false] {
                    let lex = Lexicon::in_memory(settings(InjectMode::Prefix, 0.0));
                    learn(&lex, "nihao", "旎好", 6);
                    learn(&lex, "nihao", "拟好", 6);
                    let mut m = multi(&lanes, None, vec![false; lanes.len()]);
                    drop(lex);
                    m.shaping.strategy = *strategy;
                    m.shaping.inject = inject;
                    m.shaping.correct = correct;
                    let want = strategy.merge(&lists(&m), 5, MERGED_PAGES * PAGE_SIZE);
                    assert_eq!(fuse(&m, scenario.preedit, None), want, "{strategy:?} {inject:?} {correct}");
                    assert!(fuse(&m, scenario.preedit, None).iter().all(|c| !c.is_injected()), "{strategy:?}");
                }
            }
            // Context off, lexicon on: the personal signal still works through the same rerank (a strong entry takes the first place).
            let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
            learn(&lex, "nihao", "拟好", 6);
            let mut m = multi(&lanes, Some(lex), vec![false; lanes.len()]);
            m.shaping.strategy = *strategy;
            assert_eq!(fuse(&m, scenario.preedit, None)[0].text, "拟好", "{strategy:?}");
            // Injection off: a word the engines did not give is not added, though correction is on.
            let lex = Lexicon::in_memory(settings(InjectMode::Full, 0.0));
            learn(&lex, "nihao", "旎好", 6);
            let mut m = multi(&lanes, Some(lex), vec![false; lanes.len()]);
            m.shaping.strategy = *strategy;
            m.shaping.inject = InjectMode::Off;
            assert!(fuse(&m, scenario.preedit, Some(&ctx)).iter().all(|c| c.text != "旎好"), "{strategy:?}");
            m.shaping.inject = InjectMode::Full;
            assert!(fuse(&m, scenario.preedit, Some(&ctx)).iter().any(|c| c.text == "旎好"), "{strategy:?}");
        }
    }
}
