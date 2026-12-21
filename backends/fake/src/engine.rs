//! State machine of the fake engine: pinyin compositions and speech sessions. Synchronous and deterministic, with no I/O.
//!
//! Engine exclusivity (when the exclusive feature is declared): only one pinyin composition or one speech session holds the engine at a time.
//! Conflicts return the protocol's business error codes; nothing is queued or waited for.

use std::sync::{Mutex, MutexGuard};

use pinshuo_proto::engine::speech_poll_result::State as SpeechState;
use pinshuo_proto::engine::{
    CandidateList, EngineError, ErrorCode, GetCapabilitiesResponse,
    GetHealthResponse, HealthReason, HealthState as PbHealthState, KeyEvent, PinyinCode, ResourceUsage,
    PinyinResult, SelectKey, SpeechDraft, SpeechFinal, SpeechNoSpeech, SpeechPending,
    SpeechPollResult,
};
use pinshuo_proto::{feature, label, Capability};

use crate::config::{FakeConfig, HealthState, UtteranceEcho};
use crate::lexicon::{candidates_with, syllables, Candidate, Extra};

/// Default candidate page size (protocol: 0 means the default, 5).
pub const DEFAULT_PAGE_SIZE: u32 = 5;

/// One business rejection: an error code plus a fixed explanation. The explanation contains no recognized text.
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

/// Pinyin composition. At most one at a time.
#[derive(Debug)]
struct Composition {
    session_id: String,
    buffer: String,
    /// Preedit is shown with apostrophes between syllables.
    apostrophes: bool,
    snapshot: u64,
    candidates: Vec<Candidate>,
    page_size: u32,
    /// Candidate depth declared (decision 0018): key and select results carry only the first page of candidates; deeper pages must be read with PinyinCandidates.
    first_page_only: bool,
}

#[derive(Debug)]
enum Phase {
    /// Held down, recording.
    Recording,
    /// Released, waiting for recognition. polls is the number of polls returned since release.
    Awaiting { polls: u32 },
    /// Final result returned, waiting for ack.
    Final,
}

#[derive(Debug)]
struct Speech {
    session_id: String,
    /// The `utterance_id` of the press (empty when the caller sent none).
    utterance_id: String,
    phase: Phase,
    /// Number of input-level answers given so far, which determines the next level value.
    level_calls: u32,
}

#[derive(Debug)]
struct State {
    /// Next snapshot number. Starts at 1; 0 is not a valid snapshot.
    next_snapshot: u64,
    pinyin: Option<Composition>,
    speech: Option<Speech>,
    /// The most recently received vocabulary, and how many times it was received.
    vocabulary: Vec<String>,
    vocabulary_calls: u32,
    /// Number of pinyin keys received and resets (for tests; see [`PinyinStats`]).
    key_calls: u64,
    reset_calls: u64,
    batch_calls: u64,
}

/// Statistics of pinyin calls, for tests: how many keys Gateway sent to the backend, how many resets happened, and what the backend currently holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinyinStats {
    /// Number of `PinyinKey` calls received (including rejected ones).
    pub keys: u64,
    /// Number of `PinyinReset` calls received.
    pub resets: u64,
    /// Number of `PinyinKey` requests carrying `more_keys` (counted only when key-batch is declared and processed).
    pub batches: u64,
    /// The composition currently held by the backend: (session id, letters entered).
    pub composing: Option<(String, String)>,
}

/// Result of one speech poll step. Computed while the lock is held; state is changed afterwards.
enum SpeechStep {
    Pending,
    Draft(String),
    Final,
    NoSpeech,
}

pub struct Engine {
    config: FakeConfig,
    state: Mutex<State>,
}

impl Engine {
    pub fn new(config: FakeConfig) -> Self {
        Self {
            config,
            state: Mutex::new(State {
                next_snapshot: 1,
                pinyin: None,
                speech: None,
                vocabulary: Vec::new(),
                vocabulary_calls: 0,
                key_calls: 0,
                reset_calls: 0,
                batch_calls: 0,
            }),
        }
    }

    pub fn declares(&self, capability: Capability) -> bool {
        self.config.declares(capability)
    }

    pub fn speech_level_declared(&self) -> bool {
        self.config.speech.level
    }

    pub fn capabilities(&self) -> GetCapabilitiesResponse {
        let mut declaration = GetCapabilitiesResponse::new(self.config.engine_id.clone())
            .with_engine_version(env!("CARGO_PKG_VERSION"))
            .with_label(label::KIND, "fake");
        for capability in &self.config.capabilities {
            declaration = declaration.with_capability(*capability);
        }
        for (capability, priority) in &self.config.priorities {
            declaration = declaration.with_priority(*capability, *priority);
        }
        // When pinyin and speech are both declared they share one engine; with only one declared, exclusivity has no meaning, so it is not declared.
        let both = Capability::ALL.iter().all(|c| self.config.declares(*c));
        declaration
            .with_feature_if(both, feature::EXCLUSIVE)
            .with_feature_if(self.config.speech.level, feature::SPEECH_LEVEL)
            .with_feature_if(self.config.supports_vocabulary, feature::VOCABULARY)
            .with_feature_if(self.config.candidate_depth_pages > 0, feature::CANDIDATE_DEPTH)
            .with_feature_if(self.config.resource_usage.is_some(), feature::RESOURCE_USAGE)
            .with_feature_if(self.config.self_learning, feature::SELF_LEARNING)
            .with_feature_if(self.config.key_batch, feature::KEY_BATCH)
            .with_feature_if(self.config.speech.utterance_echo != UtteranceEcho::Off && self.config.declares(Capability::Speech), feature::UTTERANCE_ID)
    }

    /// Declares batch keys and processes `more_keys`.
    pub fn key_batch(&self) -> bool {
        self.config.key_batch
    }

    /// Records one batch key request.
    pub fn note_batch(&self) {
        self.lock().batch_calls += 1;
    }

    /// Replaces the whole vocabulary and returns the number of entries accepted (the fake backend accepts all). Not stored when vocabulary is not declared; returns `None`;
    /// the call count is still incremented, so tests can detect "called without being declared".
    pub fn set_vocabulary(&self, phrases: Vec<String>) -> Option<u32> {
        let mut state = self.lock();
        state.vocabulary_calls += 1;
        if !self.config.supports_vocabulary {
            return None;
        }
        state.vocabulary = phrases;
        Some(state.vocabulary.len() as u32)
    }

    /// The most recently received vocabulary, and the number of SetVocabulary calls (including rejected ones; for tests).
    pub fn vocabulary(&self) -> (Vec<String>, u32) {
        let state = self.lock();
        (state.vocabulary.clone(), state.vocabulary_calls)
    }

    /// Pinyin call statistics (for tests).
    pub fn pinyin_stats(&self) -> PinyinStats {
        let state = self.lock();
        PinyinStats {
            keys: state.key_calls,
            resets: state.reset_calls,
            batches: state.batch_calls,
            composing: state
                .pinyin
                .as_ref()
                .map(|c| (c.session_id.clone(), c.buffer.clone())),
        }
    }

    pub fn health(&self) -> GetHealthResponse {
        // When the engine is unavailable, health also reports unavailable; the two places stay consistent.
        if self.config.faults.engine_unavailable {
            return GetHealthResponse {
                state: PbHealthState::Unavailable as i32,
                reason: HealthReason::Failed as i32,
                detail: "injected fault: engine unavailable".to_string(),
                resources: None,
            };
        }
        let (state, reason) = match self.config.health.state {
            HealthState::Ready => (PbHealthState::Ready, HealthReason::None),
            HealthState::Degraded => (PbHealthState::Degraded, HealthReason::SlowResponse),
            HealthState::Unavailable => (PbHealthState::Unavailable, HealthReason::Failed),
        };
        GetHealthResponse {
            state: state as i32,
            reason: reason as i32,
            detail: self.config.health.detail.clone(),
            resources: self.resource_usage(),
        }
    }

    fn resource_usage(&self) -> Option<ResourceUsage> {
        let fake = self.config.resource_usage.as_ref()?;
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        Some(ResourceUsage {
            sampled_at_unix_ms: now_ms,
            // 500 microseconds of CPU per wall-clock millisecond: 50%.
            cpu_usage_usec: now_ms.saturating_mul(500),
            memory_bytes: fake.memory_bytes,
            memory_limit_bytes: fake.memory_limit_bytes,
            pids: fake.pids,
            disk_bytes: fake.disk_bytes,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Nothing panics while the lock is held; if it is poisoned, the state is still taken out, so one panic does not take down the whole fake engine.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn available(&self) -> Result<(), Rejection> {
        if self.config.faults.engine_unavailable {
            return Err(Rejection::new(
                ErrorCode::EngineUnavailable,
                "engine unavailable (injected fault)",
            ));
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Pinyin
    // -----------------------------------------------------------------------

    /// Key press. Letters are appended to the composition; Backspace deletes the last letter; Esc clears the composition.
    /// Space, digit keys and paging keys are handed back to the front end, to be handled by PinyinSelect or Gateway (see README).
    pub fn pinyin_key(
        &self,
        session_id: &str,
        key: Option<&KeyEvent>,
        page_size: u32,
    ) -> Result<PinyinResult, Rejection> {
        self.available()?;
        require_session(session_id)?;
        let key = key.ok_or(Rejection::new(ErrorCode::InvalidRequest, "missing key"))?;
        if !(1..=254).contains(&key.virtual_key) {
            return Err(Rejection::new(
                ErrorCode::InvalidKey,
                "virtual_key must be between 1 and 254",
            ));
        }
        let page_size = match page_size {
            0 => DEFAULT_PAGE_SIZE,
            1..=9 => page_size,
            _ => {
                return Err(Rejection::new(
                    ErrorCode::InvalidRequest,
                    "candidate page size must be between 0 and 9",
                ))
            }
        };

        let mut st = self.lock();
        st.key_calls += 1;
        if let Some(speech) = &st.speech {
            return Err(if speech.session_id == session_id {
                Rejection::new(
                    ErrorCode::SessionSpeechInProgress,
                    "speech in the same session has not ended; pinyin request rejected",
                )
            } else {
                Rejection::new(ErrorCode::EngineHeldBySpeech, "engine is held by a speech session")
            });
        }
        if let Some(comp) = &st.pinyin {
            if comp.session_id != session_id {
                return Err(Rejection::new(
                    ErrorCode::EngineHeldByPinyin,
                    "engine is held by another pinyin session",
                ));
            }
        }

        let modifiers = key.modifiers.unwrap_or_default();
        if modifiers.control || modifiers.alt || modifiers.meta {
            return Ok(unhandled());
        }

        let State {
            next_snapshot,
            pinyin,
            ..
        } = &mut *st;
        match key.virtual_key {
            // Letters A to Z: append lowercase letters.
            0x41..=0x5A => {
                let letter = (key.virtual_key as u8 + 0x20) as char;
                let comp = pinyin.get_or_insert_with(|| Composition {
                    session_id: session_id.to_string(),
                    buffer: String::new(),
                    apostrophes: self.config.apostrophe_preedit,
                    snapshot: 0,
                    candidates: Vec::new(),
                    page_size,
                    first_page_only: self.config.candidate_depth_pages > 0,
                });
                comp.page_size = page_size;
                comp.buffer.push(letter);
                refresh(next_snapshot, comp, &self.config.pinyin_lexicon);
                Ok(composing(comp))
            }
            // Backspace: delete the last letter; when the composition is empty, it ends without committing text.
            0x08 => {
                let Some(comp) = pinyin.as_mut() else {
                    return Ok(unhandled());
                };
                comp.buffer.pop();
                if comp.buffer.is_empty() {
                    pinyin.take();
                    return Ok(cancelled());
                }
                refresh(next_snapshot, comp, &self.config.pinyin_lexicon);
                Ok(composing(comp))
            }
            // Esc: clear the composition without committing text.
            0x1B => match pinyin.take() {
                None => Ok(unhandled()),
                Some(_) => Ok(cancelled()),
            },
            // Other keys (space, digits 1 to 9, PgUp, PgDn, etc.) are handed back to the front end.
            _ => Ok(unhandled()),
        }
    }

    /// Select a candidate. index is the index into the snapshot's texts (starting at 0), independent of pages.
    pub fn pinyin_select(
        &self,
        session_id: &str,
        snapshot: u64,
        index: u32,
        select_key: i32,
    ) -> Result<PinyinResult, Rejection> {
        self.available()?;
        require_session(session_id)?;
        if select_key != SelectKey::Space as i32 && select_key != SelectKey::Digit as i32 {
            return Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "select_key is not set or has an invalid value",
            ));
        }

        let mut st = self.lock();
        let State {
            next_snapshot,
            pinyin,
            ..
        } = &mut *st;
        let comp = match pinyin.as_ref() {
            Some(c) if c.session_id == session_id => c,
            _ => {
                return Err(Rejection::new(
                    ErrorCode::StaleSnapshot,
                    "snapshot does not belong to this session, or the composition has ended",
                ))
            }
        };
        if comp.snapshot != snapshot {
            return Err(Rejection::new(
                ErrorCode::StaleSnapshot,
                "snapshot has been replaced",
            ));
        }
        let candidate = comp
            .candidates
            .get(index as usize)
            .cloned()
            .ok_or(Rejection::new(
                ErrorCode::InvalidCandidate,
                "index is outside the candidate range",
            ))?;

        // Commit candidate.consumed bytes; the remaining pinyin stays in the preedit.
        let comp = pinyin.take().expect("composition was confirmed above");
        let remaining = comp.buffer[candidate.consumed..].to_string();
        if remaining.is_empty() {
            return Ok(PinyinResult {
                code: PinyinCode::Committed as i32,
                commit_text: candidate.text.clone(),
                preedit: String::new(),
                cursor: 0,
                candidates: None,
            });
        }
        let mut rest = Composition {
            session_id: comp.session_id,
            buffer: remaining,
            apostrophes: comp.apostrophes,
            snapshot: 0,
            candidates: Vec::new(),
            page_size: comp.page_size,
            first_page_only: comp.first_page_only,
        };
        refresh(next_snapshot, &mut rest, &self.config.pinyin_lexicon);
        let result = PinyinResult {
            code: PinyinCode::Committed as i32,
            commit_text: candidate.text.clone(),
            preedit: display(&rest),
            cursor: display(&rest).len() as u32,
            candidates: Some(candidate_list(&rest)),
        };
        *pinyin = Some(rest);
        Ok(result)
    }

    pub fn supports_candidate_depth(&self) -> bool {
        self.config.candidate_depth_pages > 0
    }

    /// Candidate depth read (decision 0018): read-only. The snapshot must be current; returns the first `pages` pages (not more than the declared limit).
    pub fn pinyin_candidates(
        &self,
        session_id: &str,
        snapshot: u64,
        pages: u32,
    ) -> Result<CandidateList, Rejection> {
        self.available()?;
        require_session(session_id)?;
        let st = self.lock();
        let comp = match st.pinyin.as_ref() {
            Some(c) if c.session_id == session_id && c.snapshot == snapshot => c,
            _ => {
                return Err(Rejection::new(
                    ErrorCode::StaleSnapshot,
                    "snapshot does not belong to this session, has been replaced, or the composition has ended",
                ))
            }
        };
        let cap = self.config.candidate_depth_pages;
        let pages = if pages == 0 { cap } else { pages.min(cap) };
        Ok(candidate_list_of(comp, pages as usize * comp.page_size as usize))
    }

    /// Reset: clears this session's composition; its candidate snapshot becomes invalid. Other sessions' compositions are not affected.
    pub fn pinyin_reset(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        st.reset_calls += 1;
        if matches!(&st.pinyin, Some(c) if c.session_id == session_id) {
            st.pinyin = None;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Speech
    // -----------------------------------------------------------------------

    pub fn speech_press(&self, session_id: &str, utterance_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        match &st.speech {
            Some(s) if s.session_id == session_id => {
                return Err(Rejection::new(
                    ErrorCode::InvalidRequest,
                    "speech session is already in progress",
                ))
            }
            Some(_) => {
                return Err(Rejection::new(
                    ErrorCode::EngineHeldBySpeech,
                    "engine is held by another speech session",
                ))
            }
            None => {}
        }
        match &st.pinyin {
            Some(c) if c.session_id != session_id => {
                return Err(Rejection::new(
                    ErrorCode::EngineHeldByPinyin,
                    "engine is held by a pinyin session",
                ))
            }
            // The same session's pinyin composition is cleared, then recording starts.
            Some(_) => st.pinyin = None,
            None => {}
        }
        st.speech = Some(Speech {
            session_id: session_id.to_string(),
            utterance_id: utterance_id.to_string(),
            phase: Phase::Recording,
            level_calls: 0,
        });
        Ok(())
    }

    pub fn speech_release(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        let speech = speech_for(&mut st, session_id)?;
        match speech.phase {
            Phase::Recording => {
                speech.phase = Phase::Awaiting { polls: 0 };
                Ok(())
            }
            _ => Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "speech session has been released",
            )),
        }
    }

    /// Input level: only available while recording (pressed, not yet released); cycles 0.2, 0.4, 0.6, 0.8 by call count.
    pub fn speech_level(&self, session_id: &str) -> Result<f32, Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        let speech = speech_for(&mut st, session_id)?;
        if !matches!(speech.phase, Phase::Recording) {
            return Err(Rejection::new(
                ErrorCode::UnknownSession,
                "speech session does not exist, or belongs to another session",
            ));
        }
        let level = 0.2 * ((speech.level_calls % 4) + 1) as f32;
        speech.level_calls += 1;
        Ok(level)
    }

    pub fn speech_poll(&self, session_id: &str) -> Result<SpeechPollResult, Rejection> {
        self.available()?;
        require_session(session_id)?;
        let cfg = &self.config.speech;
        let mut st = self.lock();
        let speech = speech_for(&mut st, session_id)?;
        let echoed = match cfg.utterance_echo {
            UtteranceEcho::Off => String::new(),
            UtteranceEcho::Echo => speech.utterance_id.clone(),
            UtteranceEcho::Wrong => format!("other-{}", speech.utterance_id),
        };

        let step = match &mut speech.phase {
            Phase::Recording => SpeechStep::Pending,
            Phase::Final => SpeechStep::Final,
            Phase::Awaiting { polls } => {
                let seen = *polls;
                if seen < cfg.pending_polls {
                    *polls += 1;
                    SpeechStep::Pending
                } else if cfg.no_speech {
                    SpeechStep::NoSpeech
                } else {
                    let draft_index = seen - cfg.pending_polls;
                    if draft_index < cfg.draft_count {
                        *polls += 1;
                        SpeechStep::Draft(draft_prefix(
                            &cfg.final_text,
                            draft_index + 1,
                            cfg.draft_count + 1,
                        ))
                    } else {
                        SpeechStep::Final
                    }
                }
            }
        };

        match step {
            SpeechStep::Pending => Ok(speech_result(SpeechState::Pending(SpeechPending {}), echoed)),
            SpeechStep::Draft(text) => {
                Ok(speech_result(SpeechState::Draft(SpeechDraft { text }), echoed))
            }
            SpeechStep::Final => {
                speech.phase = Phase::Final;
                Ok(speech_result(
                    SpeechState::FinalResult(SpeechFinal {
                        text: cfg.final_text.clone(),
                    }),
                    echoed,
                ))
            }
            SpeechStep::NoSpeech => {
            // No speech: the session ends after this poll.
                st.speech = None;
                Ok(speech_result(SpeechState::NoSpeech(SpeechNoSpeech {}), echoed))
            }
        }
    }

    pub fn speech_ack(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        let speech = speech_for(&mut st, session_id)?;
        match speech.phase {
            Phase::Final => {
                st.speech = None;
                Ok(())
            }
            _ => Err(Rejection::new(
                ErrorCode::FinalNotReady,
                "no final result yet, or the key has not been released",
            )),
        }
    }

    pub fn speech_cancel(&self, session_id: &str) -> Result<(), Rejection> {
        self.available()?;
        require_session(session_id)?;
        let mut st = self.lock();
        speech_for(&mut st, session_id)?;
        st.speech = None;
        Ok(())
    }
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

/// Takes out the speech session belonging to this session; returns UNKNOWN_SESSION if it does not exist or belongs to another session.
fn speech_for<'a>(st: &'a mut State, session_id: &str) -> Result<&'a mut Speech, Rejection> {
    match st.speech.as_mut() {
        Some(s) if s.session_id == session_id => Ok(s),
        _ => Err(Rejection::new(
            ErrorCode::UnknownSession,
            "speech session does not exist, or belongs to another session",
        )),
    }
}

/// Draft number `k`: the first `n * k / total` characters of the final text (at least 1 character).
fn draft_prefix(final_text: &str, k: u32, total: u32) -> String {
    let chars: Vec<char> = final_text.chars().collect();
    let n = chars.len();
    let len = (n * k as usize / total as usize).clamp(1, n);
    chars[..len].iter().collect()
}

fn speech_result(state: SpeechState, utterance_id: String) -> SpeechPollResult {
    SpeechPollResult { state: Some(state), utterance_id }
}

/// Regenerates candidates and assigns a new snapshot number. Snapshot numbers increase globally, and older snapshots become invalid.
fn refresh(next_snapshot: &mut u64, comp: &mut Composition, extra: &[Extra]) {
    comp.candidates = candidates_with(&comp.buffer, extra);
    comp.snapshot = *next_snapshot;
    *next_snapshot += 1;
}

/// Preedit display: the typed letters, or (with `apostrophe_preedit`) the apostrophe-separated syllable form.
fn display(comp: &Composition) -> String {
    if comp.apostrophes {
        syllables(&comp.buffer).join("'")
    } else {
        comp.buffer.clone()
    }
}

/// When `letters` letters have been consumed, the number of bytes counted from the start of the displayed preedit.
/// With apostrophes, counts up to the apostrophe after the last consumed syllable (for the whole string there is no apostrophe to count); if a syllable is cut in the middle, counts up to that letter.
fn display_len(comp: &Composition, letters: usize) -> usize {
    if !comp.apostrophes {
        return letters;
    }
    let shown = display(comp);
    let mut seen = 0;
    for (at, c) in shown.char_indices() {
        if c != '\'' {
            seen += 1;
        }
        if seen == letters {
            let end = at + c.len_utf8();
            return if shown[end..].starts_with('\'') { end + 1 } else { end };
        }
    }
    shown.len()
}

fn candidate_list(comp: &Composition) -> CandidateList {
    let limit = if comp.first_page_only {
        comp.page_size as usize
    } else {
        usize::MAX
    };
    candidate_list_of(comp, limit)
}

/// The first `limit` candidates.
fn candidate_list_of(comp: &Composition, limit: usize) -> CandidateList {
    CandidateList {
        snapshot: comp.snapshot,
        texts: comp.candidates.iter().take(limit).map(|c| c.text.clone()).collect(),
        page_size: comp.page_size,
        // The fake backend always gives the consumed length: the whole preedit for a whole-entry match, or the prefix length for a prefix match.
        consumed_lens: comp
            .candidates
            .iter()
            .take(limit)
            .map(|c| display_len(comp, c.consumed) as u32)
            .collect(),
    }
}

fn composing(comp: &Composition) -> PinyinResult {
    PinyinResult {
        code: PinyinCode::Composing as i32,
        commit_text: String::new(),
        preedit: display(comp),
        cursor: display(comp).len() as u32,
        candidates: Some(candidate_list(comp)),
    }
}

fn cancelled() -> PinyinResult {
    PinyinResult {
        code: PinyinCode::Cancelled as i32,
        ..Default::default()
    }
}

fn unhandled() -> PinyinResult {
    PinyinResult {
        code: PinyinCode::Unhandled as i32,
        ..Default::default()
    }
}
