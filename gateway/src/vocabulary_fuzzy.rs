//! Pronunciation fuzzy matching for hotwords (decision 0036): fragments of the recognition result that "sound like a hotword but are not written as one" are changed into the hotword.
//!
//! Exact replacement (decision 0008) only recognizes misrecognized spellings written down in the vocabulary; if the engine makes a different mistake, it is missed. Here, misrecognized spellings do not need to be written in advance:
//! hotwords and recognized text are both converted to toneless pinyin, and the reading cost already in [`speech_phonetic`](crate::frontend::speech_phonetic)
//! (same sound 0, accent confusion 0.4 / 0.7, different 1) is compared with a sliding window over the text; if the cost is low enough, they are treated as the same word.
//!
//! To avoid corrupting normal speech, the threshold is narrow:
//! - Only windows of equal length are compared (no handling of added or missing characters). A window cannot contain punctuation, English or digits (characters without pinyin break the window).
//! - Only hotwords of at least 3 characters are handled (two-character words collide with ordinary words by sound too often; measured in decision 0036); the total cost must not exceed `0.2 × character count`
//!   (3 characters allow at most one near-sound, i.e. at most half the characters are near-sounds), and every character must be the same sound or a near-sound; no character with a completely different reading is allowed.
//! - If a window is already a hotword exactly, it is left alone and does not overlap it; if two hotwords tie on cost for the same window, it is ambiguous and not changed.
//! - Overlapping candidates are taken by lower cost, longer length, and earlier position; once one is taken, candidates overlapping it are not taken.
//!
//! English hotwords have another path: "split" spellings such as `DS Py` and `hagi-code`, which equal the hotword after removing spaces and hyphens and ignoring case, are changed into the hotword.
//! Only hotwords made of ASCII letters and digits with length at least 4 are handled, and they must split into at least two words (words differing only in case are handled by exact replacement).
//!
//! **Multi-engine consensus protection**: same-sound collisions (`压缩文件` vs hotword `锁文件`) cannot be separated by pronunciation, but with multiple engines there is a ready signal: if the spelling in this window
//! is the same in **a majority** of the channels (including this one), it is treated as the engines agreeing it is right and is not changed by pronunciation. Only when the paths write it differently,
//! or only a minority of paths write it this way, is a change allowed. Without text from other channels (single engine, other channels failed) there is no protection. Cost: when several engines make the same mistake,
//! that mistake is also protected (if the `peers` spellings agree, it is not changed).
//!
//! Pure functions, no network or files; recognized text is only processed in memory and not logged.

use std::collections::{BTreeMap, BTreeSet};

use crate::frontend::speech_phonetic::{substitution_cost, Unit};

/// English hotwords must be at least this long, after removing spaces and hyphens, before "split" matching is done (shorter ones collide too easily with common phrases).
const MIN_ASCII_SKELETON: usize = 4;
/// The largest letter difference allowed for approximate matching (see `edits_allowed`); used only to leave margin for the concatenated length.
const MAX_FUZZY_EDITS: usize = 2;
/// The most adjacent words approximate matching may join together (three words such as `hag is code` are normal English and must not count as `HagiCode`).
const MAX_FUZZY_TOKENS: usize = 2;
const EPS: f32 = 1e-4;
/// A single character's replacement cost reaching this value means the readings are completely different (see `speech_phonetic::kind_of`).
const DISTINCT: f32 = 0.8;

/// Pronunciation-matched hotwords must have at least this many characters. Two-character Chinese words collide with same-sound text too easily in ordinary text (scanning the repo docs with a real vocabulary, the two-character same-sound rule
/// turned `话交` into `花椒` and `键只` into `剑指`, see decision 0036), so two-character hotwords only go through exact replacement.
const MIN_PHONETIC_CHARS: usize = 3;

/// Edit distance allowed for approximate matching: a skeleton of 5 to 7 letters differs by 1, 8 or more by 2; shorter ones are not approximated.
fn edits_allowed(skeleton_len: usize) -> usize {
    match skeleton_len {
        0..=4 => 0,
        5..=7 => 1,
        _ => MAX_FUZZY_EDITS,
    }
}

/// English hotwords with internal capitals or digits (`HagiCode`, `SQLite`, `DSPy`, `Base64`): the spelling itself does not look like an ordinary word, so approximate matches collide less.
fn is_special(term: &str) -> bool {
    term.chars().skip(1).any(|c| c.is_ascii_uppercase()) || term.chars().any(|c| c.is_ascii_digit())
}

/// Edit distance (insertion, deletion, substitution, adjacent swap each count 1).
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

/// Total cost allowed for a window: on average 0.2 per character (3 characters: at most one near-sound; 5 characters: at most two).
fn budget(len: usize) -> f32 {
    0.2 * len as f32
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    chars: Vec<char>,
    units: Vec<Unit>,
}

/// One rewrite: `[start, end)` are character indices, `to` is the hotword's spelling, `cost` is the reading cost (0 for split English).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fix {
    pub start: usize,
    pub end: usize,
    pub to: String,
    pub cost: f32,
}

/// Fuzzy matcher built from hotwords. An empty matcher changes nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Fuzzy {
    /// Hotwords made entirely of Chinese characters, at least two characters.
    phonetic: Vec<Target>,
    /// English hotwords: skeleton after removing separators and lowercasing -> hotword spelling. Skeletons that repeat with a different spelling are dropped.
    ascii: BTreeMap<String, String>,
    ascii_max: usize,
    /// English hotwords with internal uppercase or digits (`MkDocs`, `SQLite`, `NuGet`): approximate matches allowed with a skeleton difference of 1 to 2 letters.
    /// All-lowercase ordinary words (`docker`, `cache`) get no approximation, otherwise they would collide with real words like `docket` and `cash`.
    special: Vec<(String, String)>,
}

impl Fuzzy {
    /// `terms` are the correct spellings of terms and hotwords (see `Vocabulary::phrases`). Unsuitable words (mixed, single characters, too-short English) are skipped.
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

    /// Finds the places to change, front to back by position, non-overlapping. `peers` is the text of other channels for the same segment: if the window's spelling agrees in a majority of channels, it is not changed (consensus protection).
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
            // The window's original text agrees in a majority of channels: the whole window is protected, and no other candidate may change part of it.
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

    /// Rewrites and returns the count.
    pub(crate) fn apply(&self, text: &str) -> (String, usize) {
        self.apply_with_peers(text, &[])
    }

    /// Same as [`Fuzzy::apply`], with consensus protection from other channels' text.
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
                    protected.push((i, i + n)); // already this hotword
                    continue;
                }
                let costs: Vec<f32> = window
                    .iter()
                    .zip(&target.units)
                    .map(|(a, b)| substitution_cost(a, b))
                    .collect();
                let cost: f32 = costs.iter().sum();
                // Each character must be the same sound or a near-sound; when the budget is large, also do not allow a character with a completely different reading (`豆包输入服务` must not change into `豆包输入法`).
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
                    // Only one space or hyphen between two words.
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
                // Exact skeleton: split (multiple words) or only differs in case (single word, only for hotwords with internal capitals or digits such as `HagiCode`; ordinary words such as `Gateway` and `token` are not changed).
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
                // Approximate skeleton: only for "special spelling" hotwords, same first letter, edit distance within the allowed range.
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

/// From the candidates, takes the non-overlapping ones: when two hotwords tie for the lowest cost on the same window, the whole window is dropped; then greedily takes by lower cost, longer length, earlier position.
fn pick(mut candidates: Vec<Fix>) -> Vec<Fix> {
    // Same window: keep only the lowest cost; if the lowest cost ties and the spellings differ, drop it.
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
        // Two-character hotwords are not changed even with the same sound: `话交` must not become `花椒` (found when scanning docs with the real vocabulary).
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
        // 3-character budget 0.6: one near-sound (0.4) is fine, two (0.8) are not. xin->xing and ci->chi are each one near-sound.
        let f = fuzzy(&["新词表"]);
        assert_eq!(f.apply("星词表").1, 1);
        assert_eq!(f.apply("星尺表").1, 0);
        // 5-character budget 1.0: shu->su, ru->lu, fa->ha are 0.4 each; two (0.8) are fine, three (1.2) are not.
        let g = fuzzy(&["台阶输入法"]);
        assert_eq!(g.apply("台阶苏路法").1, 1);
        assert_eq!(g.apply("台阶苏路哈").1, 0);
    }

    #[test]
    fn peers_that_agree_on_a_window_protect_it() {
        let f = fuzzy(&["锁文件"]);
        let text = "打开压缩文件";
        // Single engine: no protection, the same-sound collision gets changed.
        assert_eq!(f.apply(text).0, "打开压锁文件");
        // Another path writes it the same way: 2 of 2 paths agree, not changed.
        assert_eq!(f.apply_with_peers(text, &["打开压缩文件"]).1, 0);
        // Another path wrote the hotword: this path's window is only 1/2, change allowed.
        assert_eq!(
            f.apply_with_peers(text, &["打开压锁文件"]).0,
            "打开压锁文件"
        );
        // 3 paths: this path plus one agreeing path (2/3, a majority) is protected; only this path writing it (1/3, not a majority) may change.
        assert_eq!(f.apply_with_peers(text, &["压缩文件", "别的话"]).1, 0);
        assert_eq!(f.apply_with_peers(text, &["别的话", "别的话"]).1, 1);
        // Exactly half is not a majority (2 of 4 paths agree).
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
        // 5-character budget is 1.0, but `服` (fu) and `法` (fa) do not sound alike, so the whole window is not changed.
        let f = fuzzy(&["豆包输入法"]);
        assert_eq!(f.apply("豆包输入服务").1, 0);
        assert_eq!(f.apply("豆包输入发").1, 1, "same sound is still changed");
    }

    #[test]
    fn existing_exact_term_is_left_alone_and_protects_its_span() {
        let f = fuzzy(&["拼说输入法"]);
        assert_eq!(f.apply("拼说输入法").1, 0);
        // A long word that appears exactly is not rewritten by a shorter hotword's approximate window.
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
        // Two hotwords with the same reading but different spellings: the same window cannot be judged, not changed.
        let f = fuzzy(&["实验室", "试验室"]);
        assert_eq!(f.apply("时验室").1, 0);
        // Still protected when the window itself is one of them.
        assert_eq!(f.apply("实验室").1, 0);
    }

    #[test]
    fn spaced_english_terms_are_joined() {
        let f = fuzzy(&["HagiCode", "DSPy"]);
        assert_eq!(f.apply("用 hagi code 写").0, "用 HagiCode 写");
        assert_eq!(f.apply("D S Py").0, "DSPy");
        assert_eq!(f.apply("hagi-code").0, "HagiCode");
        // Differs only in case: when the hotword has capitals it is also changed to the hotword spelling; two spaces do not count as split.
        assert_eq!(f.apply("hagicode").0, "HagiCode");
        assert_eq!(f.apply("hagi  code").1, 0);
    }

    #[test]
    fn short_or_ambiguous_english_terms_are_ignored() {
        assert!(fuzzy(&["Go", "AI"]).is_empty());
        // Same skeleton, different spelling: dropped.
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
    // Evaluation set: `gateway/testdata/vocab-eval.tsv`. Synthetic samples (not real engine output), used when changing thresholds or reading costs to
    // check whether recall dropped and whether text that should not change was changed. `cargo test -p pinshuo-gateway vocab_eval -- --nocapture` prints the metrics.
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
        /// Number of paths that a single path would falsely change but that are protected once other channels are compared.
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
                        problems.push(format!("wrong fix {input} -> {got} (expected {expected})"));
                    } else {
                        problems.push(format!("missed fix {input} (expected {expected})"));
                    }
                }
                ["=", input] => {
                    tally.negatives += 1;
                    let got = vocab.correct(input, true).text;
                    if got != *input {
                        tally.false_fix += 1;
                        problems.push(format!("false fix {input} -> {got}"));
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
                    // Each path first does exact replacement (consistent with `Gateway::correct_speech_exact`), then does fuzzy matching with the other paths' text.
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
                                "consensus path {} {} -> {got} (expected {})",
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
            "vocabulary eval: should fix {} items, exact replacement alone fixes {} ({:.0}%), with fuzzy matching {} ({:.0}%), wrong fixes {};\
             should not fix {} items, false fixes {}; known misses {} items, of which now fixed {};\
             multi-engine consensus {} paths, mismatches {}, edits blocked by consensus {}",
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
        assert!(t.positives >= 20 && t.negatives >= 20, "evaluation set too small");
        assert_eq!(t.false_fix, 0, "text that should not change was changed: {problems:?}");
        assert_eq!(t.wrong_fix, 0, "changed into a different word: {problems:?}");
        assert!(
            pct(t.fuzzy_hits, t.positives) >= 90.0,
            "fuzzy-match recall dropped below 90%: {problems:?}"
        );
        assert!(t.fuzzy_hits > t.exact_hits, "fuzzy matching did not fix more than exact replacement");
        assert_eq!(t.lane_wrong, 0, "multi-engine consensus result does not match expectations: {problems:?}");
        assert!(
            t.protected >= 3,
            "consensus protection should block some places that a single path would falsely change: {problems:?}"
        );
        assert_eq!(
            t.known_misses_now_fixed, 0,
            "a known-miss sample is now fixed; move it from ~ to +"
        );
    }

    /// Stress test (not run by default): scans a batch of Chinese text with the real vocabulary to see where fuzzy matching would change things. Places where pronunciation collides with a hotword in ordinary text are candidates for false changes.
    /// `PINSHUO_VOCAB_DIR=<vocab dir> PINSHUO_SCAN_DIR=<text dir> cargo test -p pinshuo-gateway vocab_scan -- --ignored --nocapture`
    /// Scans only `.md` and `.txt`; prints the matched fragments to the terminal (no file written, not logged).
    #[test]
    fn camel_case_hotword_fixes_case_only_difference() {
        let f = fuzzy(&["HagiCode", "token"]);
        assert_eq!(f.apply("open hagicode now").0, "open HagiCode now");
        // Lowercase hotwords do not change case: a sentence-initial `Token` should be capitalized anyway.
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
        // Too different, not changed.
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
            println!("PINSHUO_VOCAB_DIR / PINSHUO_SCAN_DIR is not set");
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
        println!("scanned {lines} lines of text containing Chinese; fuzzy matching changed {fixed_lines} lines");
    }
}
