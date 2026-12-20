//! The named lifecycle of one voice input (decision 0064, step 1), shared by the Gateway and the frontend core.
//!
//! An utterance moves through [`Stage`]s and ends in exactly one [`Outcome`]. The legal moves are one table ([`Stage::can_go_to`], [`Stage::can_end_with`]), not flags kept at each emit site.
//! Each side holds its own [`Lifecycle`] and reads where the utterance is from it, never from separate flags: the Gateway in `Segment` (`speech.rs`, where the taps hang on its stage edges), the frontend core in `VoiceController` (`voice.rs`).
//! No text, audio or engine output lives here, only stage names, so nothing here can reach a log.
//!
//! ```text
//! Captured -> Recognizing -> Merging -> Selecting -> Finalizing -> Committed -> Settled
//!                  \             \          \            ^
//!                   \             +----------+-----------+   (agreement, or one kind of text: Selecting is skipped)
//!                    +-> Finalizing (single engine: no Merging, no Selecting; a tapped lane may also finish while still Captured)
//! any stage before Committed -> Cancelled | Failed        Captured, Recognizing, Merging -> Missed        Committed -> Undone
//! ```
//!
//! Who owns what: the Gateway sees an utterance up to `Finalizing`, where `SpeechFinal` is pushed. `Committed` and what follows happen in the frontend core (commit ledger, decision 0062); the Gateway
//! only knows them through the types here, so both sides use the same names.

/// Where an utterance is. Listed in the order a normal voice input passes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Key down to key up: the audio is being taken.
    Captured,
    /// The engines are working on it.
    Recognizing,
    /// Reading merge, slot alignment and vote across engines.
    Merging,
    /// Agreement, the countdown, or a person's choice picks the text.
    Selecting,
    /// Vocabulary replacement is behind it; the inline chain runs (decision 0060). Ends with `SpeechFinal`.
    Finalizing,
    /// Inserted into the application; the commit ledger has it (decision 0062).
    Committed,
}

/// How an utterance ended. Every utterance has exactly one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// The person cancelled (`SpeechCancel`, Esc on the card).
    Cancelled,
    /// The Gateway ended the segment without the person asking: focus loss, the event stream closed, the session closed. Kept apart from `Cancelled` so statistics do not count it as a choice.
    Lost,
    /// No sound or no text came out. The decision log's `SpeechMiss` (decision 0053).
    Missed,
    /// An error ended it (engine failure, no backend, no event stream).
    Failed,
    /// The person undid the commit (decision 0062).
    Undone,
    /// The undo window passed with the text in place.
    Settled,
}

/// Which process moves an utterance out of a stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Gateway,
    Frontend,
}

impl Stage {
    pub const ALL: [Stage; 6] =
        [Stage::Captured, Stage::Recognizing, Stage::Merging, Stage::Selecting, Stage::Finalizing, Stage::Committed];

    pub fn name(self) -> &'static str {
        match self {
            Stage::Captured => "captured",
            Stage::Recognizing => "recognizing",
            Stage::Merging => "merging",
            Stage::Selecting => "selecting",
            Stage::Finalizing => "finalizing",
            Stage::Committed => "committed",
        }
    }

    /// The process that leaves this stage. `Finalizing` is the Gateway's last: it pushes `SpeechFinal` and the frontend takes over.
    pub fn side(self) -> Side {
        match self {
            Stage::Committed => Side::Frontend,
            _ => Side::Gateway,
        }
    }

    /// The forward moves. A single engine has no `Merging`; agreement or one kind of text has no `Selecting`; tapping a lane (`PICK_LANE`) finishes the utterance at once, even while the key is still down. Nothing goes back.
    pub fn can_go_to(self, next: Stage) -> bool {
        use Stage::*;
        matches!(
            (self, next),
            (Captured, Recognizing | Finalizing)
                | (Recognizing, Merging | Finalizing)
                | (Merging, Selecting | Finalizing)
                | (Selecting, Finalizing)
                | (Finalizing, Committed)
        )
    }

    /// The outcomes an utterance may end with from this stage. Nothing a person did can reach back before `Committed`'s own outcomes, and the Gateway cannot cancel after `SpeechFinal` is out.
    pub fn can_end_with(self, outcome: Outcome) -> bool {
        use Outcome::*;
        use Stage::*;
        matches!(
            (self, outcome),
            (Captured | Recognizing | Merging, Missed)
                | (Captured | Recognizing | Merging | Selecting, Cancelled | Lost)
                | (Captured | Recognizing | Merging | Selecting | Finalizing, Failed)
                | (Committed, Undone | Settled)
        )
    }
}

/// The state of one utterance: in flight at a stage, or done with its outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    At(Stage),
    Done(Outcome),
}

/// A move the table does not allow. It carries the two names so a caller can log them; there is no text in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejected {
    pub from: State,
    pub to: State,
}

/// One utterance's lifecycle. `id` is the `utterance_id` of decision 0056 (empty when no audio is retained; the lifecycle does not depend on it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lifecycle {
    id: String,
    state: State,
    reopened: bool,
}

impl Lifecycle {
    /// A new utterance at key down.
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into(), state: State::At(Stage::Captured), reopened: false }
    }

    /// A choice card reopened after the utterance ended (decision 0049 `rechosen`). The first utterance already has its outcome and keeps it, so this is a new lifecycle for the same id,
    /// entered at `Selecting`, and it ends with its own outcome.
    pub fn reopened(id: impl Into<String>) -> Self {
        Self { id: id.into(), state: State::At(Stage::Selecting), reopened: true }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn is_reopened(&self) -> bool {
        self.reopened
    }

    pub fn stage(&self) -> Option<Stage> {
        match self.state {
            State::At(stage) => Some(stage),
            State::Done(_) => None,
        }
    }

    pub fn outcome(&self) -> Option<Outcome> {
        match self.state {
            State::At(_) => None,
            State::Done(outcome) => Some(outcome),
        }
    }

    /// Moves forward. On a move the table does not allow, nothing changes.
    pub fn advance(&mut self, next: Stage) -> Result<(), Rejected> {
        match self.state {
            State::At(stage) if stage.can_go_to(next) => {
                self.state = State::At(next);
                Ok(())
            }
            from => Err(Rejected { from, to: State::At(next) }),
        }
    }

    /// Moves forward to `target`, through the stages in between when the table has no direct move. For a side that only learns where the utterance is when a message arrives: the frontend core is told
    /// "the choice card is open" while the key is still down, and the Gateway has been through `Recognizing` and `Merging` by then. Already at `target` is not a move. Going back, or onto a stage
    /// the path cannot reach, is rejected and changes nothing.
    pub fn reach(&mut self, target: Stage) -> Result<(), Rejected> {
        let State::At(from) = self.state else {
            return Err(Rejected { from: self.state, to: State::At(target) });
        };
        if from == target {
            return Ok(());
        }
        if from.can_go_to(target) {
            self.state = State::At(target);
            return Ok(());
        }
        let position = |stage: Stage| Stage::ALL.iter().position(|candidate| *candidate == stage);
        let (Some(here), Some(there)) = (position(from), position(target)) else {
            return Err(Rejected { from: self.state, to: State::At(target) });
        };
        let path = Stage::ALL.get(here + 1..=there).unwrap_or(&[]);
        let walkable = !path.is_empty() && path.iter().fold((true, from), |(ok, at), next| (ok && at.can_go_to(*next), *next)).0;
        if !walkable {
            return Err(Rejected { from: self.state, to: State::At(target) });
        }
        self.state = State::At(target);
        Ok(())
    }

    /// Ends the utterance. A second call is rejected: an utterance has exactly one outcome.
    pub fn finish(&mut self, outcome: Outcome) -> Result<(), Rejected> {
        match self.state {
            State::At(stage) if stage.can_end_with(outcome) => {
                self.state = State::Done(outcome);
                Ok(())
            }
            from => Err(Rejected { from, to: State::Done(outcome) }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTCOMES: [Outcome; 6] = [Outcome::Cancelled, Outcome::Lost, Outcome::Missed, Outcome::Failed, Outcome::Undone, Outcome::Settled];

    #[test]
    fn the_stages_are_listed_in_order_and_named_once() {
        let names: Vec<_> = Stage::ALL.iter().map(|stage| stage.name()).collect();
        assert_eq!(names, ["captured", "recognizing", "merging", "selecting", "finalizing", "committed"]);
    }

    #[test]
    fn only_the_listed_forward_moves_are_allowed() {
        let mut allowed = Vec::new();
        for from in Stage::ALL {
            for to in Stage::ALL {
                if from.can_go_to(to) {
                    allowed.push((from, to));
                }
            }
        }
        use Stage::*;
        assert_eq!(
            allowed,
            [
                (Captured, Recognizing),
                (Captured, Finalizing),
                (Recognizing, Merging),
                (Recognizing, Finalizing),
                (Merging, Selecting),
                (Merging, Finalizing),
                (Selecting, Finalizing),
                (Finalizing, Committed),
            ]
        );
    }

    #[test]
    fn nothing_goes_back_or_stays() {
        let rank = |stage: Stage| Stage::ALL.iter().position(|s| *s == stage).unwrap();
        for from in Stage::ALL {
            for to in Stage::ALL {
                if from.can_go_to(to) {
                    assert!(rank(to) > rank(from), "{} -> {} goes back", from.name(), to.name());
                }
            }
        }
    }

    #[test]
    fn every_stage_reaches_an_outcome_and_every_stage_is_reachable() {
        for stage in Stage::ALL {
            assert!(OUTCOMES.iter().any(|o| stage.can_end_with(*o)), "{} has no way out", stage.name());
        }
        let mut seen = vec![Stage::Captured];
        let mut frontier = vec![Stage::Captured];
        while let Some(from) = frontier.pop() {
            for to in Stage::ALL {
                if from.can_go_to(to) && !seen.contains(&to) {
                    seen.push(to);
                    frontier.push(to);
                }
            }
        }
        assert_eq!(seen.len(), Stage::ALL.len(), "a stage cannot be reached from Captured");
    }

    #[test]
    fn the_outcomes_each_stage_allows() {
        use Outcome::*;
        use Stage::*;
        let expect = |stage: Stage| -> Vec<Outcome> { OUTCOMES.iter().copied().filter(|o| stage.can_end_with(*o)).collect() };
        assert_eq!(expect(Captured), [Cancelled, Lost, Missed, Failed]);
        assert_eq!(expect(Recognizing), [Cancelled, Lost, Missed, Failed]);
        assert_eq!(expect(Merging), [Cancelled, Lost, Missed, Failed]);
        // A person chose or the countdown ran: it is text, so it cannot be a miss.
        assert_eq!(expect(Selecting), [Cancelled, Lost, Failed]);
        // SpeechFinal is the point of no return for a cancel.
        assert_eq!(expect(Finalizing), [Failed]);
        assert_eq!(expect(Committed), [Undone, Settled]);
    }

    #[test]
    fn the_gateway_owns_everything_up_to_finalizing() {
        for stage in Stage::ALL {
            let expected = if stage == Stage::Committed { Side::Frontend } else { Side::Gateway };
            assert_eq!(stage.side(), expected, "{}", stage.name());
        }
    }

    fn walk(path: &[Stage]) -> Lifecycle {
        let mut life = Lifecycle::new("u1");
        for stage in path {
            life.advance(*stage).unwrap_or_else(|r| panic!("rejected {r:?}"));
        }
        life
    }

    #[test]
    fn a_multi_engine_utterance_with_a_choice_runs_the_whole_way() {
        use Stage::*;
        let mut life = walk(&[Recognizing, Merging, Selecting, Finalizing, Committed]);
        assert_eq!(life.stage(), Some(Committed));
        assert_eq!(life.state(), State::At(Committed));
        assert_eq!(life.outcome(), None);
        life.finish(Outcome::Settled).unwrap();
        assert_eq!(life.outcome(), Some(Outcome::Settled));
        assert_eq!(life.stage(), None);
    }

    #[test]
    fn agreement_and_single_engine_skip_stages() {
        use Stage::*;
        walk(&[Recognizing, Merging, Finalizing, Committed]);
        walk(&[Recognizing, Finalizing, Committed]);
    }

    #[test]
    fn tapping_a_lane_can_finish_an_utterance_while_the_key_is_still_down() {
        let mut life = walk(&[Stage::Finalizing]);
        assert_eq!(life.stage(), Some(Stage::Finalizing));
        assert!(life.finish(Outcome::Cancelled).is_err());
        life.advance(Stage::Committed).unwrap();
    }

    #[test]
    fn a_move_the_table_forbids_changes_nothing() {
        let mut life = Lifecycle::new("u1");
        let before = life.clone();
        let rejected = life.advance(Stage::Committed).unwrap_err();
        assert_eq!(rejected, Rejected { from: State::At(Stage::Captured), to: State::At(Stage::Committed) });
        assert_eq!(life, before);
        let rejected = life.finish(Outcome::Settled).unwrap_err();
        assert_eq!(rejected.to, State::Done(Outcome::Settled));
        assert_eq!(life, before);
    }

    #[test]
    fn an_utterance_has_exactly_one_outcome() {
        let mut life = walk(&[Stage::Recognizing]);
        life.finish(Outcome::Missed).unwrap();
        assert!(life.finish(Outcome::Failed).is_err());
        assert!(life.finish(Outcome::Missed).is_err());
        assert!(life.advance(Stage::Merging).is_err());
        assert_eq!(life.outcome(), Some(Outcome::Missed));
    }

    #[test]
    fn a_cancel_after_speech_final_is_rejected() {
        let mut life = walk(&[Stage::Recognizing, Stage::Finalizing]);
        assert!(life.finish(Outcome::Cancelled).is_err());
        assert_eq!(life.stage(), Some(Stage::Finalizing));
    }

    #[test]
    fn a_reopened_choice_card_is_a_new_lifecycle_for_the_same_utterance() {
        let mut first = walk(&[Stage::Recognizing, Stage::Merging, Stage::Selecting, Stage::Finalizing]);
        first.advance(Stage::Committed).unwrap();
        first.finish(Outcome::Settled).unwrap();

        let mut again = Lifecycle::reopened(first.id());
        assert!(again.is_reopened() && !first.is_reopened());
        assert_eq!(again.id(), first.id());
        assert_eq!(again.stage(), Some(Stage::Selecting));
        again.advance(Stage::Finalizing).unwrap();
        // The first lifecycle keeps its outcome.
        assert_eq!(first.outcome(), Some(Outcome::Settled));
    }

    #[test]
    fn the_lifecycle_does_not_need_an_id() {
        // Without audio retention the id is empty (decision 0056); that must not matter.
        let mut life = Lifecycle::new("");
        life.advance(Stage::Recognizing).unwrap();
        assert_eq!(life.id(), "");
    }

    #[test]
    fn reach_walks_the_normal_path_and_never_goes_back() {
        let mut life = Lifecycle::new("");
        // The choice card arrives while the key is still down: Recognizing and Merging happened in the Gateway.
        assert!(life.reach(Stage::Selecting).is_ok());
        assert_eq!(life.stage(), Some(Stage::Selecting));
        assert!(life.reach(Stage::Selecting).is_ok(), "already there is not a move");
        assert!(life.reach(Stage::Recognizing).is_err());
        assert_eq!(life.stage(), Some(Stage::Selecting), "a rejected move changes nothing");
        assert!(life.reach(Stage::Finalizing).is_ok());
        assert!(life.reach(Stage::Committed).is_ok());
        assert!(life.reach(Stage::Finalizing).is_err());
    }

    #[test]
    fn reach_takes_the_direct_move_the_table_allows() {
        let mut life = Lifecycle::new("");
        assert!(life.reach(Stage::Finalizing).is_ok(), "a tapped lane finishes while the key is down");
        assert_eq!(life.stage(), Some(Stage::Finalizing));
    }

    #[test]
    fn reach_from_every_stage_to_every_later_stage_is_allowed_and_to_every_earlier_one_is_not() {
        for (i, from) in Stage::ALL.iter().enumerate() {
            for (j, to) in Stage::ALL.iter().enumerate() {
                let mut life = Lifecycle::new("");
                life.state = State::At(*from);
                let moved = life.reach(*to).is_ok();
                assert_eq!(moved, j >= i, "{from:?} -> {to:?}");
                assert_eq!(life.stage(), Some(if moved { *to } else { *from }));
            }
        }
    }

    #[test]
    fn reach_after_an_outcome_is_rejected() {
        let mut life = Lifecycle::new("");
        life.finish(Outcome::Cancelled).unwrap();
        assert!(life.reach(Stage::Recognizing).is_err());
        assert_eq!(life.outcome(), Some(Outcome::Cancelled));
    }
}
