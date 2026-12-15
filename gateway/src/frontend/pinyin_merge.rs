//! 多个拼音后端的候选聚合(决策 0009,排序规则由决策 0018 修订):覆盖度分级、多数一致、RRF 和首位锚定。
//! 纯函数,不碰会话和后端。
//!
//! 为什么是排名融合:引擎返回的候选只有文字和顺序,没有可比的分数(`protocol/engine/engine.proto`),
//! 所以不做分数相加,只用每个候选在各引擎里的名次。
//!
//! 规则:
//! 1. 去重的键是(文字, 消耗的拼音长度)。同样的字、消耗长度不同(整段 / 只吃一个前缀)是两个不同的候选:
//!    选它们之后剩下的拼音不一样。同一个引擎里重复出现的候选只算第一次(名次最靠前)。
//! 2. 分数 = Σ 引擎权重 / (K + 名次),名次从 1 起,`K` = 60。只有一个引擎给出的候选也保留。
//! 3. 排序键依次是:覆盖等级(整段的 A 级在部分的 B 级之前)、多数一致(给出它的引擎数严格多于参与引擎的一半)优先、
//!    消耗的字母数多的在前、RRF 分数高的在前、有更高优先级引擎给出的在前、那个引擎里的名次。
//!    整段候选要算 A 级,须含非 ASCII 字符(拼音回显、英文、符号不算),并且在某个引擎的第 1 页内,或至少两个引擎给出;
//!    否则只在一个引擎的深页里冒出来的整段候选,会越过首页的候选。
//! 4. 首位锚定:第一项默认是优先级最高的引擎(锚定引擎,下标最小的有候选的引擎)的第一项,
//!    这样"打字后直接按空格"的结果可预期。例外有两个:另一个候选在**严格多于一半**的参与引擎里排第一,
//!    它取代锚定引擎的第一项(两个引擎时不会触发);锚定引擎的第一项覆盖等级低于表里最高的覆盖等级时,
//!    第一项是排序后的第一个(覆盖度优先:搜狗给出的四字整句不能因为主引擎的第一项只有两个字就排在第二)。
//!    锚定只管第一项,其余按排序键。
//! 5. 只有一个引擎有候选时,保持它自己的顺序(只去重):这和单后端路径一致,覆盖度和多数一致都无从比较。
//! 6. 结果最多保留 `limit` 项(0 为不限)。调用方可以把各引擎的列表先截到前 d 页再融合,
//!    所以本函数同时适用于"逐页异步整合"(决策 0018):先用第 1 页融合,后面的页到了再重新融合。

use std::collections::HashMap;

/// RRF 的平滑常数。
const RRF_K: f64 = 60.0;

/// 某个引擎在这一轮给出的候选。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LaneList {
    /// 引擎在配置里的顺序,也是优先级:0 最高。
    pub lane: usize,
    /// 引擎权重,正数。缺省 1.0。
    pub weight: f64,
    pub texts: Vec<String>,
    /// 与 `texts` 等长,每项是选中后消耗的拼音字母数(1 到预编辑长度)。见 [`normalize_consumed`]。
    pub consumed: Vec<u32>,
}

/// 合并候选的来源:哪个引擎、在它的全表里的下标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Source {
    pub lane: usize,
    pub index: usize,
}

/// 合并候选从哪里来。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// 至少一个引擎给出的候选。
    Engines,
    /// 个人词库补入的候选(决策 0037):没有引擎来源,选它由 Gateway 自己上屏。
    Lexicon,
}

/// 合并后的一个候选。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Merged {
    pub text: String,
    pub consumed: u32,
    /// 给出这个候选的引擎,按引擎优先级排列(下标小的在前)。`origin` 为 [`Origin::Engines`] 时至少有一项,
    /// 为 [`Origin::Lexicon`] 时为空。读它的地方都要先看 `origin`,不要直接按下标取。
    pub sources: Vec<Source>,
    pub score: f64,
    pub origin: Origin,
}

impl Merged {
    /// 优先级最高的来源:选词时先在它上面执行。补入的候选没有引擎来源,返回 `None`。
    pub fn primary(&self) -> Option<Source> {
        self.sources.first().copied()
    }

    /// 个人词库补入的候选。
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

/// 把引擎给的 `consumed_lens` 整理成与 `texts` 等长的列表:长度不符(含没有提供)时每项都是整段预编辑;
/// 单项为 0 或超过预编辑长度也按整段处理。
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

/// 一个引擎的第 1 页是几个候选(名次小于它的算在第 1 页内)。与 `pinyin::PAGE_SIZE` 相同。
const FIRST_PAGE: usize = 5;

/// 合并多个引擎的候选。`lists` 里每个引擎只出现一次;没有候选的引擎可以出现,不影响结果。
///
/// `total` 是当前预编辑的字母数,`LaneList::consumed` 等于它的候选就是整段;`limit` 是最多保留几项(0 为不限)。
pub(crate) fn merge(lists: &[LaneList], total: u32, limit: usize) -> Vec<Merged> {
    struct Entry {
        text: String,
        consumed: u32,
        sources: Vec<Source>,
        score: f64,
        /// 最好的来源的 (引擎优先级, 名次),用于同分时排序。
        best: (usize, usize),
        seen: usize,
    }

    let mut index: HashMap<(&str, u32), usize> = HashMap::new();
    let mut entries: Vec<Entry> = Vec::new();
    for list in lists {
        // 同一个引擎里重复的候选只算第一次。
        let mut own: HashMap<(&str, u32), ()> = HashMap::new();
        for (rank, text) in list.texts.iter().enumerate() {
            let consumed = list.consumed.get(rank).copied().unwrap_or(0);
            let key = (text.as_str(), consumed);
            if own.insert(key, ()).is_some() {
                continue;
            }
            let contribution = list.weight / (RRF_K + (rank + 1) as f64);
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

    // 参与的引擎:有候选的。
    let participating = lists.iter().filter(|l| !l.texts.is_empty()).count();
    let full_of = |e: &Entry| {
        e.consumed >= total
            && !e.text.is_ascii()
            && (e.sources.len() >= 2 || e.sources.iter().any(|s| s.index < FIRST_PAGE))
    };
    let majority_of = |e: &Entry| e.sources.len() * 2 > participating;

    if participating < 2 {
        // 只有一路:保持它自己的顺序。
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
    let mut merged: Vec<Merged> = entries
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
        .collect();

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

/// 第一项应该是哪一个(在 `merged` 里的下标)。没有候选时为 `None`。
/// `classes` 与 `merged` 等长,是每一项是否 A 级(整段且合格)。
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

    // 参与的引擎:有候选的。锚定引擎是其中优先级最高的。
    let tops: Vec<(usize, (String, u32))> = lists
        .iter()
        .filter_map(|list| top_of(list).map(|top| (list.lane, top)))
        .collect();
    let (_, anchor_top) = tops.iter().min_by_key(|(lane, _)| *lane)?;

    // 表里最高的覆盖等级:排序后的第一项所在的等级。
    let best_class = *classes.first()?;
    let class_of = |candidate: &(String, u32)| {
        position(&candidate.0, candidate.1)
            .and_then(|at| classes.get(at).copied())
            .unwrap_or(false)
    };
    // 锚定引擎的第一项覆盖等级不够(例如主引擎的第一项只吃了前几个字,另一个引擎给出了整句):取排序后的第一项。
    if class_of(anchor_top) != best_class {
        return Some(0);
    }

    // 严格多于一半的引擎都把同一个候选排第一(且覆盖等级不低于锚定引擎的):取代锚定引擎的第一项。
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

    /// 预编辑 5 个字母、不截断。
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
        // 三个不同的候选,不是四个。
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn consensus_beats_a_single_high_rank() {
        // 乙 在两个引擎里都排第 2;丙 只在引擎 1 排第 1(但引擎 0 是锚定引擎,首位是它的 甲)。
        let merged = merge5(&[list(0, &["甲", "乙"]), list(1, &["丙", "乙"])]);
        assert_eq!(texts(&merged), ["甲", "乙", "丙"]);
    }

    #[test]
    fn ties_go_to_the_higher_priority_lane() {
        let merged = merge5(&[list(0, &["甲", "乙"]), list(1, &["乙", "甲"])]);
        // 分数相同;甲 在优先级高的引擎里排第一。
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
        // 乙 的分数最高(两个引擎的第 2 和第 1),但锚定引擎(0)的第一项是 甲。
        // 三个引擎里只有一个把 乙 排第一,不够多数。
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
        // 引擎 0 没有候选:锚定引擎变成引擎 1;引擎 0 不计入"参与"。
        let merged = merge5(&[list(0, &[]), list(1, &["乙", "甲"]), list(2, &["丙", "乙"])]);
        assert_eq!(merged[0].text, "乙");
    }

    #[test]
    fn weights_change_the_order_below_the_first_item() {
        let mut heavy = list(1, &["丙", "丁"]);
        heavy.weight = 5.0;
        let merged = merge5(&[list(0, &["甲", "乙", "丁"]), heavy]);
        // 首位仍是锚定引擎的 甲;之后按分数:丁(5/62 + 1/63)、丙(5/61)、乙(1/62)。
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
        // 没有提供或长度不符:整段。
        assert_eq!(normalize_consumed(&[], 3, 4), [4, 4, 4]);
        assert_eq!(normalize_consumed(&[1, 2], 3, 4), [4, 4, 4]);
        // 0 和超出预编辑长度:整段;其余照用。
        assert_eq!(normalize_consumed(&[0, 2, 9], 3, 4), [4, 2, 4]);
    }

    // ---- 决策 0018:覆盖度、多数一致、截断 ----

    /// 带各自消耗长度的列表。
    fn covered(lane: usize, items: &[(&str, u32)]) -> LaneList {
        LaneList {
            lane,
            weight: 1.0,
            texts: items.iter().map(|(t, _)| t.to_string()).collect(),
            consumed: items.iter().map(|(_, n)| *n).collect(),
        }
    }

    /// 预编辑 `nihaoshijie`(11 个字母),三路引擎,见决策 0018 的例子。
    fn nihaoshijie() -> Vec<LaneList> {
        vec![
            covered(0, &[("你好", 5), ("你好世界", 11), ("拟好", 5), ("你", 2), ("尼好", 5)]),
            covered(1, &[("你好世界", 11), ("你好视界", 11), ("你好", 5), ("你", 2)]),
            covered(2, &[("你好", 5), ("你好世界", 11), ("你", 2), ("泥好", 5)]),
        ]
    }

    #[test]
    fn full_coverage_beats_the_anchor_top_that_only_covers_a_prefix() {
        let merged = merge(&nihaoshijie(), 11, 0);
        // 旧算法里 你好 与 你好世界 几乎同分,主引擎的第一项 你好 锚定在最前,整句排第二。
        assert_eq!(texts(&merged), ["你好世界", "你好视界", "你好", "你", "拟好", "泥好", "尼好"]);
    }

    #[test]
    fn a_full_candidate_found_only_deep_in_one_lane_does_not_jump_the_first_page() {
        // 引擎 1 只在第 8 名给出整段的 甲乙丙丁;不合格,按 B 级排。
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
        // 引擎 1 把拼音原样回显在第一位:不能因为"整段"越过汉字候选。
        let lists = [
            covered(0, &[("你好", 5), ("尼好", 5)]),
            covered(1, &[("nihao", 5), ("你好", 5)]),
        ];
        let merged = merge(&lists, 5, 0);
        assert_eq!(merged[0].text, "你好");
    }

    #[test]
    fn majority_comes_before_a_single_lane_candidate_of_the_same_coverage() {
        // 三个引擎:乙 两路给出(多数),丙 只有一路但排第 1;同为部分覆盖。
        let lists = [
            covered(0, &[("甲", 2), ("乙", 2)]),
            covered(1, &[("丙", 2), ("乙", 2)]),
            covered(2, &[("丁", 2), ("戊", 2)]),
        ];
        let merged = merge(&lists, 4, 0);
        // 首位仍是锚定引擎的 甲;乙 是多数,排在 丙 之前。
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
        // 丁戊、庚辛 都是单路、消耗 4;丙、己 单路、消耗 2:消耗多的在前。
        assert!(at("丁戊") < at("丙") && at("庚辛") < at("己"), "{:?}", texts(&merged));
    }

    #[test]
    fn strict_majority_for_a_lower_coverage_top_does_not_override_full_coverage() {
        // 三个引擎里两个把 你好(部分)排第一,一个把 你好世界(整句)排第一:整句覆盖更全,第一项是它。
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
        // 其他路都退出后,只剩一路:按它自己的顺序,不重新分级。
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
        // 截断不影响来源下标:保留项仍指向各引擎全表里的原位置。
        assert_eq!(cut[1].sources, all[1].sources);
    }

    #[test]
    fn depth_prefixes_can_be_merged_progressively() {
        // 逐页整合:先用各引擎靠前的候选融合,深页到了再重新融合。
        // 验证:后一次包含前一次的全部候选,两次的第一项都是整句。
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
        // 词库补入的候选没有引擎来源:没有"优先级最高的来源",选词不能去引擎里找它。
        let injected = Merged::lexicon("西游记".to_string(), 5, 3.0);
        assert!(injected.is_injected());
        assert_eq!(injected.primary(), None);
        assert!(injected.sources.is_empty());
        // 融合出来的候选都有来源,也都不是补入的。
        let merged = merge5(&[list(0, &["甲", "乙"]), list(1, &["丙", "乙"])]);
        assert!(merged.iter().all(|m| !m.is_injected() && m.primary().is_some()));
    }
}
