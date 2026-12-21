//! Pinyin session: composition state kept by the Gateway, candidate paging and highlight, and calls to the pinyin backends and mapping of their results.
//!
//! Conventions with `protocol/client/client.proto`:
//! - Candidates per page: [`PAGE_SIZE`](5), set by the Gateway and echoed in `CandidatePage.page_size`. The engine returns the full table; paging is done here.
//! - Candidate state (snapshot, full table, highlight) is kept by the Gateway; the frontend never touches the engine snapshot. Selection uses the in-page index `index_in_page`,
//!   which the Gateway converts to a full-table index before passing it to the engine's `PinyinSelect` (together with the snapshot).
//! - Highlight: the Gateway records the full-table index. Up/down do not wrap; moving past the end of a page turns to the next page (as taijie's `CandidatePaging` does).
//!   Paging (PgUp, PgDn or `PinyinPage`) moves the highlight to the first item of the new page. Space commits the highlighted item.
//! - Digits 1 to 5 commit the item at that position on the current page. If the page has no such candidate, the digit is swallowed: the composition is unchanged and COMPOSING is returned
//!   (taijie's behaviour). Digits 0 and 6 to 9 return UNHANDLED during a composition, handing the key back to the application (see the differences below).
//! - Space, digit keys, PgUp, PgDn, Up and Down are handled by the Gateway only during a composition and are not sent to the engine (matching the doubao backend's D2 behaviour:
//!   the engine receives no space, digits 1 to 9 or paging keys). Without a composition they return UNHANDLED and no backend is called.
//! - Shift, Ctrl, Alt or Meta held down: returns UNHANDLED, composition unchanged (taijie's behaviour: left to the application).
//! - A letter starts a composition when there is none and is forwarded to the engine. Backspace, Esc and other keys are forwarded to the engine during a composition; without one they return UNHANDLED.
//!
//! Differences from taijie (all declared here and covered by tests):
//! - Digits 6 to 9 and 0: taijie handles them as ordinary keys; here they return UNHANDLED directly and are not sent to the engine.
//! - Candidate rules (pin, hide, demote) and statistics are out of scope for this period and are not implemented.
//!
//! Merged commit with speech (G3): pinyin and speech are mutually exclusive in one session and take turns.
//! - While a speech segment is in progress (from press until the final result is confirmed or cancelled), pinyin keys, paging and selection return SPEECH_IN_PROGRESS,
//!   and the composition is unchanged and nothing is sent to the engine. Reset is allowed (the composition was already empty when speech started, so reset is a no-op).
//! - When speech starts the composition must be empty (checked by the speech module, which returns PINYIN_COMPOSING and leaves the composition untouched).
//! - Pinyin returns to normal after the speech segment ends.
//!
//! Failure and state:
//! - Backend unavailable, timed out or disconnected: returns CAPABILITY_UNAVAILABLE and the session's composition is discarded. The frontend should clear the pre-edit and hand the keys back.
//!   In other words, after pinyin returns CAPABILITY_UNAVAILABLE, the Gateway's composition for this session is certainly empty.
//! - After a composition is discarded the backend may still hold it (for example, the call timed out but the engine had already processed it). Reset the backend before next use
//!   (`needs_reset`). If the reset also fails, the session id is recorded in orphans and retried before any later pinyin call.
//! - A composition belongs to one backend connection (`Link`: registration sequence, supervisor generation and backend generation). Disconnection, a generation change, a transport rebuild,
//!   the backend being observed as unavailable, or capability unavailable means the composition is already lost: it no longer matches the current connection. Comparisons happen when each RPC enters the session (`live`), after the backend handle is obtained
//!   (`prepare`), after an engine reply (`still_linked`), and when the event stream wakes up (`sync_link`).
//! - If the backend restarts between two frontend calls, faster than the health-check period (or the health check never observed it), the Gateway records no disconnect;
//!   only the transport connection is transparently rebuilt by tonic. To catch this, `live` makes one `GetHealth` probe first when the composition's connection is currently available:
//!   if the connection the probe went through has been rebuilt, the backend generation has gone up by one and the comparison detects it. This way the next PinyinPage, PinyinKey (space)
//!   or PinyinKey (letter) does not continue on the old composition, and the frontend is told the composition was lost.
//! - After the probe and again after the engine reply, a comparison is made: the reply's connection must be the one the composition was recorded on, otherwise the reply cannot be recorded into it.
//!   The probe costs one extra local RPC per pinyin call.
//! - Each discarded composition records a "pending notice" (`lost_notice`). The notice has two paths, and one loss is delivered only once: the `composition_lost` event on the
//!   PinyinEvents stream (immediately), or `composition_lost` in the next successful key or selection result.
//!   On receipt the frontend clears the pre-edit.
//! - Error text returned by the engine is not forwarded; only the fixed description here is used, so content does not leak into logs or the frontend.

use std::sync::Arc;

use crate::gateway::Link;
use crate::{BackendHandle, CallError, Capability};
use pinshuo_proto::client::{self as pb, ClientErrorCode, PageDirection, PinyinOutcome};
use pinshuo_proto::engine::{
    self as eng, pinyin_key_response, pinyin_reset_response, pinyin_select_response, ErrorCode,
    SelectKey,
};
use tokio::sync::MutexGuard;

use super::error::Failure;
use super::session::{Core, Orphan, Session, SessionState};
use super::speech;

/// Candidate page size. A Gateway constant, passed to the engine with each key request and echoed in `CandidatePage.page_size`.
pub(crate) const PAGE_SIZE: usize = 5;

pub(super) const VK_SPACE: u32 = 0x20;
pub(super) const VK_PRIOR: u32 = 0x21; // PgUp
pub(super) const VK_NEXT: u32 = 0x22; // PgDn
pub(super) const VK_UP: u32 = 0x26;
pub(super) const VK_DOWN: u32 = 0x28;
pub(super) const VK_DIGIT_1: u32 = 0x31;
pub(super) const VK_DIGIT_5: u32 = 0x35;
pub(super) const VK_LETTER_A: u32 = 0x41;
pub(super) const VK_LETTER_Z: u32 = 0x5A;

/// Pinyin composition: a composition as seen from the Gateway. It corresponds one-to-one with the engine's composition (drift is managed by `needs_reset`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Composition {
    /// The engine's candidate snapshot number. Echoed back on selection.
    pub snapshot: u64,
    /// Pre-edit: pinyin letters not yet committed.
    pub preedit: String,
    /// Cursor position within the pre-edit, given by the engine and returned to the frontend as-is.
    pub cursor: u32,
    /// Full-table candidates.
    pub texts: Vec<String>,
    /// Full-table index of the highlighted item. Its page is the current page; 0 for an empty table.
    pub highlight: usize,
    /// The backend connection the composition was produced on. Once the connection changes, the composition is lost (see `sync_link`).
    /// A composition of a multi-pinyin backend (decision 0009) is built from several connections and has no single connection: `None`; `pinyin_multi` checks it per lane's connection.
    pub link: Option<Link>,
    /// Source information of a multi-pinyin backend (decision 0014), set only when `pinyin_multi` merges; `None` for a single backend.
    pub note: Option<MultiNote>,
    /// Deep-read consolidation of a multi-pinyin backend (decision 0018): earlier snapshot numbers for the same candidate run. Deep-read consolidation only changes candidates after page 1,
    /// so selections on page 1 that use these snapshot numbers remain valid. Empty for a single backend or when no deep-read consolidation has happened.
    pub earlier: Vec<u64>,
    /// Matched picture candidates appended after page 0's text candidates (decision 0067): `(picture_id, label)`.
    pub images: Vec<(String, String)>,
}

/// Source information of a merged result, sent with the candidate page to the frontend so the UI can show which engine gave which candidate and which lanes still take part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MultiNote {
    /// Parallel to the full-table `texts`: the engine ids that gave each candidate, in engine priority order.
    pub sources: Vec<Vec<String>>,
    /// One entry per configured pinyin backend, in configuration order; `true` means it still takes part in this composition.
    pub lanes: Vec<(String, bool)>,
    /// The reason for the first item (preferred).
    pub preferred: pb::PreferredReason,
}

impl Composition {
    pub(super) fn page_count(&self) -> usize {
        self.texts.len().div_ceil(PAGE_SIZE)
    }

    pub(super) fn page_index(&self) -> usize {
        self.highlight / PAGE_SIZE
    }

    /// Full-table index = start of the current page + in-page index. Returns None for an in-page index beyond the current page.
    pub(super) fn index_in_page(&self, row: usize) -> Option<usize> {
        let index = self.page_index() * PAGE_SIZE + row;
        (index < self.texts.len()).then_some(index)
    }

    /// Move the highlight up, no wrap. Past the first item of a page it turns to the previous page. Returns whether the state changed.
    pub(super) fn move_up(&mut self) -> bool {
        if self.highlight == 0 {
            return false;
        }
        self.highlight -= 1;
        true
    }

    /// Move the highlight down, no wrap. Past the last item of a page it turns to the next page. Returns whether the state changed.
    pub(super) fn move_down(&mut self) -> bool {
        if self.highlight + 1 >= self.texts.len() {
            return false;
        }
        self.highlight += 1;
        true
    }

    /// Previous page: highlight to the first item of the previous page. Unchanged when already on the first page.
    pub(super) fn page_up(&mut self) -> bool {
        let page = self.page_index();
        if page == 0 {
            return false;
        }
        self.highlight = (page - 1) * PAGE_SIZE;
        true
    }

    /// Next page: highlight to the first item of the next page. Unchanged when already on the last page.
    pub(super) fn page_down(&mut self) -> bool {
        let page = self.page_index();
        if page + 1 >= self.page_count() {
            return false;
        }
        self.highlight = (page + 1) * PAGE_SIZE;
        true
    }

    /// Source of each candidate on the current page. Empty when there is no source information (single backend) or the count does not match the candidates.
    fn page_sources(&self, start: usize, end: usize) -> Vec<pb::CandidateSources> {
        match &self.note {
            Some(note) if note.sources.len() == self.texts.len() => note.sources[start..end]
                .iter()
                .map(|ids| pb::CandidateSources {
                    engine_ids: ids.clone(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn page_lanes(&self) -> Vec<pb::PinyinLane> {
        self.note.as_ref().map_or_else(Vec::new, |note| {
            note.lanes
                .iter()
                .map(|(id, active)| pb::PinyinLane {
                    engine_id: id.clone(),
                    state: if *active {
                        pb::PinyinLaneState::Active
                    } else {
                        pb::PinyinLaneState::Dropped
                    } as i32,
                })
                .collect()
        })
    }

    /// The candidate page for the current page, for `CandidatePage`.
    pub(super) fn candidate_page(&self) -> pb::CandidatePage {
        let start = (self.page_index() * PAGE_SIZE).min(self.texts.len());
        let end = (start + PAGE_SIZE).min(self.texts.len());
        let mut texts = self.texts[start..end].to_vec();
        let mut sources = self.page_sources(start, end);
        let mut picture_ids = Vec::new();
        if self.page_index() == 0 && !self.images.is_empty() {
            picture_ids.resize(texts.len(), String::new());
            let pad_sources = !sources.is_empty();
            for (id, label) in &self.images {
                texts.push(label.clone());
                picture_ids.push(id.clone());
                if pad_sources {
                    sources.push(pb::CandidateSources { engine_ids: Vec::new() });
                }
            }
        }
        pb::CandidatePage {
            snapshot: self.snapshot,
            page_index: self.page_index() as u32,
            page_count: self.page_count() as u32,
            page_size: PAGE_SIZE as u32,
            total: self.texts.len() as u32,
            texts,
            highlight_in_page: (self.highlight % PAGE_SIZE) as u32,
            sources,
            lanes: self.page_lanes(),
            preferred: self.note.as_ref().map_or(0, |n| n.preferred as i32),
            picture_ids,
        }
    }
}

// ---------------------------------------------------------------------------
// Public entry points: one function per RPC. The session's state lock is taken inside the function and held until it returns.
// ---------------------------------------------------------------------------

/// Pinyin key.
pub(crate) async fn key(
    core: &Arc<Core>,
    session: &Arc<Session>,
    key: Option<pb::KeyEvent>,
    context: Option<pb::InputContext>,
    prefer: Vec<String>,
) -> Result<pb::PinyinResult, Failure> {
    // A missing key is a request error; it is checked before the state and does not take the session's state lock.
    let key = key.ok_or_else(|| Failure::invalid_request("缺少按键"))?;
    let vk = key.virtual_key;
    if !(1..=254).contains(&vk) {
        return Err(Failure::invalid_request("按键的虚拟键码超出 1 到 254"));
    }
    let mut st = live(core, session).await?;
    reject_during_speech(&st)?;
    // Picture prefix mode (decision 0067): handled entirely in the Gateway, never sent to a backend.
    if st.image_prefix.is_some() {
        let mut result = super::images::key_prefix(core, &mut st, &key);
        result.composition_lost = take_notice(&mut st);
        return Ok(result);
    }
    // The input context follows a composition: a key with no composition is the first key, so it takes the context it carries (cleared if none); keys within a composition do not change it.
    if st.composition.is_none() {
        // The sensitive-input-field marker is read before `context_rerank` (checked even when context rerank is off, decision 0037): nothing in this composition is learned.
        st.no_learn = context
            .as_ref()
            .is_some_and(|c| c.field_kind == pb::InputFieldKind::Sensitive as i32);
        if let Some(mut result) = super::images::maybe_start_prefix(core, &mut st, &key) {
            st.last_write = None;
            result.composition_lost = take_notice(&mut st);
            return Ok(result);
        }
        if (VK_LETTER_A..=VK_LETTER_Z).contains(&vk) {
            // A new composition: a previous write can no longer be undone by backspace.
            st.last_write = None;
        }
        st.context = bind_context(core, context);
        st.pinyin_prefer = prefer;
    }
    let mut result = if multi_path(core, &st) {
        let result = super::pinyin_multi::key_locked(core, session, &mut st, key).await?;
        super::pinyin_multi::schedule_deepen(core, session, &mut st);
        result
    } else {
        key_locked(core, session, &mut st, key).await?
    };
    if result.page.is_some() && st.composition.is_some() {
        super::images::attach(core, &mut st);
        if let Some(comp) = st.composition.as_ref() {
            if !comp.images.is_empty() {
                result.page = Some(comp.candidate_page());
            }
        }
    }
    // The composition-lost notice is delivered with the first successful key result (only once).
    result.composition_lost = take_notice(&mut st);
    Ok(result)
}

/// Body of the key handler, executed under the session's state lock.
async fn key_locked(
    core: &Core,
    session: &Session,
    mut st: &mut SessionState,
    key: pb::KeyEvent,
) -> Result<pb::PinyinResult, Failure> {
    let vk = key.virtual_key;
    let m = key.modifiers.unwrap_or_default();
    if m.shift || m.control || m.alt || m.meta {
        return Ok(unhandled(&st));
    }

    if st.composition.is_none() {
        // No composition: only letters start one and go to the engine; other keys need no backend.
        if (VK_LETTER_A..=VK_LETTER_Z).contains(&vk) {
            return engine_key(core, session, &mut st, vk).await;
        }
        return Ok(unhandled(&st));
    }

    match vk {
        VK_SPACE => {
            let prepared = prepare(core, session, &mut st).await?;
            let index = composition(&st)?.highlight;
            select_on_engine(core, prepared, session, &mut st, index, SelectKey::Space).await
        }
        VK_DIGIT_1..=VK_DIGIT_5 => {
            let row = (vk - VK_DIGIT_1) as usize;
            if let Some(id) = super::images::picture_at_row(st, row) {
                return Ok(commit_picture_single(core, session, st, id).await);
            }
            let prepared = prepare(core, session, &mut st).await?;
            let index = composition(&st)?.index_in_page(row);
            match index {
                Some(index) => {
                    select_on_engine(core, prepared, session, &mut st, index, SelectKey::Digit)
                        .await
                }
                // The page has no such candidate: the digit is swallowed, composition unchanged.
                None => composing(&st),
            }
        }
        // Digits 6 to 9 select an appended picture candidate on page 0 when present; otherwise handed back to the application with digit 0.
        0x36..=0x39 => {
            let row = (vk - VK_DIGIT_1) as usize;
            if let Some(id) = super::images::picture_at_row(st, row) {
                return Ok(commit_picture_single(core, session, st, id).await);
            }
            Ok(unhandled(&st))
        }
        0x30 => Ok(unhandled(&st)),
        VK_UP => navigate(core, session, &mut st, Composition::move_up).await,
        VK_DOWN => navigate(core, session, &mut st, Composition::move_down).await,
        VK_PRIOR => navigate(core, session, &mut st, Composition::page_up).await,
        VK_NEXT => navigate(core, session, &mut st, Composition::page_down).await,
        _ => engine_key(core, session, &mut st, vk).await,
    }
}

/// Paging. Returns STALE_CANDIDATES when there is no composition.
pub(crate) async fn page(
    core: &Core,
    session: &Session,
    direction: PageDirection,
) -> Result<pb::CandidatePage, Failure> {
    let mut st = live(core, session).await?;
    reject_during_speech(&st)?;
    if direction == PageDirection::Unspecified {
        return Err(Failure::invalid_request("翻页方向未指定"));
    }
    if st.image_prefix.is_some() {
        return super::images::page_prefix(&mut st, direction);
    }
    if st.composition.is_none() {
        return Err(Failure::stale_candidates());
    }
    if multi_path(core, &st) {
        super::pinyin_multi::prepare(core, session, &mut st).await?;
    } else {
        prepare(core, session, &mut st).await?;
    }
    let comp = composition_mut(&mut st)?;
    match direction {
        PageDirection::Previous => comp.page_up(),
        _ => comp.page_down(),
    };
    Ok(comp.candidate_page())
}

/// Whether this key, paging, selection or reset takes the multi-backend path. During a composition, it looks at the path the composition started on (only multi-backend compositions have `st.multi`),
/// and does not change with backends registered later: a single-backend composition does not switch to the multi-backend path when a second backend comes online. With no composition, it looks at the current list.
pub(super) fn multi_path(core: &Core, st: &SessionState) -> bool {
    match st.composition {
        Some(_) => st.multi.is_some(),
        None => super::pinyin_multi::enabled(core),
    }
}

/// Selection by in-page index. When the snapshot is non-zero it must match the current snapshot.
pub(crate) async fn select(
    core: &Arc<Core>,
    session: &Arc<Session>,
    index_in_page: u32,
    snapshot: u64,
) -> Result<pb::PinyinResult, Failure> {
    let mut st = live(core, session).await?;
    reject_during_speech(&st)?;
    if st.image_prefix.is_some() {
        let mut result = super::images::select_prefix(&mut st, index_in_page, snapshot)?;
        result.composition_lost = take_notice(&mut st);
        return Ok(result);
    }
    let mut result = if multi_path(core, &st) {
        let result =
            super::pinyin_multi::select_locked(core, session, &mut st, index_in_page, snapshot).await?;
        super::pinyin_multi::schedule_deepen(core, session, &mut st);
        result
    } else {
        select_locked(core, session, &mut st, index_in_page, snapshot).await?
    };
    if result.page.is_some() && st.composition.is_some() {
        super::images::attach(core, &mut st);
        if let Some(comp) = st.composition.as_ref() {
            if !comp.images.is_empty() {
                result.page = Some(comp.candidate_page());
            }
        }
    }
    result.composition_lost = take_notice(&mut st);
    Ok(result)
}

/// Body of selection, executed under the session's state lock.
async fn select_locked(
    core: &Core,
    session: &Session,
    mut st: &mut SessionState,
    index_in_page: u32,
    snapshot: u64,
) -> Result<pb::PinyinResult, Failure> {
    let comp = composition(st)?;
    if snapshot != 0 && snapshot != comp.snapshot {
        return Err(Failure::stale_candidates());
    }
    if let Some(id) = super::images::picture_at_row(st, index_in_page as usize) {
        return Ok(commit_picture_single(core, session, st, id).await);
    }
    if index_in_page as usize >= PAGE_SIZE {
        return Err(Failure::invalid_candidate());
    }
    let index = comp
        .index_in_page(index_in_page as usize)
        .ok_or_else(Failure::invalid_candidate)?;
    let prepared = prepare(core, session, &mut st).await?;
    select_on_engine(core, prepared, session, &mut st, index, SelectKey::Digit).await
}

/// Reset: clear the composition. When the backend is unavailable the Gateway's composition is still cleared; the backend's reset is left for the next time it is used.
///
/// When `retract` is true (the frontend reports that the key after a commit is backspace, decision 0037) and there is no composition, the most recent lexicon learning is undone.
/// The receipt is consumed once taken: whether or not the undo succeeds, the same commit cannot be undone twice.
pub(crate) async fn reset(core: &Core, session: &Session, retract: bool) -> Result<(), Failure> {
    let mut st = live(core, session).await?;
    // The frontend reset it explicitly: it has already cleared the pre-edit and no longer needs the composition-lost notice.
    st.lost_notice = false;
    st.image_prefix = None;
    if retract && st.composition.is_none() {
        if let (Some(receipt), Some(lexicon)) = (st.last_write.take(), core.lexicon.as_ref()) {
            lexicon.rollback(&receipt);
        }
        // The input ended `Undone` (decision 0071): the taps see it, the decision log records one correction (decision 0049). The decision number is consumed when taken, regardless of whether there is a lexicon.
        let target = st.last_decision_seq.take();
        super::taps::emit(core, &super::taps::Edge::PinyinUndone { target });
    }
    if st.composition.is_none() && !st.needs_reset {
        return Ok(());
    }
    if multi_path(core, &st) {
        super::pinyin_multi::reset_locked(core, session, &mut st).await;
        return Ok(());
    }
    // Take the handle first: after clearing the composition we no longer know which backend it was on.
    let handle = pinyin_handle_for(core, &st);
    st.composition = None;
    st.needs_reset = true;
    if let Ok(handle) = handle {
        if engine_reset(&handle, &session.id).await.is_ok() {
            st.needs_reset = false;
        }
    }
    Ok(())
}

/// On session release, reset its composition in the backend. On failure the caller records it in orphans.
pub(crate) async fn release_engine(core: &Core, session_id: &str) -> Result<(), Failure> {
    let handle = pinyin_handle(core)?;
    engine_reset(&handle, session_id).await
}

/// Retry the orphans (pinyin reset and speech cancel) before each backend call. Done in recorded order; stops at the first failure,
/// the rest (including the failed one) are left for next time.
pub(crate) async fn retry_orphans(core: &Core) {
    let pending = core.take_orphans();
    if pending.is_empty() {
        return;
    }
    let mut kept: Vec<Orphan> = Vec::new();
    let mut stopped = false;
    for mut orphan in pending {
        if stopped {
            kept.push(orphan);
            continue;
        }
        if orphan.pinyin && super::pinyin_multi::enabled(core) {
            // Multi-backend: reset each backend in turn. Those not successful stay in the record, but do not block the other records
            // (a backend that stays offline should not make other sessions' cleanup queue up forever).
            super::pinyin_multi::retry_orphan(core, &mut orphan).await;
        } else if orphan.pinyin {
            let reset = match pinyin_handle(core) {
                Ok(handle) => engine_reset(&handle, &orphan.id).await.is_ok(),
                Err(_) => false,
            };
            if reset {
                orphan.pinyin = false;
            } else {
                stopped = true;
            }
        }
        if !stopped && orphan.speech {
            let done = if orphan.lanes.is_empty() {
                speech::cancel_on_engine(core, &orphan.id, None).await.is_ok()
            } else {
                super::speech_multi::cancel_orphan(core, &mut orphan).await
            };
            if done {
                orphan.speech = false;
            } else {
                stopped = true;
            }
        }
        if orphan.pinyin || orphan.speech {
            kept.push(orphan);
        }
    }
    core.requeue_orphans(kept);
}

// ---------------------------------------------------------------------------
// Backend calls
// ---------------------------------------------------------------------------

/// Get the pinyin backend handle. Obtained fresh on each call; not cached across state changes.
fn pinyin_handle(core: &Core) -> Result<BackendHandle, Failure> {
    core.gateway
        .backend_for(Capability::Pinyin)
        .map_err(|_| Failure::unavailable())
}

/// The backend used by the single-backend path. A composition in progress uses the backend it started on: after a second backend is registered and routing becomes multi-backend, the composition stays on its original backend
/// (decision 0035); with no composition, the current routing is used.
fn pinyin_handle_for(core: &Core, st: &SessionState) -> Result<BackendHandle, Failure> {
    let handle = match st.composition.as_ref().and_then(|comp| comp.link) {
        Some(held) => core.gateway.backend_at(held, Capability::Pinyin),
        None => core.gateway.backend_for(Capability::Pinyin),
    };
    handle.map_err(|_| Failure::unavailable())
}

/// Preparation before a call: retry orphans first, confirm pinyin is available, and reset the session's own composition first if needed.
///
/// If any step fails, the composition is discarded (subsequent keys are handed back to the application by the frontend).
async fn prepare(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
) -> Result<BackendHandle, Failure> {
    retry_orphans(core).await;
    let handle = match pinyin_handle_for(core, st) {
        Ok(handle) => handle,
        Err(failure) => return Err(fail(st, failure)),
    };
    // Retrying orphans may have waited on the backend, and the connection may have changed generation: the composition does not belong to the new connection, so discard it and tell the frontend.
    if sync_link(st, Some(handle.link())) {
        return Err(Failure::unavailable());
    }
    if st.needs_reset {
        if let Err(failure) = engine_reset(&handle, &session.id).await {
            return Err(fail(st, failure));
        }
        st.needs_reset = false;
    }
    Ok(handle)
}

async fn engine_key(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    vk: u32,
) -> Result<pb::PinyinResult, Failure> {
    let handle = prepare(core, session, st).await?;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinKeyRequest {
        session_id: session.id.clone(),
        key: Some(eng::KeyEvent {
            virtual_key: vk,
            modifiers: None,
        }),
        candidate_page_size: PAGE_SIZE as u32,
        more_keys: Vec::new(),
    };
    // Record needs_reset before the await: if the frontend cancels the request before the backend answers (future dropped),
    // the backend may already have started a composition; keeping needs_reset=true lets the next call or session release clean it up in the engine.
    let prev_needs_reset = st.needs_reset;
    st.needs_reset = true;
    let reply = match handle.call_units(1, client.pinyin_key(request)).await {
        Ok(reply) => reply.into_inner(),
        Err(err) => return Err(fail(st, call_failure(err))),
    };
    if !still_linked(core, link) {
        return Err(fail(st, Failure::unavailable()));
    }
    match reply.outcome {
        Some(pinyin_key_response::Outcome::Result(result)) => apply_engine_result(st, result, link),
        Some(pinyin_key_response::Outcome::Error(error)) => Err(fail_with_prev_reset(
            st,
            prev_needs_reset,
            engine_failure(error.code),
        )),
        None => Err(fail(st, Failure::internal("后端没有返回结果"))),
    }
}

/// Select on the engine (space, digit key or PinyinSelect); `index` is the full-table index.
async fn select_on_engine(
    core: &Core,
    handle: BackendHandle,
    session: &Session,
    st: &mut SessionState,
    index: usize,
    select_key: SelectKey,
) -> Result<pb::PinyinResult, Failure> {
    // Decision event export (decision 0049): take a snapshot before selection and record one after the commit succeeds. Space, Enter and digit selection all pass through here.
    let engine = core.gateway.engine_list(crate::Capability::Pinyin).into_iter().next().unwrap_or_default();
    let snapshot = st.composition.as_ref().and_then(|comp| {
        super::decision_log::PinyinSnapshot::single(
            core,
            st,
            &super::pinyin_multi::letters(&comp.preedit),
            &comp.texts,
            index,
            &engine,
        )
    });
    let result = select_on_engine_inner(core, handle, session, st, index, select_key).await?;
    if let Some(snapshot) = snapshot {
        st.last_decision_seq = super::taps::emit_pinyin_chosen(core, &snapshot, &result);
    }
    Ok(result)
}

async fn select_on_engine_inner(
    core: &Core,
    handle: BackendHandle,
    session: &Session,
    st: &mut SessionState,
    index: usize,
    select_key: SelectKey,
) -> Result<pb::PinyinResult, Failure> {
    let snapshot = composition(st)?.snapshot;
    let link = handle.link();
    let mut client = handle.client();
    let request = eng::PinyinSelectRequest {
        session_id: session.id.clone(),
        snapshot,
        index: index as u32,
        select_key: select_key as i32,
    };
    // Same as engine_key: record needs_reset first, so that if the client cancels midway, an orphaned composition in the engine can still be released.
    let prev_needs_reset = st.needs_reset;
    st.needs_reset = true;
    let reply = match handle.call(client.pinyin_select(request)).await {
        Ok(reply) => reply.into_inner(),
        Err(err) => return Err(fail(st, call_failure(err))),
    };
    if !still_linked(core, link) {
        return Err(fail(st, Failure::unavailable()));
    }
    match reply.outcome {
        Some(pinyin_select_response::Outcome::Result(result)) => {
            apply_engine_result(st, result, link)
        }
        Some(pinyin_select_response::Outcome::Error(error)) => Err(fail_with_prev_reset(
            st,
            prev_needs_reset,
            engine_failure(error.code),
        )),
        None => Err(fail(st, Failure::internal("后端没有返回结果"))),
    }
}

/// Send PinyinReset to the engine.
async fn engine_reset(handle: &BackendHandle, session_id: &str) -> Result<(), Failure> {
    let mut client = handle.client();
    let request = eng::PinyinResetRequest {
        session_id: session_id.to_string(),
    };
    let reply = handle
        .call(client.pinyin_reset(request))
        .await
        .map_err(call_failure)?
        .into_inner();
    match reply.outcome {
        Some(pinyin_reset_response::Outcome::Result(_)) => Ok(()),
        Some(pinyin_reset_response::Outcome::Error(error)) => Err(engine_failure(error.code)),
        None => Err(Failure::internal("后端没有返回结果")),
    }
}

/// Only moves the highlight or pages within the composition; does not call the engine. It still checks that the backend is available, to keep the rule "pinyin is available while a composition exists".
async fn navigate(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    step: fn(&mut Composition) -> bool,
) -> Result<pb::PinyinResult, Failure> {
    prepare(core, session, st).await?;
    let comp = composition_mut(st)?;
    step(comp);
    composing(st)
}

// ---------------------------------------------------------------------------
// Engine result to client result
// ---------------------------------------------------------------------------

/// Write the engine's result into the session state, and return the result to the frontend.
fn apply_engine_result(
    st: &mut SessionState,
    result: eng::PinyinResult,
    link: Link,
) -> Result<pb::PinyinResult, Failure> {
    let code = eng::PinyinCode::try_from(result.code).unwrap_or(eng::PinyinCode::Unspecified);
    let mut commit_text = String::new();
    match code {
        eng::PinyinCode::Composing | eng::PinyinCode::Committed => {
            if code == eng::PinyinCode::Committed {
                commit_text = result.commit_text.clone();
            }
            if result.preedit.is_empty() {
                st.composition = None;
            } else {
                let Some(list) = result.candidates else {
                    return Err(fail(st, Failure::internal("后端有预编辑却没有候选")));
                };
                if list.page_size as usize != PAGE_SIZE {
                    return Err(fail(
                        st,
                        Failure::internal("后端的候选页大小与 Gateway 不一致"),
                    ));
                }
                st.composition = Some(Composition {
                    snapshot: list.snapshot,
                    preedit: result.preedit,
                    cursor: result.cursor,
                    texts: list.texts,
                    highlight: 0,
                    link: Some(link),
                    note: None,
                    earlier: Vec::new(),
                    images: Vec::new(),
                });
            }
        }
        eng::PinyinCode::Cancelled => st.composition = None,
        eng::PinyinCode::Unhandled => {}
        eng::PinyinCode::Unspecified => {
            return Err(fail(st, Failure::internal("后端返回了未指定的拼音结果")));
        }
    }
    st.needs_reset = false;
    let outcome = match code {
        eng::PinyinCode::Composing => PinyinOutcome::Composing,
        eng::PinyinCode::Committed => PinyinOutcome::Committed,
        eng::PinyinCode::Cancelled => PinyinOutcome::Cancelled,
        _ => PinyinOutcome::Unhandled,
    };
    Ok(result_of(outcome, commit_text, st.composition.as_ref()))
}

pub(super) fn result_of(
    code: PinyinOutcome,
    commit_text: String,
    comp: Option<&Composition>,
) -> pb::PinyinResult {
    match comp {
        Some(comp) => pb::PinyinResult {
            code: code as i32,
            commit_text,
            preedit: comp.preedit.clone(),
            cursor: comp.cursor,
            page: Some(comp.candidate_page()),
            composition_lost: false,
            commit_image: String::new(),
        },
        None => pb::PinyinResult {
            code: code as i32,
            commit_text,
            preedit: String::new(),
            cursor: 0,
            page: None,
            composition_lost: false,
            commit_image: String::new(),
        },
    }
}

pub(super) fn unhandled(st: &SessionState) -> pb::PinyinResult {
    result_of(
        PinyinOutcome::Unhandled,
        String::new(),
        st.composition.as_ref(),
    )
}

/// Commits an appended picture candidate on the single-backend path and clears/resets the engine composition (decision 0067 item 9: no ledger or learning).
async fn commit_picture_single(
    core: &Core,
    session: &Session,
    st: &mut SessionState,
    id: String,
) -> pb::PinyinResult {
    let handle = pinyin_handle_for(core, st);
    st.composition = None;
    st.needs_reset = true;
    if let Ok(handle) = handle {
        if engine_reset(&handle, &session.id).await.is_ok() {
            st.needs_reset = false;
        }
    }
    super::images::committed(id)
}

pub(super) fn composing(st: &SessionState) -> Result<pb::PinyinResult, Failure> {
    Ok(result_of(
        PinyinOutcome::Composing,
        String::new(),
        Some(composition(st)?),
    ))
}

// ---------------------------------------------------------------------------
// Error mapping and session state
// ---------------------------------------------------------------------------

/// Engine business error to client error. The engine's explanation text is not forwarded.
fn engine_failure(code: i32) -> Failure {
    match ErrorCode::try_from(code).unwrap_or(ErrorCode::Unspecified) {
        ErrorCode::InvalidRequest | ErrorCode::InvalidKey => {
            Failure::invalid_request("后端拒绝了请求参数")
        }
        ErrorCode::EngineUnavailable => Failure::unavailable(),
        ErrorCode::EngineHeldByPinyin | ErrorCode::EngineHeldBySpeech => {
            Failure::new(ClientErrorCode::EngineBusy, "引擎正被另一个会话占用", true)
        }
        ErrorCode::SessionSpeechInProgress => Failure::new(
            ClientErrorCode::SpeechInProgress,
            "同一会话的语音尚未结束",
            true,
        ),
        ErrorCode::InvalidCandidate => Failure::new(
            ClientErrorCode::InvalidCandidate,
            "候选下标与后端不一致",
            true,
        ),
        ErrorCode::StaleSnapshot => {
            Failure::new(ClientErrorCode::StaleCandidates, "候选快照已过期", true)
        }
        _ => Failure::internal("后端返回了无法解释的结果"),
    }
}

/// Transport failure (timeout, disconnect, connection broken, or the backend returned a gRPC error) to capability unavailable.
fn call_failure(_: CallError) -> Failure {
    Failure::unavailable()
}

/// Failure handling: a failure that invalidates the composition discards it and marks reset as needed.
fn fail(st: &mut SessionState, failure: Failure) -> Failure {
    if failure.invalidates {
        discard(st);
    }
    failure
}

/// In a call that has already set `needs_reset`, if a business error does not invalidate the composition (for example a bad parameter), restore the `needs_reset` from before the call.
fn fail_with_prev_reset(
    st: &mut SessionState,
    prev_needs_reset: bool,
    failure: Failure,
) -> Failure {
    if failure.invalidates {
        discard(st);
    } else {
        st.needs_reset = prev_needs_reset;
    }
    failure
}

/// Discard the composition. The backend may still hold it, so mark reset as needed; when the composition is actually discarded, record a pending notice for the frontend.
pub(super) fn discard(st: &mut SessionState) {
    if st.composition.take().is_some() {
        st.lost_notice = true;
    }
    st.multi = None;
    st.needs_reset = true;
}

/// The connection the session's pinyin composition currently belongs to, used by `sync_link`. A composition in progress looks at its own backend: after a single-backend composition started, a second backend was registered
/// and routing became multi-backend; the composition continues on its original backend and must not be discarded because of that (decision 0035). With no composition, the current routing is used.
pub(crate) fn current_link(core: &Core, st: &SessionState) -> Option<Link> {
    match st.composition.as_ref().and_then(|comp| comp.link) {
        Some(link) => core.gateway.current_link_of(link),
        None => core.gateway.link_for(Capability::Pinyin),
    }
}

/// Discard the composition when the connection it belongs to is not `current`: the connection disconnected, changed generation, or capability is unavailable (`current` is `None`).
/// Returns whether the composition was discarded. With no composition, does nothing.
///
/// Both the event stream and every RPC call this, so composition loss does not depend on the frontend's next call.
pub(crate) fn sync_link(st: &mut SessionState, current: Option<Link>) -> bool {
    let moved = matches!(
        &st.composition,
        Some(comp) if comp.link.is_some_and(|link| Some(link) != current)
    );
    if moved {
        discard(st);
    }
    moved
}

/// Take and clear the pending composition-lost notice.
pub(crate) fn take_notice(st: &mut SessionState) -> bool {
    std::mem::take(&mut st.lost_notice)
}

/// Obtain the session's state lock. Returns UNKNOWN_SESSION if the session has been released.
///
/// Clean the input context the frontend sent into the context used for this composition (decision 0022). When closed (`context_rerank = false`), absent, empty, or from a sensitive input field,
/// there is no context. Nothing is logged here: context content is private and the count has no diagnostic value.
fn bind_context(core: &Core, raw: Option<pb::InputContext>) -> Option<super::context::Context> {
    let section = &core.gateway.config().gateway;
    // Decision 0072: the `pinyin-context-rerank` file wins over `context_rerank` of gateway.toml; the choice is made here, when the composition starts.
    if !section.pinyin_context_rerank_now() {
        return None;
    }
    let profiles = super::context::profile_dir(section.context_dir.as_deref());
    super::context::Context::from_proto(raw?, profiles.as_deref())
}

/// After obtaining it, if pinyin is currently available, first make a probe over the current connection (see [`confirm_transport`]), then compare with the current pinyin connection,
/// and discard the composition if it no longer belongs to the current connection.
pub(crate) async fn live<'a>(
    core: &Core,
    session: &'a Session,
) -> Result<MutexGuard<'a, SessionState>, Failure> {
    let mut st = session.state.lock().await;
    if st.closed {
        return Err(Failure::unknown_session());
    }
    if core.gateway.link_for(Capability::Pinyin).is_some() {
        confirm_transport(core).await;
    }
    let current = current_link(core, &st);
    sync_link(&mut st, current);
    // Before a pinyin call, first finish any pending speech cancel (left over from a failed cancel at wrap-up or release), without waiting for the backend to reconnect.
    speech::settle(core, &mut st, &session.id).await;
    Ok(st)
}

/// Make one health probe (GetHealth) over the current pinyin connection; the call has a timeout cap. The result is unused: its purpose is to let the transport connection
/// finish rebuilding before the composition is read (if the backend restarted between two calls, tonic transparently reconnects here and the backend generation goes up by one).
/// If the probe fails, the handle's `call` has already marked pinyin unavailable, and the following `sync_link` discards the composition.
async fn confirm_transport(core: &Core) {
    let Ok(handle) = pinyin_handle(core) else {
        return;
    };
    let mut client = handle.client();
    let _ = handle
        .call(client.get_health(eng::GetHealthRequest {}))
        .await;
}

/// After the engine replies: pinyin's connection is still the one obtained before the call. If not, the reply cannot be determined to come from the composition's connection,
/// so the caller treats it as a transport failure (discard the composition, do not record the result).
fn still_linked(core: &Core, link: Link) -> bool {
    // Checks this lane's own backend, not pinyin's routing: after a second backend is registered, routing becomes multi-backend, and a single-backend composition stays on its original backend.
    core.gateway.current_link_of(link) == Some(link)
}

/// While a speech segment is in progress, pinyin keys, paging and selection are rejected: returns SPEECH_IN_PROGRESS; neither the composition nor the engine changes.
pub(super) fn reject_during_speech(st: &SessionState) -> Result<(), Failure> {
    if st.speech.is_some() {
        return Err(Failure::speech_in_progress());
    }
    Ok(())
}

pub(super) fn composition(st: &SessionState) -> Result<&Composition, Failure> {
    st.composition
        .as_ref()
        .ok_or_else(Failure::stale_candidates)
}

pub(super) fn composition_mut(st: &mut SessionState) -> Result<&mut Composition, Failure> {
    st.composition
        .as_mut()
        .ok_or_else(Failure::stale_candidates)
}
