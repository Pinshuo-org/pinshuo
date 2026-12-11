//! 多引擎语音的多序列对齐、槽位投票和不确定度(纯函数,不碰网络和会话;决策 0032)。
//!
//! 做法是 ROVER / 混淆网络(confusion network)那一套,按字比较、按读音算代价:
//! 1. 每一路文字先归一(同 `speech_merge::normalize`),再拆成"字 + 无声调拼音"的单位(`speech_phonetic`)。
//! 2. 渐进式对齐:先选"与其他各路最像"的一路做起点,其余各路按与它相似的程度由近到远,逐路对齐到已有的剖面
//!    (profile,每一列是各路在这一位置的字,或空缺)。代价:同音 0,近音 0.4 / 0.7,不同 1,空缺 1。
//!    五路各约 50 字时,动态规划一共约 10⁴ 格。不再依赖某一路做锚,所以非锚点的几路之间的差异也落在同一列。
//! 3. 各路在某一列上字都一样的叫"一致"。连续的不一致列合成一个槽位(slot)。槽位里每一路给出一个候选(它在这一段里
//!    的文字,可以是空,即这一路漏了这一段)。
//! 4. 槽位投票:每个候选的票权是说它的引擎的权重之和(权重来自选中率历史,没有历史时全是 1)。读音相同的几种写法,
//!    只有某种写法严格领先时才并进它;平票不并(北京/背景 这类要让人看到)。
//! 5. 槽位的不确定度是候选分布的香农熵(比特)。领先者占六成以上并严格多于第二名的槽位算"有把握",由系统定下;
//!    其余的槽位交给人。倒计时按未定槽位的熵之和浮动,而不是按差异字数。
//! 6. 综合结果:取与各槽位赢家最一致的那一路为底稿,把它没赢的槽位换成赢家的原文。它可能是没有任何一路说过的句子,
//!    所以只作为额外的候选或评测指标,不替代各路原文。
//!
//! 识别文字只在内存里处理,不写日志。

use pinshuo_proto::client as pb;

use super::speech_merge::normalize_char;
use super::speech_phonetic::{self, kind_of, substitution_cost, Kind, Unit};

/// 一路的输入。
#[derive(Debug, Clone, Copy)]
pub(crate) struct LaneText<'a> {
    pub text: &'a str,
    /// 票权:一个引擎的可靠度(见 [`weights_from_record`]);没有历史时是 1。
    pub weight: f64,
}

/// 空缺(插入、删除)的代价。比"完全不同"(1.0)不低,所以同样长度的两段不会靠空缺绕开替换。
const GAP: f32 = 1.0;
/// 领先者占比至少这么多、并且严格多于第二名,槽位才算有把握(和决策 0027 的"多数一致"同一个门槛)。
pub(crate) const CONFIDENT_SHARE: f64 = 0.6;
/// 参与对齐的每一路最多这么多个字;超过的整体不对齐(与 `speech_merge::diff` 的上限同量级)。
const MAX_UNITS: usize = 600;

/// 一路里的一个字:比较单位,以及它在这一路原文(字符下标)里的位置。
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

/// 剖面的一列:每一路在这一位置的字(在该路单位序列里的下标),没有则空缺。
type Column = Vec<Option<usize>>;

/// 把一路对齐进剖面,返回新剖面和总代价。
fn align_into(
    profile: &[Column],
    units: &[Vec<LaneUnit>],
    lane: usize,
    lanes_in_profile: &[usize],
) -> (Vec<Column>, f32) {
    let seq = &units[lane];
    let (rows, cols) = (profile.len(), seq.len());
    // 列与字的替换代价:列里各路的字与它的代价取平均。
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
    // 回溯:相同代价时优先对角线(替换),让长度相同的两段按位置对上。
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

/// 一个候选:一种文字,以及说它的各路。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate {
    /// 原文(带标点),取说它的几路里权重最大的那一路的写法;空串表示这些路漏了这一段。
    pub text: String,
    /// 说它的路(按输入顺序的下标)。
    pub lanes: Vec<usize>,
    pub weight: f64,
    /// 占这个槽位全部票权的比例。
    pub share: f64,
    /// 与领先候选的读音关系(领先者自己是 `Homophone`)。
    pub kind: Kind,
}

/// 一个槽位:连续的几列不一致。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Slot {
    /// 列范围 [start, end)。
    pub columns: (usize, usize),
    /// 按票权从高到低,票权相同按输入顺序。
    pub candidates: Vec<Candidate>,
    /// 候选分布的熵(比特)。
    pub entropy: f64,
    /// 各路在这一段的原文字符区间(插入点时为空区间);综合结果用。
    ranges: Vec<(usize, usize)>,
}

impl Slot {
    /// 领先者占六成以上并严格多于第二名:系统可以直接定下。
    pub fn confident(&self) -> bool {
        match (self.candidates.first(), self.candidates.get(1)) {
            (Some(top), Some(second)) => top.share >= CONFIDENT_SHARE && top.weight > second.weight,
            (Some(_), None) => true,
            _ => false,
        }
    }
}

/// 对齐的结果。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Alignment {
    pub lane_count: usize,
    pub columns: usize,
    pub slots: Vec<Slot>,
    /// 每一路的原文(字符序列),综合结果用。
    raws: Vec<Vec<char>>,
    weights: Vec<f64>,
}

impl Alignment {
    /// 还要人来定的槽位,按熵从高到低。
    pub fn open_slots(&self) -> Vec<&Slot> {
        let mut open: Vec<&Slot> = self.slots.iter().filter(|slot| !slot.confident()).collect();
        open.sort_by(|a, b| b.entropy.partial_cmp(&a.entropy).unwrap_or(std::cmp::Ordering::Equal));
        open
    }

    /// 要人来定的不确定度(比特):未定槽位的熵之和。
    pub fn uncertainty_bits(&self) -> f64 {
        self.slots.iter().filter(|slot| !slot.confident()).map(|slot| slot.entropy).sum()
    }

    /// 综合结果:各槽位取赢家,没有任何不一致时返回 None(各路本来就相同)。
    pub fn composite(&self) -> Option<String> {
        if self.slots.is_empty() || self.raws.is_empty() {
            return None;
        }
        // 底稿:赢下槽位最多的那一路;一样多取权重大的,再一样取靠前的。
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

/// 一个候选字符串(归一后)与另一个的差异类别:同长时取逐位代价的最大值,不同长算"读音不同"。
fn kind_between(a: &[LaneUnit], b: &[LaneUnit]) -> Kind {
    if a.len() != b.len() {
        return Kind::Distinct;
    }
    let worst = a.iter().zip(b).map(|(x, y)| substitution_cost(&x.unit, &y.unit)).fold(0.0f32, f32::max);
    kind_of(worst)
}

/// 把各路对齐、分槽位、投票。少于两路有文字时没有槽位。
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

    // 起点:与其他各路总代价最小的一路。顺序:与起点由近到远。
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

    // 一致列:所有有文字的路都有字,并且是同一个字。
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
    // 每一路在这一段的字,以及它在原文里的区间。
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
                // 这一路漏了这一段:插入点取它前一个字的末尾(没有前一个字就是开头)。
                let before = profile[..start].iter().rev().find_map(|column| column[l]).map(|k| units[l][k].end).unwrap_or(0);
                (before, before)
            }
        };
    }
    // 第一步:写法完全相同的路并成一个候选。
    struct Group {
        key: String,
        sound: String,
        lanes: Vec<usize>,
        weight: f64,
        /// 代表这一种写法的那一路(写法相同的几路里权重最大、同重取靠前的);读音归并之后仍是领先写法的那一路。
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
    // 第二步:读音相同的几种写法,只有一种严格领先时才并进它。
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

/// 倒计时时长:未定槽位的不确定度(比特)。1 比特(两个等票的候选)是 3 秒,往后每多 1 比特加 1.4 秒,封顶 10 秒。
/// 和 `speech_merge::wait_for` 同一条曲线,只是把"不同字数的对数"换成了"熵"。
pub(crate) fn wait_for_bits(bits: f64) -> std::time::Duration {
    let seconds = (3.0 + 1.4 * (bits - 1.0).max(0.0)).min(10.0);
    std::time::Duration::from_millis((seconds * 1000.0).round() as u64)
}

/// 各引擎的票权:选中率历史(`speech_history`)里的"被选中次数 / 出现次数",加上先验平滑,映射到 0.5..1.5。
/// 没有历史(`record` 为空,或某个引擎没有记录)时是 1.0,所以刚装好时所有引擎等权。
/// 平滑:先验相当于 10 次、一半被选中,所以样本很少时权重几乎不动,不会因为一两次选择就偏向某个引擎。
pub(crate) fn weights_from_record(order: &[String], record: &[pb::EngineRecord]) -> Vec<f64> {
    order
        .iter()
        .map(|id| {
            record
                .iter()
                .find(|r| &r.engine_id == id && r.picks > 0)
                .map(|r| 0.5 + (r.won as f64 + 5.0) / (r.picks as f64 + 10.0))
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
        assert!(slot.entropy < 0.8, "熵 {}", slot.entropy);
        assert_eq!(a.uncertainty_bits(), 0.0, "有把握的槽位不算要人定的");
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
        assert!(slot.confident(), "三分之二占六成以上并严格领先");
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
        // 五路:两处不同,分在不同的几路里。不论哪一路做起点,两个槽位都应各只有一个。
        let a = align(&lanes(&["今天天空很好我想去北京", "今天天气很好我想出北京", "今天天气很好我想去北京", "今天天气很坏我想去北京", "今天天气很好我想去北京"]));
        assert_eq!(a.slots.len(), 3, "{:?}", a.slots);
        assert!(a.slots.iter().all(Slot::confident));
        let winners: Vec<&str> = a.slots.iter().map(|s| s.candidates[0].text.as_str()).collect();
        assert_eq!(winners, ["气", "好", "去"]);
    }

    #[test]
    fn homophones_fold_only_when_one_spelling_leads() {
        // 三比一:同音的"再"并进"在"(票权 3 对 1 严格领先),只剩一个候选,槽位算有把握。
        let a = align(&lanes(&["我在这里", "我再这里", "我再这里", "我再这里"]));
        assert_eq!(a.slots.len(), 1);
        assert_eq!(a.slots[0].candidates.len(), 1);
        assert_eq!(a.slots[0].candidates[0].text, "再");
        // 平票不并。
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
        // 每一路各错一处,没有任何一路是对的;综合结果取各槽位的赢家。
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
        // 宽松的上限,只防退化成秒级;真实耗时用 `tools/pinshuo-latency` 量。
        assert!(took < std::time::Duration::from_millis(250), "{took:?}");
    }

    #[test]
    fn weights_start_equal_and_move_slowly_with_history() {
        let order: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(weights_from_record(&order, &[]), [1.0, 1.0, 1.0]);
        let record = vec![
            pb::EngineRecord { engine_id: "a".into(), picks: 2, won: 2 },
            pb::EngineRecord { engine_id: "b".into(), picks: 200, won: 40 },
            pb::EngineRecord { engine_id: "c".into(), picks: 0, won: 0 },
        ];
        let w = weights_from_record(&order, &record);
        assert!(w[0] > 1.0 && w[0] < 1.2, "样本少,权重几乎不动:{}", w[0]);
        assert!(w[1] < 0.8, "常年不被选:{}", w[1]);
        assert_eq!(w[2], 1.0, "没有记录");
    }

    #[test]
    fn a_lane_with_no_words_does_not_take_part() {
        let a = align(&lanes(&["今天天空很好", ",。", "今天天气很好"]));
        assert_eq!(a.slots.len(), 1);
        assert_eq!(a.slots[0].candidates.len(), 2);
    }
}
