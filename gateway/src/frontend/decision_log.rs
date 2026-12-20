//! Collection points for decision events (decision 0049): records "one decision" into the export buffer (`crate::export`).
//!
//! Each handling path calls only the functions here and never builds protocol messages directly. When export is off (no `export_listen` in the config), each function returns at its first step,
//! without building the payload. Writing to the buffer neither blocks nor fails, so it never affects candidate returns.
//!
//! - Pinyin: take a snapshot before choosing (pre-edit letters, candidate list, each candidate's source); record it only after the commit succeeds. Failed or cancelled choices are not recorded.
//!   Compositions in an input box of a sensitive type (`st.no_learn`) are not recorded.
//! - Speech: one function entry per kind of selection; `SpeechSelection` marks whether a person confirmed it, whether all lanes agreed, whether it was auto-picked when the countdown ended, whether a specific lane was tapped, or a single engine.
//! - Speech miss: an utterance that gave no text, or in which some engines gave none (decision 0053): which engines and why, never what was said.
//! - Retained audio (decision 0056): when the Gateway kept the audio of an utterance, its decision and miss carry the `utterance_id` that names the audio file. Never the audio itself.
//! - Timing (decision 0054): how long the key was held and how long each engine took after release, as plain milliseconds on speech decisions and misses.
//! - Panel input (decision 0054): the frontend reports every segment it committed, and [`pinyin_segments`] records each as a pinyin decision marked `from_segments`.
//! - Correction: a backspace right after commit that undoes the choice records a `Correction` pointing at that decision's `seq`. For voice the frontend reports the undo with the `decision_seq` that `SpeechFinal` carried (decision 0064 step 9).
//!
//! What is recorded is the user's input record: nothing is logged here; the caller's logs contain only counts and status.

use std::time::Duration;

use pinshuo_proto::client as pb;
use pinshuo_proto::ingest::{
    decision_event::Payload, Correction, CorrectionKind, EngineMiss, EngineMissReason, PinyinCandidate, PinyinDecision,
    SpeechDecision, SpeechLane, SpeechMiss, SpeechMissKind, SpeechSelection,
};

use super::pinyin_merge::{Merged, Origin};
use super::session::{Core, SessionState};

/// Maximum number of candidates carried in a pinyin choice snapshot (including the selected one).
const SHOWN_MAX: usize = 10;

/// Snapshot taken before a choice. After a successful commit, [`PinyinSnapshot::commit`] fills in the result and records it into the buffer.
pub(super) struct PinyinSnapshot {
    letters: String,
    rank: u32,
    consumed: u32,
    sources: Vec<String>,
    from_personal_lexicon: bool,
    shown: Vec<PinyinCandidate>,
    backends_total: u32,
}

impl PinyinSnapshot {
    /// Multi-pinyin-backend choice: `merged` is the fused full table, `index` is the selected index, `ids` is the backend list when the composition started (indices of `Source.lane`).
    /// Returns `None` when export is off or the input box is sensitive.
    pub fn multi(
        core: &Core,
        st: &SessionState,
        letters: &str,
        merged: &[Merged],
        index: usize,
        ids: &[String],
        backends_total: usize,
    ) -> Option<Self> {
        if !recording(core, st) {
            return None;
        }
        let chosen = merged.get(index)?;
        let names = |m: &Merged| -> Vec<String> {
            m.sources.iter().filter_map(|s| ids.get(s.lane).cloned()).collect()
        };
        // The selected item must be in `shown`: when it was chosen after SHOWN_MAX, put the first SHOWN_MAX - 1 items together with it.
        let mut shown: Vec<PinyinCandidate> = merged
            .iter()
            .take(SHOWN_MAX)
            .map(|m| PinyinCandidate { text: m.text.clone(), consumed: m.consumed, sources: names(m) })
            .collect();
        if index >= SHOWN_MAX {
            shown.truncate(SHOWN_MAX - 1);
            shown.push(PinyinCandidate { text: chosen.text.clone(), consumed: chosen.consumed, sources: names(chosen) });
        }
        Some(Self {
            letters: letters.to_string(),
            rank: index as u32,
            consumed: chosen.consumed,
            sources: names(chosen),
            from_personal_lexicon: chosen.origin == Origin::Lexicon,
            shown,
            backends_total: backends_total as u32,
        })
    }

    /// Single-pinyin-backend choice: `texts` is the engine's full candidate table, `index` is the selected index, `engine` is this backend's id (empty if unavailable).
    /// The engine does not report the number of letters consumed; it is inferred from the letters remaining in the pre-edit after commit, see [`PinyinSnapshot::commit`].
    pub fn single(core: &Core, st: &SessionState, letters: &str, texts: &[String], index: usize, engine: &str) -> Option<Self> {
        if !recording(core, st) {
            return None;
        }
        let sources: Vec<String> = (!engine.is_empty()).then(|| engine.to_string()).into_iter().collect();
        let mut shown: Vec<PinyinCandidate> = texts
            .iter()
            .take(SHOWN_MAX)
            .map(|text| PinyinCandidate { text: text.clone(), consumed: 0, sources: sources.clone() })
            .collect();
        if index >= SHOWN_MAX {
            if let Some(text) = texts.get(index) {
                shown.truncate(SHOWN_MAX - 1);
                shown.push(PinyinCandidate { text: text.clone(), consumed: 0, sources: sources.clone() });
            }
        }
        Some(Self {
            letters: letters.to_string(),
            rank: index as u32,
            consumed: 0,
            sources,
            from_personal_lexicon: false,
            shown,
            backends_total: 1,
        })
    }

    /// The choice result is in. It is recorded only if committed (`COMMITTED`); after recording, `seq` is kept in the session for a backspace that undoes right after.
    pub fn commit(self, core: &Core, st: &mut SessionState, result: &pb::PinyinResult) {
        st.last_decision_seq = None;
        if result.code != pb::PinyinOutcome::Committed as i32 {
            return;
        }
        // When the engine did not report consumed letters (consumed is 0), infer them as "letters originally in the pre-edit minus letters remaining".
        let consumed = if self.consumed != 0 {
            self.consumed
        } else {
            let left = super::pinyin_multi::letters(&result.preedit).len();
            self.letters.len().saturating_sub(left) as u32
        };
        let payload = PinyinDecision {
            letters: self.letters,
            text: result.commit_text.clone(),
            consumed,
            rank: self.rank,
            sources: self.sources,
            from_personal_lexicon: self.from_personal_lexicon,
            shown: self.shown,
            backends_total: self.backends_total,
            from_segments: false,
        };
        st.last_decision_seq = core.record_decision(|| Payload::Pinyin(payload));
    }
}

/// A backspace right after commit undid the choice: records a correction pointing at the most recent pinyin decision. Takes `last_decision_seq`, so the same decision is never corrected twice.
pub(super) fn undone_by_backspace(core: &Core, st: &mut SessionState) {
    if let Some(target_seq) = st.last_decision_seq.take() {
        core.record_decision(|| {
            Payload::Correction(Correction {
                target_seq,
                kind: CorrectionKind::UndoneByBackspace as i32,
                text: String::new(),
                chosen_engines: Vec::new(),
            })
        });
    }
}

/// The frontend reported that a voice text was undone by a Backspace right after it went in (decision 0064 step 9): records a correction pointing at that speech decision, the same
/// `UndoneByBackspace` the pinyin path records. `target` is the number `SpeechFinal` carried; without it, or when the buffer no longer holds a speech decision under that number (an earlier run of
/// the Gateway, a number that is not one of ours), nothing is recorded: a correction with nothing to point at is worse than none.
pub(super) fn undone_voice(core: &Core, target: Option<u64>) {
    let Some(target_seq) = target.filter(|seq| *seq != 0) else { return };
    if !core.export.as_ref().is_some_and(|buffer| buffer.is_speech_decision(target_seq)) {
        return;
    }
    core.record_decision(|| {
        Payload::Correction(Correction {
            target_seq,
            kind: CorrectionKind::UndoneByBackspace as i32,
            text: String::new(),
            chosen_engines: Vec::new(),
        })
    });
}

/// How long one utterance took (decision 0054): the record key held, the wait from release to the moment the Gateway could go on, and when each engine answered.
/// Plain durations, no text. `Default` is "not known" and is exported as 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SpeechTiming {
    /// Press accepted to release.
    pub hold: Duration,
    /// Release to the moment this was recorded or the lanes had all finished.
    pub wait: Duration,
    /// Release to each engine's final answer, by engine id; engines that did not answer (or whose time is not known) are absent.
    pub answered: Vec<(String, Duration)>,
    /// Decision 0056: the id of the retained audio of this utterance; empty when audio retention is off or no audio was captured.
    pub utterance_id: String,
}

impl SpeechTiming {
    fn answered_ms(&self, engine: &str) -> u32 {
        self.answered.iter().find(|(id, _)| id == engine).map_or(0, |(_, d)| millis(*d))
    }
}

fn millis(d: Duration) -> u32 {
    d.as_millis().min(u128::from(u32::MAX)) as u32
}

/// The final selection of one speech utterance. `lanes` are each engine's own results (engine id, text); only built when export is on.
pub(super) fn speech(
    core: &Core,
    selection: SpeechSelection,
    text: &str,
    chosen_engines: &[String],
    deliberation: Option<Duration>,
    timing: &SpeechTiming,
    lanes: impl FnOnce() -> Vec<(String, String)>,
) -> Option<u64> {
    let seq = core.record_decision(|| {
        Payload::Speech(SpeechDecision {
            lanes: lanes()
                .into_iter()
                .map(|(engine_id, text)| {
                    let answered_ms = timing.answered_ms(&engine_id);
                    SpeechLane { engine_id, text, answered_ms }
                })
                .collect(),
            text: text.to_string(),
            chosen_engines: chosen_engines.to_vec(),
            selection: selection as i32,
            deliberation_ms: deliberation.map_or(0, millis),
            hold_ms: millis(timing.hold),
            wait_ms: millis(timing.wait),
            utterance_id: timing.utterance_id.clone(),
        })
    });
    // Recorded on the latest choice; when the choice card is reopened and a different item is picked, the correction event uses it to point back at this decision.
    if let Some(last) = core.last_choice().as_mut() {
        last.decision_seq = seq;
    }
    seq
}

/// Speech that produced no text, or in which some engines gave none (decision 0053). `engines` are the engines without text and why; it is only built when export is on.
/// The caller decides whether there is anything to record: for `Partial` it calls this only when at least one engine gave no text.
pub(super) fn speech_miss(
    core: &Core,
    kind: SpeechMissKind,
    timing: &SpeechTiming,
    engines: impl FnOnce() -> Vec<(String, EngineMissReason)>,
) {
    core.record_decision(|| {
        Payload::SpeechMiss(SpeechMiss {
            kind: kind as i32,
            engines: engines()
                .into_iter()
                .map(|(engine_id, reason)| EngineMiss { engine_id, reason: reason as i32 })
                .collect(),
            hold_ms: millis(timing.hold),
            wait_ms: millis(timing.wait),
            utterance_id: timing.utterance_id.clone(),
        })
    });
}

/// Panel input (decision 0054): the frontend reported the segments it committed. Each becomes one pinyin decision with `from_segments` set.
/// The Gateway did not see the merged candidate list, so `sources`, `from_personal_lexicon` and `backends_total` stay empty ("unknown"). A segment that breaks the limits was already
/// rejected by the caller; this only records. Nothing happens when export is off or the input box is sensitive. No correction is tracked for these (`last_decision_seq` is left alone).
pub(super) fn pinyin_segments(core: &Core, st: &SessionState, segments: &[pb::SelectedSegment]) {
    if !recording(core, st) {
        return;
    }
    for segment in segments {
        core.record_decision(|| {
            let whole = segment.letters.len() as u32;
            Payload::Pinyin(PinyinDecision {
                letters: segment.letters.clone(),
                text: segment.text.clone(),
                consumed: if segment.consumed == 0 || segment.consumed > whole { whole } else { segment.consumed },
                rank: segment.rank,
                sources: Vec::new(),
                from_personal_lexicon: false,
                shown: segment
                    .shown
                    .iter()
                    .take(SHOWN_MAX)
                    .map(|c| PinyinCandidate { text: c.text.clone(), consumed: c.consumed, sources: Vec::new() })
                    .collect(),
                backends_total: 0,
                from_segments: true,
            })
        });
    }
}

/// On a reopened choice card, a person picked a different item: records a correction pointing at this speech's original decision, carrying the newly chosen text and engine.
/// Not recorded when the original decision was not recorded (export was off at the time, or it was cancelled), since the correction then has nothing to point to.
pub(super) fn rechosen(core: &Core, target_seq: Option<u64>, text: &str, chosen_engines: &[String]) {
    let Some(target_seq) = target_seq else { return };
    core.record_decision(|| {
        Payload::Correction(Correction {
            target_seq,
            kind: CorrectionKind::Rechosen as i32,
            text: text.to_string(),
            chosen_engines: chosen_engines.to_vec(),
        })
    });
}

fn recording(core: &Core, st: &SessionState) -> bool {
    core.export.is_some() && !st.no_learn
}
