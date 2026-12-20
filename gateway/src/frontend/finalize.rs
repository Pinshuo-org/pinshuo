//! The slow step before a final voice text is pushed (decision 0066, plan step 1).
//!
//! Voice post-processing by rules (ADR 0060) is cheap and runs with the session lock held. A model (translation, ADR 0066) is not: it takes a second or more.
//! Waiting for it under the lock would stop the session from handling keys, cancels and focus changes. So a [`VoiceFinalizer`], when the Gateway has one, runs in three steps:
//!
//! 1. Under the lock: take the text, run the rules, mark the segment as emitting, release the lock.
//! 2. Off the lock: run the finalizer on a blocking thread, bounded by a semaphore shared by all sessions (full means the finalizer is skipped for this utterance) and by [`MAX_WAIT`].
//! 3. Under the lock again: push only if the segment is still the current, live one. A cancel, a focus loss, a closed session or a stream that went away during the wait has ended the segment already;
//!    its lifecycle outcome was set then (`Cancelled`, `Lost`, `Failed`), and nothing is pushed.
//!
//! The lifecycle enters `Finalizing` only in step 3, because `Finalizing` means "`SpeechFinal` is out" and from there the Gateway can no longer cancel. During the wait the stage stays where it was.
//! With no finalizer the Gateway never takes this path, and the code that runs is the code that ran before.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::client::TranslationStatus;
use tokio::sync::Semaphore;

/// How many finalizers may run at once, over all sessions. A finalizer is a blocking call into a model; more than this means the machine is busy and the utterance goes out without it.
pub(crate) const SLOTS: usize = 2;

/// The longest the Gateway waits for a finalizer. A finalizer bounds itself (the `Completer` contract of `pinshuo-chain`); this is the backstop for one that does not,
/// so that a stuck call never holds an utterance. The thread cannot be stopped, so it keeps its slot until it returns.
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(10);

/// What a finalizer is asked for one utterance.
#[derive(Debug, Clone)]
pub struct FinalizeRequest {
    /// The text after the rules.
    pub text: String,
    /// The translation direction the person chose for this utterance (`zh-en`), checked by the Gateway; empty when none was asked for.
    pub translate: String,
    /// The longest the finalizer may take, all in all. It must stop by then; the Gateway's own backstop is [`MAX_WAIT`].
    pub budget: Duration,
}

/// What a finalizer gives back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finalized {
    /// The text to commit.
    pub text: String,
    /// How the translation ended; `Unspecified` when none was asked for.
    pub translation: TranslationStatus,
}

impl Finalized {
    /// The text as it was, with no translation involved.
    pub fn unchanged(text: String) -> Self {
        Self { text, translation: TranslationStatus::Unspecified }
    }
}

/// A step that changes the text of a final voice result and may take a long time. It is called on a blocking thread, never under a lock.
///
/// It gets the text after the rules and returns the text to commit. On any failure it returns the text it was given and says why in the status: a failed step is not an error for the person
/// (decision 0066, "failure is acceptable"). It must not log the text (repository rule: no text in logs).
pub trait VoiceFinalizer: Send + Sync + 'static {
    /// Whether this utterance needs the finalizer at all. When it does not, no slot is taken and no thread is used. `translate` is the direction the person chose (empty for none).
    fn wants(&self, _translate: &str) -> bool {
        true
    }

    fn finalize(&self, request: FinalizeRequest) -> Finalized;
}

/// How many utterances that asked for a translation ended each way, since the Gateway started. In memory; counts only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TranslationCounts {
    pub applied: u64,
    pub skipped: u64,
    pub timed_out: u64,
    pub failed: u64,
}

/// The totals of [`TranslationCounts`], shared between the [`Finalizer`] and the tasks it starts.
#[derive(Default)]
pub(crate) struct Counters {
    applied: AtomicU64,
    skipped: AtomicU64,
    timed_out: AtomicU64,
    failed: AtomicU64,
}

impl Counters {
    /// Counts how one utterance's translation ended. `Unspecified` (none asked for) is not counted.
    pub(crate) fn record(&self, status: TranslationStatus) {
        let counter = match status {
            TranslationStatus::Unspecified => return,
            TranslationStatus::Applied => &self.applied,
            TranslationStatus::Skipped => &self.skipped,
            TranslationStatus::TimedOut => &self.timed_out,
            TranslationStatus::Failed => &self.failed,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn counts(&self) -> TranslationCounts {
        TranslationCounts {
            applied: self.applied.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            timed_out: self.timed_out.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
        }
    }
}

/// The finalizer, the semaphore that bounds it and the counters of how translations ended. Lives in `Core`; `None` there means the feature is not wired and every path is the synchronous one.
pub(crate) struct Finalizer {
    pub(crate) hook: Arc<dyn VoiceFinalizer>,
    pub(crate) slots: Arc<Semaphore>,
    pub(crate) counters: Arc<Counters>,
}

impl Finalizer {
    pub(crate) fn new(hook: Arc<dyn VoiceFinalizer>) -> Self {
        Self { hook, slots: Arc::new(Semaphore::new(SLOTS)), counters: Arc::default() }
    }
}
