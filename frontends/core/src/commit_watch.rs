//! What happens to a voice input after its text went in (decision 0064 step 7, on top of the commit ledger of ADR 0062): the two outcomes only the frontend can give, `Settled` and `Undone`.
//!
//! A [`CommitWatch`] holds the [`Lifecycle`] of the most recent voice commit while it can still be undone, and ends it in exactly one of:
//!
//! - **`Undone`**: the first key the person presses after the commit is Backspace. This is the convention ADR 0037 item 15 already uses for pinyin ("delete right after commit"): the person started deleting what was just inserted.
//!   It is a signal about the person, not a check of the text: nothing here reads the application's text, and one Backspace does not mean the whole sentence went.
//! - **`Settled`**: anything else ends the window with the text in place. That is a time ([`SETTLE_WINDOW`]); any other key; the ledger being cleared (focus out, application reset, caret move, session close),
//!   after which nothing may touch the commit (ADR 0062 item 4); a newer commit, which makes this one no longer the most recent entry; or a commit the ledger did not record (an unknown or sensitive field,
//!   IBus and TSF), where there was never anything to undo.
//!
//! The watch lives in the [`GatewaySession`](crate::session::GatewaySession) because the keys arrive at the pinyin controller and the commit comes from the voice controller, which share nothing else.
//! It holds stage and outcome names only, never text, so nothing here can reach a log.

use std::time::Duration;

use pinshuo_chain::lifecycle::{Lifecycle, Outcome, Stage, State};

/// How long a voice commit counts as "just inserted". It is the Gateway's own rollback window for the lexicon (`ROLLBACK_WINDOW`, five seconds), so "right after" means the same thing on both sides.
pub const SETTLE_WINDOW: Duration = Duration::from_secs(5);

/// The lifecycle of one voice commit, from `Committed` until it ends. `seq` tells a timer which commit it was set for.
#[derive(Debug, Clone)]
pub struct CommitWatch {
    seq: u64,
    life: Lifecycle,
    /// The number the Gateway recorded this utterance's decision under (`SpeechFinal.decision_seq`), 0 when it recorded none. A number, never text; it is handed back when the outcome is reported.
    decision_seq: u64,
}

impl CommitWatch {
    pub(crate) fn new(seq: u64, life: Lifecycle, decision_seq: u64) -> Self {
        Self { seq, life, decision_seq }
    }

    pub fn decision_seq(&self) -> u64 {
        self.decision_seq
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn state(&self) -> State {
        self.life.state()
    }

    /// Ends the watch with `outcome` while it is still at `Committed`. Returns whether it moved: a second ending is not an error, because every way out races with the others (a timer and a key, a key and a caret event).
    pub(crate) fn end(&mut self, outcome: Outcome) -> bool {
        self.life.stage() == Some(Stage::Committed) && self.life.finish(outcome).is_ok()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.life.stage() == Some(Stage::Committed)
    }
}
