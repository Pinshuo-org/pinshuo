//! Commit ledger (ADR 0062, phase 1): remembers, in memory only, the text the frontend committed into the current input context, so that a later phase can undo or replace it.
//!
//! Phase 1 only records. Phase 2 adds the local read path's check ([`CommitLedger::check_tail`]); still nothing deletes and no behaviour depends on the ledger.
//!
//! - **Memory only.** Never written to disk and never passed to the log. [`LedgerEntry`]'s `Debug` prints the length, not the text.
//! - **Bounded.** At most [`MAX_ENTRIES`] entries and [`MAX_CODE_POINTS`] code points in total. Code points are counted with `chars()`, not bytes.
//! - **Default-deny on sensitivity.** A commit is recorded only when the adapter reports a field kind that [`records_in`] lists. An unknown kind (`Unspecified`) and `Sensitive` record nothing.
//! - **One ledger per input context.** The ledger is a field of [`GatewaySession`], which pinyin and voice of the same input context already share. Every commit goes through [`commit_text`], the one place that records.
//! - **Cleared** on focus out, application reset, caret move, and session close (the clear calls are in `pinyin.rs`, `voice.rs` and `session.rs`).

use std::collections::VecDeque;
use std::fmt;
use std::time::Instant;

use pinshuo_proto::client::InputFieldKind;

use crate::session::GatewaySession;

/// Most entries kept at once (ADR 0062 item 2).
pub const MAX_ENTRIES: usize = 32;
/// Most code points kept in total, over all entries (ADR 0062 item 2).
pub const MAX_CODE_POINTS: usize = 256;

/// Which commit site produced the text. Pinyin is the classic path; `Symbol` is a symbol committed without a composition; `Panel` is streaming segmented input (decision 0046), which in production is the only streaming path; `Voice` is the final result, suffix included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitKind {
    Pinyin,
    Symbol,
    Panel,
    Voice,
}

/// Whether a commit into a field of this kind may be recorded. Default-deny (ADR 0062 item 3): only the kinds listed here are recorded.
/// `Unspecified` (unknown), `Sensitive` and any kind added to the protocol later are not, until someone audits them.
pub fn records_in(field: InputFieldKind) -> bool {
    matches!(
        field,
        InputFieldKind::Normal
            | InputFieldKind::Url
            | InputFieldKind::Email
            | InputFieldKind::Number
            | InputFieldKind::Terminal
    )
}

/// What the local read path says about the most recent entry (ADR 0062 phase 2). Nothing deletes without [`TailCheck::Match`] (item 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailCheck {
    /// The text before the cursor ends with the most recent entry.
    Match,
    /// The text before the cursor does not end with it: the application changed it (autocorrect, an edit, a caret move) or has not caught up yet. Refuse.
    Mismatch,
    /// No answer: the ledger is empty, the field is not one that records, or the application gives no text before the cursor. The read-free guard applies instead.
    Unknown,
}

/// One committed text. The text is the exact string handed to the framework (voice suffix included).
#[derive(Clone)]
pub struct LedgerEntry {
    text: String,
    code_points: usize,
    kind: CommitKind,
    at: Instant,
    field: InputFieldKind,
}

impl LedgerEntry {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Length of the text in code points (`chars()`), the unit the cap is counted in.
    pub fn code_points(&self) -> usize {
        self.code_points
    }

    pub fn kind(&self) -> CommitKind {
        self.kind
    }

    /// When the commit happened (monotonic clock; never shown or logged).
    pub fn at(&self) -> Instant {
        self.at
    }

    /// The field kind the adapter reported when the text was committed. Always a recordable kind (see [`records_in`]).
    pub fn field(&self) -> InputFieldKind {
        self.field
    }
}

/// Redacted: the text is not printed, so a `{:?}` in a log line cannot leak it.
impl fmt::Debug for LedgerEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LedgerEntry")
            .field("kind", &self.kind)
            .field("field", &self.field)
            .field("code_points", &self.code_points)
            .finish_non_exhaustive()
    }
}

/// The entries of one input context, oldest first.
#[derive(Default, Clone)]
pub struct CommitLedger {
    entries: VecDeque<LedgerEntry>,
    code_points: usize,
}

impl fmt::Debug for CommitLedger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommitLedger")
            .field("entries", &self.entries.len())
            .field("code_points", &self.code_points)
            .finish()
    }
}

impl CommitLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one commit. Only the core's commit helper calls this (through [`GatewaySession`]).
    ///
    /// - An empty text is not a commit: nothing changes.
    /// - A commit that may not be recorded (`field` not in [`records_in`]) or that is longer than [`MAX_CODE_POINTS`] clears the whole ledger. A commit the ledger does not hold must not leave an older entry looking like the most recent one, so every older entry goes too.
    /// - Otherwise the oldest entries are dropped until the new one fits under both caps.
    ///
    /// Returns whether the text was recorded.
    pub fn record(
        &mut self,
        kind: CommitKind,
        field: InputFieldKind,
        text: &str,
        at: Instant,
    ) -> bool {
        if text.is_empty() {
            return false;
        }
        let cp = text.chars().count();
        if !records_in(field) || cp > MAX_CODE_POINTS {
            self.clear();
            return false;
        }
        while self.entries.len() >= MAX_ENTRIES || self.code_points + cp > MAX_CODE_POINTS {
            let Some(oldest) = self.entries.pop_front() else {
                break;
            };
            self.code_points -= oldest.code_points;
        }
        self.code_points += cp;
        self.entries.push_back(LedgerEntry {
            text: text.to_string(),
            code_points: cp,
            kind,
            at,
            field,
        });
        true
    }

    /// Drops every entry.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.code_points = 0;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total code points over all entries.
    pub fn code_points(&self) -> usize {
        self.code_points
    }

    /// Entries from oldest to newest.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &LedgerEntry> {
        self.entries.iter()
    }

    /// The most recent entry, of any kind.
    pub fn last(&self) -> Option<&LedgerEntry> {
        self.entries.back()
    }

    /// Compares the text before the cursor with the most recent entry. `before_cursor` is what the application reports, at least as many code points as the entry has (more is fine).
    /// An empty ledger answers [`TailCheck::Unknown`]. The text is only compared, never stored or logged.
    pub fn check_tail(&self, before_cursor: &str) -> TailCheck {
        match self.entries.back() {
            None => TailCheck::Unknown,
            Some(last) if before_cursor.ends_with(last.text.as_str()) => TailCheck::Match,
            Some(_) => TailCheck::Mismatch,
        }
    }

    /// The most recent entry of one kind (for example the last voice commit).
    pub fn last_of(&self, kind: CommitKind) -> Option<&LedgerEntry> {
        self.entries.iter().rev().find(|entry| entry.kind == kind)
    }
}

/// The one way the frontend core commits text. Records `text` in the session's ledger, then hands it to `commit`, the framework's commit call.
///
/// Recording comes first: if the framework's commit re-enters the core and clears the ledger, nothing stale is left behind. Every commit site in the core goes through here.
pub fn commit_text(
    session: &GatewaySession,
    kind: CommitKind,
    field: InputFieldKind,
    text: &str,
    commit: impl FnOnce(&str),
) {
    session.record_commit(kind, field, text);
    commit(text);
}
