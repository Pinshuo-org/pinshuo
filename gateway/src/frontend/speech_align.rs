//! Multi-sequence alignment, slot voting and uncertainty for multi-engine speech (pure functions; no network or sessions; decision 0032).
//!
//! The approach follows ROVER / the confusion network: compare character by character, and compute the cost by sound:
//! 1. Each lane's text is first normalized (same as `speech_merge::normalize`), then split into units of "character + toneless pinyin" (`speech_phonetic`).
//! 2. Progressive alignment: first pick the lane "most similar to the other lanes" as the starting point; the others are aligned one by one into the existing profile, in order of similarity to it, from near to far
//!    (profile: each column holds each lane's character at that position, or a gap). Cost: homophone 0, near-sound 0.4 / 0.7, different 1, gap 1.
//!    With five lanes of about 50 characters each, dynamic programming takes about 10⁴ cells in total. No single lane serves as the anchor any more, so differences among the non-anchor lanes also land in the same column.
//! 3. A column where all lanes agree on the character is "agreement". Consecutive disagreeing columns are merged into one slot. Within a slot each lane gives one candidate (its text in this segment,
//!    which may be empty, i.e. this lane omitted this segment).
//! 4. Slot voting: each candidate's vote weight is the sum of the weights of the engines that say it (weights come from the choice-rate history; all 1 when there is no history). Several spellings with the same pronunciation
//!    are merged into one only when one spelling strictly leads; a tie is not merged (cases like 北京/背景 must be shown to the person).
//! 5. A slot's uncertainty is the Shannon entropy (bits) of the candidate distribution. A slot where the leader has more than 60% and strictly more than the runner-up counts as "confident" and is decided by the system;
//!    the rest go to a person. The countdown varies with the sum of the entropies of the open slots, not with the number of differing characters.
//! 6. Composite result: take the lane that best agrees with each slot's winners as the base text, and replace its non-winning slots with the winners' original text. It may be a sentence no lane said,
//!    so it is used only as an extra candidate or evaluation metric, and does not replace the lanes' original text.
//!
//! Recognized text is handled only in memory and is not logged.

use pinshuo_proto::client as pb;

use super::speech_merge::normalize_char;
use super::speech_phonetic::{self, kind_of, substitution_cost, Kind, Unit};

/// One lane's input.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LaneText<'a> {
    pub text: &'a str,
    /// Vote weight: an engine's reliability (see [`weights_from_record`]); 1 when there is no history.
    pub weight: f64,
}

/// Cost of a gap (insertion or deletion). Not lower than "completely different" (1.0), so two segments of equal length cannot avoid substitutions by using gaps.
const GAP: f32 = 1.0;
/// The leader must hold at least this share and strictly exceed the runner-up for a slot to count as confident (the same threshold as decision 0027's "majority agreement").
pub(crate) const CONFIDENT_SHARE: f64 = 0.6;
/// At most this many characters per lane take part in alignment; longer input is not aligned as a whole (same order of magnitude as the limit in `speech_merge::diff`).
const MAX_UNITS: usize = 600;

/// One character in a lane: the comparison unit, and its position in that lane's original text (character index).
#[derive(Debug, Clone, Copy)]
struct LaneUnit {
    unit: Unit,
    start: usize,
    end: usize,
}

fn lane_units(raw: &str) -> Vec<LaneUnit> {
    raw.chars()
        .enumerate()
        .filter_map(|(i, c)| {
            normalize_char(c).map(|n| LaneUnit {
                unit: Unit::of(n),
                start: i,
                end: i + 1,
            })
        })
        .collect()
}

/// One column of the profile: each lane's character at this position (its index in that lane's unit sequence), or a gap if there is none.
type Column = Vec<Option<usize>>;

/// Aligns one lane into the profile; returns the new profile and the total cost.
fn align_into(
    profile: &[Column],
    units: &[Vec<LaneUnit>],
    lane: usize,
    lanes_in_profile: &[usize],
) -> (Vec<Column>, f32) {
    let seq = &units[lane];
    let (rows, cols) = (profile.len(), seq.len());
    // Column-to-character substitution cost: the average of each lane's character in the column against it.
    let sub = |i: usize, j: usize| -> f32 {
        let (mut total, mut count) = (0.0, 0);
        for &l in lanes_in_profile {
            if let Some(k) = profile[i][l] {
                total += substitution_cost(&units[l][k].unit, &seq[j].unit);
                count += 1;
            }
        }
        if count == 0 {
            GAP
        } else {
            total / count as f32
        }
    };
    let w = cols + 1;
    let mut dp = vec![0f32; (rows + 1) * w];
    for i in 1..=rows {
        dp[i * w] = i as f32 * GAP;
    }
    for (j, cell) in dp.iter_mut().enumerate().take(cols + 1).skip(1) {
        *cell = j as f32 * GAP;
    }
    for i in 1..=rows {
        for j in 1..=cols {
            let diagonal = dp[(i - 1) * w + j - 1] + sub(i - 1, j - 1);
            let up = dp[(i - 1) * w + j] + GAP;
            let left = dp[i * w + j - 1] + GAP;
            dp[i * w + j] = diagonal.min(up).min(left);
        }
    }
    // Traceback: on equal cost, prefer the diagonal (substitution) so that equal-length segments line up by position.
    let total_lanes = units.len();
    let (mut i, mut j) = (rows, cols);
    let mut reversed: Vec<Column> = Vec::with_capacity(rows + cols);
    while i > 0 || j > 0 {
        let here = dp[i * w + j];
        if i > 0 && j > 0 && (here - (dp[(i - 1) * w + j - 1] + sub(i - 1, j - 1))).abs() < 1e-5 {
            let mut column = profile[i - 1].clone();
            column[lane] = Some(j - 1);
            reversed.push(column);
            i -= 1;
            j -= 1;
        } else if i > 0 && (here - (dp[(i - 1) * w + j] + GAP)).abs() < 1e-5 {
            reversed.push(profile[i - 1].clone());
            i -= 1;
        } else {
            let mut column: Column = vec![None; total_lanes];
            column[lane] = Some(j - 1);
            reversed.push(column);
            j -= 1;
        }
    }
    reversed.reverse();
    (reversed, dp[rows * w + cols])
}

/// One candidate: one text, and the lanes that say it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate {
    /// Original text (with punctuation), taking the spelling of the heaviest-weighted lane among those that say it; an empty string means these lanes omitted this segment.
    pub text: String,
    /// Lanes that say it (indexes in input order).
    pub lanes: Vec<usize>,
    pub weight: f64,
    /// Share of all the slot's vote weight.
    pub share: f64,
    /// Pronunciation relation to the leading candidate (the leader itself is `Homophone`).
    pub kind: Kind,
}

/// A slot: consecutive disagreeing columns.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Slot {
    /// Column range [start, end).
    pub columns: (usize, usize),
    /// By vote weight, high to low; equal weights in input order.
    pub candidates: Vec<Candidate>,
    /// Entropy of the candidate distribution (bits).
    pub entropy: f64,
    /// The original character span of each lane in this segment (an empty span at an insertion point); used by the composite result.
    ranges: Vec<(usize, usize)>,
}

impl Slot {
    /// The leader holds more than 60% and strictly exceeds the runner-up: the system can decide it directly.
    pub fn confident(&self) -> bool {
        match (self.candidates.first(), self.candidates.get(1)) {
            (Some(top), Some(second)) => top.share >= CONFIDENT_SHARE && top.weight > second.weight,
            (Some(_), None) => true,
            _ => false,
        }
    }
}

/// Result of alignment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Alignment {
    pub lane_count: usize,
    pub columns: usize,
    pub slots: Vec<Slot>,
    /// Each lane's original text (character sequence), used by the composite result.
    raws: Vec<Vec<char>>,
    weights: Vec<f64>,
}

impl Alignment {
    /// What lane `lane` wrote in `slot`, as it wrote it.
    pub(crate) fn spelled(&self, slot: &Slot, lane: usize) -> String {
        let (start, end) = slot.ranges[lane];
        let raw = &self.raws[lane];
        raw[start.min(raw.len())..end.clamp(start.min(raw.len()), raw.len())].iter().collect()
    }

    /// Slots that still need a person, sorted by entropy, high to low.
    pub fn open_slots(&self) -> Vec<&Slot> {
        let mut open: Vec<&Slot> = self.slots.iter().filter(|slot| !slot.confident()).collect();
        open.sort_by(|a, b| b.entropy.partial_cmp(&a.entropy).unwrap_or(std::cmp::Ordering::Equal));
        open
    }

    /// Uncertainty (bits) that needs a person: the sum of the entropies of the open slots.
    pub fn uncertainty_bits(&self) -> f64 {
        self.slots.iter().filter(|slot| !slot.confident()).map(|slot| slot.entropy).sum()
    }

    /// Composite result: each slot takes its winner; None if there is no disagreement at all (the lanes were already identical).
    pub fn composite(&self) -> Option<String> {
        if self.slots.is_empty() || self.raws.is_empty() {
            return None;
        }
        // Base text: the lane that wins the most slots; on a tie, the heavier weight; on a further tie, the earlier one.
        let wins: Vec<usize> = (0..self.lane_count)
            .map(|lane| {
                self.slots
                    .iter()
                    .filter(|slot| slot.candidates.first().is_some_and(|top| top.lanes.contains(&lane)))
                    .count()
            })
            .collect();
        let base = (0..self.lane_count).max_by(|&a, &b| {
            wins[a]
                .cmp(&wins[b])
                .then(self.weights[a].partial_cmp(&self.weights[b]).unwrap_or(std::cmp::Ordering::Equal))
                .then(b.cmp(&a))
        })?;
        let raw = &self.raws[base];
        let mut out = String::new();
        let mut cursor = 0;
        for slot in &self.slots {
            let Some(top) = slot.candidates.first() else { continue };
            if top.lanes.contains(&base) {
                continue;
            }
            let (start, end) = slot.ranges[base];
            let start = start.max(cursor).min(raw.len());
            let end = end.max(start).min(raw.len());
            out.extend(&raw[cursor..start]);
            out.push_str(&top.text);
            cursor = end;
        }
        out.extend(&raw[cursor..]);
        Some(out)
    }
}

fn entropy_bits(shares: impl Iterator<Item = f64>) -> f64 {
    -shares.filter(|p| *p > 0.0).map(|p| p * p.log2()).sum::<f64>()
}

/// The difference category between one candidate string (normalized) and another: for equal length, the maximum per-position cost; for different lengths, "different pronunciation".
fn kind_between(a: &[LaneUnit], b: &[LaneUnit]) -> Kind {
    if a.len() != b.len() {
        return Kind::Distinct;
    }
    let worst = a.iter().zip(b).map(|(x, y)| substitution_cost(&x.unit, &y.unit)).fold(0.0f32, f32::max);
    kind_of(worst)
}

/// Aligns lanes, divides them into slots, and votes. When fewer than two lanes have text there are no slots.
pub(crate) fn align(lanes: &[LaneText]) -> Alignment {
    let n = lanes.len();
    let units: Vec<Vec<LaneUnit>> = lanes.iter().map(|lane| lane_units(lane.text)).collect();
    let raws: Vec<Vec<char>> = lanes.iter().map(|lane| lane.text.chars().collect()).collect();
    let weights: Vec<f64> = lanes.iter().map(|lane| lane.weight.max(0.0)).collect();
    let empty = Alignment { lane_count: n, columns: 0, slots: Vec::new(), raws: raws.clone(), weights: weights.clone() };
    let active: Vec<usize> = (0..n).filter(|&l| !units[l].is_empty()).collect();
    if active.len() < 2 || active.iter().any(|&l| units[l].len() > MAX_UNITS) {
        return empty;
    }

    // Starting point: the lane with the smallest total cost against the other lanes. Order: from near to far relative to the starting point.
    let cost_between = |a: usize, b: usize| -> f32 {
        let profile: Vec<Column> = (0..units[a].len())
            .map(|k| {
                let mut column: Column = vec![None; n];
                column[a] = Some(k);
                column
            })
            .collect();
        align_into(&profile, &units, b, &[a]).1
    };
    let mut totals: Vec<(usize, f32)> = active
        .iter()
        .map(|&a| (a, active.iter().filter(|&&b| b != a).map(|&b| cost_between(a, b)).sum()))
        .collect();
    totals.sort_by(|x, y| x.1.partial_cmp(&y.1).unwrap_or(std::cmp::Ordering::Equal).then(x.0.cmp(&y.0)));
    let anchor = totals[0].0;
    let mut rest: Vec<(usize, f32)> = active.iter().filter(|&&l| l != anchor).map(|&l| (l, cost_between(anchor, l))).collect();
    rest.sort_by(|x, y| x.1.partial_cmp(&y.1).unwrap_or(std::cmp::Ordering::Equal).then(x.0.cmp(&y.0)));

    let mut profile: Vec<Column> = (0..units[anchor].len())
        .map(|k| {
            let mut column: Column = vec![None; n];
            column[anchor] = Some(k);
            column
        })
        .collect();
    let mut in_profile = vec![anchor];
    for (lane, _) in rest {
        profile = align_into(&profile, &units, lane, &in_profile).0;
        in_profile.push(lane);
    }

    // Agreement column: all lanes with text have a character, and it is the same character.
    let agreed = |column: &Column| -> bool {
        let mut chars = active.iter().map(|&l| column[l].map(|k| units[l][k].unit.ch));
        match chars.next() {
            Some(Some(first)) => chars.all(|c| c == Some(first)),
            _ => false,
        }
    };

    let mut slots = Vec::new();
    let mut c = 0;
    while c < profile.len() {
        if agreed(&profile[c]) {
            c += 1;
            continue;
        }
        let start = c;
        while c < profile.len() && !agreed(&profile[c]) {
            c += 1;
        }
        slots.push(build_slot(&profile, &units, &raws, lanes, &active, (start, c)));
    }
    Alignment { lane_count: n, columns: profile.len(), slots, raws, weights }
}

fn build_slot(
    profile: &[Column],
    units: &[Vec<LaneUnit>],
    raws: &[Vec<char>],
    lanes: &[LaneText],
    active: &[usize],
    (start, end): (usize, usize),
) -> Slot {
    let n = lanes.len();
    // Each lane's characters in this segment, and their spans in the original text.
    let mut pieces: Vec<Vec<LaneUnit>> = vec![Vec::new(); n];
    let mut ranges = vec![(0usize, 0usize); n];
    for &l in active {
        for column in &profile[start..end] {
            if let Some(k) = column[l] {
                pieces[l].push(units[l][k]);
            }
        }
        ranges[l] = match (pieces[l].first(), pieces[l].last()) {
            (Some(first), Some(last)) => (first.start, last.end),
            _ => {
                // This lane omitted this segment: the insertion point is the end of the character before it (or the start, if there is none).
                let before = profile[..start].iter().rev().find_map(|column| column[l]).map(|k| units[l][k].end).unwrap_or(0);
                (before, before)
            }
        };
    }
    // Step 1: lanes with exactly the same spelling merge into one candidate.
    struct Group {
        key: String,
        sound: String,
        lanes: Vec<usize>,
        weight: f64,
        /// The lane representing this spelling (the heaviest-weighted of the lanes with the same spelling, the earlier one on a tie); after pronunciation merging it remains the lane of the leading spelling.
        spokesman: usize,
    }
    let mut groups: Vec<Group> = Vec::new();
    for &l in active {
        let key: String = pieces[l].iter().map(|u| u.unit.ch).collect();
        match groups.iter_mut().find(|g| g.key == key) {
            Some(g) => {
                g.lanes.push(l);
                g.weight += lanes[l].weight.max(0.0);
                if lanes[l].weight > lanes[g.spokesman].weight {
                    g.spokesman = l;
                }
            }
            None => groups.push(Group {
                sound: speech_phonetic::sound_key(&key),
                key,
                lanes: vec![l],
                weight: lanes[l].weight.max(0.0),
                spokesman: l,
            }),
        }
    }
    // Step 2: spellings with the same pronunciation are merged into one only when one leads strictly.
    for i in 0..groups.len() {
        let same: Vec<usize> = (0..groups.len()).filter(|&j| groups[j].sound == groups[i].sound && !groups[j].lanes.is_empty()).collect();
        if same.len() < 2 || same[0] != i {
            continue;
        }
        let top = same
            .iter()
            .copied()
            .max_by(|&x, &y| groups[x].weight.partial_cmp(&groups[y].weight).unwrap_or(std::cmp::Ordering::Equal).then(y.cmp(&x)))
            .unwrap_or(i);
        if same.iter().all(|&j| j == top || groups[j].weight < groups[top].weight) {
            for &j in &same {
                if j != top {
                    let lanes_moved = std::mem::take(&mut groups[j].lanes);
                    let weight = groups[j].weight;
                    groups[top].lanes.extend(lanes_moved);
                    groups[top].weight += weight;
                    groups[j].weight = 0.0;
                }
            }
            groups[top].lanes.sort_unstable();
        }
    }
    groups.retain(|g| !g.lanes.is_empty());
    groups.sort_by(|a, b| b.weight.partial_cmp(&a.weight).unwrap_or(std::cmp::Ordering::Equal).then(a.lanes[0].cmp(&b.lanes[0])));
    let total: f64 = groups.iter().map(|g| g.weight).sum();
    let share = |g: &Group| if total > 0.0 { g.weight / total } else { 1.0 / groups.len() as f64 };
    let leader_pieces = groups.first().map(|g| pieces[g.lanes[0]].clone()).unwrap_or_default();
    let candidates: Vec<Candidate> = groups
        .iter()
        .enumerate()
        .map(|(rank, g)| {
            let spokesman = g.spokesman;
            let (a, b) = ranges[spokesman];
            Candidate {
                text: raws[spokesman][a..b.min(raws[spokesman].len())].iter().collect(),
                lanes: g.lanes.clone(),
                weight: g.weight,
                share: share(g),
                kind: if rank == 0 { Kind::Homophone } else { kind_between(&leader_pieces, &pieces[g.lanes[0]]) },
            }
        })
        .collect();
    let entropy = entropy_bits(candidates.iter().map(|c| c.share));
    Slot { columns: (start, end), candidates, entropy, ranges }
}

/// Countdown duration: the uncertainty (bits) of the open slots. 1 bit (two equally weighted candidates) is 3 seconds; each further bit adds 1.4 seconds, capped at 10 seconds.
/// Same curve as `speech_merge::wait_for`, except that "log of the character count difference" is replaced by "entropy".
pub(crate) fn wait_for_bits(bits: f64) -> std::time::Duration {
    let seconds = (3.0 + 1.4 * (bits - 1.0).max(0.0)).min(10.0);
    std::time::Duration::from_millis((seconds * 1000.0).round() as u64)
}

/// Each engine's vote weight: "places won / places" from the choice-rate history (`speech_history`), with prior smoothing, mapped to 0.5..1.5.
/// With no history (`record` empty, or an engine has no records) it is 1.0, so all engines have equal weight when first installed.
/// Smoothing: the prior is equivalent to 10 places with half won, so with few samples the weight barely moves and is not pushed toward an engine by one or two choices.
pub(crate) fn weights_from_record(order: &[String], record: &[pb::EngineRecord]) -> Vec<f64> {
    order
        .iter()
        .map(|id| {
            record
                .iter()
                .find(|r| &r.engine_id == id && r.places > 0)
                .map(|r| 0.5 + (r.won as f64 + 5.0) / (r.places as f64 + 10.0))
                .unwrap_or(1.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lanes<'a>(texts: &'a [&'a str]) -> Vec<LaneText<'a>> {
        texts.iter().map(|t| LaneText { text: t, weight: 1.0 }).collect()
    }

    #[test]
    fn identical_lanes_have_no_slots() {
        let a = align(&lanes(&["今天天气很好", "今天天气很好,", "今天,天气很好"]));
        assert!(a.slots.is_empty());
        assert_eq!(a.uncertainty_bits(), 0.0);
        assert_eq!(a.composite(), None);
    }

    #[test]
    fn one_dissenter_is_a_confident_slot() {
        let a = align(&lanes(&["今天天空很好", "今天天气很好", "今天天气很好", "今天天气很好", "今天天气很好"]));
        assert_eq!(a.slots.len(), 1);
        let slot = &a.slots[0];
        assert!(slot.confident());
        assert_eq!(slot.candidates[0].text, "气");
        assert_eq!(slot.candidates[0].lanes, [1, 2, 3, 4]);
        assert!((slot.candidates[0].share - 0.8).abs() < 1e-9);
        assert!(slot.entropy < 0.8, "entropy {}", slot.entropy);
        assert_eq!(a.uncertainty_bits(), 0.0, "a confident slot does not count as needing a person");
        assert!(a.open_slots().is_empty());
    }

    #[test]
    fn a_split_vote_is_one_bit() {
        let a = align(&lanes(&["今天天空很好", "今天天气很好"]));
        assert_eq!(a.slots.len(), 1);
        assert!(!a.slots[0].confident());
        assert!((a.slots[0].entropy - 1.0).abs() < 1e-9);
        assert!((a.uncertainty_bits() - 1.0).abs() < 1e-9);
        assert_eq!(wait_for_bits(a.uncertainty_bits()).as_millis(), 3000);
    }

    #[test]
    fn engine_weights_decide_a_split() {
        let mut input = lanes(&["今天天空很好", "今天天气很好"]);
        input[1].weight = 2.0;
        let a = align(&input);
        let slot = &a.slots[0];
        assert_eq!(slot.candidates[0].text, "气");
        assert!((slot.candidates[0].share - 2.0 / 3.0).abs() < 1e-9);
        assert!(slot.confident(), "two-thirds holds more than 60% and strictly leads");
        assert!(slot.entropy < 1.0);
    }

    #[test]
    fn lanes_that_missed_the_end_vote_for_an_empty_candidate() {
        let a = align(&lanes(&["我要买苹果手机", "我要买苹果手机", "我要买苹果"]));
        assert_eq!(a.slots.len(), 1);
        let slot = &a.slots[0];
        assert_eq!(slot.candidates[0].text, "手机");
        assert_eq!(slot.candidates[1].text, "");
        assert_eq!(slot.candidates[1].lanes, [2]);
        assert!(slot.confident());
    }

    #[test]
    fn differences_between_non_anchor_lanes_share_a_column() {
        // Five lanes: two differences, spread across different lanes. No matter which lane is the starting point, each of the two slots should have only one.
        let a = align(&lanes(&["今天天空很好我想去北京", "今天天气很好我想出北京", "今天天气很好我想去北京", "今天天气很坏我想去北京", "今天天气很好我想去北京"]));
        assert_eq!(a.slots.len(), 3, "{:?}", a.slots);
        assert!(a.slots.iter().all(Slot::confident));
        let winners: Vec<&str> = a.slots.iter().map(|s| s.candidates[0].text.as_str()).collect();
        assert_eq!(winners, ["气", "好", "去"]);
    }

    #[test]
    fn homophones_fold_only_when_one_spelling_leads() {
        // Three to one: the homophone "再" merges into "在" (vote weight 3 to 1, strictly leading), leaving one candidate, so the slot is confident.
        let a = align(&lanes(&["我在这里", "我再这里", "我再这里", "我再这里"]));
        assert_eq!(a.slots.len(), 1);
        assert_eq!(a.slots[0].candidates.len(), 1);
        assert_eq!(a.slots[0].candidates[0].text, "再");
        // A tie is not merged.
        let a = align(&lanes(&["我在这里", "我再这里"]));
        assert_eq!(a.slots[0].candidates.len(), 2);
        assert_eq!(a.slots[0].candidates[1].kind, Kind::Homophone);
    }

    #[test]
    fn a_near_sound_is_told_apart_from_a_different_word() {
        let a = align(&lanes(&["我知道了", "我资道了", "我知道了", "我想道了"]));
        let slot = &a.slots[0];
        let kinds: Vec<(String, Kind)> = slot.candidates.iter().map(|c| (c.text.clone(), c.kind)).collect();
        assert!(kinds.contains(&("资".to_string(), Kind::Near)), "{kinds:?}");
        assert!(kinds.contains(&("想".to_string(), Kind::Distinct)), "{kinds:?}");
    }

    #[test]
    fn the_composite_fixes_each_lanes_own_mistake() {
        // Each lane is wrong in one place, and no lane is entirely right; the composite takes each slot's winner.
        let a = align(&lanes(&["今天天空很好我想去北京", "今天天气很好我想出北京", "今天天气很好我想去背影"]));
        assert_eq!(a.composite().as_deref(), Some("今天天气很好我想去北京"));
    }

    #[test]
    fn the_composite_keeps_the_base_lanes_punctuation() {
        let a = align(&lanes(&["你好,今天天空很好。", "你好,今天天气很好。", "你好今天天气很好"]));
        assert_eq!(a.composite().as_deref(), Some("你好,今天天气很好。"));
    }

    #[test]
    fn five_lanes_of_fifty_characters_align_quickly() {
        let base = "今天上午我们开会讨论了下一个季度的产品路线图和人员安排以及预算问题最后决定先做语音再做拼音";
        let variants: Vec<String> = (0..5).map(|i| base.replacen("季度", ["季渡", "纪度", "季度", "几度", "季度"][i], 1)).collect();
        let refs: Vec<&str> = variants.iter().map(String::as_str).collect();
        let started = std::time::Instant::now();
        let a = align(&lanes(&refs));
        let took = started.elapsed();
        assert!(!a.slots.is_empty());
        // A lenient bound, only to guard against degenerating into seconds; real timing is measured with `tools/pinshuo-latency`.
        assert!(took < std::time::Duration::from_millis(250), "{took:?}");
    }

    #[test]
    fn weights_start_equal_and_move_slowly_with_history() {
        let order: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(weights_from_record(&order, &[]), [1.0, 1.0, 1.0]);
        let record = vec![
            pb::EngineRecord { engine_id: "a".into(), places: 2, won: 2 },
            pb::EngineRecord { engine_id: "b".into(), places: 200, won: 40 },
            pb::EngineRecord { engine_id: "c".into(), places: 0, won: 0 },
        ];
        let w = weights_from_record(&order, &record);
        assert!(w[0] > 1.0 && w[0] < 1.2, "few samples, the weight barely moves: {}", w[0]);
        assert!(w[1] < 0.8, "rarely chosen: {}", w[1]);
        assert_eq!(w[2], 1.0, "no records");
    }

    #[test]
    fn a_lane_with_no_words_does_not_take_part() {
        let a = align(&lanes(&["今天天空很好", ",。", "今天天气很好"]));
        assert_eq!(a.slots.len(), 1);
        assert_eq!(a.slots[0].candidates.len(), 2);
    }
}
