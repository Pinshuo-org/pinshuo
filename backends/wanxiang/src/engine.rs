//! Session state for the protocol layer: the mapping from `session_id` to input-method sessions, candidate snapshots, and translation of IME state into protocol result codes.
//!
//! Differences from the other backends (all declared here and covered by tests):
//! - Not exclusive (does not declare the exclusive feature): IME sessions are independent, and several `session_id`s can compose at the same time.
//! - Partial selection is committed on the spot, as the protocol requires. librime itself keeps the chosen candidate in the composition (the preedit becomes "chosen text plus remaining pinyin", and backspace can undo it),
//!   so here the chosen text is taken out as `commit_text`, and the remaining pinyin is replayed into a clean composition; `PinyinSelect` returns
//!   COMMITTED plus the remaining preedit and new candidates, consistent with the protocol and the other backends (the multi-pinyin backends' Gateway relies on this too; see decision 0009).
//!   Cost: candidates for the remaining pinyin no longer carry the context of the chosen text (librime's sentence-level association stops working after a partial selection), and backspace cannot undo the selection.
//! - The preedit contains only pinyin letters and apostrophes: the spaces librime inserts between syllables are replaced with apostrophes (`ni hao` becomes `ni'hao`), matching the Doubao backend,
//!   the Gateway compares by letters only and replays only letters and apostrophes. `cursor` is a UTF-8 byte offset.
//! - Candidate snapshot numbers increase globally. Each time candidates are returned, a new snapshot is issued, and the old one becomes invalid.
//!
//! Privacy: pinyin, preedit, candidates and committed text are not written to logs; error messages also use fixed text only.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use pinshuo_proto::engine::{
    CandidateList, EngineError, ErrorCode, GetCapabilitiesResponse, GetHealthResponse,
    HealthReason, HealthState, KeyEvent, PinyinCode, PinyinResult, SelectKey,
};
use pinshuo_proto::{feature, label, Capability};

/// Pinyin priority (`param.pinshuo.dev/*-priority`): lower numbers come first. The Gateway sorts the engine list by it when auto-registering (decision 0029).
/// Ranks of all backends: pinyin doubao 10, wanxiang 20, sogou 30, xunfei 40, qqpinyin 50, baidu 60, wetype 70;
/// voice: online recognizers first (doubao 10, sogou 20, azure 30, xunfei 40), local models after (sensevoice 50, funasr 60, qwen 70). Gaps are left so new backends can be inserted in between.
/// The same program can run several Rime scheme instances (Wanxiang, Rime Ice, Rime Frost, ...). Each instance gives its own rank with `--pinyin-priority`; this is the default (Wanxiang).
pub const DEFAULT_PINYIN_PRIORITY: u32 = 20;

use crate::ime::{Ime, ImeContext};
use crate::keymap;

/// Default candidate page size (protocol: 0 means the default, 5).
pub const DEFAULT_PAGE_SIZE: u32 = 5;
/// Upper bound on IME sessions kept at once. When it is reached, the least recently used session that is not composing is evicted.
/// The protocol has no call that closes a session, so idle ones stay until this bound; every live session makes each key slower
/// (the Lua scripts keep state per session).
const MAX_SESSIONS: usize = 8;

/// A business rejection: an error code plus fixed explanatory text. The text never contains user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejection {
    pub code: ErrorCode,
    pub message: &'static str,
}

impl Rejection {
    const fn new(code: ErrorCode, message: &'static str) -> Self {
        Self { code, message }
    }
}

impl From<Rejection> for EngineError {
    fn from(r: Rejection) -> Self {
        EngineError {
            code: r.code as i32,
            message: r.message.to_string(),
        }
    }
}

/// How the composition that is left after a partial selection is rebuilt (see `pinyin_select`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReplayMode {
    /// The keys are letters (full pinyin): the remaining pinyin is typed again, letter by letter. This is the behaviour before double pinyin was added.
    #[default]
    Letters,
    /// The keys are not letters (double pinyin): the remaining keys are typed again from librime's raw input, after the keys the chosen text used.
    Keystrokes,
}

impl ReplayMode {
    /// Double-pinyin schemes are named `double_pinyin*` in Rime's data (for example `double_pinyin_flypy`). Every other scheme types its letters.
    pub fn for_schema(schema: &str) -> Self {
        if schema.starts_with("double_pinyin") {
            Self::Keystrokes
        } else {
            Self::Letters
        }
    }
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Maximum number of pages to read deep (decision 0018); 0 means the deep-read capability is not declared, and keys return all candidates.
    /// When greater than 0, keys and selections return only the first page; deeper candidates are read via `pinyin_candidates` (librime runs in-process, so reading deeper only fetches a few more items).
    pub candidate_depth_pages: u32,
    /// Engine identifier, written into the capability declaration, e.g. `wanxiang`.
    pub engine_id: String,
    /// Pinyin priority, written into the capability declaration as `param.pinshuo.dev/pinyin-priority`; lower numbers come first (decision 0029).
    pub pinyin_priority: u32,
    /// How the remainder of a partial selection is rebuilt. Set from the scheme with `ReplayMode::for_schema`.
    pub replay: ReplayMode,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            candidate_depth_pages: 0,
            engine_id: "wanxiang".to_string(),
            pinyin_priority: DEFAULT_PINYIN_PRIORITY,
            replay: ReplayMode::Letters,
        }
    }
}

/// Backend health state. `detail` is a fixed explanation for people and contains no user input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// Starting (initializing, deploying the scheme).
    Starting,
    Ready,
    /// Startup failed.
    Failed(String),
    /// Missing dependency: no librime, or the Wanxiang scheme file was not found.
    DependencyMissing(String),
}

struct Sess {
    ime_id: u64,
    /// Snapshot number of the most recent candidates returned to the caller. 0 means no valid snapshot.
    snapshot: u64,
    /// Number of candidates in that snapshot.
    candidates: usize,
    composing: bool,
    /// `State::clock` at the last key this session received.
    used: u64,
    /// Preedit (as-is), candidates and page size most recently returned to the caller; when reading deep, checks that it is "the same table, only appended to".
    /// `candidates` is still the full-table count in the engine; selection indices are counted against the full table.
    preedit: String,
    sent: Vec<String>,
    page_size: u32,
}

struct State {
    sessions: HashMap<String, Sess>,
    /// Counts key presses, to order sessions by last use.
    clock: u64,
}

pub struct Engine {
    config: EngineConfig,
    ime: Mutex<Option<Arc<dyn Ime>>>,
    health: Mutex<Health>,
    /// Information about the IME software, read once when the IME is attached.
    software: Mutex<crate::software::SoftwareInfo>,
    state: Mutex<State>,
    next_snapshot: AtomicU64,
    /// Reads this container's resource usage for the health check (decision 0026).
    resources: pinshuo_resources::ResourceReader,
}

impl Engine {
    /// Creates an engine. The IME is not attached yet, so health is "starting" and pinyin requests return ENGINE_UNAVAILABLE.
    pub fn new(config: EngineConfig) -> Self {
        Self {
            config,
            ime: Mutex::new(None),
            health: Mutex::new(Health::Starting),
            software: Mutex::new(crate::software::SoftwareInfo::default()),
            state: Mutex::new(State {
                sessions: HashMap::new(),
                clock: 0,
            }),
            next_snapshot: AtomicU64::new(1),
            resources: pinshuo_resources::ResourceReader::from_env(),
        }
    }

    /// Attaches an already started IME; the state becomes ready.
    pub fn attach(&self, ime: Arc<dyn Ime>) {
        *lock(&self.software) = ime.software_info();
        *lock(&self.ime) = Some(ime);
        *lock(&self.health) = Health::Ready;
    }

    pub fn set_health(&self, health: Health) {
        *lock(&self.health) = health;
    }

    pub fn health_state(&self) -> Health {
        lock(&self.health).clone()
    }

    pub fn capabilities(&self) -> GetCapabilitiesResponse {
        let caps = GetCapabilitiesResponse::new(self.config.engine_id.clone())
            .with_engine_version(env!("CARGO_PKG_VERSION"))
            .with_label(label::KIND, "ime")
            .with_capability(Capability::Pinyin)
            .with_priority(Capability::Pinyin, self.config.pinyin_priority)
            .with_feature_if(self.config.candidate_depth_pages > 0, feature::CANDIDATE_DEPTH)
            .with_feature(feature::RESOURCE_USAGE);
        // IME software version: absent while the IME is not yet attached (starting); available from the next declaration read after attaching.
        lock(&self.software).apply(caps)
    }

    pub fn health(&self) -> GetHealthResponse {
        let (state, reason, detail) = match self.health_state() {
            Health::Starting => (
                HealthState::Unavailable,
                HealthReason::Starting,
                "Wanxiang scheme is being deployed".to_string(),
            ),
            Health::Ready => (HealthState::Ready, HealthReason::None, String::new()),
            Health::Failed(detail) => (HealthState::Unavailable, HealthReason::Failed, detail),
            Health::DependencyMissing(detail) => (
                HealthState::Unavailable,
                HealthReason::DependencyMissing,
                detail,
            ),
        };
        GetHealthResponse {
            state: state as i32,
            reason: reason as i32,
            detail,
            resources: Some(self.resources.read()),
        }
    }

    /// Returns the IME only when ready; otherwise ENGINE_UNAVAILABLE.
    fn ready(&self) -> Result<Arc<dyn Ime>, Rejection> {
        if self.health_state() != Health::Ready {
            return Err(Rejection::new(
                ErrorCode::EngineUnavailable,
                "Wanxiang engine is not ready",
            ));
        }
        lock(&self.ime)
            .clone()
            .ok_or(Rejection::new(ErrorCode::EngineUnavailable, "Wanxiang engine is not ready"))
    }

    // -----------------------------------------------------------------------
    // Pinyin
    // -----------------------------------------------------------------------

    /// Key press. When not composing, only letters can start a composition; other keys are returned to the frontend.
    pub fn pinyin_key(
        &self,
        session_id: &str,
        key: Option<&KeyEvent>,
        page_size: u32,
    ) -> Result<PinyinResult, Rejection> {
        let ime = self.ready()?;
        require_session(session_id)?;
        let key = key.ok_or(Rejection::new(ErrorCode::InvalidRequest, "missing key"))?;
        if !(1..=254).contains(&key.virtual_key) {
            return Err(Rejection::new(
                ErrorCode::InvalidKey,
                "virtual_key is not in 1 to 254",
            ));
        }
        let page_size = effective_page_size(page_size)?;

        let modifiers = key.modifiers.unwrap_or_default();
        if modifiers.control || modifiers.alt || modifiers.meta {
            return Ok(unhandled());
        }
        let Some((code, mask)) = keymap::rime_key(key.virtual_key, modifiers.shift) else {
            return Ok(unhandled());
        };

        let mut st = lock(&self.state);
        let was_composing = st.sessions.get(session_id).is_some_and(|s| s.composing);
        if !was_composing && !keymap::starts_composition(key.virtual_key) {
            return Ok(unhandled());
        }
        let ime_id = self.ensure_session(&mut st, ime.as_ref(), session_id)?;

        let handled = ime.process_key(ime_id, code, mask);
        let commit = ime.take_commit(ime_id);
        let context = ime.context(ime_id).filter(|c| c.composing);
        let sess = st.sessions.get_mut(session_id).expect("session was just confirmed to exist");
        Ok(self.outcome(sess, was_composing, handled, commit, context, page_size))
    }

    /// Selects a candidate. `index` is the position in the snapshot (starting at 0), independent of pages.
    pub fn pinyin_select(
        &self,
        session_id: &str,
        snapshot: u64,
        index: u32,
        select_key: i32,
    ) -> Result<PinyinResult, Rejection> {
        let ime = self.ready()?;
        require_session(session_id)?;
        if select_key != SelectKey::Space as i32 && select_key != SelectKey::Digit as i32 {
            return Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "select_key is unset or has an invalid value",
            ));
        }

        let mut st = lock(&self.state);
        let sess = match st.sessions.get_mut(session_id) {
            Some(s) if s.composing && s.snapshot != 0 => s,
            _ => {
                return Err(Rejection::new(
                    ErrorCode::StaleSnapshot,
                    "snapshot does not belong to this session, or the composition has ended",
                ))
            }
        };
        if sess.snapshot != snapshot {
            return Err(Rejection::new(ErrorCode::StaleSnapshot, "snapshot has been replaced"));
        }
        if index as usize >= sess.candidates {
            return Err(Rejection::new(
                ErrorCode::InvalidCandidate,
                "index is out of the candidate range",
            ));
        }
        if !ime.select(sess.ime_id, index as usize) {
            return Err(Rejection::new(
                ErrorCode::InvalidCandidate,
                "the engine does not accept this candidate",
            ));
        }
        let mut commit = ime.take_commit(sess.ime_id);
        let mut context = ime.context(sess.ime_id).filter(|c| c.composing);
        // librime's partial selection does not commit; the chosen text stays at the start of the preedit. Take it out and commit it on the spot, and replay the remaining pinyin into a clean composition.
        if commit.is_none() {
            if let Some(ctx) = context.as_ref().filter(|c| c.sel_start > 0) {
                let (confirmed, rest) = split_confirmed(ctx);
                match self.config.replay {
                    ReplayMode::Letters => {
                        ime.clear(sess.ime_id);
                        for ch in rest.chars() {
                            ime.process_key(sess.ime_id, ch as u32, 0);
                        }
                    }
                    ReplayMode::Keystrokes => {
                        if !replay_keystrokes(ime.as_ref(), sess.ime_id, &sess.preedit, &rest) {
                            // The remainder cannot be rebuilt: it is dropped, and the chosen text is still committed. Fixed text only, no user input.
                            ime.clear(sess.ime_id);
                            eprintln!("pinshuo-backend-wanxiang: the pinyin left after a partial selection could not be rebuilt from the keys; it was dropped");
                        }
                    }
                }
                // Replay should not produce a commit; if it does, discard it so it is not mistaken for this call's result next time.
                let _ = ime.take_commit(sess.ime_id);
                commit = Some(confirmed);
                context = ime.context(sess.ime_id).filter(|c| c.composing);
            }
        }
        Ok(self.outcome(sess, true, true, commit, context, DEFAULT_PAGE_SIZE))
    }

    pub fn supports_candidate_depth(&self) -> bool {
        self.config.candidate_depth_pages > 0
    }

    /// Deep read (decision 0018): read-only. The snapshot must be the session's current one; librime's candidate table must be unchanged (the preedit matches, and what was returned before is its prefix),
    /// only then are the first `pages` pages returned (not exceeding `candidate_depth_pages`); otherwise the composition is treated as changed and STALE_SNAPSHOT is returned.
    pub fn pinyin_candidates(
        &self,
        session_id: &str,
        snapshot: u64,
        pages: u32,
    ) -> Result<CandidateList, Rejection> {
        let ime = self.ready()?;
        require_session(session_id)?;
        let stale = Rejection::new(
            ErrorCode::StaleSnapshot,
            "snapshot does not belong to this session, has been replaced, or the composition has ended",
        );
        let mut st = lock(&self.state);
        let Some(sess) = st
            .sessions
            .get_mut(session_id)
            .filter(|s| s.composing && s.snapshot != 0 && s.snapshot == snapshot)
        else {
            return Err(stale);
        };
        let Some(ctx) = ime.context(sess.ime_id).filter(|c| c.composing) else {
            return Err(stale);
        };
        if ctx.preedit != sess.preedit || !ctx.candidates.starts_with(&sess.sent) {
            return Err(stale);
        }
        let cap = self.config.candidate_depth_pages.max(1);
        let pages = if pages == 0 { cap } else { pages.min(cap) };
        // Not fewer than already returned: the earlier part must match exactly what was returned before.
        let take = (pages as usize * sess.page_size as usize).max(sess.sent.len());
        let texts: Vec<String> = ctx.candidates.into_iter().take(take).collect();
        sess.sent = texts.clone();
        let consumed_lens = consumed_lens(&ctx.preedit.replace(' ', "'"), &texts);
        Ok(CandidateList {
            snapshot,
            texts,
            page_size: sess.page_size,
            consumed_lens,
        })
    }

    /// Reset: clears this session's composition; its candidate snapshot becomes invalid. Other sessions are unaffected.
    pub fn pinyin_reset(&self, session_id: &str) -> Result<(), Rejection> {
        require_session(session_id)?;
        let mut st = lock(&self.state);
        let Some(sess) = st.sessions.get_mut(session_id) else {
            return Ok(());
        };
        if let Some(ime) = lock(&self.ime).clone() {
            ime.clear(sess.ime_id);
        }
        sess.composing = false;
        sess.snapshot = 0;
        sess.candidates = 0;
        Ok(())
    }

    /// Fetches (or creates) the IME session for this `session_id`, evicting one idle session when `MAX_SESSIONS` is reached.
    fn ensure_session(
        &self,
        st: &mut MutexGuard<'_, State>,
        ime: &dyn Ime,
        session_id: &str,
    ) -> Result<u64, Rejection> {
        st.clock += 1;
        let now = st.clock;
        if let Some(s) = st.sessions.get_mut(session_id) {
            s.used = now;
            return Ok(s.ime_id);
        }
        if st.sessions.len() >= MAX_SESSIONS {
            let oldest = st
                .sessions
                .iter()
                .filter(|(_, s)| !s.composing)
                .min_by_key(|(_, s)| s.used)
                .map(|(k, _)| k.clone());
            if let Some(s) = oldest.and_then(|key| st.sessions.remove(&key)) {
                ime.destroy_session(s.ime_id);
            }
        }
        let ime_id = ime.create_session().ok_or(Rejection::new(
            ErrorCode::EngineUnavailable,
            "cannot create an input-method session",
        ))?;
        st.sessions.insert(
            session_id.to_string(),
            Sess {
                ime_id,
                snapshot: 0,
                candidates: 0,
                composing: false,
                used: now,
                preedit: String::new(),
                sent: Vec::new(),
                page_size: DEFAULT_PAGE_SIZE,
            },
        );
        Ok(ime_id)
    }

    /// Translates the IME state after a key press or selection into a protocol result, and updates the session record.
    fn outcome(
        &self,
        sess: &mut Sess,
        was_composing: bool,
        handled: bool,
        commit: Option<String>,
        context: Option<ImeContext>,
        page_size: u32,
    ) -> PinyinResult {
        match (commit, context) {
            // There is committed text. If the composition is still active (something remains after the commit), include the remaining preedit and new candidates.
            (Some(text), context) => {
                sess.composing = context.is_some();
                let mut result = match context {
                    Some(ctx) => self.composing_result(sess, ctx, page_size),
                    None => {
                        sess.snapshot = 0;
                        sess.candidates = 0;
                        PinyinResult::default()
                    }
                };
                result.code = PinyinCode::Committed as i32;
                result.commit_text = text;
                result
            }
            // The composition is still active. The engine did not handle this key and the composition was already there: return it to the frontend; the composition and snapshot are unchanged.
            (None, Some(ctx)) => {
                if !handled && was_composing {
                    return unhandled();
                }
                sess.composing = true;
                self.composing_result(sess, ctx, page_size)
            }
            // The composition is gone and there is no committed text: cancelled (backspace emptied it, or Esc). If there was no composition to begin with, the key was not handled.
            (None, None) => {
                sess.composing = false;
                sess.snapshot = 0;
                sess.candidates = 0;
                if was_composing {
                    PinyinResult {
                        code: PinyinCode::Cancelled as i32,
                        ..Default::default()
                    }
                } else {
                    unhandled()
                }
            }
        }
    }

    /// Result while composing: assigns a new snapshot and records the candidate count.
    fn composing_result(&self, sess: &mut Sess, ctx: ImeContext, page_size: u32) -> PinyinResult {
        let snapshot = self.next_snapshot.fetch_add(1, Ordering::SeqCst);
        sess.snapshot = snapshot;
        sess.candidates = ctx.candidates.len();
        // Deep read on: only the first page is included; deeper ones are read via `pinyin_candidates`. Off: the full table is included.
        let texts: Vec<String> = if self.config.candidate_depth_pages > 0 {
            ctx.candidates.iter().take(page_size as usize).cloned().collect()
        } else {
            ctx.candidates
        };
        sess.preedit = ctx.preedit.clone();
        sess.sent = texts.clone();
        sess.page_size = page_size;
        let preedit = ctx.preedit.replace(' ', "'");
        let consumed_lens = consumed_lens(&preedit, &texts);
        PinyinResult {
            code: PinyinCode::Composing as i32,
            commit_text: String::new(),
            // librime inserts spaces between syllables; the protocol preedit has only letters and apostrophes, so they are replaced with apostrophes (same byte width, cursor unchanged).
            preedit,
            cursor: ctx.cursor,
            candidates: Some(CandidateList {
                snapshot,
                texts,
                page_size,
                // Inferred where it is sure (see `consumed_lens`); empty = every candidate consumes the whole preedit (protocol convention).
                // On partial selection Wanxiang replays the remaining pinyin itself, so the Gateway does not need to align it.
                consumed_lens,
            }),
        }
    }
}

/// Letters (bytes of the apostrophe-separated preedit) each candidate consumes when selected (protocol `CandidateList.consumed_lens`, decision 0009).
///
/// librime does not report how much of the input a candidate covers through the C API, so this infers it only where it is sure, as the Doubao backend does, and gives 0 (the whole preedit) otherwise:
/// - the preedit must be ASCII and split into syllables with apostrophes (`ni'hao'ma`); without a split there are no syllable boundaries, and with one syllable the whole preedit is right anyway;
/// - the candidate must be all Chinese characters and have fewer characters than there are syllables: each character then consumes one syllable, and the length runs up to the apostrophe after the k-th syllable;
/// - everything else (English, symbols, as many characters as syllables or more) is 0.
///
/// A wrong inference affects only merging and order, not correctness: after a selection the Gateway checks each lane's remaining preedit and replays the ones that do not match.
/// Returns an empty list when no candidate could be inferred (the protocol reads empty as "all whole").
fn consumed_lens(preedit: &str, candidates: &[String]) -> Vec<u32> {
    if !preedit.is_ascii() || !preedit.contains('\'') {
        return Vec::new();
    }
    // The byte position after each syllable's apostrophe; the last syllable has none and is not a boundary.
    let ends: Vec<u32> = preedit.match_indices('\'').map(|(at, _)| (at + 1) as u32).collect();
    let syllables = ends.len() + 1;
    let lens: Vec<u32> = candidates
        .iter()
        .map(|text| {
            let chars = text.chars().count();
            let all_chinese = chars > 0 && text.chars().all(is_han);
            if all_chinese && chars < syllables {
                ends[chars - 1]
            } else {
                0
            }
        })
        .collect();
    if lens.iter().all(|&n| n == 0) {
        Vec::new()
    } else {
        lens
    }
}

/// Whether a character is a Han character: the main blocks, the compatibility block, the rare extensions (U+20000 on) and the ideographic zero 〇. The rare ones are real candidates:
/// librime lists them for the syllables they read as, and one of them consumes one syllable like any other.
fn is_han(c: char) -> bool {
    matches!(c, '\u{3007}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

/// Splits the preedit after a partial selection into "chosen text" and "remaining pinyin" (keeps only letters and apostrophes; spaces added by librime are dropped).
fn split_confirmed(ctx: &ImeContext) -> (String, String) {
    let mut at = (ctx.sel_start as usize).min(ctx.preedit.len());
    // If the offset falls inside a character, back up to the boundary so no Chinese character is split.
    while !ctx.preedit.is_char_boundary(at) {
        at -= 1;
    }
    let (confirmed, rest) = ctx.preedit.split_at(at);
    let rest: String = rest
        .chars()
        .filter(|c| c.is_ascii_alphabetic() || *c == '\'')
        .collect();
    (confirmed.to_string(), rest)
}

/// Rebuilds the composition after a partial selection in keystroke mode (double pinyin). Returns `true` only when the rebuilt composition shows exactly `rest`.
///
/// `before` is the expanded preedit from before the selection, and `rest` the expanded remainder librime shows now. librime keeps every key in its raw input,
/// including the keys the chosen text used, so the chosen text is a prefix of the raw input whose letters are the letters the selection consumed
/// (`before` minus `rest`). One syllable can be typed in more than one way (flypy `aa` and `a` both show `a`), so a shorter prefix can show the same letters
/// and still be the wrong cut: every such prefix is tried, and the first one whose remaining keys rebuild exactly `rest` is used. When none does, `false`
/// is returned and the caller drops the composition (`pinyin_select` clears it).
fn replay_keystrokes(ime: &dyn Ime, id: u64, before: &str, rest: &str) -> bool {
    let (Some(raw), Some(consumed)) = (ime.raw_input(id), consumed_letters(before, rest)) else {
        return false;
    };
    let keys: Vec<char> = raw.chars().collect();
    // The cuts: each prefix of the raw keys whose letters are exactly the consumed letters.
    let mut cuts = Vec::new();
    ime.clear(id);
    for (n, &ch) in keys.iter().enumerate() {
        let (code, mask) = raw_key(ch);
        ime.process_key(id, code, mask);
        if ime.context(id).is_some_and(|ctx| letters(&ctx.preedit) == consumed) {
            cuts.push(n + 1);
        }
    }
    ime.clear(id);
    let _ = ime.take_commit(id);
    for cut in cuts {
        // The chosen text used the keys before `cut`; the keys after it are typed into a clean composition, which must show exactly `rest`.
        ime.clear(id);
        for &ch in &keys[cut..] {
            let (code, mask) = raw_key(ch);
            ime.process_key(id, code, mask);
        }
        let _ = ime.take_commit(id);
        if ime.context(id).is_some_and(|ctx| ctx.composing && letters(&ctx.preedit) == letters(rest)) {
            return true;
        }
    }
    ime.clear(id);
    false
}

/// The letters the chosen text consumed: the letters before the selection, without the remainder that is left. `None` when the remainder is empty or not at the end.
fn consumed_letters(before: &str, rest: &str) -> Option<String> {
    let (before, rest) = (letters(before), letters(rest));
    if rest.is_empty() {
        return None;
    }
    let head = before.strip_suffix(rest.as_str())?;
    (!head.is_empty()).then(|| head.to_string())
}

/// The lowercase letters of a preedit; apostrophes and the spaces between syllables are dropped.
fn letters(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The librime key for one character of raw input. A capital is Shift plus the capital, the same as `keymap::rime_key` sends it when it is typed.
fn raw_key(ch: char) -> (u32, u32) {
    if ch.is_ascii_uppercase() {
        (ch as u32, keymap::MASK_SHIFT)
    } else {
        (ch as u32, 0)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing panics while the lock is held; if it is poisoned, still take the state so one panic does not take down the whole backend.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn require_session(session_id: &str) -> Result<(), Rejection> {
    if session_id.is_empty() {
        return Err(Rejection::new(
            ErrorCode::InvalidRequest,
            "session_id must not be empty",
        ));
    }
    Ok(())
}

fn effective_page_size(requested: u32) -> Result<u32, Rejection> {
    match requested {
        0 => Ok(DEFAULT_PAGE_SIZE),
        1..=9 => Ok(requested),
        _ => Err(Rejection::new(
            ErrorCode::InvalidRequest,
            "candidate page size must be between 0 and 9",
        )),
    }
}

fn unhandled() -> PinyinResult {
    PinyinResult {
        code: PinyinCode::Unhandled as i32,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(preedit: &str, sel_start: u32) -> ImeContext {
        ImeContext {
            preedit: preedit.to_string(),
            cursor: preedit.len() as u32,
            sel_start,
            page_size: 5,
            composing: true,
            candidates: vec!["x".to_string()],
        }
    }

    #[test]
    fn split_confirmed_separates_chosen_text_from_remaining_pinyin() {
        let (done, rest) = split_confirmed(&ctx("拟好ma", 6));
        assert_eq!(done, "拟好");
        assert_eq!(rest, "ma");
    }

    #[test]
    fn split_confirmed_drops_the_spaces_librime_adds() {
        let (done, rest) = split_confirmed(&ctx("你hao ma", 3));
        assert_eq!(done, "你");
        assert_eq!(rest, "haoma");
    }

    #[test]
    fn split_confirmed_keeps_typed_apostrophes() {
        let (_, rest) = split_confirmed(&ctx("你xi'an", 3));
        assert_eq!(rest, "xi'an");
    }

    #[test]
    fn split_confirmed_never_cuts_inside_a_character() {
        // Offset 4 falls in the middle of the second character (3 bytes each): back up to the boundary.
        let (done, rest) = split_confirmed(&ctx("你好ma", 4));
        assert_eq!(done, "你");
        assert_eq!(rest, "ma", "the character cut by the offset is dropped, leaving only the pinyin");
    }

    #[test]
    fn declares_the_configured_engine_id_and_priority() {
        let default_caps = Engine::new(EngineConfig::default()).capabilities();
        assert_eq!(default_caps.engine_id, "wanxiang");
        assert_eq!(default_caps.priority(Capability::Pinyin), Some(DEFAULT_PINYIN_PRIORITY));

        let caps = Engine::new(EngineConfig {
            engine_id: "rime-ice".to_string(),
            pinyin_priority: 24,
            ..EngineConfig::default()
        })
        .capabilities();
        assert_eq!(caps.engine_id, "rime-ice");
        assert_eq!(caps.priority(Capability::Pinyin), Some(24), "each Rime scheme instance uses its own rank");
    }

    #[test]
    fn composing_result_writes_syllable_separators_as_apostrophes() {
        let engine = Engine::new(EngineConfig::default());
        let mut sess = Sess {
            ime_id: 1,
            snapshot: 0,
            candidates: 0,
            composing: false,
            used: 0,
            preedit: String::new(),
            sent: Vec::new(),
            page_size: DEFAULT_PAGE_SIZE,
        };
        let result = engine.composing_result(&mut sess, ctx("ni hao ma", 0), 5);
        assert_eq!(result.preedit, "ni'hao'ma");
        assert_eq!(result.cursor, 9, "the byte count is unchanged before and after the replacement, so the cursor is unchanged");
    }

    fn texts(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn consumed_lens_counts_one_syllable_per_chinese_character() {
        // ni'hao'ma: one character takes "ni'" (3), two take "ni'hao'" (7), three are the whole preedit (0).
        assert_eq!(consumed_lens("ni'hao'ma", &texts(&["你", "你好", "你好吗", "泥"])), vec![3, 7, 0, 3]);
    }

    #[test]
    fn consumed_lens_gives_zero_when_not_sure() {
        // English, symbols, mixed text, as many characters as syllables or more, and the empty text are 0; the sure ones in the same list are still given.
        assert_eq!(consumed_lens("ni'hao", &texts(&["你", "hello", "你好", "你好吗", "你a", ""])), vec![3, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn consumed_lens_counts_the_rare_han_characters_and_the_ideographic_zero() {
        // Measured on the real scheme: these are listed for one syllable and consume one syllable (they were taken for mixed text and read as the whole preedit).
        assert_eq!(consumed_lens("ling'wai'yi", &texts(&["\u{3007}", "\u{26c21}", "\u{2b27c}", "\u{4e00}\u{3007}", "a"])), vec![5, 5, 5, 9, 0]);
    }

    #[test]
    fn consumed_lens_is_empty_when_there_is_nothing_to_infer() {
        // No apostrophe (no syllable boundaries), one syllable (the whole preedit is right), a preedit that is not ASCII, no candidate that is sure, no candidates.
        assert!(consumed_lens("nihao", &texts(&["你好", "你"])).is_empty());
        assert!(consumed_lens("ni", &texts(&["你"])).is_empty());
        assert!(consumed_lens("你好ya'ni", &texts(&["你"])).is_empty());
        assert!(consumed_lens("ni'hao", &texts(&["hello", "你好"])).is_empty());
        assert!(consumed_lens("ni'hao", &[]).is_empty());
    }

    #[test]
    fn consumed_letters_is_the_part_of_the_preedit_before_the_remainder() {
        assert_eq!(consumed_letters("ni hao ma", "ma").as_deref(), Some("nihao"));
        assert_eq!(consumed_letters("你好ma", "ma"), None, "a preedit that already holds chosen text is not the input");
        assert_eq!(consumed_letters("nihao", ""), None, "an empty remainder is not a partial selection");
        assert_eq!(consumed_letters("nihao", "xi"), None, "the remainder must be the end of the preedit");
        assert_eq!(consumed_letters("ni'hao", "hao"), Some("ni".to_string()), "apostrophes separate syllables and are not letters");
    }

    #[test]
    fn raw_keys_send_capitals_with_shift_as_keymap_does() {
        assert_eq!(raw_key('n'), ('n' as u32, 0));
        assert_eq!(raw_key('\''), (0x27, 0));
        assert_eq!(raw_key('N'), ('N' as u32, keymap::MASK_SHIFT));
    }

    #[test]
    fn replay_mode_follows_the_scheme_name() {
        assert_eq!(ReplayMode::for_schema("double_pinyin_flypy"), ReplayMode::Keystrokes);
        assert_eq!(ReplayMode::for_schema("wanxiang"), ReplayMode::Letters);
        assert_eq!(ReplayMode::for_schema("rime_ice"), ReplayMode::Letters);
        assert_eq!(ReplayMode::for_schema("mini"), ReplayMode::Letters);
        assert_eq!(EngineConfig::default().replay, ReplayMode::Letters);
    }

    /// Types `letters`, selects the candidate `你好` (a partial selection: `ma` is left) and returns the result.
    fn partial_select_in_mode(replay: ReplayMode) -> PinyinResult {
        let engine = Engine::new(EngineConfig { replay, ..EngineConfig::default() });
        engine.attach(Arc::new(crate::mock::MockIme::new()));
        let mut last = None;
        for c in "nihaoma".chars() {
            // Virtual-key codes: letters are the capitals (0x41 to 0x5A), as the frontends send them.
            let key = KeyEvent { virtual_key: c.to_ascii_uppercase() as u32, modifiers: None };
            last = Some(engine.pinyin_key("s", Some(&key), 0).expect("key"));
        }
        let typed = last.expect("typed");
        let candidates = typed.candidates.expect("candidates");
        let index = candidates.texts.iter().position(|t| t == "你好").expect("你好 is a candidate") as u32;
        engine
            .pinyin_select("s", candidates.snapshot, index, SelectKey::Digit as i32)
            .expect("partial selection")
    }

    #[test]
    fn at_the_session_limit_only_the_least_recently_used_idle_session_is_evicted() {
        let engine = Engine::new(EngineConfig::default());
        engine.attach(Arc::new(crate::mock::MockIme::new()));
        let key = KeyEvent { virtual_key: u32::from(b'N'), modifiers: None };
        let press = |id: &str| {
            engine.pinyin_key(id, Some(&key), 0).expect("key");
        };
        // "0" stays composing; the others are reset, so they are idle.
        press("0");
        for n in 1..MAX_SESSIONS {
            press(&n.to_string());
            engine.pinyin_reset(&n.to_string()).expect("reset");
        }
        // Using "1" again makes "2" the oldest idle one.
        press("1");
        engine.pinyin_reset("1").expect("reset");
        press("new");

        let st = lock(&engine.state);
        assert_eq!(st.sessions.len(), MAX_SESSIONS);
        assert!(!st.sessions.contains_key("2"));
        assert!(["0", "1", "3", "new"].iter().all(|id| st.sessions.contains_key(*id)));
    }

    /// A stand-in for flypy's double-letter syllable: the keys `aa` show as one `a`, so the single key `a` shows the same letters.
    /// The letters before a cut can match in more than one place, which is what the keystroke replay has to get right.
    struct AliasIme {
        keys: Mutex<String>,
    }

    impl AliasIme {
        fn shown(keys: &str) -> String {
            let mut out = String::new();
            let mut chars = keys.chars().peekable();
            while let Some(c) = chars.next() {
                if c == 'a' && chars.peek() == Some(&'a') {
                    chars.next();
                }
                out.push(c);
            }
            out
        }
    }

    impl crate::ime::Ime for AliasIme {
        fn create_session(&self) -> Option<u64> {
            Some(1)
        }
        fn destroy_session(&self, _id: u64) {}
        fn process_key(&self, _id: u64, keycode: u32, _mask: u32) -> bool {
            let c = char::from_u32(keycode).unwrap_or('?').to_ascii_lowercase();
            self.keys.lock().unwrap().push(c);
            true
        }
        fn take_commit(&self, _id: u64) -> Option<String> {
            None
        }
        fn context(&self, _id: u64) -> Option<ImeContext> {
            let keys = self.keys.lock().unwrap().clone();
            Some(ImeContext { preedit: Self::shown(&keys), composing: !keys.is_empty(), ..ImeContext::default() })
        }
        fn select(&self, _id: u64, _index: usize) -> bool {
            false
        }
        fn clear(&self, _id: u64) {
            self.keys.lock().unwrap().clear();
        }
        fn raw_input(&self, _id: u64) -> Option<String> {
            Some(self.keys.lock().unwrap().clone())
        }
    }

    #[test]
    fn keystroke_replay_skips_a_cut_that_shows_the_right_letters_but_leaves_the_wrong_remainder() {
        // Typed "aayi" (shown "ayi"); the chosen text used "aa" (shown "a"), so "yi" is left.
        // The single key "a" also shows "a", but typing "ayi" after it shows "ayi", not "yi": the replay must move on to the next cut.
        let ime = AliasIme { keys: Mutex::new("aayi".to_string()) };
        assert!(replay_keystrokes(&ime, 1, "ayi", "yi"));
        let after = ime.context(1).expect("context");
        assert_eq!(after.preedit, "yi");
        assert!(after.composing);
    }

    #[test]
    fn keystroke_replay_reports_failure_when_no_cut_rebuilds_the_remainder() {
        let ime = AliasIme { keys: Mutex::new("aayi".to_string()) };
        // "ayi" minus "zz" is not a suffix, so there is no consumed part to cut at; the caller drops the composition.
        assert!(!replay_keystrokes(&ime, 1, "ayi", "zz"));
    }

    #[test]
    fn keystroke_replay_leaves_the_same_remainder_as_letter_replay_when_keys_are_letters() {
        let by_letters = partial_select_in_mode(ReplayMode::Letters);
        let by_keys = partial_select_in_mode(ReplayMode::Keystrokes);
        assert_eq!(by_keys.commit_text, "你好");
        assert_eq!(by_keys.commit_text, by_letters.commit_text);
        assert_eq!(by_keys.preedit, "ma");
        assert_eq!(by_keys.preedit, by_letters.preedit);
        let texts = |r: &PinyinResult| r.candidates.as_ref().expect("candidates").texts.clone();
        assert_eq!(texts(&by_keys), ["吗", "马", "码", "妈"]);
        assert_eq!(texts(&by_keys), texts(&by_letters));
    }
}
