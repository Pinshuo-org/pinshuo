//! The named lifecycle of one pinyin input (decision 0071), the pinyin counterpart of [`crate::lifecycle`] (decision 0064).
//!
//! One lifecycle is one *commit attempt*: it starts with the first letter of a composition and ends in exactly one [`Outcome`]. A composition that commits part of its letters and goes on is two
//! lifecycles: the first ends at the commit, the second starts at once for the letters that are left.
//!
//! ```text
//! Composing -> Committed -> Settled | Undone
//!     \
//!      +-> Cancelled | Lost | Failed
//! ```
//!
//! Pinyin has fewer stages than voice because the work that voice splits into `Recognizing`, `Merging` and `Selecting` happens key by key here: paging, highlighting and the lanes of several backends are all
//! still `Composing`. There is no `Finalizing` (no text chain runs before the commit) and no `Missed` (a composition that gives nothing was cancelled).
//!
//! The outcomes are the ones of the voice lifecycle ([`Outcome`]), with the same meaning where they apply: `Cancelled` (the person ended the composition without a commit: Esc, backspace down to nothing),
//! `Lost` (it ended without the person asking: focus left, the application reset the field, the Gateway lost the composition), `Failed` (a call failed), `Undone` (the first key after the commit was
//! Backspace) and `Settled` (the commit stayed).
//!
//! Only stage and outcome names live here, never letters or text, so nothing here can reach a log.

use crate::lifecycle::Outcome;

/// Where a pinyin input is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PinyinStage {
    /// Letters are being typed: the pre-edit exists and candidates are shown, paged and re-ranked.
    Composing,
    /// A candidate (or the pre-edit itself) went into the application.
    Committed,
}

impl PinyinStage {
    pub const ALL: [PinyinStage; 2] = [PinyinStage::Composing, PinyinStage::Committed];

    pub fn name(self) -> &'static str {
        match self {
            PinyinStage::Composing => "composing",
            PinyinStage::Committed => "committed",
        }
    }

    /// The forward moves. Nothing goes back.
    pub fn can_go_to(self, next: PinyinStage) -> bool {
        matches!((self, next), (PinyinStage::Composing, PinyinStage::Committed))
    }

    /// The outcomes an input may end with from this stage. A composition has no text in the application yet, so it cannot be undone or settled; a commit cannot be cancelled.
    pub fn can_end_with(self, outcome: Outcome) -> bool {
        matches!(
            (self, outcome),
            (PinyinStage::Composing, Outcome::Cancelled | Outcome::Lost | Outcome::Failed) | (PinyinStage::Committed, Outcome::Undone | Outcome::Settled)
        )
    }
}

/// The state of one input: in flight at a stage, or done with its outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinyinState {
    At(PinyinStage),
    Done(Outcome),
}

/// A move the table does not allow. Names only, no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejected {
    pub from: PinyinState,
    pub to: PinyinState,
}

/// One pinyin input's lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinyinLifecycle {
    state: PinyinState,
}

impl Default for PinyinLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl PinyinLifecycle {
    /// A new input at its first letter.
    pub fn new() -> Self {
        Self { state: PinyinState::At(PinyinStage::Composing) }
    }

    pub fn state(&self) -> PinyinState {
        self.state
    }

    pub fn stage(&self) -> Option<PinyinStage> {
        match self.state {
            PinyinState::At(stage) => Some(stage),
            PinyinState::Done(_) => None,
        }
    }

    pub fn outcome(&self) -> Option<Outcome> {
        match self.state {
            PinyinState::At(_) => None,
            PinyinState::Done(outcome) => Some(outcome),
        }
    }

    /// Moves forward. On a move the table does not allow, nothing changes.
    pub fn advance(&mut self, next: PinyinStage) -> Result<(), Rejected> {
        match self.state {
            PinyinState::At(stage) if stage.can_go_to(next) => {
                self.state = PinyinState::At(next);
                Ok(())
            }
            from => Err(Rejected { from, to: PinyinState::At(next) }),
        }
    }

    /// Ends the input. A second call is rejected: an input has exactly one outcome.
    pub fn finish(&mut self, outcome: Outcome) -> Result<(), Rejected> {
        match self.state {
            PinyinState::At(stage) if stage.can_end_with(outcome) => {
                self.state = PinyinState::Done(outcome);
                Ok(())
            }
            from => Err(Rejected { from, to: PinyinState::Done(outcome) }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTCOMES: [Outcome; 6] = [Outcome::Cancelled, Outcome::Lost, Outcome::Missed, Outcome::Failed, Outcome::Undone, Outcome::Settled];

    #[test]
    fn the_stages_are_named_once_and_in_order() {
        let names: Vec<_> = PinyinStage::ALL.iter().map(|stage| stage.name()).collect();
        assert_eq!(names, ["composing", "committed"]);
    }

    #[test]
    fn composing_goes_to_committed_and_nothing_goes_back_or_stays() {
        use PinyinStage::*;
        assert!(Composing.can_go_to(Committed));
        assert!(!Committed.can_go_to(Composing));
        assert!(!Composing.can_go_to(Composing));
        assert!(!Committed.can_go_to(Committed));
    }

    #[test]
    fn the_outcomes_each_stage_allows() {
        use Outcome::*;
        use PinyinStage::*;
        let expect = |stage: PinyinStage| -> Vec<Outcome> { OUTCOMES.iter().copied().filter(|o| stage.can_end_with(*o)).collect() };
        // Nothing is in the application yet: it can be dropped in three ways, but not undone or settled, and a pinyin input has no "no text" outcome.
        assert_eq!(expect(Composing), [Cancelled, Lost, Failed]);
        // Once the text is in, only what happens to it afterwards is left.
        assert_eq!(expect(Committed), [Undone, Settled]);
    }

    #[test]
    fn a_commit_runs_the_whole_way() {
        let mut life = PinyinLifecycle::new();
        assert_eq!(life.stage(), Some(PinyinStage::Composing));
        life.advance(PinyinStage::Committed).unwrap();
        assert_eq!(life.state(), PinyinState::At(PinyinStage::Committed));
        assert_eq!(life.outcome(), None);
        life.finish(Outcome::Undone).unwrap();
        assert_eq!(life.outcome(), Some(Outcome::Undone));
        assert_eq!(life.stage(), None);
    }

    #[test]
    fn a_dropped_composition_ends_without_a_commit() {
        for outcome in [Outcome::Cancelled, Outcome::Lost, Outcome::Failed] {
            let mut life = PinyinLifecycle::new();
            life.finish(outcome).unwrap();
            assert_eq!(life.outcome(), Some(outcome));
            assert!(life.advance(PinyinStage::Committed).is_err(), "an ended input does not commit");
        }
    }

    #[test]
    fn an_input_has_exactly_one_outcome() {
        let mut life = PinyinLifecycle::new();
        life.finish(Outcome::Cancelled).unwrap();
        for outcome in OUTCOMES {
            assert!(life.finish(outcome).is_err());
        }
        assert_eq!(life.outcome(), Some(Outcome::Cancelled));
    }

    #[test]
    fn a_move_the_table_forbids_changes_nothing() {
        let mut life = PinyinLifecycle::new();
        let before = life.clone();
        let rejected = life.finish(Outcome::Settled).unwrap_err();
        assert_eq!(rejected, Rejected { from: PinyinState::At(PinyinStage::Composing), to: PinyinState::Done(Outcome::Settled) });
        assert_eq!(life, before);
        life.advance(PinyinStage::Committed).unwrap();
        let before = life.clone();
        assert!(life.finish(Outcome::Cancelled).is_err(), "a commit cannot be cancelled");
        assert!(life.advance(PinyinStage::Composing).is_err());
        assert_eq!(life, before);
    }

    #[test]
    fn every_stage_has_a_way_out() {
        for stage in PinyinStage::ALL {
            assert!(OUTCOMES.iter().any(|o| stage.can_end_with(*o)), "{} has no way out", stage.name());
        }
    }
}
