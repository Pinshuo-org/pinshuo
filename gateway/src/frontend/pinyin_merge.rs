//! Candidate merging across several pinyin backends (decision 0009; the ordering rules are revised by decision 0018): coverage tiers, majority agreement, RRF and first-place anchoring.
//! Pure functions; they do not touch sessions or backends.
//!
//! Why rank fusion: engine candidates carry only text and order, with no comparable score (`protocol/engine/engine.proto`),
//! so scores are not added; only each candidate's rank in each engine is used.
//!
//! Rules:
//! 1. The de-duplication key is (text, pinyin length consumed). The same text with a different consumed length (the whole pre-edit vs. only a prefix) is two different candidates:
//!    the pinyin left after choosing them differs. A candidate repeated within one engine counts only once (its best rank).
//! 2. Score = sum of engine weight / (K + rank), rank starting at 1, `K` = 60. A candidate given by only one engine is kept too.
//! 3. Sort keys, in order: coverage tier (a whole-pre-edit A-tier candidate before a partial B-tier one), majority agreement (given by more than half of the participating engines, strictly) first,
//!    more consumed letters first, higher RRF score first, given by a higher-priority engine first, then the rank in that engine.
//!    A whole-pre-edit candidate counts as A-tier only if it contains non-ASCII characters (pinyin echoes, English and symbols do not count), and it is on page 1 of some engine or given by at least two engines;
//!    otherwise a whole-pre-edit candidate that surfaces only on one engine's deep page would jump ahead of the first-page candidates.
//! 4. First-place anchoring: the first item is by default the first item of the highest-priority engine (the anchor engine, the one with the smallest index that has candidates),
//!    so the result of typing and then pressing space is predictable. There are two exceptions: if another candidate is ranked first by a **strict majority** of the participating engines,
//!    it replaces the anchor engine's first item (this cannot trigger with two engines); and if the anchor engine's first item has a lower coverage tier than the highest tier in the table,
//!    the first item is the first one after sorting (coverage first: Sogou's four-character full sentence must not drop to second place because the main engine's first item covers only two characters).
//!    Anchoring governs only the first item; the rest follow the sort keys.
//! 5. When only one engine has candidates, its own order is kept (only de-duplicated), which matches the single-backend path; coverage and agreement have nothing to compare against.
//! 6. At most `limit` items are kept (0 means no limit). A caller may truncate each engine's list to its first d pages before merging,
//!    so this function also serves "page-by-page asynchronous consolidation" (decision 0018): merge with page 1 first, and merge again when later pages arrive.

use std::collections::HashMap;

/// Smoothing constant for RRF.
const RRF_K: f64 = 60.0;

/// A candidate given by one engine in this round.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LaneList {
    /// The engine's order in the configuration, which is also its priority: 0 is highest.
    pub lane: usize,
    /// Engine weight, positive. Defaults to 1.0.
    pub weight: f64,
    pub texts: Vec<String>,
    /// Same length as `texts`; each item is the number of pinyin letters consumed by that choice (1 to the pre-edit length). See [`normalize_consumed`].
    pub consumed: Vec<u32>,
}

/// Source of a merged candidate: which engine, and its index in that engine's full table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Source {
    pub lane: usize,
    pub index: usize,
}

/// Where a merged candidate comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// At least one engine gave this candidate.
    Engines,
    /// A candidate added from the personal lexicon (decision 0037): no engine source, so choosing it is committed by the Gateway itself.
    Lexicon,
}

/// One merged candidate.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Merged {
    pub text: String,
    pub consumed: u32,
    /// The engines that gave this candidate, in engine priority order (smaller index first). When `origin` is [`Origin::Engines`] there is at least one entry;
    /// for [`Origin::Lexicon`] it is empty. Code that reads it must check `origin` first and must not index it directly.
    pub sources: Vec<Source>,
    pub score: f64,
    pub origin: Origin,
}

impl Merged {
    /// The highest-priority source: selection is tried on it first. A lexicon-added candidate has no engine source, so this returns `None`.
    pub fn primary(&self) -> Option<Source> {
        self.sources.first().copied()
    }

    /// A candidate added from the personal lexicon.
    pub fn lexicon(text: String, consumed: u32, score: f64) -> Self {
        Self {
            text,
            consumed,
            sources: Vec::new(),
            score,
            origin: Origin::Lexicon,
        }
    }

    pub fn is_injected(&self) -> bool {
        self.origin == Origin::Lexicon
    }
}

/// Normalize the engine's `consumed_lens` into a list the same length as `texts`. If the length does not match (including when it is not supplied), every item is the whole pre-edit;
/// an item that is 0 or longer than the pre-edit is also treated as the whole pre-edit.
pub(crate) fn normalize_consumed(consumed: &[u32], texts: usize, preedit_len: u32) -> Vec<u32> {
    if consumed.len() != texts {
        return vec![preedit_len; texts];
    }
    consumed
        .iter()
        .map(|&n| {
            if n == 0 || n > preedit_len {
                preedit_len
            } else {
                n
            }
        })
        .collect()
}

/// How many candidates are on one engine's page 1 (ranks below this count as page 1). Same as `pinyin::PAGE_SIZE`.
const FIRST_PAGE: usize = 5;

/// How the lists of several engines are fused into one (decision 0072, step S1 of the candidate pipeline). The strategy is chosen once per composition and decides only the
/// set of candidates and their base order; the shaping steps after it (personal lexicon, context rerank, sentence correction) see its output and nothing else.
///
/// Every strategy returns each candidate with its `sources` and `consumed` intact (selection on the source backend and the replay of the remaining letters depend on them),
/// gives a predictable first place (Space commits it), and does not decide which lanes take part. The setting that picks one is `pinyin-fusion` (`config.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum FusionStrategy {
    /// Coverage first, majority agreement, RRF and first-place anchoring (decisions 0009 and 0018): the rule in [`merge`]. The default.
    #[default]
    CoverageMajority,
    /// Weighted reciprocal rank fusion with first-place anchoring and nothing else (decision 0009 as written, before decision 0018): no coverage tiers, no agreement key,
    /// no preference for longer consumption. Score = sum of weight / (60 + rank); ties go to the higher-priority engine, then to the rank in it.
    Rrf,
    /// The highest-priority engine's order is kept as it is; candidates only other engines gave follow it, by engine priority and rank. Nothing is voted: the nearest to a single engine.
    Anchor,
    /// By how many engines gave the candidate, most first; ties go to the higher-priority engine, then to the rank in it. No anchoring: the first item is the most agreed one.
    Majority,
    /// Weighted reciprocal rank fusion: score = sum of weight / (60 + rank) with the weight of each engine from the `pinyin-fusion-weights` setting (1 for an engine not listed). The first item is the
    /// best score: no anchoring, since the weights are how the user says which engine to trust. Ties go to the higher-priority engine, then to the rank in it. With equal weights it orders like `Rrf` but may have a different first place.
    Weighted,
}

impl FusionStrategy {
    /// Every built-in strategy, in the order they are listed to the user.
    pub const ALL: &'static [FusionStrategy] = &[
        FusionStrategy::CoverageMajority,
        FusionStrategy::Rrf,
        FusionStrategy::Anchor,
        FusionStrategy::Majority,
        FusionStrategy::Weighted,
    ];

    /// The name used in the setting and in logs. Names only, never candidates (decision 0072 item 8).
    pub const fn id(self) -> &'static str {
        match self {
            FusionStrategy::CoverageMajority => "coverage-majority",
            FusionStrategy::Rrf => "rrf",
            FusionStrategy::Anchor => "anchor",
            FusionStrategy::Majority => "majority",
            FusionStrategy::Weighted => "weighted",
        }
    }

    /// The strategy with this name, `None` when there is none.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|s| s.id() == id)
    }

    /// Fuse the lists with this strategy. Same arguments and same meaning as [`merge`].
    pub(crate) fn merge(self, lists: &[LaneList], total: u32, limit: usize) -> Vec<Merged> {
        match self {
            FusionStrategy::CoverageMajority => merge(lists, total, limit),
            FusionStrategy::Rrf => merge_rrf(lists, limit),
            FusionStrategy::Anchor => merge_anchor(lists, limit),
            FusionStrategy::Majority => merge_majority(lists, limit),
            FusionStrategy::Weighted => merge_weighted(lists, limit),
        }
    }
}

/// One distinct candidate while the lists are being merged: the de-duplication key is (text, letters consumed).
struct Entry {
    text: String,
    consumed: u32,
    sources: Vec<Source>,
    score: f64,
    /// The best source's (engine priority, rank), used to order ties.
    best: (usize, usize),
    /// Order of first appearance, the last tie-break.
    seen: usize,
}

/// Collect the distinct candidates of all lists, each with all of its sources and its RRF score (the part every strategy shares); the engine weights count only when `use_weights` is set (strategy `weighted`). The entries come in order of first appearance.
fn collect(lists: &[LaneList], use_weights: bool) -> Vec<Entry> {
    let mut index: HashMap<(&str, u32), usize> = HashMap::new();
    let mut entries: Vec<Entry> = Vec::new();
    for list in lists {
        // A candidate repeated within one engine counts only once.
        let mut own: HashMap<(&str, u32), ()> = HashMap::new();
        for (rank, text) in list.texts.iter().enumerate() {
            let consumed = list.consumed.get(rank).copied().unwrap_or(0);
            let key = (text.as_str(), consumed);
            if own.insert(key, ()).is_some() {
                continue;
            }
            let weight = if use_weights { list.weight } else { 1.0 };
            let contribution = weight / (RRF_K + (rank + 1) as f64);
            let source = Source {
                lane: list.lane,
                index: rank,
            };
            match index.get(&key) {
                Some(&at) => {
                    let entry = &mut entries[at];
                    entry.score += contribution;
                    entry.sources.push(source);
                    entry.best = entry.best.min((list.lane, rank));
                }
                None => {
                    index.insert(key, entries.len());
                    entries.push(Entry {
                        text: text.clone(),
                        consumed,
                        sources: vec![source],
                        score: contribution,
                        best: (list.lane, rank),
                        seen: entries.len(),
                    });
                }
            }
        }
    }
    entries
}

/// Turn the entries, already in their final order, into merged candidates (sources in engine priority order).
fn into_merged(entries: Vec<Entry>) -> Vec<Merged> {
    entries
        .into_iter()
        .map(|mut e| {
            e.sources.sort_by_key(|s| (s.lane, s.index));
            Merged {
                text: e.text,
                consumed: e.consumed,
                sources: e.sources,
                score: e.score,
                origin: Origin::Engines,
            }
        })
        .collect()
}

/// Merge candidates from several engines. Each engine appears at most once in `lists`; engines with no candidates may appear and do not affect the result.
///
/// `total` is the number of pinyin letters in the current pre-edit; a candidate whose `LaneList::consumed` equals it is a whole-pre-edit candidate. `limit` is the maximum number kept (0 means no limit).
pub(crate) fn merge(lists: &[LaneList], total: u32, limit: usize) -> Vec<Merged> {
    let mut entries = collect(lists, false);

    // Participating engines: those with candidates.
    let participating = lists.iter().filter(|l| !l.texts.is_empty()).count();
    let full_of = |e: &Entry| {
        e.consumed >= total
            && !e.text.is_ascii()
            && (e.sources.len() >= 2 || e.sources.iter().any(|s| s.index < FIRST_PAGE))
    };
    let majority_of = |e: &Entry| e.sources.len() * 2 > participating;

    if participating < 2 {
        // Only one lane: keep its own order.
        entries.sort_by_key(|e| e.seen);
    } else {
        entries.sort_by(|a, b| {
            (!full_of(a))
                .cmp(&!full_of(b))
                .then((!majority_of(a)).cmp(&!majority_of(b)))
                .then(b.consumed.cmp(&a.consumed))
                .then(b.score.total_cmp(&a.score))
                .then(a.best.cmp(&b.best))
                .then(a.seen.cmp(&b.seen))
        });
    }
    let classes: Vec<bool> = entries.iter().map(full_of).collect();
    let mut merged = into_merged(entries);

    if participating >= 2 {
        if let Some(first) = anchored_first(lists, &merged, &classes) {
            let moved = merged.remove(first);
            merged.insert(0, moved);
        }
    }
    if limit > 0 {
        merged.truncate(limit);
    }
    merged
}

/// Strategy `rrf`: score order plus first-place anchoring (decision 0009). One engine with candidates keeps its own order, as in every strategy.
fn merge_rrf(lists: &[LaneList], limit: usize) -> Vec<Merged> {
    let mut entries = collect(lists, false);
    let participating = lists.iter().filter(|l| !l.texts.is_empty()).count();
    if participating < 2 {
        entries.sort_by_key(|e| e.seen);
    } else {
        entries.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.best.cmp(&b.best))
                .then(a.seen.cmp(&b.seen))
        });
    }
    let classes = vec![false; entries.len()];
    let mut merged = into_merged(entries);
    if participating >= 2 {
        // No coverage tiers here, so every class is the same and only the majority exception of decision 0009 item 4 can move the first place.
        if let Some(first) = anchored_first(lists, &merged, &classes) {
            let moved = merged.remove(first);
            merged.insert(0, moved);
        }
    }
    finish(merged, limit)
}

/// Strategy `weighted`: the weighted score decides, nothing else. One engine with candidates keeps its own order, as in every strategy.
fn merge_weighted(lists: &[LaneList], limit: usize) -> Vec<Merged> {
    let mut entries = collect(lists, true);
    let participating = lists.iter().filter(|l| !l.texts.is_empty()).count();
    if participating < 2 {
        entries.sort_by_key(|e| e.seen);
    } else {
        entries.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.best.cmp(&b.best))
                .then(a.seen.cmp(&b.seen))
        });
    }
    finish(into_merged(entries), limit)
}

/// Strategy `anchor`: the order of the highest-priority engine that has candidates, then the rest by engine priority and rank (`best` is the smallest (engine, rank) of the sources).
fn merge_anchor(lists: &[LaneList], limit: usize) -> Vec<Merged> {
    let mut entries = collect(lists, false);
    entries.sort_by_key(|e| e.best);
    finish(into_merged(entries), limit)
}

/// Strategy `majority`: the most agreed first; ties by engine priority and rank.
fn merge_majority(lists: &[LaneList], limit: usize) -> Vec<Merged> {
    let mut entries = collect(lists, false);
    entries.sort_by(|a, b| {
        b.sources
            .len()
            .cmp(&a.sources.len())
            .then(a.best.cmp(&b.best))
            .then(a.seen.cmp(&b.seen))
    });
    finish(into_merged(entries), limit)
}

/// The cap every strategy ends with: `limit` items, 0 meaning no limit.
fn finish(mut merged: Vec<Merged>, limit: usize) -> Vec<Merged> {
    if limit > 0 {
        merged.truncate(limit);
    }
    merged
}

/// Which item should be first (its index in `merged`). `None` when there are no candidates.
/// `classes` has the same length as `merged` and says for each item whether it is A-tier (whole pre-edit and qualifying).
fn anchored_first(
    lists: &[LaneList],
    merged: &[Merged],
    classes: &[bool],
) -> Option<usize> {
    let position = |text: &str, consumed: u32| {
        merged
            .iter()
            .position(|m| m.text == text && m.consumed == consumed)
    };
    let top_of = |list: &LaneList| -> Option<(String, u32)> {
        let text = list.texts.first()?;
        Some((text.clone(), list.consumed.first().copied().unwrap_or(0)))
    };

    // Participating engines: those with candidates. The anchor engine is the one with the highest priority among them.
    let tops: Vec<(usize, (String, u32))> = lists
        .iter()
        .filter_map(|list| top_of(list).map(|top| (list.lane, top)))
        .collect();
    let (_, anchor_top) = tops.iter().min_by_key(|(lane, _)| *lane)?;

    // The highest coverage tier in the table: the tier of the first item after sorting.
    let best_class = *classes.first()?;
    let class_of = |candidate: &(String, u32)| {
        position(&candidate.0, candidate.1)
            .and_then(|at| classes.get(at).copied())
            .unwrap_or(false)
    };
    // The anchor engine's first item does not have enough coverage (for example, the main engine's first item covers only the first few characters and another engine gave the full sentence): take the first item after sorting.
    if class_of(anchor_top) != best_class {
        return Some(0);
    }

    // More than half of the engines strictly rank the same candidate first (and its coverage tier is not lower than the anchor engine's): it replaces the anchor engine's first item.
    for (_, candidate) in &tops {
        if candidate == anchor_top || class_of(candidate) != best_class {
            continue;
        }
        let votes = tops.iter().filter(|(_, top)| top == candidate).count();
        if votes * 2 > tops.len() {
            return position(&candidate.0, candidate.1);
        }
    }
    position(&anchor_top.0, anchor_top.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(lane: usize, texts: &[&str]) -> LaneList {
        LaneList {
            lane,
            weight: 1.0,
            texts: texts.iter().map(|t| t.to_string()).collect(),
            consumed: vec![5; texts.len()],
        }
    }

    /// Pre-edit of 5 letters, not truncated.
    fn merge5(lists: &[LaneList]) -> Vec<Merged> {
        merge(lists, 5, 0)
    }

    fn texts(merged: &[Merged]) -> Vec<&str> {
        merged.iter().map(|m| m.text.as_str()).collect()
    }

    #[test]
    fn empty_input_gives_nothing() {
        assert!(merge5(&[]).is_empty());
        assert!(merge5(&[list(0, &[]), list(1, &[])]).is_empty());
    }

    #[test]
    fn single_lane_keeps_its_order() {
        let merged = merge5(&[list(0, &["你好", "尼豪", "泥好"])]);
        assert_eq!(texts(&merged), ["你好", "尼豪", "泥好"]);
        assert_eq!(merged[1].sources, [Source { lane: 0, index: 1 }]);
    }

    #[test]
    fn same_text_and_length_is_merged_with_all_sources() {
        let merged = merge5(&[list(0, &["甲", "乙"]), list(1, &["丙", "乙"])]);
        let b = merged.iter().find(|m| m.text == "乙").unwrap();
        assert_eq!(
            b.sources,
            [Source { lane: 0, index: 1 }, Source { lane: 1, index: 1 }]
        );
        assert_eq!(b.primary(), Some(Source { lane: 0, index: 1 }));
        // Three distinct candidates, not four.
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn consensus_beats_a_single_high_rank() {
        // 乙 is ranked 2nd by both engines; 丙 is ranked 1st only by engine 1 (but engine 0 is the anchor engine, so the first item is its 甲).
        let merged = merge5(&[list(0, &["甲", "乙"]), list(1, &["丙", "乙"])]);
        assert_eq!(texts(&merged), ["甲", "乙", "丙"]);
    }

    #[test]
    fn ties_go_to_the_higher_priority_lane() {
        let merged = merge5(&[list(0, &["甲", "乙"]), list(1, &["乙", "甲"])]);
        // Tied scores; 甲 is ranked first by the higher-priority engine.
        assert_eq!(texts(&merged), ["甲", "乙"]);
    }

    #[test]
    fn same_text_with_different_consumed_is_not_merged() {
        let mut a = list(0, &["你"]);
        a.consumed = vec![2];
        let mut b = list(1, &["你"]);
        b.consumed = vec![5];
        let merged = merge5(&[a, b]);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().all(|m| m.sources.len() == 1));
    }

    #[test]
    fn duplicate_inside_one_lane_counts_once() {
        let merged = merge5(&[list(0, &["甲", "乙", "甲"])]);
        assert_eq!(texts(&merged), ["甲", "乙"]);
        assert_eq!(merged[0].sources.len(), 1);
    }

    #[test]
    fn anchor_lane_top_stays_first_even_when_rrf_prefers_another() {
        // 乙 has the highest score (2nd and 1st across two engines), but the anchor engine (0)'s first item is 甲.
        // Only one of the three engines ranks 乙 first, which is not a majority.
        let merged = merge5(&[
            list(0, &["甲", "乙"]),
            list(1, &["乙", "丙"]),
            list(2, &["丁", "戊"]),
        ]);
        assert_eq!(merged[0].text, "甲");
        assert_eq!(merged[1].text, "乙");
    }

    #[test]
    fn strict_majority_overrides_the_anchor() {
        let merged = merge5(&[
            list(0, &["甲", "乙"]),
            list(1, &["乙", "甲"]),
            list(2, &["乙", "丙"]),
        ]);
        assert_eq!(merged[0].text, "乙");
        assert_eq!(merged[1].text, "甲");
    }

    #[test]
    fn two_lanes_never_override_the_anchor() {
        let merged = merge5(&[list(0, &["甲", "乙"]), list(1, &["乙", "甲"])]);
        assert_eq!(merged[0].text, "甲");
    }

    #[test]
    fn exactly_half_is_not_a_majority() {
        let merged = merge5(&[
            list(0, &["甲"]),
            list(1, &["乙"]),
            list(2, &["乙"]),
            list(3, &["甲"]),
        ]);
        assert_eq!(merged[0].text, "甲");
    }

    #[test]
    fn lane_without_candidates_does_not_vote_or_anchor() {
        // Engine 0 has no candidates: the anchor engine becomes engine 1; engine 0 is not counted as participating.
        let merged = merge5(&[list(0, &[]), list(1, &["乙", "甲"]), list(2, &["丙", "乙"])]);
        assert_eq!(merged[0].text, "乙");
    }

    #[test]
    fn weights_change_the_order_below_the_first_item() {
        let mut heavy = list(1, &["丙", "丁"]);
        heavy.weight = 5.0;
        let merged = merge5(&[list(0, &["甲", "乙", "丁"]), heavy]);
        // The first item is still the anchor engine's 甲; after that by score: 丁 (5/62 + 1/63), 丙 (5/61), 乙 (1/62).
        assert_eq!(texts(&merged), ["甲", "丁", "丙", "乙"]);
    }

    #[test]
    fn merging_is_deterministic() {
        let lists = [
            list(0, &["甲", "乙", "丙"]),
            list(1, &["丙", "乙", "丁"]),
            list(2, &["丁", "甲", "乙"]),
        ];
        assert_eq!(merge5(&lists), merge5(&lists));
    }

    #[test]
    fn normalize_consumed_rules() {
        // Not supplied or wrong length: whole pre-edit.
        assert_eq!(normalize_consumed(&[], 3, 4), [4, 4, 4]);
        assert_eq!(normalize_consumed(&[1, 2], 3, 4), [4, 4, 4]);
        // 0 and beyond the pre-edit length: whole pre-edit; the rest are used as given.
        assert_eq!(normalize_consumed(&[0, 2, 9], 3, 4), [4, 2, 4]);
    }

    // ---- Decision 0018: coverage, majority agreement, truncation ----

    /// Lists with their own consumed lengths.
    fn covered(lane: usize, items: &[(&str, u32)]) -> LaneList {
        LaneList {
            lane,
            weight: 1.0,
            texts: items.iter().map(|(t, _)| t.to_string()).collect(),
            consumed: items.iter().map(|(_, n)| *n).collect(),
        }
    }

    /// Pre-edit `nihaoshijie` (11 letters), three engines; see the example in decision 0018.
    fn nihaoshijie() -> Vec<LaneList> {
        vec![
            covered(0, &[("你好", 5), ("你好世界", 11), ("拟好", 5), ("你", 2), ("尼好", 5)]),
            covered(1, &[("你好世界", 11), ("你好视界", 11), ("你好", 5), ("你", 2)]),
            covered(2, &[("你好", 5), ("你好世界", 11), ("你", 2), ("泥好", 5)]),
        ]
    }

    /// Decision 0072, F2: the default strategy gives exactly what the rule gave before the strategy type existed. The expected list was recorded from `merge` on the example of
    /// decision 0018 (three engines, `nihaoshijie`) before the type was added: text, letters consumed and sources (lane, index in that lane's table), in order.
    #[test]
    fn the_default_strategy_is_the_recorded_coverage_majority_output() {
        let recorded: [(&str, u32, &[(usize, usize)]); 7] = [
            ("你好世界", 11, &[(0, 1), (1, 0), (2, 1)]),
            ("你好视界", 11, &[(1, 1)]),
            ("你好", 5, &[(0, 0), (1, 2), (2, 0)]),
            ("你", 2, &[(0, 3), (1, 3), (2, 2)]),
            ("拟好", 5, &[(0, 2)]),
            ("泥好", 5, &[(2, 3)]),
            ("尼好", 5, &[(0, 4)]),
        ];
        for merged in [
            FusionStrategy::default().merge(&nihaoshijie(), 11, 0),
            FusionStrategy::CoverageMajority.merge(&nihaoshijie(), 11, 0),
            merge(&nihaoshijie(), 11, 0),
        ] {
            let got: Vec<(String, u32, Vec<(usize, usize)>)> = merged
                .iter()
                .map(|m| (m.text.clone(), m.consumed, m.sources.iter().map(|s| (s.lane, s.index)).collect()))
                .collect();
            let want: Vec<(String, u32, Vec<(usize, usize)>)> =
                recorded.iter().map(|(t, n, s)| (t.to_string(), *n, s.to_vec())).collect();
            assert_eq!(got, want);
        }
        // The limit is the strategy's argument too.
        assert_eq!(FusionStrategy::default().merge(&nihaoshijie(), 11, 3).len(), 3);
    }

    fn text_of(merged: &[Merged]) -> Vec<&str> {
        merged.iter().map(|m| m.text.as_str()).collect()
    }

    /// Decision 0072, F3: every strategy returns each candidate once, with its sources and its letters consumed intact.
    #[test]
    fn every_strategy_keeps_candidates_sources_and_consumed_intact() {
        let lists = nihaoshijie();
        let reference = merge(&lists, 11, 0);
        for strategy in FusionStrategy::ALL {
            let merged = strategy.merge(&lists, 11, 0);
            assert_eq!(merged.len(), reference.len(), "{}", strategy.id());
            let mut keys: Vec<(String, u32)> = merged.iter().map(|m| (m.text.clone(), m.consumed)).collect();
            keys.sort();
            keys.dedup();
            assert_eq!(keys.len(), merged.len(), "{}: a candidate appears twice", strategy.id());
            for m in &merged {
                let same = reference.iter().find(|r| r.text == m.text && r.consumed == m.consumed);
                let same = same.unwrap_or_else(|| panic!("{}: {} was not given by any engine", strategy.id(), m.text));
                assert_eq!(m.sources, same.sources, "{}: {}", strategy.id(), m.text);
                for source in &m.sources {
                    let lane = lists.iter().find(|l| l.lane == source.lane).expect("a real lane");
                    assert_eq!(lane.texts[source.index], m.text, "{}", strategy.id());
                    assert_eq!(lane.consumed[source.index], m.consumed, "{}", strategy.id());
                }
                assert!(m.sources.windows(2).all(|w| (w[0].lane, w[0].index) < (w[1].lane, w[1].index)), "{}", strategy.id());
            }
            assert_eq!(strategy.merge(&lists, 11, 3).len(), 3, "{}", strategy.id());
        }
    }

    /// F6 `anchor`: the first place is the first item of the highest-priority engine that has candidates, and that engine's order is kept whole.
    #[test]
    fn anchor_keeps_the_main_engine_order_and_appends_the_rest() {
        let merged = FusionStrategy::Anchor.merge(&nihaoshijie(), 11, 0);
        assert_eq!(text_of(&merged), ["你好", "你好世界", "拟好", "你", "尼好", "你好视界", "泥好"]);
        // The main engine is lane 1 when lane 0 has nothing.
        let lists = vec![covered(0, &[]), covered(1, &[("乙", 5), ("甲", 5)]), covered(2, &[("丙", 5), ("甲", 5)])];
        assert_eq!(text_of(&FusionStrategy::Anchor.merge(&lists, 5, 0)), ["乙", "甲", "丙"]);
    }

    /// F6 `majority`: the most agreed candidate is first, ties go to the higher-priority engine and then to the rank.
    #[test]
    fn majority_puts_the_most_agreed_first_and_breaks_ties_by_priority() {
        let lists = vec![covered(0, &[("甲", 5), ("乙", 5)]), covered(1, &[("丙", 5), ("乙", 5)]), covered(2, &[("丁", 5), ("乙", 5), ("甲", 5)])];
        let merged = FusionStrategy::Majority.merge(&lists, 5, 0);
        assert_eq!(text_of(&merged), ["乙", "甲", "丙", "丁"]);
        assert_eq!(merged[0].sources.len(), 3);
    }

    /// F6 `rrf`: no coverage tiers, so the prefix candidate the main engine ranks first stays first even though another engine gave the whole sentence.
    #[test]
    fn rrf_has_no_coverage_tiers_and_keeps_the_anchor_first() {
        let merged = FusionStrategy::Rrf.merge(&nihaoshijie(), 11, 0);
        assert_eq!(merged[0].text, "你好");
        // The default rule puts the whole sentence first: that is what the other strategies differ in.
        assert_eq!(FusionStrategy::CoverageMajority.merge(&nihaoshijie(), 11, 0)[0].text, "你好世界");
        // A strict majority for another first item still replaces the anchor's.
        let lists = vec![covered(0, &[("甲", 5), ("乙", 5)]), covered(1, &[("乙", 5)]), covered(2, &[("乙", 5)])];
        assert_eq!(FusionStrategy::Rrf.merge(&lists, 5, 0)[0].text, "乙");
    }

    fn weighted(mut lists: Vec<LaneList>, weights: &[f64]) -> Vec<LaneList> {
        for (list, weight) in lists.iter_mut().zip(weights) {
            list.weight = *weight;
        }
        lists
    }

    /// F12 `weighted`: the engine weights decide, and only this strategy reads them.
    #[test]
    fn weighted_follows_the_engine_weights_and_no_other_strategy_reads_them() {
        let lists = vec![covered(0, &[("甲", 5), ("乙", 5)]), covered(1, &[("丙", 5), ("甲", 5)]), covered(2, &[("丁", 5), ("丙", 5)])];
        // Equal weights: 甲 and 丙 are both given twice at ranks 1 and 2, so the scores tie and the higher-priority engine's 甲 wins.
        let equal = FusionStrategy::Weighted.merge(&lists, 5, 0);
        assert_eq!(text_of(&equal)[..2], ["甲", "丙"]);
        // A light main engine: its first item loses to what two others agree on.
        let light = weighted(lists.clone(), &[0.1, 1.0, 1.0]);
        assert_eq!(FusionStrategy::Weighted.merge(&light, 5, 0)[0].text, "丙");
        // A heavy third engine that shares nothing: its first item is first and its second item is second, no anchoring.
        let lists = vec![covered(0, &[("甲", 5), ("乙", 5)]), covered(1, &[("丙", 5), ("甲", 5)]), covered(2, &[("丁", 5), ("戊", 5)])];
        let heavy = weighted(lists.clone(), &[1.0, 1.0, 5.0]);
        let merged = FusionStrategy::Weighted.merge(&heavy, 5, 0);
        assert_eq!(text_of(&merged)[..2], ["丁", "戊"]);
        // The weights are ignored by every other strategy.
        for strategy in FusionStrategy::ALL.iter().filter(|s| **s != FusionStrategy::Weighted) {
            assert_eq!(strategy.merge(&heavy, 5, 0), strategy.merge(&lists, 5, 0), "{} must not read the weights", strategy.id());
        }
        // Scores are the weighted sums.
        let top = &FusionStrategy::Weighted.merge(&heavy, 5, 0)[0];
        assert!((top.score - 5.0 / 61.0).abs() < 1e-12, "{}", top.score);
    }

    /// F6: the same input gives the same output on every run, for every strategy.
    #[test]
    fn every_strategy_is_deterministic() {
        for strategy in FusionStrategy::ALL {
            let first = strategy.merge(&nihaoshijie(), 11, 0);
            for _ in 0..20 {
                assert_eq!(strategy.merge(&nihaoshijie(), 11, 0), first, "{}", strategy.id());
            }
        }
    }

    /// One engine with candidates keeps its own order in every strategy, as the single-backend path does.
    #[test]
    fn one_lane_keeps_its_own_order_in_every_strategy() {
        let lists = vec![covered(0, &[("甲", 2), ("乙", 5), ("丙", 5)]), covered(1, &[])];
        for strategy in FusionStrategy::ALL {
            assert_eq!(text_of(&strategy.merge(&lists, 5, 0)), ["甲", "乙", "丙"], "{}", strategy.id());
        }
    }

    #[test]
    fn strategy_names_round_trip_and_the_default_is_listed_first() {
        assert_eq!(FusionStrategy::default().id(), "coverage-majority");
        assert_eq!(FusionStrategy::ALL.first().copied(), Some(FusionStrategy::default()));
        for strategy in FusionStrategy::ALL {
            assert_eq!(FusionStrategy::from_id(strategy.id()), Some(*strategy));
        }
        assert_eq!(FusionStrategy::from_id("no-such-strategy"), None);
        assert_eq!(FusionStrategy::from_id(""), None);
        assert_eq!(FusionStrategy::from_id("Coverage-Majority"), None);
    }

    #[test]
    fn full_coverage_beats_the_anchor_top_that_only_covers_a_prefix() {
        let merged = merge(&nihaoshijie(), 11, 0);
        // Under the old algorithm 你好 and 你好世界 scored almost the same, and the main engine's first item 你好 anchored at the front, so the full sentence came second.
        assert_eq!(texts(&merged), ["你好世界", "你好视界", "你好", "你", "拟好", "泥好", "尼好"]);
    }

    #[test]
    fn a_full_candidate_found_only_deep_in_one_lane_does_not_jump_the_first_page() {
        // Engine 1 gives the whole-pre-edit 甲乙丙丁 only at rank 8; it does not qualify, so it is ranked as B-tier.
        let mut deep: Vec<(&str, u32)> = vec![("甲", 2); 7];
        deep.push(("甲乙丙丁", 8));
        let lists = [
            covered(0, &[("甲乙", 4), ("甲", 2)]),
            covered(1, &deep),
        ];
        let merged = merge(&lists, 8, 0);
        let at = |t: &str| merged.iter().position(|m| m.text == t).unwrap();
        assert!(at("甲乙") < at("甲乙丙丁"), "{:?}", texts(&merged));
    }

    #[test]
    fn a_full_candidate_given_by_two_lanes_counts_even_when_deep() {
        let mut deep0: Vec<(&str, u32)> = vec![("甲", 2); 7];
        deep0.push(("甲乙丙丁", 8));
        let deep1 = deep0.clone();
        let lists = [covered(0, &deep0), covered(1, &deep1)];
        let merged = merge(&lists, 8, 0);
        assert_eq!(merged[0].text, "甲乙丙丁");
    }

    #[test]
    fn ascii_echo_is_never_full_coverage() {
        // Engine 1 echoes the pinyin unchanged in first place: it must not beat the Chinese candidates just because it is a "whole pre-edit".
        let lists = [
            covered(0, &[("你好", 5), ("尼好", 5)]),
            covered(1, &[("nihao", 5), ("你好", 5)]),
        ];
        let merged = merge(&lists, 5, 0);
        assert_eq!(merged[0].text, "你好");
    }

    #[test]
    fn majority_comes_before_a_single_lane_candidate_of_the_same_coverage() {
        // Three engines: 乙 is given by two lanes (majority), 丙 by only one lane but ranked first; both are partial coverage.
        let lists = [
            covered(0, &[("甲", 2), ("乙", 2)]),
            covered(1, &[("丙", 2), ("乙", 2)]),
            covered(2, &[("丁", 2), ("戊", 2)]),
        ];
        let merged = merge(&lists, 4, 0);
        // The first item is still the anchor engine's 甲; 乙 is a majority, so it ranks before 丙.
        assert_eq!(texts(&merged)[..3], ["甲", "乙", "丙"]);
    }

    #[test]
    fn within_the_same_tier_longer_consumption_comes_first() {
        let lists = [
            covered(0, &[("甲乙", 4), ("甲", 2)]),
            covered(1, &[("丙", 2), ("丁戊", 4)]),
            covered(2, &[("己", 2), ("庚辛", 4)]),
        ];
        let merged = merge(&lists, 8, 0);
        let at = |t: &str| merged.iter().position(|m| m.text == t).unwrap();
        // 丁戊 and 庚辛 are single-lane with consumed 4; 丙 and 己 are single-lane with consumed 2: more consumed first.
        assert!(at("丁戊") < at("丙") && at("庚辛") < at("己"), "{:?}", texts(&merged));
    }

    #[test]
    fn strict_majority_for_a_lower_coverage_top_does_not_override_full_coverage() {
        // Three engines: two rank 你好 (partial) first and one ranks 你好世界 (full sentence) first. The full sentence covers more, so it is the first item.
        let lists = [
            covered(0, &[("你好", 5), ("你好世界", 11)]),
            covered(1, &[("你好", 5)]),
            covered(2, &[("你好世界", 11), ("你好", 5)]),
        ];
        let merged = merge(&lists, 11, 0);
        assert_eq!(merged[0].text, "你好世界");
    }

    #[test]
    fn a_lone_lane_keeps_its_own_order_even_if_a_prefix_comes_first() {
        // After the other lanes exit, only one is left: its own order is used, with no re-tiering.
        let merged = merge(&[covered(1, &[("你", 2), ("你好世界", 11)])], 11, 0);
        assert_eq!(texts(&merged), ["你", "你好世界"]);
    }

    #[test]
    fn limit_keeps_only_the_first_items_after_ranking() {
        let lists = [list(0, &["甲", "乙", "丙", "丁"]), list(1, &["乙", "戊", "己"])];
        let all = merge(&lists, 5, 0);
        let cut = merge(&lists, 5, 3);
        assert_eq!(cut.len(), 3);
        assert_eq!(texts(&cut), texts(&all)[..3]);
        // Truncation does not affect the source index: kept items still point to their original positions in each engine's full table.
        assert_eq!(cut[1].sources, all[1].sources);
    }

    #[test]
    fn depth_prefixes_can_be_merged_progressively() {
        // Page-by-page consolidation: merge first with each engine's leading candidates; when the deeper pages arrive, merge again.
        // Check: the later merge contains all the candidates of the earlier one, and the first item of both is the full sentence.
        let full = nihaoshijie();
        let first: Vec<LaneList> = full
            .iter()
            .map(|l| LaneList {
                lane: l.lane,
                weight: l.weight,
                texts: l.texts[..2].to_vec(),
                consumed: l.consumed[..2].to_vec(),
            })
            .collect();
        let early = merge(&first, 11, 15);
        let late = merge(&full, 11, 15);
        for m in &early {
            assert!(late.iter().any(|x| x.text == m.text && x.consumed == m.consumed));
        }
        assert_eq!(early[0].text, "你好世界");
        assert_eq!(late[0].text, "你好世界");
    }

    #[test]
    fn a_lexicon_candidate_has_no_primary_source() {
        // Candidates added from the personal lexicon have no engine source: there is no "highest-priority source", so selection must not look for them in an engine.
        let injected = Merged::lexicon("西游记".to_string(), 5, 3.0);
        assert!(injected.is_injected());
        assert_eq!(injected.primary(), None);
        assert!(injected.sources.is_empty());
        // Merged candidates all have sources, and none is a lexicon addition.
        let merged = merge5(&[list(0, &["甲", "乙"]), list(1, &["丙", "乙"])]);
        assert!(merged.iter().all(|m| !m.is_injected() && m.primary().is_some()));
    }
}
