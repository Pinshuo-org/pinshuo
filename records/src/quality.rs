//! Pinyin quality and when-you-type statistics (decision 0053). Counts only, never text.
//!
//! - **Quality**: where in the candidate list the chosen word was, how often it was the first one, how often the commit was undone, and how the personal lexicon,
//!   each source backend, the number of fused backends and the length of the consumed letters affect that. Computed over the same window as `/api/stats/summary`.
//! - **After an undo**: for each undone candidate-list selection, whether the undone word was the first candidate, and what the next selection within
//!   [`FOLLOW_UP_MS`] was (the same number of letters at the first or a lower candidate, a different number of letters, speech, or nothing). This tells a ranking
//!   miss (the right word was further down) from a wrong pick or a typing slip, without looking at any text.
//! - **Hourly**: for each local hour of the day, how many decisions and how many characters, summed over the window.
//!
//! Definitions (shared by every table here):
//! - `decisions` are selections that were not undone; `undone` are selections undone by Backspace right after commit. The undo rate is `undone / (decisions + undone)`.
//! - `first_choice` counts decisions whose rank is 0. The reciprocal rank of a decision is `1 / (rank + 1)`; `mrr` is the mean over `decisions`.
//! - Rank buckets are by the rank among the merged candidates: 0, 1 to 2, 3 to 4, 5 to 9, 10 and beyond. Only decisions that were not undone are put in them.
//! - **Two input paths** (decision 0054). A decision from the classic candidate list carries its sources, the lexicon flag and the number of fused backends. A decision the frontend reported
//!   (`from_segments`, panel input) does not: the Gateway never saw the merged list, and those facts are *unknown*. Such decisions are counted **only** in `by_input.segments`: not in the totals,
//!   rates, rank buckets, MRR, length, lexicon, source or backend tables. Every committed segment is reported, one left at its top candidate included (rank 0), so `by_input.segments.first_choice`
//!   is the share of segments kept at the default. Events written before decision 0054 was completed carry only the picks that moved away from it, so a window that reaches back to them is biased.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::dataset::Dataset;
use crate::model::{Decision, Kind};
use crate::stats::{date_string, local_day, MAX_DAYS, MS_PER_DAY};

/// Letter-length buckets of the consumed letters: `(label, max inclusive)`. The last one is open-ended.
const LENGTHS: [(&str, u32); 5] = [
    ("1-2", 2),
    ("3-4", 4),
    ("5-6", 6),
    ("7-10", 10),
    ("11+", u32::MAX),
];

/// How long after an undone selection the next selection still counts as its follow-up.
pub const FOLLOW_UP_MS: u64 = 30_000;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Tally {
    pub decisions: u64,
    pub first_choice: u64,
    pub undone: u64,
}

impl Tally {
    fn add(&mut self, rank: u32, undone: bool) {
        if undone {
            self.undone += 1;
        } else {
            self.decisions += 1;
            self.first_choice += u64::from(rank == 0);
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct SourceTally {
    #[serde(flatten)]
    pub tally: Tally,
    /// Decisions in which this backend was the only one that gave the chosen candidate (its exclusive contribution).
    pub sole: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct RankBuckets {
    pub r0: u64,
    pub r1_2: u64,
    pub r3_4: u64,
    pub r5_9: u64,
    pub r10_plus: u64,
}

impl RankBuckets {
    fn add(&mut self, rank: u32) {
        let slot = match rank {
            0 => &mut self.r0,
            1..=2 => &mut self.r1_2,
            3..=4 => &mut self.r3_4,
            5..=9 => &mut self.r5_9,
            _ => &mut self.r10_plus,
        };
        *slot += 1;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LengthTally {
    pub label: &'static str,
    #[serde(flatten)]
    pub tally: Tally,
}

/// The two ways a selection reaches the records (decision 0054).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ByInput {
    /// Chosen in the Gateway's candidate list (the classic path).
    pub candidate_list: Tally,
    /// Reported by the frontend after a segmented composition (panel input).
    pub segments: Tally,
}

/// What came right after an undone selection (counts only).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct FollowUp {
    /// The next pinyin selection consumed as many letters and took the first candidate (typically a slip: the word was right, or the same letters were retyped).
    pub same_letters_first: u64,
    /// The next pinyin selection consumed as many letters and took a lower candidate: the wanted word was not first (a ranking miss).
    pub same_letters_lower: u64,
    /// The next pinyin selection consumed a different number of letters (the spelling or the split changed), or its letters are unknown.
    pub other_letters: u64,
    /// The next selection was speech.
    pub speech: u64,
    /// No selection in the same Gateway run within [`FOLLOW_UP_MS`].
    pub none: u64,
}

impl FollowUp {
    fn add(&mut self, undone_letters: u32, next: Option<&Decision>) {
        let slot = match next.map(|n| &n.kind) {
            None => &mut self.none,
            Some(Kind::Speech { .. }) => &mut self.speech,
            Some(Kind::Pinyin { letters, rank, .. }) => {
                if undone_letters == 0 || *letters != undone_letters {
                    &mut self.other_letters
                } else if *rank == 0 {
                    &mut self.same_letters_first
                } else {
                    &mut self.same_letters_lower
                }
            }
        };
        *slot += 1;
    }
}

/// Undone candidate-list selections, split by the rank of the undone word and by what followed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UndoFollowUp {
    pub window_ms: u64,
    /// The undone word was the first candidate.
    pub undone_first: FollowUp,
    /// The undone word was a lower candidate.
    pub undone_lower: FollowUp,
}

impl Default for UndoFollowUp {
    fn default() -> Self {
        Self {
            window_ms: FOLLOW_UP_MS,
            undone_first: FollowUp::default(),
            undone_lower: FollowUp::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PinyinQuality {
    pub from: String,
    pub to: String,
    pub days: u32,
    #[serde(flatten)]
    pub total: Tally,
    pub ranks: RankBuckets,
    /// Mean reciprocal rank over `decisions`; 0 when there are none.
    pub mrr: f64,
    /// Candidates the personal lexicon added or rewrote, against all others.
    pub lexicon: Tally,
    pub non_lexicon: Tally,
    /// By source backend. A candidate given by several backends is counted once for each of them.
    pub by_source: BTreeMap<String, SourceTally>,
    /// By the number of pinyin backends that took part in the fusion (`backends_total`; 0 means the event did not say).
    pub by_backends: BTreeMap<u32, Tally>,
    /// By how many letters the chosen word consumed.
    pub by_length: Vec<LengthTally>,
    pub by_input: ByInput,
    /// What followed each undone candidate-list selection.
    pub undo_follow_up: UndoFollowUp,
}

fn window(end_day: i64, days: u32) -> (u32, i64) {
    let days = days.clamp(1, MAX_DAYS);
    (days, end_day - i64::from(days) + 1)
}

pub fn pinyin_quality(
    dataset: &Dataset,
    end_day: i64,
    days: u32,
    offset_minutes: i32,
) -> PinyinQuality {
    let (days, start) = window(end_day, days);
    let mut q = PinyinQuality {
        from: date_string(start),
        to: date_string(end_day),
        days,
        total: Tally::default(),
        ranks: RankBuckets::default(),
        mrr: 0.0,
        lexicon: Tally::default(),
        non_lexicon: Tally::default(),
        by_source: BTreeMap::new(),
        by_backends: BTreeMap::new(),
        by_length: LENGTHS
            .iter()
            .map(|(label, _)| LengthTally {
                label,
                tally: Tally::default(),
            })
            .collect(),
        by_input: ByInput::default(),
        undo_follow_up: UndoFollowUp::default(),
    };
    let mut reciprocal = 0.0f64;
    for (at, d) in dataset.decisions.iter().enumerate() {
        if !(start..=end_day).contains(&local_day(d.time_ms, offset_minutes)) {
            continue;
        }
        let Kind::Pinyin {
            letters,
            rank,
            from_personal_lexicon,
            sources,
            backends_total,
            from_segments,
        } = &d.kind
        else {
            continue;
        };
        if *from_segments {
            // The frontend reports what it committed, not what the Gateway offered (unknown sources, no undo), so these stay out of the candidate-list
            // rates, ranks, MRR and length table and are shown on their own.
            q.by_input.segments.add(*rank, d.undone);
            continue;
        }
        q.total.add(*rank, d.undone);
        q.by_input.candidate_list.add(*rank, d.undone);
        let group = if *from_personal_lexicon {
            &mut q.lexicon
        } else {
            &mut q.non_lexicon
        };
        group.add(*rank, d.undone);
        q.by_backends
            .entry(*backends_total)
            .or_default()
            .add(*rank, d.undone);
        // `letters` is 0 when the event did not report it; such a decision has no length, so it is left out of the length table.
        if *letters > 0 {
            let at = LENGTHS
                .iter()
                .position(|(_, max)| letters <= max)
                .unwrap_or(LENGTHS.len() - 1);
            q.by_length[at].tally.add(*rank, d.undone);
        }
        for source in sources {
            let entry = q.by_source.entry(source.clone()).or_default();
            entry.tally.add(*rank, d.undone);
            entry.sole += u64::from(!d.undone && sources.len() == 1);
        }
        if d.undone {
            let next = dataset.decisions[at + 1..]
                .iter()
                .find(|n| n.boot_id == d.boot_id)
                .filter(|n| n.time_ms.saturating_sub(d.time_ms) <= FOLLOW_UP_MS);
            let group = if *rank == 0 {
                &mut q.undo_follow_up.undone_first
            } else {
                &mut q.undo_follow_up.undone_lower
            };
            group.add(*letters, next);
        } else {
            q.ranks.add(*rank);
            reciprocal += 1.0 / (f64::from(*rank) + 1.0);
        }
    }
    if q.total.decisions > 0 {
        q.mrr = reciprocal / q.total.decisions as f64;
    }
    q
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Hour {
    pub hour: u8,
    pub pinyin_decisions: u64,
    pub speech_decisions: u64,
    pub output_chars: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hourly {
    pub from: String,
    pub to: String,
    pub days: u32,
    /// Always 24 items, hour 0 to 23 in the local time of the request.
    pub hours: Vec<Hour>,
}

/// Local hour of the day (0 to 23) of a time in UTC milliseconds.
pub fn local_hour(time_ms: u64, offset_minutes: i32) -> u8 {
    ((time_ms as i64 + i64::from(offset_minutes) * 60_000).rem_euclid(MS_PER_DAY) / 3_600_000) as u8
}

pub fn hourly(dataset: &Dataset, end_day: i64, days: u32, offset_minutes: i32) -> Hourly {
    let (days, start) = window(end_day, days);
    let mut hours: Vec<Hour> = (0..24)
        .map(|hour| Hour {
            hour,
            ..Hour::default()
        })
        .collect();
    for d in &dataset.decisions {
        if d.undone || !(start..=end_day).contains(&local_day(d.time_ms, offset_minutes)) {
            continue;
        }
        let slot = &mut hours[usize::from(local_hour(d.time_ms, offset_minutes))];
        add_to_hour(slot, d);
    }
    Hourly {
        from: date_string(start),
        to: date_string(end_day),
        days,
        hours,
    }
}

fn add_to_hour(slot: &mut Hour, d: &Decision) {
    match d.kind {
        Kind::Pinyin { .. } => slot.pinyin_decisions += 1,
        Kind::Speech { .. } => slot.speech_decisions += 1,
    }
    slot.output_chars += u64::from(d.chars);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Row, Selection};

    const HOUR: u64 = 3_600_000;

    #[allow(clippy::too_many_arguments)]
    fn pinyin(
        seq: u64,
        time: u64,
        letters: u32,
        rank: u32,
        lexicon: bool,
        sources: &[&str],
        total: u32,
        chars: u32,
    ) -> Row {
        Row::Decision(Decision {
            boot_id: "b".into(),
            seq,
            time_ms: time,
            chars,
            text: String::new(),
            kind: Kind::Pinyin {
                letters,
                rank,
                from_personal_lexicon: lexicon,
                sources: sources.iter().map(|s| s.to_string()).collect(),
                backends_total: total,
                from_segments: false,
            },
            undone: false,
            rechosen: false,
        })
    }

    fn segment(seq: u64, time: u64, letters: u32, rank: u32) -> Row {
        let Row::Decision(mut d) = pinyin(seq, time, letters, rank, false, &[], 0, 2) else {
            unreachable!()
        };
        if let Kind::Pinyin { from_segments, .. } = &mut d.kind {
            *from_segments = true;
        }
        Row::Decision(d)
    }

    #[test]
    fn reported_segments_are_counted_on_their_own_and_stay_out_of_every_rate() {
        let set = Dataset::from_rows([
            pinyin(1, HOUR, 2, 1, true, &["a"], 2, 1),
            segment(2, 2 * HOUR, 6, 0),
            segment(3, 3 * HOUR, 8, 4),
        ]);
        let q = pinyin_quality(&set, 0, 1, 0);
        assert_eq!((q.total.decisions, q.total.first_choice), (1, 0));
        assert_eq!(
            q.ranks,
            RankBuckets {
                r0: 0,
                r1_2: 1,
                r3_4: 0,
                r5_9: 0,
                r10_plus: 0
            }
        );
        assert!((q.mrr - 0.5).abs() < 1e-9);
        assert_eq!(
            (
                q.by_input.candidate_list.decisions,
                q.by_input.segments.decisions,
                q.by_input.segments.first_choice
            ),
            (1, 2, 1)
        );
        // Unknown, not "none": the segments are in no lexicon, source or backend group.
        assert_eq!((q.lexicon.decisions, q.non_lexicon.decisions), (1, 0));
        assert_eq!(q.by_source.keys().collect::<Vec<_>>(), ["a"]);
        assert_eq!(q.by_backends.keys().copied().collect::<Vec<_>>(), [2]);
        // Nor do their letters fill the length table: only the 2-letter candidate-list selection is there.
        let lengths: Vec<u64> = q.by_length.iter().map(|l| l.tally.decisions).collect();
        assert_eq!(lengths, [1, 0, 0, 0, 0]);
    }

    fn undo(seq: u64) -> Row {
        Row::Undone {
            boot_id: "b".into(),
            target_seq: seq,
        }
    }

    #[test]
    fn ranks_mrr_and_undo_are_counted_per_group() {
        let set = Dataset::from_rows([
            pinyin(1, HOUR, 2, 0, false, &["a"], 2, 1),
            pinyin(2, 2 * HOUR, 4, 1, true, &["a", "b"], 2, 2),
            pinyin(3, 3 * HOUR, 12, 12, false, &["b"], 2, 4),
            pinyin(4, 4 * HOUR, 5, 0, true, &["b"], 2, 2),
            undo(4),
        ]);
        let q = pinyin_quality(&set, 0, 1, 0);
        assert_eq!(
            (q.total.decisions, q.total.first_choice, q.total.undone),
            (3, 1, 1)
        );
        assert_eq!(
            q.ranks,
            RankBuckets {
                r0: 1,
                r1_2: 1,
                r3_4: 0,
                r5_9: 0,
                r10_plus: 1
            }
        );
        // (1 + 1/2 + 1/13) / 3
        assert!((q.mrr - (1.0 + 0.5 + 1.0 / 13.0) / 3.0).abs() < 1e-9);
        // The undone lexicon selection is not a decision but is counted as undone, so the lexicon undo rate is visible.
        assert_eq!((q.lexicon.decisions, q.lexicon.undone), (1, 1));
        assert_eq!(
            (q.non_lexicon.decisions, q.non_lexicon.first_choice),
            (2, 1)
        );
        assert_eq!(q.by_source["a"].tally.decisions, 2);
        assert_eq!(q.by_source["b"].tally.decisions, 2);
        // Backend b was the only source of two selections, one of which was undone: only the surviving one is exclusive.
        assert_eq!((q.by_source["b"].sole, q.by_source["a"].sole), (1, 1));
        assert_eq!(q.by_backends[&2].decisions, 3);
    }

    #[test]
    fn undone_selections_are_split_by_rank_and_by_what_followed() {
        let set = Dataset::from_rows([
            // Undone first candidate, then the same 4 letters at rank 2: a ranking miss.
            pinyin(1, HOUR, 4, 0, false, &["a"], 2, 2),
            undo(1),
            pinyin(2, HOUR + 2_000, 4, 2, false, &["a"], 2, 2),
            // Undone rank-1 pick, then the same letters at the first candidate: a wrong pick.
            pinyin(3, 2 * HOUR, 6, 1, false, &["a"], 2, 3),
            undo(3),
            pinyin(4, 2 * HOUR + 1_000, 6, 0, false, &["a"], 2, 3),
            // Undone, then a different number of letters.
            pinyin(5, 3 * HOUR, 6, 0, false, &["a"], 2, 3),
            undo(5),
            pinyin(6, 3 * HOUR + 1_000, 5, 0, false, &["a"], 2, 3),
            // Undone, and the next selection is too late to count.
            pinyin(7, 4 * HOUR, 2, 0, false, &["a"], 2, 1),
            undo(7),
            pinyin(8, 4 * HOUR + FOLLOW_UP_MS + 1, 2, 3, false, &["a"], 2, 1),
            // Undone as the last selection of the window: nothing followed.
            pinyin(9, 5 * HOUR, 2, 4, false, &["a"], 2, 1),
            undo(9),
        ]);
        let q = pinyin_quality(&set, 0, 1, 0);
        assert_eq!(q.total.undone, 5);
        assert_eq!(
            q.undo_follow_up.undone_first,
            FollowUp {
                same_letters_first: 0,
                same_letters_lower: 1,
                other_letters: 1,
                speech: 0,
                none: 1,
            }
        );
        assert_eq!(
            q.undo_follow_up.undone_lower,
            FollowUp {
                same_letters_first: 1,
                none: 1,
                ..FollowUp::default()
            }
        );
        assert_eq!(q.undo_follow_up.window_ms, FOLLOW_UP_MS);
    }

    #[test]
    fn a_follow_up_must_be_in_the_same_gateway_run_and_may_be_speech() {
        let speech = Row::Decision(Decision {
            boot_id: "b".into(),
            seq: 2,
            time_ms: HOUR + 500,
            chars: 3,
            text: String::new(),
            kind: Kind::Speech {
                selection: Selection::AutoAgreed,
                engines: vec![],
                offers: Vec::new(),
                deliberation_ms: 0,
                lanes: vec![],
                timing: Default::default(),
            },
            undone: false,
            rechosen: false,
        });
        let Row::Decision(mut other_boot) = pinyin(1, 2 * HOUR + 100, 2, 0, false, &["a"], 2, 1)
        else {
            unreachable!()
        };
        other_boot.boot_id = "c".into();
        let set = Dataset::from_rows([
            pinyin(1, HOUR, 2, 0, false, &["a"], 2, 1),
            undo(1),
            speech,
            pinyin(3, 2 * HOUR, 2, 0, false, &["a"], 2, 1),
            undo(3),
            Row::Decision(other_boot),
        ]);
        let q = pinyin_quality(&set, 0, 1, 0);
        let f = &q.undo_follow_up.undone_first;
        assert_eq!((f.speech, f.none, f.same_letters_first), (1, 1, 0));
    }

    #[test]
    fn length_buckets_cover_every_length_and_skip_unknown_ones() {
        let set = Dataset::from_rows([
            pinyin(1, HOUR, 1, 0, false, &[], 1, 1),
            pinyin(2, HOUR, 4, 0, false, &[], 1, 1),
            pinyin(3, HOUR, 6, 0, false, &[], 1, 1),
            pinyin(4, HOUR, 10, 0, false, &[], 1, 1),
            pinyin(5, HOUR, 11, 3, false, &[], 1, 1),
            pinyin(6, HOUR, 0, 0, false, &[], 1, 1),
        ]);
        let q = pinyin_quality(&set, 0, 1, 0);
        let counts: Vec<u64> = q.by_length.iter().map(|l| l.tally.decisions).collect();
        assert_eq!(counts, [1, 1, 1, 1, 1]);
        assert_eq!(q.total.decisions, 6);
    }

    #[test]
    fn speech_decisions_and_other_days_are_left_out_of_quality() {
        let speech = Row::Decision(Decision {
            boot_id: "b".into(),
            seq: 9,
            time_ms: HOUR,
            chars: 3,
            text: String::new(),
            kind: Kind::Speech {
                selection: Selection::AutoAgreed,
                engines: vec![],
                offers: Vec::new(),
                deliberation_ms: 0,
                lanes: vec![],
                timing: Default::default(),
            },
            undone: false,
            rechosen: false,
        });
        let set = Dataset::from_rows([
            speech,
            pinyin(1, 10 * MS_PER_DAY as u64, 2, 0, false, &[], 1, 1),
        ]);
        let q = pinyin_quality(&set, 0, 1, 0);
        assert_eq!(q.total, Tally::default());
        assert_eq!(q.mrr, 0.0);
    }

    #[test]
    fn local_hours_follow_the_offset_and_wrap_around_midnight() {
        assert_eq!(local_hour(0, 0), 0);
        assert_eq!(local_hour(0, 480), 8);
        assert_eq!(local_hour(0, -60), 23);
        assert_eq!(local_hour(23 * HOUR + 1, 60), 0);
    }

    #[test]
    fn hourly_always_has_24_slots_and_ignores_undone_decisions() {
        let set = Dataset::from_rows([
            pinyin(1, 9 * HOUR, 2, 0, false, &[], 1, 2),
            pinyin(2, 9 * HOUR + 5, 2, 0, false, &[], 1, 3),
            pinyin(3, 10 * HOUR, 2, 0, false, &[], 1, 5),
            undo(3),
        ]);
        let h = hourly(&set, 0, 1, 0);
        assert_eq!(h.hours.len(), 24);
        assert_eq!(
            (h.hours[9].pinyin_decisions, h.hours[9].output_chars),
            (2, 5)
        );
        assert_eq!(
            h.hours[10],
            Hour {
                hour: 10,
                ..Hour::default()
            }
        );
        // In UTC+8 the same events are at 17:00.
        let shifted = hourly(&set, 0, 1, 480);
        assert_eq!(shifted.hours[17].pinyin_decisions, 2);
    }
}
