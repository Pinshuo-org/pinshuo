//! Speech engine comparison (decision 0053). Counts only, never text.
//!
//! Every multi-engine speech decision carries each engine's own result (`lanes`). From them the report tells how often the engines agreed, which engine a person
//! picked when they did not, and how each engine's result lines up with the majority. The engine texts are compared inside the process and are never put in a response.
//!
//! Definitions:
//! - A lane is *empty* when the engine gave no text. Empty lanes are not compared; they are counted separately (`empty`), as a failure signal.
//! - Two texts are the same when they are equal after dropping everything that is not a letter or a digit and lower-casing, so punctuation and spaces do not count as a disagreement.
//! - A decision is *comparable* when at least two lanes have text. It is *unanimous* when all of them are the same and *contested* otherwise.
//! - The *majority* of a decision is the one text that more lanes gave than any other, and at least two lanes. With no such text (a tie, or all different) there is no majority.
//! - A decision is *human* when a person decided it: confirmed on the choice card (`human_confirm`), or re-chosen later. Only those carry a trustworthy label (decision 0007 item 7);
//!   automatic choices (agreement, countdown, a single engine) say nothing about which engine was right. `human_cards` and `human_won` count only human decisions.
//! - An engine *won* a human decision when it is among the engines of the chosen item (`chosen_engines`). Each engine with text on that card had one chance. A decision that names no engine (a composed sentence) is not scored.
//! - `overrode_majority` counts human decisions where a majority existed and the person chose something else.
//! - **Misses** come from `speech_miss` events (decision 0053), which list the engines that gave no text. An engine's `failed` and `blank` counts come from every miss;
//!   its `no_speech` only from *partial* misses (other engines did hear something), because when nobody heard anything the engine is not at fault.
//!   An engine's attempts are `lanes + no_speech + failed + timeout + blank`: a lane is either in a decision (it gave text) or in a miss (it did not), never both.
//! - **Undo** (decision 0064 step 9): a voice text whose first key afterwards was Backspace is exported as an `undone_by_backspace` correction. Such a decision is counted in `undone` (and in `undone` of the engines that
//!   produced the chosen text) and in nothing else here. The undo rate is `undone / (decisions + undone)`, and for an engine `undone / (chosen + undone)`. Only the first key after the commit counts, so it is a floor.
//! - **Offers** (decision 0095): for cards confirmed from the fork view, how often the final reading differs from the suggested one and from the one first offered, with
//!   trial cards apart from the usual ones. A card left to Enter or the countdown without touching the fork view says nothing and is not in it.
//! - **Timing** (decision 0054): how long the key was held and the wait after release, over the decisions and misses that say (a zero means "not said" and is left out), and for each engine
//!   how long after release its text arrived (`answered`). They are summarised as a count, the median and the 90th percentile (nearest rank). `timeout` is an engine that did not answer
//!   before the Gateway's time limit; before decision 0054 these were counted as `failed`, and old events still are.
//! - **Answer time by key-hold length** (`answered_by_hold`): the same answer times split by how long the key was held, so that a slower engine can be told from longer speech.
//!   It takes the decisions that say both times. Engines that did not answer are not in it, so it says nothing about timeouts.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::dataset::Dataset;
use crate::model::{Decision, Kind, Lane, MissKind, MissReason, Selection, Timing};
use crate::stats::{date_string, local_day, MAX_DAYS};

/// Median and 90th percentile of a set of durations in milliseconds, with how many there were. All zero when there are none.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Spread {
    pub count: u64,
    pub p50_ms: u32,
    pub p90_ms: u32,
}

impl Spread {
    /// Nearest-rank percentiles. Zeros ("not said") are dropped first.
    fn of(mut values: Vec<u32>) -> Self {
        values.retain(|v| *v > 0);
        values.sort_unstable();
        let at = |p: usize| values[(p * values.len()).div_ceil(100).max(1) - 1];
        if values.is_empty() {
            return Self::default();
        }
        Self {
            count: values.len() as u64,
            p50_ms: at(50),
            p90_ms: at(90),
        }
    }
}

/// Key-hold buckets: `(label in seconds, max inclusive in milliseconds)`. The last one is open-ended.
const HOLDS: [(&str, u32); 5] = [
    ("<5", 4_999),
    ("5-10", 9_999),
    ("10-20", 19_999),
    ("20-40", 39_999),
    ("40+", u32::MAX),
];

/// An engine's answer times over the utterances whose key was held for the length in `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HoldSpread {
    pub label: &'static str,
    #[serde(flatten)]
    pub answered: Spread,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct EngineReport {
    /// Decisions in which this engine had a lane (with or without text).
    pub lanes: u64,
    /// Lanes with no text.
    pub empty: u64,
    /// Human decisions with comparable lanes on which this engine had text.
    pub human_cards: u64,
    /// Of those, the ones where this engine's text was the one chosen.
    pub human_won: u64,
    /// Decisions with a majority in which this engine had text.
    pub majority_cases: u64,
    /// Of those, the ones where this engine's text was the majority text.
    pub majority_agree: u64,
    /// Utterances other engines heard but this one did not (partial misses only).
    pub no_speech: u64,
    /// Utterances in which this engine failed: an error or a lost connection (and, in events from before decision 0054, also a missing answer in time).
    pub failed: u64,
    /// Utterances in which this engine did not answer before the Gateway's time limit (decision 0054).
    pub timeout: u64,
    /// Utterances in which this engine answered with blank text.
    pub blank: u64,
    /// Utterances the user cancelled while this engine was still recognising.
    pub pending: u64,
    /// How long after release this engine's text arrived (decision 0054).
    pub answered: Spread,
    /// `answered` split by how long the key was held: one item per bucket, shortest first.
    pub answered_by_hold: Vec<HoldSpread>,
    /// Utterances whose chosen text came from this engine and stayed (not undone). `undone / (chosen + undone)` is the engine's undo rate (decision 0064 step 9).
    pub chosen: u64,
    /// Utterances whose chosen text came from this engine and were undone by Backspace right after they went in.
    pub undone: u64,
}

/// What people did with what the fork view offered (decision 0095), over the decisions whose card was confirmed from the fork view.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OfferTally {
    /// Decisions, not undone.
    pub decisions: u64,
    /// Decisions undone by Backspace.
    pub undone: u64,
    /// Forks of the decisions not undone.
    pub forks: u64,
    /// Forks that ended on another reading than the suggested one.
    pub off_suggestion: u64,
    /// Forks that ended on another reading than the one first offered.
    pub changed: u64,
    /// Forks the chaining rule holds for.
    pub qualified: u64,
    /// Of those, the ones changed.
    pub qualified_changed: u64,
    /// Time the card took.
    pub deliberation: Spread,
}

/// `usual` cards against `trial` ones (nothing chained in advance, readings in reverse order): the difference between the two
/// `qualified_changed / qualified` rates is how much the offer sways the pick.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OfferReport {
    pub usual: OfferTally,
    pub trial: OfferTally,
}

/// Counts one measured decision; returns whether it was a trial card, or `None` when it was not measured.
fn note_offer(report: &mut OfferReport, offers: &[u32], undone: bool) -> Option<bool> {
    let trial = offers.first()? & 16 != 0;
    let tally = if trial { &mut report.trial } else { &mut report.usual };
    if undone {
        tally.undone += 1;
        return Some(trial);
    }
    tally.decisions += 1;
    for flags in offers {
        tally.forks += 1;
        tally.off_suggestion += u64::from(flags & 2 != 0);
        tally.changed += u64::from(flags & 8 != 0);
        tally.qualified += u64::from(flags & 4 != 0);
        tally.qualified_changed += u64::from(flags & 12 == 12);
    }
    Some(trial)
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct SpeechReport {
    pub from: String,
    pub to: String,
    pub days: u32,
    /// All speech decisions in the window that were not undone.
    pub decisions: u64,
    /// Speech decisions in the window that were undone by Backspace right after the text went in (decision 0064 step 9). `undone / (decisions + undone)` is the undo rate.
    /// They count nowhere else in this report: an undone utterance says nothing about how the engines compared.
    pub undone: u64,
    /// Decisions with at least two lanes that had text.
    pub comparable: u64,
    pub unanimous: u64,
    pub contested: u64,
    /// Human decisions among the comparable ones.
    pub human: u64,
    /// Comparable decisions that had a majority.
    pub with_majority: u64,
    /// Human decisions with a majority where the person chose something else.
    pub overrode_majority: u64,
    /// Utterances nobody heard anything in.
    pub no_speech: u64,
    /// Utterances in which every engine failed.
    pub all_failed: u64,
    /// Utterances cancelled after the key was released, before the result.
    pub cancelled: u64,
    /// Utterances in which some engines gave text and some did not.
    pub partial: u64,
    /// How long the record key was held, over decisions and misses (decision 0054): about the length of what was said.
    pub hold: Spread,
    /// The wait from release until the Gateway could go on: every engine finished, or the person gave up (decision 0054).
    pub wait: Spread,
    pub engines: BTreeMap<String, EngineReport>,
    pub offers: OfferReport,
}

/// Text key for comparing lanes: letters and digits only, lower-cased.
fn key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The text more lanes gave than any other, and at least two. `keys` are the keys of the non-empty lanes.
fn majority(keys: &[String]) -> Option<&str> {
    let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
    for k in keys {
        *counts.entry(k.as_str()).or_insert(0) += 1;
    }
    let mut ranked: Vec<(&str, u32)> = counts.into_iter().collect();
    ranked.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    match ranked.as_slice() {
        [(text, n), rest @ ..] if *n >= 2 && rest.first().is_none_or(|(_, second)| second < n) => {
            Some(*text)
        }
        _ => None,
    }
}

fn is_human(d: &Decision, selection: Selection) -> bool {
    selection == Selection::HumanConfirm || d.rechosen
}

pub fn speech_report(
    dataset: &Dataset,
    end_day: i64,
    days: u32,
    offset_minutes: i32,
) -> SpeechReport {
    let days = days.clamp(1, MAX_DAYS);
    let start = end_day - i64::from(days) + 1;
    let mut r = SpeechReport {
        from: date_string(start),
        to: date_string(end_day),
        days,
        ..SpeechReport::default()
    };
    let (mut holds, mut waits) = (Vec::new(), Vec::new());
    let mut answered: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let mut by_hold: BTreeMap<String, [Vec<u32>; HOLDS.len()]> = BTreeMap::new();
    let mut took: [Vec<u32>; 2] = Default::default();
    let mut note = |timing: &Timing| {
        holds.push(timing.hold_ms);
        waits.push(timing.wait_ms);
    };
    for d in &dataset.decisions {
        if !(start..=end_day).contains(&local_day(d.time_ms, offset_minutes)) {
            continue;
        }
        if d.undone {
            if let Kind::Speech { engines, offers, .. } = &d.kind {
                note_offer(&mut r.offers, offers, true);
                r.undone += 1;
                for engine in engines {
                    r.engines.entry(engine.clone()).or_default().undone += 1;
                }
            }
            continue;
        }
        let Kind::Speech {
            selection,
            engines,
            lanes,
            timing,
            offers,
            deliberation_ms,
        } = &d.kind
        else {
            continue;
        };
        r.decisions += 1;
        if let Some(trial) = note_offer(&mut r.offers, offers, false) {
            took[usize::from(trial)].push(*deliberation_ms);
        }
        for engine in engines {
            r.engines.entry(engine.clone()).or_default().chosen += 1;
        }
        note(timing);
        let bucket = (timing.hold_ms > 0)
            .then(|| HOLDS.iter().position(|(_, max)| timing.hold_ms <= *max))
            .flatten();
        for lane in lanes {
            answered
                .entry(lane.engine.clone())
                .or_default()
                .push(lane.answered_ms);
            if let Some(bucket) = bucket {
                by_hold.entry(lane.engine.clone()).or_default()[bucket].push(lane.answered_ms);
            }
        }
        add(&mut r, d, *selection, engines, lanes);
    }
    for miss in &dataset.misses {
        if !(start..=end_day).contains(&local_day(miss.time_ms, offset_minutes)) {
            continue;
        }
        match miss.kind {
            MissKind::NoSpeech => r.no_speech += 1,
            MissKind::AllFailed => r.all_failed += 1,
            MissKind::Cancelled => r.cancelled += 1,
            MissKind::Partial => r.partial += 1,
        }
        note(&miss.timing);
        for (engine, reason) in &miss.engines {
            let e = r.engines.entry(engine.clone()).or_default();
            match reason {
                MissReason::NoSpeech if miss.kind == MissKind::Partial => e.no_speech += 1,
                MissReason::Failed => e.failed += 1,
                MissReason::Timeout => e.timeout += 1,
                MissReason::Empty => e.blank += 1,
                MissReason::Pending => e.pending += 1,
                _ => {}
            }
        }
    }
    r.hold = Spread::of(holds);
    r.wait = Spread::of(waits);
    let [usual, trial] = took;
    r.offers.usual.deliberation = Spread::of(usual);
    r.offers.trial.deliberation = Spread::of(trial);
    for (engine, values) in answered {
        r.engines.entry(engine).or_default().answered = Spread::of(values);
    }
    for (engine, e) in &mut r.engines {
        let mut values = by_hold.remove(engine).unwrap_or_default();
        e.answered_by_hold = HOLDS
            .iter()
            .zip(&mut values)
            .map(|((label, _), v)| HoldSpread {
                label,
                answered: Spread::of(std::mem::take(v)),
            })
            .collect();
    }
    r
}

fn add(
    r: &mut SpeechReport,
    d: &Decision,
    selection: Selection,
    chosen: &[String],
    lanes: &[Lane],
) {
    // An engine id that appears twice in one decision (it should not) counts once, with its last text.
    let mut by_engine: BTreeMap<&str, String> = BTreeMap::new();
    for lane in lanes {
        by_engine.insert(lane.engine.as_str(), key(&lane.text));
    }
    for (engine, text) in &by_engine {
        let e = r.engines.entry((*engine).to_string()).or_default();
        e.lanes += 1;
        e.empty += u64::from(text.is_empty());
    }
    let keys: Vec<String> = by_engine
        .values()
        .filter(|t| !t.is_empty())
        .cloned()
        .collect();
    if keys.len() < 2 {
        return;
    }
    r.comparable += 1;
    let top = majority(&keys);
    if keys.iter().all(|k| *k == keys[0]) {
        r.unanimous += 1;
    } else {
        r.contested += 1;
    }
    r.with_majority += u64::from(top.is_some());
    let human = is_human(d, selection);
    // A sentence put together from several results (decision 0088) is a human decision with no engine of its own: it judges no engine here.
    let judged = human && !chosen.is_empty();
    r.human += u64::from(human);
    let mut chose_majority = false;
    for (engine, text) in by_engine.iter().filter(|(_, t)| !t.is_empty()) {
        let e = r.engines.entry((*engine).to_string()).or_default();
        if let Some(top) = top {
            e.majority_cases += 1;
            e.majority_agree += u64::from(text == top);
        }
        if judged {
            let won = chosen.iter().any(|c| c == engine);
            e.human_cards += 1;
            e.human_won += u64::from(won);
            chose_majority |= won && top == Some(text.as_str());
        }
    }
    if judged && top.is_some() && !chose_majority {
        r.overrode_majority += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Row;

    const HOUR: u64 = 3_600_000;

    fn speech(seq: u64, selection: Selection, chosen: &[&str], lanes: &[(&str, &str)]) -> Row {
        Row::Decision(Decision {
            boot_id: "b".into(),
            seq,
            time_ms: seq * HOUR,
            chars: 4,
            text: String::new(),
            kind: Kind::Speech {
                selection,
                engines: chosen.iter().map(|s| s.to_string()).collect(),
                offers: Vec::new(),
                deliberation_ms: 0,
                timing: Default::default(),
                lanes: lanes
                    .iter()
                    .map(|(e, t)| Lane {
                        engine: e.to_string(),
                        text: t.to_string(),
                        answered_ms: 0,
                    })
                    .collect(),
            },
            undone: false,
            rechosen: false,
        })
    }

    fn report(rows: impl IntoIterator<Item = Row>) -> SpeechReport {
        speech_report(&Dataset::from_rows(rows), 0, 1, 0)
    }

    #[test]
    fn punctuation_and_case_do_not_make_a_disagreement() {
        let r = report([speech(
            1,
            Selection::AutoAgreed,
            &["a", "b"],
            &[("a", "Hello, world."), ("b", "hello world")],
        )]);
        assert_eq!((r.comparable, r.unanimous, r.contested), (1, 1, 0));
    }

    #[test]
    fn a_human_card_credits_the_engines_of_the_chosen_item_and_the_others_lose() {
        let r = report([
            speech(
                1,
                Selection::HumanConfirm,
                &["b"],
                &[("a", "天气不错"), ("b", "天七不错"), ("c", "天气不错")],
            ),
            speech(
                2,
                Selection::HumanConfirm,
                &["a", "c"],
                &[("a", "今天"), ("b", "金天"), ("c", "今天")],
            ),
        ]);
        assert_eq!((r.comparable, r.contested, r.human), (2, 2, 2));
        let (a, b, c) = (&r.engines["a"], &r.engines["b"], &r.engines["c"]);
        assert_eq!((a.human_cards, a.human_won), (2, 1));
        assert_eq!((b.human_cards, b.human_won), (2, 1));
        assert_eq!((c.human_cards, c.human_won), (2, 1));
        // In the first card the person chose the minority text.
        assert_eq!((r.with_majority, r.overrode_majority), (2, 1));
        assert_eq!((a.majority_cases, a.majority_agree), (2, 2));
        assert_eq!((b.majority_cases, b.majority_agree), (2, 0));
    }

    #[test]
    fn automatic_choices_carry_no_human_label() {
        let r = report([speech(
            1,
            Selection::AutoCountdown,
            &["a"],
            &[("a", "甲"), ("b", "乙")],
        )]);
        assert_eq!((r.comparable, r.contested, r.human), (1, 1, 0));
        assert_eq!(r.engines["a"].human_cards, 0);
        // Two different texts: no majority.
        assert_eq!(r.with_majority, 0);
    }

    #[test]
    fn a_tie_has_no_majority_and_empty_lanes_are_not_compared() {
        let r = report([
            speech(
                1,
                Selection::HumanConfirm,
                &["a"],
                &[("a", "甲"), ("b", "乙"), ("c", "甲"), ("d", "乙")],
            ),
            speech(
                2,
                Selection::HumanConfirm,
                &["a"],
                &[("a", "甲"), ("b", ""), ("c", "")],
            ),
        ]);
        assert_eq!((r.comparable, r.with_majority), (1, 0));
        let (b, c) = (&r.engines["b"], &r.engines["c"]);
        assert_eq!((b.lanes, b.empty, b.human_cards), (2, 1, 1));
        assert_eq!(c.empty, 1);
    }

    #[test]
    fn a_rechosen_decision_counts_as_human_and_undone_or_old_ones_are_left_out() {
        let mut rows = vec![
            speech(
                1,
                Selection::AutoCountdown,
                &["a"],
                &[("a", "甲"), ("b", "乙")],
            ),
            speech(
                2,
                Selection::HumanConfirm,
                &["a"],
                &[("a", "甲"), ("b", "乙")],
            ),
            speech(
                3,
                Selection::HumanConfirm,
                &["a"],
                &[("a", "甲"), ("b", "乙")],
            ),
        ];
        rows.push(Row::Rechosen {
            boot_id: "b".into(),
            target_seq: 1,
            chars: 2,
            text: "乙".into(),
            engines: vec!["b".into()],
        });
        rows.push(Row::Undone {
            boot_id: "b".into(),
            target_seq: 3,
        });
        let r = report(rows);
        assert_eq!((r.decisions, r.comparable, r.human), (2, 2, 2));
        // After the re-choice the first card was won by b, not a.
        assert_eq!(
            (r.engines["b"].human_cards, r.engines["b"].human_won),
            (2, 1)
        );
    }

    #[test]
    fn an_undone_utterance_counts_only_as_an_undo_against_the_engines_that_gave_its_text() {
        let r = report([
            speech(1, Selection::AutoAgreed, &["a", "b"], &[("a", "甲"), ("b", "甲")]),
            speech(2, Selection::AutoAgreed, &["a", "b"], &[("a", "乙"), ("b", "乙")]),
            speech(3, Selection::HumanConfirm, &["b"], &[("a", "丙"), ("b", "丁")]),
            speech(4, Selection::HumanConfirm, &["a"], &[("a", "戊"), ("b", "己")]),
            Row::Undone { boot_id: "b".into(), target_seq: 2 },
            Row::Undone { boot_id: "b".into(), target_seq: 4 },
        ]);
        // Left out of everything the comparison reports; counted once, and against the engines of the chosen text.
        assert_eq!((r.decisions, r.undone, r.comparable, r.human), (2, 2, 2, 1));
        let (a, b) = (&r.engines["a"], &r.engines["b"]);
        assert_eq!((a.chosen, a.undone), (1, 2));
        assert_eq!((b.chosen, b.undone), (2, 1));
        assert_eq!((a.lanes, b.lanes), (2, 2), "the lanes of undone decisions are not counted");
    }

    #[test]
    fn an_undo_outside_the_window_is_not_counted_and_a_pinyin_undo_is_not_a_speech_one() {
        let mut rows = vec![speech(30, Selection::SingleEngine, &["a"], &[("a", "甲")]), Row::Undone { boot_id: "b".into(), target_seq: 30 }];
        rows.push(Row::Decision(Decision {
            boot_id: "b".into(),
            seq: 31,
            time_ms: 31 * HOUR,
            chars: 2,
            text: String::new(),
            kind: Kind::Pinyin { letters: 4, rank: 0, from_personal_lexicon: false, sources: vec![], backends_total: 0, from_segments: false },
            undone: false,
            rechosen: false,
        }));
        rows.push(Row::Undone { boot_id: "b".into(), target_seq: 31 });
        // Window is day 0 only; both decisions are on day 1.
        assert_eq!(report(rows.clone()).undone, 0);
        assert_eq!(speech_report(&Dataset::from_rows(rows), 1, 1, 0).undone, 1, "the speech one only");
    }

    fn miss(seq: u64, kind: MissKind, engines: &[(&str, MissReason)]) -> Row {
        Row::Miss(crate::model::Miss {
            boot_id: "b".into(),
            seq,
            time_ms: seq * HOUR,
            kind,
            engines: engines.iter().map(|(e, r)| (e.to_string(), *r)).collect(),
            timing: Default::default(),
        })
    }

    /// A speech decision that says how long it took: `(engine, text, answered_ms)` per lane.
    fn timed(seq: u64, hold_ms: u32, wait_ms: u32, lanes: &[(&str, &str, u32)]) -> Row {
        Row::Decision(Decision {
            boot_id: "b".into(),
            seq,
            time_ms: seq * HOUR,
            chars: 4,
            text: String::new(),
            kind: Kind::Speech {
                selection: Selection::AutoAgreed,
                engines: vec![],
                offers: Vec::new(),
                deliberation_ms: 0,
                timing: Timing { hold_ms, wait_ms },
                lanes: lanes
                    .iter()
                    .map(|(e, t, ms)| Lane {
                        engine: e.to_string(),
                        text: t.to_string(),
                        answered_ms: *ms,
                    })
                    .collect(),
            },
            undone: false,
            rechosen: false,
        })
    }

    #[test]
    fn timing_is_summarised_by_median_and_90th_percentile_and_zero_means_not_said() {
        let mut rows: Vec<Row> = (1..=10u64)
            .map(|n| {
                timed(
                    n,
                    1000 * n as u32,
                    100 * n as u32,
                    &[("a", "甲", 100 * n as u32), ("b", "甲", 0)],
                )
            })
            .collect();
        // A miss with a timeout adds a wait and a hold of its own.
        rows.push(Row::Miss(crate::model::Miss {
            boot_id: "b".into(),
            seq: 11,
            time_ms: 11 * HOUR,
            kind: MissKind::Partial,
            engines: vec![("b".into(), MissReason::Timeout)],
            timing: Timing {
                hold_ms: 500,
                wait_ms: 3000,
            },
        }));
        let r = report(rows);
        // Ten decisions and one miss: the holds are 500 and 1000..10000, so the median is the 6th of 11 (nearest rank: 500, 1000, ... 5000) and the 90th percentile the 10th.
        assert_eq!(
            r.hold,
            Spread {
                count: 11,
                p50_ms: 5000,
                p90_ms: 9000
            }
        );
        assert_eq!(r.wait.count, 11);
        assert_eq!(
            r.engines["a"].answered,
            Spread {
                count: 10,
                p50_ms: 500,
                p90_ms: 900
            }
        );
        assert_eq!(
            r.engines["b"].answered,
            Spread::default(),
            "lanes that did not say count for nothing"
        );
        assert_eq!(
            (r.engines["b"].timeout, r.engines["b"].failed),
            (1, 0),
            "a timeout is not a failure"
        );
    }

    #[test]
    fn answer_times_are_split_by_how_long_the_key_was_held() {
        let r = report([
            timed(1, 4_999, 100, &[("a", "甲", 100), ("b", "甲", 700)]),
            timed(2, 5_000, 100, &[("a", "甲", 200), ("b", "甲", 0)]),
            timed(3, 9_999, 100, &[("a", "甲", 400)]),
            timed(4, 60_000, 100, &[("a", "甲", 900)]),
            // A decision that does not say how long the key was held is in no bucket.
            timed(5, 0, 100, &[("a", "甲", 5_000)]),
        ]);
        let counts = |engine: &str| -> Vec<(&str, u64, u32)> {
            r.engines[engine]
                .answered_by_hold
                .iter()
                .map(|b| (b.label, b.answered.count, b.answered.p90_ms))
                .collect()
        };
        assert_eq!(
            counts("a"),
            [
                ("<5", 1, 100),
                ("5-10", 2, 400),
                ("10-20", 0, 0),
                ("20-40", 0, 0),
                ("40+", 1, 900)
            ]
        );
        assert_eq!(
            counts("b"),
            [
                ("<5", 1, 700),
                ("5-10", 0, 0),
                ("10-20", 0, 0),
                ("20-40", 0, 0),
                ("40+", 0, 0)
            ],
            "a lane that did not say when it answered counts for nothing"
        );
        assert_eq!(
            r.engines["a"].answered.count, 5,
            "the overall spread is unchanged"
        );
    }

    #[test]
    fn events_from_before_the_timing_fields_leave_the_spreads_empty() {
        let r = report([speech(
            1,
            Selection::AutoAgreed,
            &["a"],
            &[("a", "甲"), ("b", "甲")],
        )]);
        assert_eq!((r.hold, r.wait), (Spread::default(), Spread::default()));
        assert_eq!(r.engines["a"].answered, Spread::default());
    }

    #[test]
    fn misses_are_counted_per_kind_and_only_partial_ones_blame_an_engine_for_hearing_nothing() {
        let r = report([
            speech(1, Selection::SingleEngine, &["a"], &[("a", "甲")]),
            miss(
                2,
                MissKind::Partial,
                &[("b", MissReason::NoSpeech), ("c", MissReason::Failed)],
            ),
            miss(
                3,
                MissKind::NoSpeech,
                &[("a", MissReason::NoSpeech), ("b", MissReason::NoSpeech)],
            ),
            miss(
                4,
                MissKind::AllFailed,
                &[("a", MissReason::Failed), ("b", MissReason::Failed)],
            ),
            miss(5, MissKind::Cancelled, &[("a", MissReason::Pending)]),
            miss(6, MissKind::Partial, &[("b", MissReason::Empty)]),
        ]);
        assert_eq!(
            (r.no_speech, r.all_failed, r.cancelled, r.partial),
            (1, 1, 1, 2)
        );
        let (a, b, c) = (&r.engines["a"], &r.engines["b"], &r.engines["c"]);
        assert_eq!((a.lanes, a.no_speech, a.failed, a.pending), (1, 0, 1, 1));
        // Nobody heard anything in the third utterance, so b is only blamed for the partial miss.
        assert_eq!((b.no_speech, b.failed, b.blank), (1, 1, 1));
        assert_eq!((c.failed, c.no_speech), (1, 0));
    }

    #[test]
    fn misses_outside_the_window_are_left_out() {
        let set = Dataset::from_rows([
            miss(1, MissKind::NoSpeech, &[]),
            miss(40, MissKind::NoSpeech, &[]),
        ]);
        // Hour 1 is on day 0; hour 40 is on day 1.
        assert_eq!(speech_report(&set, 0, 1, 0).no_speech, 1);
        assert_eq!(speech_report(&set, 1, 1, 0).no_speech, 1);
        assert_eq!(speech_report(&set, 1, 2, 0).no_speech, 2);
    }

    #[test]
    fn single_lane_and_laneless_decisions_are_decisions_but_not_comparable() {
        let r = report([
            speech(1, Selection::SingleEngine, &["a"], &[("a", "甲")]),
            speech(2, Selection::AutoAgreed, &["a"], &[]),
        ]);
        assert_eq!((r.decisions, r.comparable), (2, 0));
        assert_eq!(r.engines["a"].lanes, 1);
    }

    #[test]
    fn offers_are_tallied_apart_for_trial_cards() {
        let with = |seq, offers: &[u32], deliberation| {
            let Row::Decision(mut d) = speech(seq, Selection::HumanConfirm, &["a"], &[("a", "x"), ("b", "y")]) else { unreachable!() };
            if let Kind::Speech { offers: o, deliberation_ms, .. } = &mut d.kind {
                *o = offers.to_vec();
                *deliberation_ms = deliberation;
            }
            Row::Decision(d)
        };
        let r = report([with(1, &[5, 15], 900), with(2, &[21, 29], 1500), with(3, &[], 100)]).offers;
        assert_eq!((r.usual.decisions, r.usual.forks, r.usual.off_suggestion, r.usual.changed), (1, 2, 1, 1));
        assert_eq!((r.usual.qualified, r.usual.qualified_changed), (2, 1));
        assert_eq!((r.trial.decisions, r.trial.qualified, r.trial.qualified_changed), (1, 2, 1));
        assert_eq!((r.usual.deliberation.p50_ms, r.trial.deliberation.p50_ms), (900, 1500));
    }
}
