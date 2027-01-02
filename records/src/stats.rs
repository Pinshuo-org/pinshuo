//! Per-day statistics. The day boundary is set by the UTC offset (in minutes): "today" is in the browser's time zone, not UTC's today.
//!
//! Definitions:
//! - **Input**: for pinyin, the letters consumed by selection (`input_letters`); for speech, the number of committed speech segments (`speech_segments`).
//!   The events have no speech duration or per-key events, so there is no other input measure.
//! - **Output**: characters committed (`output_chars`), pinyin plus speech. Pinyin decisions undone by Backspace are not output; they are counted separately in `undone`.
//!   Speech that was re-chosen counts the new text.
//! - Counts only, no text.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::dataset::Dataset;
use crate::model::{Decision, Kind, Selection};

pub const MS_PER_DAY: i64 = 86_400_000;
pub const MAX_DAYS: u32 = 366;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct PinyinCounts {
    /// Number of selections (excluding undone ones).
    pub decisions: u64,
    /// Total letters consumed by selections.
    pub letters: u64,
    pub chars: u64,
    /// Number of times the first candidate was chosen: `first_choice / decisions` is the first-choice hit rate.
    pub first_choice: u64,
    /// Number of times a candidate added or rewritten by the personal lexicon was chosen.
    pub from_lexicon: u64,
    /// Number of times a commit was immediately undone by Backspace.
    pub undone: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct SpeechCounts {
    pub decisions: u64,
    pub chars: u64,
    pub human_confirm: u64,
    pub auto_agreed: u64,
    pub auto_countdown: u64,
    pub pick_lane: u64,
    pub single_engine: u64,
    pub rechosen: u64,
    /// Sum of deliberation time for decisions confirmed by a person on the selection card; divide by `human_confirm` for the average.
    pub deliberation_ms_total: u64,
    /// Number of times the text was undone by Backspace right after it went in (decision 0064 step 9). Like pinyin, not counted in `decisions` or as output.
    pub undone: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub input_letters: u64,
    pub speech_segments: u64,
    pub output_chars: u64,
    pub pinyin: PinyinCounts,
    pub speech: SpeechCounts,
}

impl Counts {
    pub fn add_decision(&mut self, decision: &Decision) {
        let chars = u64::from(decision.chars);
        match &decision.kind {
            Kind::Pinyin {
                letters,
                rank,
                from_personal_lexicon,
                ..
            } => {
                if decision.undone {
                    self.pinyin.undone += 1;
                    return;
                }
                self.pinyin.decisions += 1;
                self.pinyin.letters += u64::from(*letters);
                self.pinyin.chars += chars;
                self.pinyin.first_choice += u64::from(*rank == 0);
                self.pinyin.from_lexicon += u64::from(*from_personal_lexicon);
                self.input_letters += u64::from(*letters);
                self.output_chars += chars;
            }
            Kind::Speech {
                selection,
                deliberation_ms,
                ..
            } => {
                if decision.undone {
                    self.speech.undone += 1;
                    return;
                }
                let s = &mut self.speech;
                s.decisions += 1;
                s.chars += chars;
                s.rechosen += u64::from(decision.rechosen);
                match selection {
                    Selection::HumanConfirm => {
                        s.human_confirm += 1;
                        s.deliberation_ms_total += u64::from(*deliberation_ms);
                    }
                    Selection::AutoAgreed => s.auto_agreed += 1,
                    Selection::AutoCountdown => s.auto_countdown += 1,
                    Selection::PickLane => s.pick_lane += 1,
                    Selection::SingleEngine => s.single_engine += 1,
                    Selection::Unspecified => {}
                }
                self.speech_segments += 1;
                self.output_chars += chars;
            }
        }
    }

    pub fn merge(&mut self, other: &Counts) {
        self.input_letters += other.input_letters;
        self.speech_segments += other.speech_segments;
        self.output_chars += other.output_chars;
        let (p, q) = (&mut self.pinyin, &other.pinyin);
        p.decisions += q.decisions;
        p.letters += q.letters;
        p.chars += q.chars;
        p.first_choice += q.first_choice;
        p.from_lexicon += q.from_lexicon;
        p.undone += q.undone;
        let (s, t) = (&mut self.speech, &other.speech);
        s.decisions += t.decisions;
        s.chars += t.chars;
        s.human_confirm += t.human_confirm;
        s.auto_agreed += t.auto_agreed;
        s.auto_countdown += t.auto_countdown;
        s.pick_lane += t.pick_lane;
        s.single_engine += t.single_engine;
        s.rechosen += t.rechosen;
        s.deliberation_ms_total += t.deliberation_ms_total;
        s.undone += t.undone;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Day {
    /// Local date `YYYY-MM-DD`.
    pub date: String,
    #[serde(flatten)]
    pub counts: Counts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub from: String,
    pub to: String,
    pub days: u32,
    /// Number of days with decisions.
    pub active_days: u32,
    pub totals: Counts,
    /// Number of times a pinyin candidate from each source backend was chosen. Candidates added from the personal lexicon have no source and are not included.
    pub pinyin_sources: BTreeMap<String, u64>,
    /// Number of times each engine was chosen for speech (one decision may have several engines giving the same result; each is counted once).
    pub speech_engines: BTreeMap<String, u64>,
}

/// Converts UTC milliseconds to a "local day number" (counted from 1970-01-01).
pub fn local_day(time_ms: u64, offset_minutes: i32) -> i64 {
    (time_ms as i64 + i64::from(offset_minutes) * 60_000).div_euclid(MS_PER_DAY)
}

/// Days since 1970-01-01 → `YYYY-MM-DD` (Howard Hinnant's civil_from_days).
pub fn date_string(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
}

/// The `days` days up to and including the end day, one item per day, days without decisions zero-filled.
pub fn daily(dataset: &Dataset, end_day: i64, days: u32, offset_minutes: i32) -> Vec<Day> {
    let days = days.clamp(1, MAX_DAYS);
    let start = end_day - i64::from(days) + 1;
    let mut counts = vec![Counts::default(); days as usize];
    for decision in &dataset.decisions {
        let day = local_day(decision.time_ms, offset_minutes);
        if (start..=end_day).contains(&day) {
            counts[(day - start) as usize].add_decision(decision);
        }
    }
    counts
        .into_iter()
        .enumerate()
        .map(|(i, counts)| Day {
            date: date_string(start + i as i64),
            counts,
        })
        .collect()
}

pub fn summary(dataset: &Dataset, end_day: i64, days: u32, offset_minutes: i32) -> Summary {
    let days = days.clamp(1, MAX_DAYS);
    let start = end_day - i64::from(days) + 1;
    let series = daily(dataset, end_day, days, offset_minutes);
    let mut totals = Counts::default();
    let mut active_days = 0;
    for day in &series {
        totals.merge(&day.counts);
        let c = &day.counts;
        active_days += u32::from(c.pinyin.decisions + c.pinyin.undone + c.speech.decisions + c.speech.undone > 0);
    }
    let mut pinyin_sources = BTreeMap::new();
    let mut speech_engines = BTreeMap::new();
    for decision in &dataset.decisions {
        if decision.undone
            || !(start..=end_day).contains(&local_day(decision.time_ms, offset_minutes))
        {
            continue;
        }
        let (names, into) = match &decision.kind {
            Kind::Pinyin { sources, .. } => (sources, &mut pinyin_sources),
            Kind::Speech { engines, .. } => (engines, &mut speech_engines),
        };
        for name in names {
            *into.entry(name.clone()).or_insert(0u64) += 1;
        }
    }
    Summary {
        from: date_string(start),
        to: date_string(end_day),
        days,
        active_days,
        totals,
        pinyin_sources,
        speech_engines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Row;

    const HOUR: u64 = 3_600_000;
    const DAY: u64 = 86_400_000;

    fn pinyin(seq: u64, time: u64, chars: u32, letters: u32, rank: u32) -> Row {
        Row::Decision(Decision {
            boot_id: "b".into(),
            seq,
            time_ms: time,
            chars,
            text: String::new(),
            kind: Kind::Pinyin {
                letters,
                rank,
                from_personal_lexicon: seq.is_multiple_of(2),
                sources: vec!["wanxiang".into()],
                backends_total: 1,
                from_segments: false,
            },
            undone: false,
            rechosen: false,
        })
    }

    fn speech(seq: u64, time: u64, chars: u32, selection: Selection, ms: u32) -> Row {
        Row::Decision(Decision {
            boot_id: "b".into(),
            seq,
            time_ms: time,
            chars,
            text: String::new(),
            kind: Kind::Speech {
                selection,
                engines: vec!["a".into(), "b".into()],
                offers: Vec::new(),
                deliberation_ms: ms,
                lanes: vec![],
                timing: Default::default(),
            },
            undone: false,
            rechosen: false,
        })
    }

    #[test]
    fn dates_are_civil_dates_including_leap_days_and_before_the_epoch() {
        assert_eq!(date_string(0), "1970-01-01");
        assert_eq!(date_string(11_016), "2000-02-29");
        assert_eq!(date_string(-1), "1969-12-31");
        assert_eq!(date_string(local_day(1_700_000_000_000, 0)), "2023-11-14");
    }

    #[test]
    fn the_offset_moves_the_day_boundary() {
        // 2023-11-14 22:13 UTC: in UTC+8 it is already the 15th, in UTC-8 it is still the 14th.
        let t = 1_700_000_000_000;
        assert_eq!(date_string(local_day(t, 480)), "2023-11-15");
        assert_eq!(date_string(local_day(t, 0)), "2023-11-14");
        assert_eq!(date_string(local_day(t, -480)), "2023-11-14");
        assert_eq!(date_string(local_day(0, -1)), "1969-12-31");
    }

    #[test]
    fn daily_sums_input_and_output_and_zero_fills_empty_days() {
        let set = Dataset::from_rows([
            pinyin(1, 10 * HOUR, 2, 5, 0),
            pinyin(2, 11 * HOUR, 3, 6, 2),
            speech(3, 12 * HOUR, 8, Selection::HumanConfirm, 1500),
            speech(4, 13 * HOUR, 4, Selection::AutoAgreed, 0),
            pinyin(5, 2 * DAY + HOUR, 1, 2, 0),
        ]);
        let days = daily(&set, 2, 4, 0);
        let dates: Vec<&str> = days.iter().map(|d| d.date.as_str()).collect();
        assert_eq!(
            dates,
            ["1969-12-31", "1970-01-01", "1970-01-02", "1970-01-03"]
        );
        let d0 = &days[1].counts; // 1970-01-01
        assert_eq!(
            (d0.input_letters, d0.speech_segments, d0.output_chars),
            (11, 2, 17)
        );
        assert_eq!(
            (
                d0.pinyin.decisions,
                d0.pinyin.first_choice,
                d0.pinyin.from_lexicon
            ),
            (2, 1, 1)
        );
        assert_eq!(
            (
                d0.speech.human_confirm,
                d0.speech.auto_agreed,
                d0.speech.deliberation_ms_total
            ),
            (1, 1, 1500)
        );
        assert_eq!(days[0].counts, Counts::default());
        assert_eq!(days[3].counts.output_chars, 1);
    }

    #[test]
    fn undone_decisions_are_not_output_but_are_counted() {
        let mut rows = vec![pinyin(1, HOUR, 2, 5, 0), pinyin(2, 2 * HOUR, 4, 8, 0)];
        rows.push(Row::Undone {
            boot_id: "b".into(),
            target_seq: 2,
        });
        let set = Dataset::from_rows(rows);
        let c = &daily(&set, 0, 1, 0)[0].counts;
        assert_eq!(
            (
                c.pinyin.decisions,
                c.pinyin.undone,
                c.output_chars,
                c.input_letters
            ),
            (1, 1, 2, 5)
        );
    }

    #[test]
    fn undone_speech_is_not_output_but_is_counted_and_makes_the_day_active() {
        let set = Dataset::from_rows([
            speech(1, HOUR, 8, Selection::SingleEngine, 0),
            speech(2, 2 * HOUR, 6, Selection::SingleEngine, 0),
            Row::Undone { boot_id: "b".into(), target_seq: 2 },
        ]);
        let day = &daily(&set, 0, 1, 0)[0].counts;
        assert_eq!((day.speech.decisions, day.speech.undone, day.speech.chars, day.output_chars, day.speech_segments), (1, 1, 8, 8, 1));
        let total = summary(&set, 0, 1, 0);
        assert_eq!((total.totals.speech.undone, total.active_days), (1, 1));
        // A day with only an undone utterance is still a day with records.
        let only = Dataset::from_rows([speech(1, HOUR, 8, Selection::SingleEngine, 0), Row::Undone { boot_id: "b".into(), target_seq: 1 }]);
        assert_eq!(summary(&only, 0, 1, 0).active_days, 1);
    }

    #[test]
    fn rechosen_speech_counts_the_new_length() {
        let set = Dataset::from_rows([
            speech(1, HOUR, 8, Selection::HumanConfirm, 900),
            Row::Rechosen {
                boot_id: "b".into(),
                target_seq: 1,
                chars: 6,
                text: String::new(),
                engines: vec!["b".into()],
            },
        ]);
        let c = &daily(&set, 0, 1, 0)[0].counts;
        assert_eq!(
            (c.speech.chars, c.speech.rechosen, c.output_chars),
            (6, 1, 6)
        );
    }

    #[test]
    fn summary_totals_match_the_series_and_break_down_by_source_and_engine() {
        let set = Dataset::from_rows([
            pinyin(1, HOUR, 2, 5, 0),
            speech(2, DAY + HOUR, 8, Selection::SingleEngine, 0),
            pinyin(3, 10 * DAY, 9, 9, 0), // outside the window
        ]);
        let s = summary(&set, 1, 2, 0);
        assert_eq!(
            (s.from.as_str(), s.to.as_str(), s.active_days),
            ("1970-01-01", "1970-01-02", 2)
        );
        assert_eq!(
            (
                s.totals.output_chars,
                s.totals.input_letters,
                s.totals.speech_segments
            ),
            (10, 5, 1)
        );
        assert_eq!(s.pinyin_sources["wanxiang"], 1);
        assert_eq!((s.speech_engines["a"], s.speech_engines["b"]), (1, 1));
    }

    #[test]
    fn the_window_is_clamped() {
        let set = Dataset::default();
        assert_eq!(daily(&set, 1000, 0, 0).len(), 1);
        assert_eq!(daily(&set, 1000, 100_000, 0).len(), MAX_DAYS as usize);
    }
}
