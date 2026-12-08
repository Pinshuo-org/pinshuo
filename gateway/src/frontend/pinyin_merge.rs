//! 多个拼音后端的候选聚合(决策 0009):加权倒数排名融合(RRF)加首位锚定。纯函数,不碰会话和后端。
//!
//! 为什么是排名融合:引擎返回的候选只有文字和顺序,没有可比的分数(`protocol/engine/engine.proto`),
//! 所以不做分数相加,只用每个候选在各引擎里的名次。
//!
//! 规则:
//! 1. 去重的键是(文字, 消耗的拼音长度)。同样的字、消耗长度不同(整段 / 只吃一个前缀)是两个不同的候选:
//!    选它们之后剩下的拼音不一样。同一个引擎里重复出现的候选只算第一次(名次最靠前)。
//! 2. 分数 = Σ 引擎权重 / (K + 名次),名次从 1 起,`K` = 60。多个引擎都给出的候选自然靠前;
//!    只有一个引擎给出的候选也保留。分数相同时,有更高优先级引擎(下标小)给出的在前,再看那个引擎里的名次。
//! 3. 首位锚定:第一项默认是优先级最高的引擎(锚定引擎,下标最小的有候选的引擎)的第一项,
//!    这样"打字后直接按空格"的结果可预期。唯一的例外:另一个候选在**严格多于一半**的参与引擎里排第一,
//!    它就取代锚定引擎的第一项。两个引擎时不会触发(要两个都同意,而锚定引擎自己不同意)。
//!    锚定只管第一项,其余按分数排。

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

/// 合并后的一个候选。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Merged {
    pub text: String,
    pub consumed: u32,
    /// 给出这个候选的引擎,按引擎优先级排列(下标小的在前);至少有一项。
    pub sources: Vec<Source>,
    pub score: f64,
}

impl Merged {
    /// 优先级最高的来源:选词时先在它上面执行。
    pub fn primary(&self) -> Source {
        self.sources[0]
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

/// 合并多个引擎的候选。`lists` 里每个引擎只出现一次;没有候选的引擎可以出现,不影响结果。
pub(crate) fn merge(lists: &[LaneList]) -> Vec<Merged> {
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

    entries.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.best.cmp(&b.best))
            .then(a.seen.cmp(&b.seen))
    });
    let mut merged: Vec<Merged> = entries
        .into_iter()
        .map(|mut e| {
            e.sources.sort_by_key(|s| (s.lane, s.index));
            Merged {
                text: e.text,
                consumed: e.consumed,
                sources: e.sources,
                score: e.score,
            }
        })
        .collect();

    if let Some(first) = anchored_first(lists, &merged) {
        let moved = merged.remove(first);
        merged.insert(0, moved);
    }
    merged
}

/// 第一项应该是哪一个(在 `merged` 里的下标)。没有候选时为 `None`。
fn anchored_first(lists: &[LaneList], merged: &[Merged]) -> Option<usize> {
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

    // 严格多于一半的引擎都把同一个候选排第一:取代锚定引擎的第一项。
    for (_, candidate) in &tops {
        if candidate == anchor_top {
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

    fn texts(merged: &[Merged]) -> Vec<&str> {
        merged.iter().map(|m| m.text.as_str()).collect()
    }

    #[test]
    fn empty_input_gives_nothing() {
        assert!(merge(&[]).is_empty());
        assert!(merge(&[list(0, &[]), list(1, &[])]).is_empty());
    }

    #[test]
    fn single_lane_keeps_its_order() {
        let merged = merge(&[list(0, &["你好", "尼豪", "泥好"])]);
        assert_eq!(texts(&merged), ["你好", "尼豪", "泥好"]);
        assert_eq!(merged[1].sources, [Source { lane: 0, index: 1 }]);
    }

    #[test]
    fn same_text_and_length_is_merged_with_all_sources() {
        let merged = merge(&[list(0, &["甲", "乙"]), list(1, &["丙", "乙"])]);
        let b = merged.iter().find(|m| m.text == "乙").unwrap();
        assert_eq!(
            b.sources,
            [Source { lane: 0, index: 1 }, Source { lane: 1, index: 1 }]
        );
        assert_eq!(b.primary(), Source { lane: 0, index: 1 });
        // 三个不同的候选,不是四个。
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn consensus_beats_a_single_high_rank() {
        // 乙 在两个引擎里都排第 2;丙 只在引擎 1 排第 1(但引擎 0 是锚定引擎,首位是它的 甲)。
        let merged = merge(&[list(0, &["甲", "乙"]), list(1, &["丙", "乙"])]);
        assert_eq!(texts(&merged), ["甲", "乙", "丙"]);
    }

    #[test]
    fn ties_go_to_the_higher_priority_lane() {
        let merged = merge(&[list(0, &["甲", "乙"]), list(1, &["乙", "甲"])]);
        // 分数相同;甲 在优先级高的引擎里排第一。
        assert_eq!(texts(&merged), ["甲", "乙"]);
    }

    #[test]
    fn same_text_with_different_consumed_is_not_merged() {
        let mut a = list(0, &["你"]);
        a.consumed = vec![2];
        let mut b = list(1, &["你"]);
        b.consumed = vec![5];
        let merged = merge(&[a, b]);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().all(|m| m.sources.len() == 1));
    }

    #[test]
    fn duplicate_inside_one_lane_counts_once() {
        let merged = merge(&[list(0, &["甲", "乙", "甲"])]);
        assert_eq!(texts(&merged), ["甲", "乙"]);
        assert_eq!(merged[0].sources.len(), 1);
    }

    #[test]
    fn anchor_lane_top_stays_first_even_when_rrf_prefers_another() {
        // 乙 的分数最高(两个引擎的第 2 和第 1),但锚定引擎(0)的第一项是 甲。
        // 三个引擎里只有一个把 乙 排第一,不够多数。
        let merged = merge(&[
            list(0, &["甲", "乙"]),
            list(1, &["乙", "丙"]),
            list(2, &["丁", "戊"]),
        ]);
        assert_eq!(merged[0].text, "甲");
        assert_eq!(merged[1].text, "乙");
    }

    #[test]
    fn strict_majority_overrides_the_anchor() {
        let merged = merge(&[
            list(0, &["甲", "乙"]),
            list(1, &["乙", "甲"]),
            list(2, &["乙", "丙"]),
        ]);
        assert_eq!(merged[0].text, "乙");
        assert_eq!(merged[1].text, "甲");
    }

    #[test]
    fn two_lanes_never_override_the_anchor() {
        let merged = merge(&[list(0, &["甲", "乙"]), list(1, &["乙", "甲"])]);
        assert_eq!(merged[0].text, "甲");
    }

    #[test]
    fn exactly_half_is_not_a_majority() {
        let merged = merge(&[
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
        let merged = merge(&[list(0, &[]), list(1, &["乙", "甲"]), list(2, &["丙", "乙"])]);
        assert_eq!(merged[0].text, "乙");
    }

    #[test]
    fn weights_change_the_order_below_the_first_item() {
        let mut heavy = list(1, &["丙", "丁"]);
        heavy.weight = 5.0;
        let merged = merge(&[list(0, &["甲", "乙", "丁"]), heavy]);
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
        assert_eq!(merge(&lists), merge(&lists));
    }

    #[test]
    fn normalize_consumed_rules() {
        // 没有提供或长度不符:整段。
        assert_eq!(normalize_consumed(&[], 3, 4), [4, 4, 4]);
        assert_eq!(normalize_consumed(&[1, 2], 3, 4), [4, 4, 4]);
        // 0 和超出预编辑长度:整段;其余照用。
        assert_eq!(normalize_consumed(&[0, 2, 9], 3, 4), [4, 2, 4]);
    }
}
