//! The slow step before a final voice text is pushed (decision 0066, plan step 1).
//!
//! Voice post-processing by rules (ADR 0060) is cheap and runs with the session lock held. A model (translation, ADR 0066; selection actions, ADR 0065) is not: it takes a second or more.
//! Waiting for it under the lock would stop the session from handling keys, cancels and focus changes. So a [`VoiceFinalizer`], when the Gateway has one, runs in three steps:
//!
//! 1. Under the lock: take the text, run the rules, mark the segment as emitting, release the lock.
//! 2. Off the lock: run the finalizer on a blocking thread, bounded by a semaphore shared by all sessions (full means the finalizer is skipped for this utterance) and by [`MAX_WAIT`].
//! 3. Under the lock again: push only if the segment is still the current, live one. A cancel, a focus loss, a closed session or a stream that went away during the wait has ended the segment already;
//!    its lifecycle outcome was set then (`Cancelled`, `Lost`, `Failed`), and nothing is pushed.
//!
//! The lifecycle enters `Finalizing` only in step 3, because `Finalizing` means "`SpeechFinal` is out" and from there the Gateway can no longer cancel. During the wait the stage stays where it was.
//! With no finalizer the Gateway never takes this path, and the code that runs is the code that ran before.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;

/// How many finalizers may run at once, over all sessions. A finalizer is a blocking call into a model; more than this means the machine is busy and the utterance goes out without it.
pub(crate) const SLOTS: usize = 2;

/// The longest the Gateway waits for a finalizer. A finalizer bounds itself (the `Completer` contract of `pinshuo-chain`); this is the backstop for one that does not,
/// so that a stuck call never holds an utterance. The thread cannot be stopped, so it keeps its slot until it returns.
pub(crate) const MAX_WAIT: Duration = Duration::from_secs(10);

/// A step that changes the text of a final voice result and may take a long time. It is called on a blocking thread, never under a lock.
///
/// It gets the text after the rules and returns the text to commit. On any failure it returns the text it was given: a failed step is not an error for the person (decision 0066, "failure is acceptable").
/// It must not log the text (repository rule: no text in logs).
pub trait VoiceFinalizer: Send + Sync + 'static {
    fn finalize(&self, text: String) -> String;
}

/// The finalizer and the semaphore that bounds it. Lives in `Core`; `None` there means the feature is not wired and every path is the synchronous one.
pub(crate) struct Finalizer {
    pub(crate) hook: Arc<dyn VoiceFinalizer>,
    pub(crate) slots: Arc<Semaphore>,
}

impl Finalizer {
    pub(crate) fn new(hook: Arc<dyn VoiceFinalizer>) -> Self {
        Self { hook, slots: Arc::new(Semaphore::new(SLOTS)) }
    }
}
