//! Configuration of the fake backend: capabilities, health, speech script and fault injection. The library API and the command line share this one struct.

use std::fmt;
use std::time::Duration;

use pinshuo_proto::Capability;

use crate::error::FakeError;

/// Health state. The reason follows from the state: ready is NONE, degraded is SLOW_RESPONSE, unavailable is FAILED.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthState {
    Ready,
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthConfig {
    pub state: HealthState,
    /// Short description for humans; contains no recognized text.
    pub detail: String,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            state: HealthState::Ready,
            detail: String::new(),
        }
    }
}

/// Speech script: what is returned in turn while the key is held and after release.
///
/// Poll order for one session: before and after release, the first `pending_polls` polls return pending;
/// then `draft_count` drafts are returned (prefixes that grow step by step); after that, final.
/// When `no_speech` is true, no_speech is returned directly after pending, with no drafts or final result.
#[derive(Clone, PartialEq, Eq)]
pub struct SpeechConfig {
    /// Final text returned after release. Fixed, and never written to logs.
    pub final_text: String,
    pub no_speech: bool,
    pub pending_polls: u32,
    pub draft_count: u32,
    /// Declares and provides the input level (SpeechLevel): while recording, returns 0.2, 0.4, 0.6, 0.8 in turn, then restarts from 0.2.
    pub level: bool,
    /// Whether and how the poll results carry the press's `utterance_id` (decision 0070). Anything but `Off` also declares the feature `utterance-id`.
    pub utterance_echo: UtteranceEcho,
}

/// How the fake engine treats the `utterance_id` of the press.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UtteranceEcho {
    /// Does not carry it and does not declare the feature (an old backend).
    #[default]
    Off,
    /// Echoes the id of the press in every poll result.
    Echo,
    /// Answers with an id that is not the press's, as an engine would that returns a late result of an earlier recognition.
    Wrong,
}

impl Default for SpeechConfig {
    fn default() -> Self {
        Self {
            final_text: "你好".to_string(),
            no_speech: false,
            pending_polls: 1,
            draft_count: 2,
            level: false,
            utterance_echo: UtteranceEcho::Off,
        }
    }
}

impl fmt::Debug for SpeechConfig {
    // Debug output carries no text, only the character count, so recognized text never enters logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpeechConfig")
            .field("final_text_chars", &self.final_text.chars().count())
            .field("no_speech", &self.no_speech)
            .field("pending_polls", &self.pending_polls)
            .field("draft_count", &self.draft_count)
            .field("level", &self.level)
            .field("utterance_echo", &self.utterance_echo)
            .finish()
    }
}

/// Fault injection. Counting covers all RPCs, starting at 1.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Faults {
    /// Fixed time each RPC waits before it is processed.
    pub delay: Duration,
    /// Each call from the Nth call onward (inclusive) returns gRPC UNAVAILABLE. The first N calls succeed.
    pub fail_after_calls: Option<u64>,
    /// Engine unavailable: session RPCs return the ENGINE_UNAVAILABLE business error, and health also reports unavailable.
    pub engine_unavailable: bool,
    /// Disconnect this long after the service starts: close the listener and all connections.
    pub disconnect_after: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeConfig {
    /// Engine identifier, used in configuration and logs, for example "fake".
    pub engine_id: String,
    /// Declared capabilities. At least one; calling an undeclared capability returns gRPC UNIMPLEMENTED.
    pub capabilities: Vec<Capability>,
    pub health: HealthConfig,
    pub speech: SpeechConfig,
    pub faults: Faults,
    /// Declares that the vocabulary (SetVocabulary) is accepted. When false, SetVocabulary returns gRPC UNIMPLEMENTED.
    pub supports_vocabulary: bool,
    /// Custom pinyin entries (pinyin, candidate text), replacing built-in entries for the same pinyin. Empty by default.
    /// For tests: lets several fake backends give different candidates for the same pinyin (decision 0009).
    pub pinyin_lexicon: Vec<(String, Vec<String>)>,
    /// Preedit separates syllables with apostrophes (`ni'hao`), as the real Doubao engine does; `consumed_lens` also counts the apostrophe preedit.
    /// Off by default: the preedit is the typed letters. For tests: lets several fake backends use different preedit styles (decision 0009).
    pub apostrophe_preedit: bool,
    /// Declares candidate-depth support (PinyinCandidates, decision 0018); the value is the maximum number of candidate pages a depth read returns. 0 means not declared.
    /// When declared, key presses return only the first page of candidates; deeper pages come only from a depth read. For tests.
    pub candidate_depth_pages: u32,
    /// Declares the `resource-usage` feature and reports this usage in health checks (decision 0026). `None` means not declared. For tests.
    pub resource_usage: Option<FakeResources>,
    /// Declares priority parameters for each capability (`param.pinshuo.dev/<capability>-priority`, decision 0028). Empty by default, so nothing is declared. For tests.
    pub priorities: Vec<(Capability, u32)>,
    /// Declares the `self-learning` feature (the backend learns on its own, decision 0037). For tests.
    pub self_learning: bool,
    /// Declares the `key-batch` feature and handles `PinyinKeyRequest.more_keys` (decision 0033). For tests.
    pub key_batch: bool,
}

/// Resource usage reported by the fake backend. CPU time accumulates with wall-clock time and is always 50% of one core, so converted results are predictable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeResources {
    pub memory_bytes: u64,
    pub memory_limit_bytes: u64,
    pub pids: u32,
    pub disk_bytes: u64,
}

impl Default for FakeConfig {
    fn default() -> Self {
        Self {
            engine_id: "fake".to_string(),
            capabilities: vec![Capability::Pinyin, Capability::Speech],
            health: HealthConfig::default(),
            speech: SpeechConfig::default(),
            faults: Faults::default(),
            supports_vocabulary: false,
            pinyin_lexicon: Vec::new(),
            apostrophe_preedit: false,
            candidate_depth_pages: 0,
            resource_usage: None,
            priorities: Vec::new(),
            self_learning: false,
            key_batch: false,
        }
    }
}

impl FakeConfig {
    /// Checks the values. Invalid values are reported as errors, never silently replaced with defaults.
    pub fn validate(&self) -> Result<(), FakeError> {
        if self.engine_id.trim().is_empty() {
            return Err(FakeError::Config("engine_id must not be empty".to_string()));
        }
        if self.capabilities.is_empty() {
            return Err(FakeError::Config("at least one capability must be declared".to_string()));
        }
        if self.speech.final_text.is_empty() {
            return Err(FakeError::Config("final speech text must not be empty".to_string()));
        }
        Ok(())
    }

    pub fn declares(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}
