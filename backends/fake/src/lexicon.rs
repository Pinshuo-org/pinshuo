//! Built-in small lexicon. Fixed, used for deterministic pinyin tests.
//!
//! Candidate rules:
//! - When the whole composition exactly equals an entry, that entry's candidates come first, and each candidate consumes the whole pinyin.
//! - Then the entry for the longest true prefix is appended (only the longest one), and each candidate consumes only that prefix.
//!   After a partial commit, the remaining pinyin stays in the preedit and candidates are regenerated.

/// A candidate: its text, and the number of bytes consumed from the start of the composition on commit (pinyin is all ASCII, so bytes are characters).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub text: String,
    pub consumed: usize,
}

/// Custom entries for tests: (pinyin, candidate text list). For the same pinyin, the entry replaces the built-in one,
/// so several fake backends can give different candidates for the same pinyin (tests for aggregating multiple pinyin backends, decision 0009).
pub type Extra = (String, Vec<String>);

/// (pinyin, candidate text). "shi" has 14 candidates, for testing paging at 5 per page.
const ENTRIES: &[(&str, &[&str])] = &[
    ("ni", &["你", "尼", "泥", "呢", "拟", "逆", "倪", "腻", "匿", "溺", "妮", "昵", "霓", "怩"]),
    ("hao", &["好", "号", "豪", "毫", "浩", "郝", "耗", "嚎", "壕", "皓"]),
    ("nihao", &["你好", "尼豪"]),
    ("shi", &["是", "十", "时", "事", "市", "实", "室", "视", "试", "世", "势", "释", "使", "施"]),
    ("zhongguo", &["中国", "中过", "种过"]),
    ("shuru", &["输入", "书入", "舒入"]),
    ("shurufa", &["输入法", "书入法"]),
    ("pinyin", &["拼音", "频音"]),
    ("wo", &["我", "窝", "握", "沃", "卧"]),
    ("tian", &["天", "田", "甜", "填"]),
    ("tianqi", &["天气", "天奇"]),
    ("qi", &["气", "其", "起", "七"]),
    ("bu", &["不", "步", "布", "部"]),
    ("cuo", &["错", "措", "挫"]),
    ("bucuo", &["不错", "布错"]),
];

/// Splits a pinyin string into syllables (used by `apostrophe_preedit`): from left to right, take the longest built-in entry of at most 4 letters each time;
/// if none matches, the rest counts as one piece (a half-typed syllable is not split into single letters).
pub fn syllables(buffer: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < buffer.len() {
        let rest = &buffer[at..];
        let len = (1..=rest.len().min(4))
            .rev()
            .find(|&n| rest.is_char_boundary(n) && lookup(&rest[..n]).is_some())
            .unwrap_or(rest.len());
        out.push(&rest[..len]);
        at += len;
    }
    out
}

/// Looks up the entry for an exact pinyin string.
pub fn lookup(key: &str) -> Option<&'static [&'static str]> {
    ENTRIES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, texts)| *texts)
}

/// Checks custom entries first, then the built-in lexicon.
fn lookup_with(key: &str, extra: &[Extra]) -> Option<Vec<String>> {
    if let Some((_, texts)) = extra.iter().find(|(k, _)| k == key) {
        return Some(texts.clone());
    }
    lookup(key).map(|texts| texts.iter().map(|t| t.to_string()).collect())
}

/// Builds the candidate list from the current composition (by the rules above). No candidates when the composition is empty.
pub fn candidates_for(buffer: &str) -> Vec<Candidate> {
    candidates_with(buffer, &[])
}

/// Same as [`candidates_for`], but also takes custom entries (see [`Extra`]).
pub fn candidates_with(buffer: &str, extra: &[Extra]) -> Vec<Candidate> {
    let mut out = Vec::new();
    if buffer.is_empty() {
        return out;
    }
    if let Some(texts) = lookup_with(buffer, extra) {
        out.extend(texts.into_iter().map(|text| Candidate {
            text,
            consumed: buffer.len(),
        }));
    }
    // Longest true prefix: search from longest to shortest for the first prefix that has an entry.
    for end in (1..buffer.len()).rev() {
        if !buffer.is_char_boundary(end) {
            continue;
        }
        if let Some(texts) = lookup_with(&buffer[..end], extra) {
            out.extend(texts.into_iter().map(|text| Candidate {
                text,
                consumed: end,
            }));
            break;
        }
    }
    out
}
