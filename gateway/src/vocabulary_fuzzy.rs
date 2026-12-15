//! 热词的读音模糊匹配(决策 0036):识别结果里"读起来像热词、写出来不是"的片段,改成热词。
//!
//! 精确替换(决策 0008)只认词表里写明的误识别写法,引擎换一种错法就漏掉。这里不要求事先写明误识别写法:
//! 把热词和识别文字都转成无声调拼音,用 [`speech_phonetic`](crate::frontend::speech_phonetic) 已有的读音代价
//! (同音 0、口音混淆 0.4 / 0.7、不同 1)在文字上滑窗比较,代价够低就当作同一个词。
//!
//! 为了不把正常的话改坏,门槛很窄:
//! - 只比等长的窗口(不处理多字、少字)。窗口里不能有标点、英文、数字(没有拼音的字符会打断窗口)。
//! - 只处理至少 3 个字的热词(2 个字同音撞上普通词的概率太高,实测见决策 0036);总代价不超过 `0.2 × 字数`
//!   (3 个字最多一个近音,也就是最多一半的字是近音),并且每个字都是同音或近音,不允许有读音完全不同的字。
//! - 窗口已经是某个热词的原样时不动,也不与它重叠;同一个窗口有两个热词代价并列时有歧义,不改。
//! - 重叠的候选按代价小、长度长、位置靠前取,取了就不再取与它重叠的。
//!
//! 英文热词另有一条路:`DS Py`、`hagi-code` 这类"拆开写"的,去掉空格和连字符、不分大小写后与热词相同就改成热词。
//! 只处理由 ASCII 字母数字组成、长度至少 4 的热词,且至少拆成两个词(单词只差大小写由精确替换处理)。
//!
//! **多引擎共识保护**:同音撞词(`压缩文件` 和热词 `锁文件`)靠读音分不出,但多引擎时有现成的信号:这个窗口里的写法,
//! 如果在**过半数**的通道里都是一样的(含本路),就当作引擎们一致认为它是对的,不按读音改。只有各路写法不一、
//! 或只有少数路这么写时才允许改。没有别的通道的文字(单引擎、其余通道失败)时没有这个保护。代价:几路引擎犯同一个错时,
//! 这个错也被保护下来(`peers` 的写法一致就不动)。
//!
//! 纯函数,不碰网络和文件;识别文字只在内存里处理,不写日志。

use std::collections::{BTreeMap, BTreeSet};

use crate::frontend::speech_phonetic::{substitution_cost, Unit};

/// 英文热词去掉空格、连字符之后至少这么长才做拆开写的匹配(更短的太容易撞上普通词组)。
const MIN_ASCII_SKELETON: usize = 4;
/// 近似匹配最多允许的字母差(见 `edits_allowed`),只用来给拼接长度留余量。
const MAX_FUZZY_EDITS: usize = 2;
/// 近似匹配最多把相邻的几个词拼起来比(三个词的 `hag is code` 是正常的英文,不能当 `HagiCode`)。
const MAX_FUZZY_TOKENS: usize = 2;
const EPS: f32 = 1e-4;
/// 单个字的替换代价达到这个值就是读音完全不同(见 `speech_phonetic::kind_of`)。
const DISTINCT: f32 = 0.8;

/// 读音匹配的热词至少这么多字。2 个字的汉字词在普通文字里太容易"同音撞上"(用真实词表扫仓库文档,2 字同音规则
/// 把 `话交` 改成 `花椒`、`键只` 改成 `剑指`,见决策 0036),所以 2 个字的热词只走精确替换。
const MIN_PHONETIC_CHARS: usize = 3;

/// 近似匹配允许的编辑距离:骨架 5~7 个字母差 1,8 个以上差 2,更短的不近似。
fn edits_allowed(skeleton_len: usize) -> usize {
    match skeleton_len {
        0..=4 => 0,
        5..=7 => 1,
        _ => MAX_FUZZY_EDITS,
    }
}

/// 带内部大写字母或数字的英文热词(`HagiCode`、`SQLite`、`DSPy`、`Base64`):写法本身就不像普通单词,近似匹配撞词的风险小。
fn is_special(term: &str) -> bool {
    term.chars().skip(1).any(|c| c.is_ascii_uppercase()) || term.chars().any(|c| c.is_ascii_digit())
}

/// 编辑距离(插入、删除、替换、相邻互换各算 1)。
fn edit_distance(a: &[u8], b: &[u8]) -> usize {
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        d[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let sub = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + sub);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[a.len()][b.len()]
}

/// 窗口允许的总代价:每个字平均 0.2(3 个字最多一个近音,5 个字最多两个)。
fn budget(len: usize) -> f32 {
    0.2 * len as f32
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    chars: Vec<char>,
    units: Vec<Unit>,
}

/// 一处改写:`[start, end)` 是字符下标,`to` 是热词的写法,`cost` 是读音代价(拆开写的英文为 0)。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fix {
    pub start: usize,
    pub end: usize,
    pub to: String,
    pub cost: f32,
}

/// 从热词建出来的模糊匹配器。空的匹配器什么都不改。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Fuzzy {
    /// 全部是汉字、至少两个字的热词。
    phonetic: Vec<Target>,
    /// 英文热词:去掉分隔、转小写之后的骨架 → 热词写法。骨架重复且写法不同的丢弃。
    ascii: BTreeMap<String, String>,
    ascii_max: usize,
    /// 英文热词里"带内部大写或数字"的(`MkDocs`、`SQLite`、`NuGet`):允许骨架差 1~2 个字母的近似匹配。
    /// 全小写的普通词(`docker`、`cache`)不做近似,否则会撞上 `docket`、`cash` 这类真实单词。
    special: Vec<(String, String)>,
}

impl Fuzzy {
    /// `terms` 是术语的正确写法和热词(见 `Vocabulary::phrases`)。不适用的词(混写、单字、过短的英文)跳过。
    pub(crate) fn build(terms: &[String]) -> Self {
        let mut phonetic: Vec<Target> = Vec::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut ascii: BTreeMap<String, String> = BTreeMap::new();
        let mut ambiguous: BTreeSet<String> = BTreeSet::new();
        for term in terms {
            if !seen.insert(term.as_str()) {
                continue;
            }
            let chars: Vec<char> = term.chars().collect();
            let units: Vec<Unit> = chars.iter().map(|c| Unit::of(*c)).collect();
            if chars.len() >= MIN_PHONETIC_CHARS && units.iter().all(|u| u.syllable.is_some()) {
                phonetic.push(Target { chars, units });
            } else if chars.iter().all(char::is_ascii_alphanumeric)
                && chars.len() >= MIN_ASCII_SKELETON
            {
                let key = term.to_ascii_lowercase();
                match ascii.get(&key) {
                    Some(prev) if prev != term => {
                        ambiguous.insert(key);
                    }
                    Some(_) => {}
                    None => {
                        ascii.insert(key, term.clone());
                    }
                }
            }
        }
        for key in &ambiguous {
            ascii.remove(key);
        }
        let ascii_max = ascii.keys().map(String::len).max().unwrap_or(0) + MAX_FUZZY_EDITS;
        let special: Vec<(String, String)> = ascii
            .iter()
            .filter(|(key, to)| is_special(to) && edits_allowed(key.len()) > 0)
            .map(|(key, to)| (key.clone(), to.clone()))
            .collect();
        Self {
            phonetic,
            ascii,
            ascii_max,
            special,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.phonetic.is_empty() && self.ascii.is_empty()
    }

    /// 找出要改的地方,按位置从前往后,互不重叠。`peers` 是同一段语音其他通道的文字:窗口的写法在过半数的通道里一致就不改(共识保护)。
    pub(crate) fn find_with_peers(&self, text: &str, peers: &[&str]) -> Vec<Fix> {
        if self.is_empty() {
            return Vec::new();
        }
        let chars: Vec<char> = text.chars().collect();
        let units: Vec<Unit> = chars.iter().map(|c| Unit::of(*c)).collect();
        let mut protected: Vec<(usize, usize)> = Vec::new();
        let mut candidates: Vec<Fix> = Vec::new();
        self.phonetic_candidates(&chars, &units, &mut protected, &mut candidates);
        self.ascii_candidates(&chars, &mut protected, &mut candidates);
        if !peers.is_empty() {
            // 窗口的原文在过半数通道里一致:整窗受保护,也不让别的候选改它的一部分。
            let total = peers.len() + 1;
            for c in &candidates {
                let window: String = chars[c.start..c.end].iter().collect();
                let agree = 1 + peers.iter().filter(|peer| peer.contains(&window)).count();
                if agree * 2 > total {
                    protected.push((c.start, c.end));
                }
            }
        }
        candidates.retain(|c| !protected.iter().any(|&(s, e)| c.start < e && s < c.end));
        pick(candidates)
    }

    /// 改写并返回处数。
    pub(crate) fn apply(&self, text: &str) -> (String, usize) {
        self.apply_with_peers(text, &[])
    }

    /// 同 [`Fuzzy::apply`],带其他通道的文字做共识保护。
    pub(crate) fn apply_with_peers(&self, text: &str, peers: &[&str]) -> (String, usize) {
        let fixes = self.find_with_peers(text, peers);
        if fixes.is_empty() {
            return (text.to_string(), 0);
        }
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for fix in &fixes {
            out.extend(&chars[at..fix.start]);
            out.push_str(&fix.to);
            at = fix.end;
        }
        out.extend(&chars[at..]);
        (out, fixes.len())
    }

    fn phonetic_candidates(
        &self,
        chars: &[char],
        units: &[Unit],
        protected: &mut Vec<(usize, usize)>,
        out: &mut Vec<Fix>,
    ) {
        for target in &self.phonetic {
            let n = target.chars.len();
            if units.len() < n {
                continue;
            }
            for i in 0..=units.len() - n {
                let window = &units[i..i + n];
                if window.iter().any(|u| u.syllable.is_none()) {
                    continue;
                }
                if chars[i..i + n] == target.chars[..] {
                    protected.push((i, i + n)); // 已经是这个热词
                    continue;
                }
                let costs: Vec<f32> = window
                    .iter()
                    .zip(&target.units)
                    .map(|(a, b)| substitution_cost(a, b))
                    .collect();
                let cost: f32 = costs.iter().sum();
                // 每个字至少要是同音或近音;预算够大时也不允许有一个字读音完全不同(`豆包输入服务` 不能改成 `豆包输入法`)。
                if cost <= budget(n) + EPS && costs.iter().all(|c| *c < DISTINCT) {
                    out.push(Fix {
                        start: i,
                        end: i + n,
                        to: target.chars.iter().collect(),
                        cost,
                    });
                }
            }
        }
    }

    fn ascii_candidates(
        &self,
        chars: &[char],
        protected: &mut Vec<(usize, usize)>,
        out: &mut Vec<Fix>,
    ) {
        if self.ascii.is_empty() {
            return;
        }
        let mut tokens: Vec<(usize, usize)> = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            if chars[i].is_ascii_alphanumeric() {
                let start = i;
                while i < chars.len() && chars[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                tokens.push((start, i));
            } else {
                i += 1;
            }
        }
        for a in 0..tokens.len() {
            let mut joined = String::new();
            for b in a..tokens.len() {
                if b > a {
                    let gap_start = tokens[b - 1].1;
                    // 两个词之间只隔一个空格或连字符。
                    if tokens[b].0 != gap_start + 1 || !matches!(chars[gap_start], ' ' | '-') {
                        break;
                    }
                }
                joined.extend(
                    chars[tokens[b].0..tokens[b].1]
                        .iter()
                        .map(char::to_ascii_lowercase),
                );
                if joined.len() > self.ascii_max {
                    break;
                }
                let window: String = chars[tokens[a].0..tokens[b].1].iter().collect();
                let (start, end) = (tokens[a].0, tokens[b].1);
                // 精确骨架:拆开写(多个词)或只差大小写(单个词,只对 `HagiCode` 这类内部有大写或数字的热词;`Gateway`、`token` 这样的普通词不动)。
                if let Some(to) = self.ascii.get(&joined) {
                    if window == *to {
                        protected.push((start, end));
                    } else if b > a || is_special(to) {
                        out.push(Fix {
                            start,
                            end,
                            to: to.clone(),
                            cost: 0.0,
                        });
                    }
                    continue;
                }
                // 近似骨架:只对"特殊写法"的热词,首字母相同,编辑距离在允许范围内。
                if b - a < MAX_FUZZY_TOKENS {
                    for (key, to) in &self.special {
                        let allowed = edits_allowed(key.len());
                        if joined.len().abs_diff(key.len()) > allowed
                            || joined.as_bytes()[0] != key.as_bytes()[0]
                        {
                            continue;
                        }
                        let dist = edit_distance(joined.as_bytes(), key.as_bytes());
                        if dist > 0 && dist <= allowed {
                            out.push(Fix {
                                start,
                                end,
                                to: to.clone(),
                                cost: dist as f32,
                            });
                        }
                    }
                }
            }
        }
    }
}

/// 在候选里取互不重叠的:同一个窗口有两个热词并列最低代价时整窗丢弃;再按代价小、长度长、位置靠前贪心取。
fn pick(mut candidates: Vec<Fix>) -> Vec<Fix> {
    // 同一窗口:只留代价最低的;最低并列且写法不同就丢弃。
    candidates.sort_by(|a, b| {
        (a.start, a.end)
            .cmp(&(b.start, b.end))
            .then(a.cost.total_cmp(&b.cost))
    });
    let mut per_window: Vec<Fix> = Vec::new();
    let mut i = 0;
    while i < candidates.len() {
        let mut j = i;
        while j < candidates.len()
            && (candidates[j].start, candidates[j].end) == (candidates[i].start, candidates[i].end)
        {
            j += 1;
        }
        let best = &candidates[i];
        let tied = candidates[i + 1..j]
            .iter()
            .any(|c| (c.cost - best.cost).abs() < EPS && c.to != best.to);
        if !tied {
            per_window.push(best.clone());
        }
        i = j;
    }
    per_window.sort_by(|a, b| {
        a.cost
            .total_cmp(&b.cost)
            .then((b.end - b.start).cmp(&(a.end - a.start)))
            .then(a.start.cmp(&b.start))
    });
    let mut chosen: Vec<Fix> = Vec::new();
    for fix in per_window {
        if chosen
            .iter()
            .all(|c| fix.end <= c.start || c.end <= fix.start)
        {
            chosen.push(fix);
        }
    }
    chosen.sort_by_key(|f| f.start);
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fuzzy(terms: &[&str]) -> Fuzzy {
        Fuzzy::build(&terms.iter().map(|t| t.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn homophone_of_a_three_character_term_is_fixed() {
        let f = fuzzy(&["选择卡"]);
        assert_eq!(f.apply("出现选泽卡").0, "出现选择卡");
    }

    #[test]
    fn two_character_terms_are_not_phonetic_targets() {
        // 2 个字的热词连同音也不改:`话交` 不能变成 `花椒`(真实词表扫文档时撞出来的)。
        let f = fuzzy(&["花椒", "拼说"]);
        assert!(f.is_empty());
        assert_eq!(f.apply("两个会话交错输入").1, 0);
        assert_eq!(f.apply("我在用品说").1, 0);
    }

    #[test]
    fn near_sounds_are_accepted_from_three_characters_up() {
        let f = fuzzy(&["仓库清单"]);
        assert_eq!(f.apply("打开仓库亲单").0, "打开仓库清单"); // qin / qing
        let f = fuzzy(&["选择卡"]);
        assert_eq!(f.apply("出现选这卡").0, "出现选择卡"); // z / zh
    }

    #[test]
    fn two_near_substitutions_in_three_characters_are_too_many() {
        // 3 个字预算 0.6:一个近音(0.4)可以,两个(0.8)不行。xin→xing、ci→chi 各是一个近音。
        let f = fuzzy(&["新词表"]);
        assert_eq!(f.apply("星词表").1, 1);
        assert_eq!(f.apply("星尺表").1, 0);
        // 5 个字预算 1.0:shu→su、ru→lu、fa→ha 各 0.4,两个(0.8)可以,三个(1.2)不行。
        let g = fuzzy(&["台阶输入法"]);
        assert_eq!(g.apply("台阶苏路法").1, 1);
        assert_eq!(g.apply("台阶苏路哈").1, 0);
    }

    #[test]
    fn peers_that_agree_on_a_window_protect_it() {
        let f = fuzzy(&["锁文件"]);
        let text = "打开压缩文件";
        // 单引擎:没有保护,同音撞词被改。
        assert_eq!(f.apply(text).0, "打开压锁文件");
        // 另一路写得一样:2 路里 2 路一致,不改。
        assert_eq!(f.apply_with_peers(text, &["打开压缩文件"]).1, 0);
        // 另一路写成了热词:本路的窗口只有 1/2,允许改。
        assert_eq!(
            f.apply_with_peers(text, &["打开压锁文件"]).0,
            "打开压锁文件"
        );
        // 3 路:本路加一路一致(2/3 过半)受保护;只有本路这么写(1/3)不过半,可以改。
        assert_eq!(f.apply_with_peers(text, &["压缩文件", "别的话"]).1, 0);
        assert_eq!(f.apply_with_peers(text, &["别的话", "别的话"]).1, 1);
        // 恰好一半不算过半(4 路里 2 路一致)。
        assert_eq!(
            f.apply_with_peers(text, &["压缩文件", "别的话", "别的话"])
                .1,
            1
        );
    }

    #[test]
    fn peer_agreement_protects_english_windows_too() {
        let f = fuzzy(&["HagiCode"]);
        assert_eq!(f.apply("用 hagi code 写").0, "用 HagiCode 写");
        assert_eq!(
            f.apply_with_peers("用 hagi code 写", &["用 hagi code 写"])
                .1,
            0
        );
    }

    #[test]
    fn one_completely_different_character_is_never_allowed() {
        // 5 个字的预算是 1.0,但 `服`(fu)和 `法`(fa)读音不近,整窗不改。
        let f = fuzzy(&["豆包输入法"]);
        assert_eq!(f.apply("豆包输入服务").1, 0);
        assert_eq!(f.apply("豆包输入发").1, 1, "同音仍然改");
    }

    #[test]
    fn existing_exact_term_is_left_alone_and_protects_its_span() {
        let f = fuzzy(&["拼说输入法"]);
        assert_eq!(f.apply("拼说输入法").1, 0);
        // 精确出现的长词不被更短的热词的近似窗口改写。
        let g = fuzzy(&["万象方案", "象方向"]);
        assert_eq!(g.apply("万象方案").1, 0);
    }

    #[test]
    fn punctuation_and_latin_break_the_window() {
        let f = fuzzy(&["仓库清单"]);
        assert_eq!(f.apply("仓库,清单").1, 0);
        assert_eq!(f.apply("仓库a清单").1, 0);
    }

    #[test]
    fn ties_between_different_terms_are_ambiguous() {
        // 两个热词读音相同、写法不同:同一个窗口无法判断,不改。
        let f = fuzzy(&["实验室", "试验室"]);
        assert_eq!(f.apply("时验室").1, 0);
        // 窗口本身是其中一个时仍受保护。
        assert_eq!(f.apply("实验室").1, 0);
    }

    #[test]
    fn spaced_english_terms_are_joined() {
        let f = fuzzy(&["HagiCode", "DSPy"]);
        assert_eq!(f.apply("用 hagi code 写").0, "用 HagiCode 写");
        assert_eq!(f.apply("D S Py").0, "DSPy");
        assert_eq!(f.apply("hagi-code").0, "HagiCode");
        // 只差大小写:热词带大写时也改成热词的写法;两个空格不算拆开写。
        assert_eq!(f.apply("hagicode").0, "HagiCode");
        assert_eq!(f.apply("hagi  code").1, 0);
    }

    #[test]
    fn short_or_ambiguous_english_terms_are_ignored() {
        assert!(fuzzy(&["Go", "AI"]).is_empty());
        // 骨架相同、写法不同:丢弃。
        assert!(fuzzy(&["HagiCode", "Hagicode"]).is_empty());
    }

    #[test]
    fn mixed_terms_are_not_phonetic_targets() {
        assert!(fuzzy(&["拼说2", "DSPy助手", "三个字2"]).is_empty());
    }

    #[test]
    fn empty_fuzzy_changes_nothing() {
        let f = Fuzzy::default();
        assert_eq!(f.apply("任意 text"), ("任意 text".to_string(), 0));
    }

    // ------------------------------------------------------------------------------------------
    // 评测集:`gateway/testdata/vocab-eval.tsv`。合成的样例(不是真实引擎的输出),用来在改门槛或读音代价时
    // 看召回有没有掉、有没有改坏不该改的话。`cargo test -p pinshuo-gateway vocab_eval -- --nocapture` 打印指标。
    // ------------------------------------------------------------------------------------------

    const EVAL: &str = include_str!("../testdata/vocab-eval.tsv");

    #[derive(Default)]
    struct Tally {
        positives: usize,
        exact_hits: usize,
        fuzzy_hits: usize,
        wrong_fix: usize,
        negatives: usize,
        false_fix: usize,
        known_misses: usize,
        known_misses_now_fixed: usize,
        lane_cases: usize,
        lane_wrong: usize,
        /// 单路会被误改、有了其他通道的对照之后被保护下来的通道数。
        protected: usize,
    }

    fn run_eval() -> (Tally, Vec<String>) {
        let mut hot = String::new();
        let mut terms = String::new();
        for line in EVAL.lines() {
            if let Some(w) = line.strip_prefix("@hot\t") {
                hot.push_str(w);
                hot.push('\n');
            } else if let Some(t) = line.strip_prefix("@term\t") {
                terms.push_str(t);
                terms.push('\n');
            }
        }
        let vocab = crate::vocabulary::Vocabulary::from_texts(&terms, &hot);
        let mut tally = Tally::default();
        let mut problems = Vec::new();
        for line in EVAL.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            match cols.as_slice() {
                ["+", input, expected] => {
                    tally.positives += 1;
                    if vocab.correct(input, false).text == *expected {
                        tally.exact_hits += 1;
                    }
                    let got = vocab.correct(input, true).text;
                    if got == *expected {
                        tally.fuzzy_hits += 1;
                    } else if got != *input {
                        tally.wrong_fix += 1;
                        problems.push(format!("改错 {input} → {got}(期望 {expected})"));
                    } else {
                        problems.push(format!("漏改 {input}(期望 {expected})"));
                    }
                }
                ["=", input] => {
                    tally.negatives += 1;
                    let got = vocab.correct(input, true).text;
                    if got != *input {
                        tally.false_fix += 1;
                        problems.push(format!("误改 {input} → {got}"));
                    }
                }
                ["~", input, expected] => {
                    tally.known_misses += 1;
                    if vocab.correct(input, true).text == *expected {
                        tally.known_misses_now_fixed += 1;
                    }
                }
                ["M", lanes, expected] => {
                    let inputs: Vec<&str> = lanes.split("||").collect();
                    let wanted: Vec<&str> = expected.split("||").collect();
                    // 每路先做精确替换(与 `Gateway::correct_speech_exact` 一致),再带着其他路的文字做模糊匹配。
                    let texts: Vec<String> = inputs
                        .iter()
                        .map(|t| vocab.correct(t, false).text)
                        .collect();
                    for i in 0..texts.len() {
                        tally.lane_cases += 1;
                        let peers: Vec<&str> = texts
                            .iter()
                            .enumerate()
                            .filter(|(j, _)| *j != i)
                            .map(|(_, t)| t.as_str())
                            .collect();
                        let got = vocab.fuzzy_with_peers(&texts[i], &peers).text;
                        let alone = vocab.correct(inputs[i], true).text;
                        if got != wanted[i] {
                            tally.lane_wrong += 1;
                            problems.push(format!(
                                "共识 第 {} 路 {} → {got}(期望 {})",
                                i + 1,
                                inputs[i],
                                wanted[i]
                            ));
                        }
                        if alone != texts[i] && got == texts[i] {
                            tally.protected += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        (tally, problems)
    }

    #[test]
    fn vocab_eval() {
        let (t, problems) = run_eval();
        let pct = |a: usize, b: usize| {
            if b == 0 {
                0.0
            } else {
                a as f64 * 100.0 / b as f64
            }
        };
        println!(
            "词表评测:应改 {} 条,只靠精确替换改对 {}({:.0}%),加模糊匹配改对 {}({:.0}%),改错 {};\
             不该改 {} 条,误改 {};已知漏掉 {} 条,其中现在改对了 {};\
             多引擎共识 {} 路,不符 {},共识拦下的改动 {}",
            t.positives,
            t.exact_hits,
            pct(t.exact_hits, t.positives),
            t.fuzzy_hits,
            pct(t.fuzzy_hits, t.positives),
            t.wrong_fix,
            t.negatives,
            t.false_fix,
            t.known_misses,
            t.known_misses_now_fixed,
            t.lane_cases,
            t.lane_wrong,
            t.protected,
        );
        for p in &problems {
            println!("  {p}");
        }
        assert!(t.positives >= 20 && t.negatives >= 20, "评测集太小");
        assert_eq!(t.false_fix, 0, "不该改的话被改了:{problems:?}");
        assert_eq!(t.wrong_fix, 0, "改成了别的词:{problems:?}");
        assert!(
            pct(t.fuzzy_hits, t.positives) >= 90.0,
            "模糊匹配召回掉到 90% 以下:{problems:?}"
        );
        assert!(t.fuzzy_hits > t.exact_hits, "模糊匹配没有比精确替换多改对");
        assert_eq!(t.lane_wrong, 0, "多引擎共识的结果与期望不符:{problems:?}");
        assert!(
            t.protected >= 3,
            "共识保护应当拦下几处单路会误改的地方:{problems:?}"
        );
        assert_eq!(
            t.known_misses_now_fixed, 0,
            "已知漏掉的样例现在改对了,把它从 ~ 挪到 +"
        );
    }

    /// 压力测试(默认不跑):用真实词表扫一批中文文本,看模糊匹配会改哪些地方。普通文字里读音撞上热词的地方就是误改的候选。
    /// `PINSHUO_VOCAB_DIR=词表目录 PINSHUO_SCAN_DIR=文本目录 cargo test -p pinshuo-gateway vocab_scan -- --ignored --nocapture`
    /// 只扫 `.md`、`.txt`;会把命中的片段打印到终端(不写文件、不进日志)。
    #[test]
    fn camel_case_hotword_fixes_case_only_difference() {
        let f = fuzzy(&["HagiCode", "token"]);
        assert_eq!(f.apply("open hagicode now").0, "open HagiCode now");
        // 全小写的热词不改大小写:句首的 `Token` 本来就该大写。
        assert_eq!(f.apply("Token is here").0, "Token is here");
    }

    #[test]
    fn special_hotword_accepts_one_or_two_letter_edits() {
        let f = fuzzy(&["MkDocs", "NuGet", "PyTorch", "HashiCorp", "SQLite"]);
        assert_eq!(
            f.apply("build with MK dos today").0,
            "build with MkDocs today"
        );
        assert_eq!(
            f.apply("install no get packages").0,
            "install NuGet packages"
        );
        assert_eq!(f.apply("train in pytoch").0, "train in PyTorch");
        assert_eq!(f.apply("by hash crop").0, "by HashiCorp");
        // 差得太多不改。
        assert_eq!(f.apply("the sequel light db").0, "the sequel light db");
    }

    #[test]
    fn plain_lowercase_hotword_is_not_approximated() {
        let f = fuzzy(&["docker", "cache", "commit"]);
        assert_eq!(
            f.apply("the docket and the cash").0,
            "the docket and the cash"
        );
    }

    #[test]
    fn approximation_requires_the_same_first_letter() {
        let f = fuzzy(&["PyTorch"]);
        assert_eq!(f.apply("try xytorch").0, "try xytorch");
    }

    #[test]
    fn exact_special_hotword_is_left_alone() {
        let f = fuzzy(&["MkDocs"]);
        assert_eq!(f.apply("use MkDocs here").1, 0);
    }

    #[test]
    #[ignore]
    fn vocab_scan() {
        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if !matches!(
                        path.file_name().and_then(|n| n.to_str()),
                        Some("target" | ".git" | "node_modules")
                    ) {
                        collect(&path, out);
                    }
                } else if matches!(
                    path.extension().and_then(|e| e.to_str()),
                    Some("md" | "txt")
                ) {
                    out.push(path);
                }
            }
        }
        let (Ok(vocab_dir), Ok(scan_dir)) = (
            std::env::var("PINSHUO_VOCAB_DIR"),
            std::env::var("PINSHUO_SCAN_DIR"),
        ) else {
            println!("没设 PINSHUO_VOCAB_DIR / PINSHUO_SCAN_DIR");
            return;
        };
        let source =
            crate::vocabulary::VocabularySource::new(Some(std::path::PathBuf::from(vocab_dir)));
        let (vocab, _) = source.current();
        let mut files = Vec::new();
        collect(std::path::Path::new(&scan_dir), &mut files);
        let (mut lines, mut fixed_lines) = (0usize, 0usize);
        for file in files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            for line in text
                .lines()
                .filter(|l| l.chars().any(|c| c as u32 > 0x4e00))
            {
                lines += 1;
                let before = vocab.correct(line, false).text;
                let after = vocab.correct(line, true).text;
                if before != after {
                    fixed_lines += 1;
                    println!("{} :: {before}\n  → {after}", file.display());
                }
            }
        }
        println!("扫描 {lines} 行含汉字的文字,模糊匹配改了 {fixed_lines} 行");
    }
}
