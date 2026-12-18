//! Word and character comparison for the proofreading animation: when speech ends, compare the draft with the final text and tell the UI which characters were changed.
//! Ported from `verify_segments()` in Taijie IME's `scripts/taijie-voice-hud`:
//! English is compared by whole word, Chinese character by character (when Taijie has jieba installed it compares Chinese by word; this code does not depend on a tokenizer and compares per character);
//! a single identical character between two changes is treated as noise and merged into the change; when the two texts have almost nothing in common, it counts as a whole-segment replacement.
//! Pure logic, no Qt dependency. The text stays in memory and is not written to logs.

use serde_json::{json, Value};

/// One comparison result: unchanged, or changed (the part in the draft and the part in the final text; either side may be empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub same: bool,
    pub draft: String,
    pub fin: String,
}

/// If the draft and final text together exceed this many characters, skip per-character comparison (whole-segment replacement) so the quadratic comparison does not slow the UI.
const MAX_TOTAL_CHARS: usize = 4000;
/// If the share of identical characters in the total of both texts is below this, it counts as a whole-segment replacement.
const MIN_SHARED_RATIO: f64 = 0.4;

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3400}'..='\u{4dbf}').contains(&c)
}

/// Letters and digits in word-based scripts (Latin, Greek, Cyrillic, ...). CJK and full-width characters do not count; they are compared character by character.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() && (c as u32) < 0x2E80
}

/// Split into comparison units: a run of letters and digits is one word (an apostrophe followed by a letter is merged in, e.g. don't); every other character is one unit.
fn tokens(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let mut j = i + 1;
        if is_word_char(chars[i]) {
            while j < chars.len() && (is_word_char(chars[j]) || (matches!(chars[j], '\'' | '\u{2019}') && j + 1 < chars.len() && is_word_char(chars[j + 1]))) {
                j += 1;
            }
        }
        out.push(chars[i..j].iter().collect());
        i = j;
    }
    out
}

/// Matching blocks of two unit sequences (a start, b start, length), in order.
/// Same approach as Python difflib: find the longest matching block first (ties take the earliest), then recurse on both sides of it.
fn matching_blocks(a: &[String], b: &[String]) -> Vec<(usize, usize, usize)> {
    let mut out = Vec::new();
    let mut stack = vec![(0usize, a.len(), 0usize, b.len())];
    while let Some((alo, ahi, blo, bhi)) = stack.pop() {
        let (i, j, k) = longest_block(a, b, alo, ahi, blo, bhi);
        if k == 0 {
            continue;
        }
        out.push((i, j, k));
        if alo < i && blo < j {
            stack.push((alo, i, blo, j));
        }
        if i + k < ahi && j + k < bhi {
            stack.push((i + k, ahi, j + k, bhi));
        }
    }
    out.sort_unstable();
    out
}

/// Longest matching block in a[alo..ahi] and b[blo..bhi]; on ties, take the one earliest in a, then earliest in b.
fn longest_block(a: &[String], b: &[String], alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
    let (mut best_i, mut best_j, mut best_k) = (alo, blo, 0);
    // run[j] = length of the matching block ending at a[i-1] and b[j-1]
    let mut run = vec![0usize; bhi - blo + 1];
    for i in alo..ahi {
        let mut next = vec![0usize; bhi - blo + 1];
        for j in blo..bhi {
            if a[i] == b[j] {
                let k = run[j - blo] + 1;
                next[j - blo + 1] = k;
                if k > best_k {
                    best_i = i + 1 - k;
                    best_j = j + 1 - k;
                    best_k = k;
                }
            }
        }
        run = next;
    }
    (best_i, best_j, best_k)
}

/// What verification changed in the draft: segments in reading order. If the draft or final text is empty, or too long, it is one whole-segment replacement.
pub fn verify_segments(draft: &str, fin: &str) -> Vec<Segment> {
    let whole = || vec![Segment { same: false, draft: draft.to_string(), fin: fin.to_string() }];
    let total = draft.chars().count() + fin.chars().count();
    if draft.is_empty() || fin.is_empty() || total > MAX_TOTAL_CHARS {
        return whole();
    }
    let a = tokens(draft);
    let b = tokens(fin);
    let blocks = matching_blocks(&a, &b);
    let shared: usize = blocks.iter().map(|&(i, _, k)| a[i..i + k].iter().map(|t| t.chars().count()).sum::<usize>()).sum();
    if 2.0 * shared as f64 / (total as f64) < MIN_SHARED_RATIO {
        return whole();
    }

    // Gaps between matching blocks are changes.
    let mut raw: Vec<Segment> = Vec::new();
    let (mut ai, mut bi) = (0, 0);
    let join = |t: &[String]| t.concat();
    for &(i, j, k) in blocks.iter().chain(std::iter::once(&(a.len(), b.len(), 0))) {
        if ai < i || bi < j {
            raw.push(Segment { same: false, draft: join(&a[ai..i]), fin: join(&b[bi..j]) });
        }
        if k > 0 {
            raw.push(Segment { same: true, draft: join(&a[i..i + k]), fin: join(&b[j..j + k]) });
        }
        ai = i + k;
        bi = j + k;
    }

    // A single identical character between two changes is noise and is merged into the change; adjacent changes are combined into one segment.
    let mut merged: Vec<Segment> = Vec::new();
    for (idx, seg) in raw.iter().enumerate() {
        let mut seg = seg.clone();
        let lone = seg.same && seg.draft.chars().count() == 1;
        let after_change = merged.last().is_some_and(|m| !m.same);
        let before_change = raw.get(idx + 1).is_some_and(|n| !n.same);
        if lone && after_change && before_change {
            seg.same = false;
        }
        match merged.last_mut() {
            Some(last) if !last.same && !seg.same => {
                last.draft.push_str(&seg.draft);
                last.fin.push_str(&seg.fin);
            }
            _ => merged.push(seg),
        }
    }
    merged
}

/// Number of changed segments, shown as the "corrected N" count in the UI title.
pub fn change_count(segments: &[Segment]) -> usize {
    segments.iter().filter(|s| !s.same).count()
}

/// JSON for the UI: `[["eq"|"chg", draft part, final part], ...]`, same format as Taijie.
pub fn segments_json(segments: &[Segment]) -> String {
    let rows: Vec<Value> = segments.iter().map(|s| json!([if s.same { "eq" } else { "chg" }, s.draft, s.fin])).collect();
    Value::Array(rows).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(segs: &[Segment]) -> Vec<(&'static str, &str, &str)> {
        segs.iter().map(|s| (if s.same { "eq" } else { "chg" }, s.draft.as_str(), s.fin.as_str())).collect()
    }

    // The two cases below come from Taijie's tests/dual-speech.test.py.
    #[test]
    fn english_is_compared_by_word_and_chinese_by_character() {
        let segs = verify_segments("please open the hegic code project", "please open the HagiCode project");
        assert_eq!(rows(&segs), vec![("eq", "please open the ", "please open the "), ("chg", "hegic code", "HagiCode"), ("eq", " project", " project")]);
        let segs = verify_segments("我想用写完输入", "我想用豆包输入");
        assert_eq!(rows(&segs), vec![("eq", "我想用", "我想用"), ("chg", "写完", "豆包"), ("eq", "输入", "输入")]);
    }

    #[test]
    fn a_wrong_trailing_character_is_one_change() {
        // With a tokenizer installed, Taijie replaces the whole word; without one it compares per character and only replaces the last character.
        let segs = verify_segments("语音识别服物", "语音识别服务");
        assert_eq!(rows(&segs), vec![("eq", "语音识别服", "语音识别服"), ("chg", "物", "务")]);
        assert_eq!(change_count(&segs), 1);
    }

    #[test]
    fn identical_texts_have_no_change() {
        let segs = verify_segments("今天天气很好", "今天天气很好");
        assert_eq!(rows(&segs), vec![("eq", "今天天气很好", "今天天气很好")]);
        assert_eq!(change_count(&segs), 0);
    }

    #[test]
    fn texts_sharing_almost_nothing_are_one_replacement() {
        let segs = verify_segments("今天天气很好", "abcdefg");
        assert_eq!(rows(&segs), vec![("chg", "今天天气很好", "abcdefg")]);
    }

    #[test]
    fn a_lone_matching_character_between_two_edits_is_folded_into_them() {
        // Only one identical character sits between the first change and the trailing change, so it is merged in.
        let segs = verify_segments("甲乙丙丁戊己庚辛", "甲X丙Y戊Z庚辛");
        // The identical single characters between the changes are merged into one change.
        assert_eq!(rows(&segs), vec![("eq", "甲", "甲"), ("chg", "乙丙丁戊己", "X丙Y戊Z"), ("eq", "庚辛", "庚辛")]);
    }

    #[test]
    fn insertions_and_deletions_have_an_empty_side() {
        let segs = verify_segments("我想输入法", "我想用输入法");
        assert_eq!(rows(&segs), vec![("eq", "我想", "我想"), ("chg", "", "用"), ("eq", "输入法", "输入法")]);
        let segs = verify_segments("我想用用输入法", "我想用输入法");
        assert_eq!(change_count(&segs), 1);
        assert!(segs.iter().any(|s| !s.same && s.fin.is_empty() && s.draft == "用"));
    }

    #[test]
    fn empty_or_huge_inputs_are_one_replacement() {
        assert_eq!(rows(&verify_segments("", "你好")), vec![("chg", "", "你好")]);
        assert_eq!(rows(&verify_segments("你好", "")), vec![("chg", "你好", "")]);
        let long = "字".repeat(2500);
        let segs = verify_segments(&long, &long);
        assert_eq!(segs.len(), 1);
        assert!(!segs[0].same);
    }

    #[test]
    fn apostrophes_stay_inside_english_words() {
        assert_eq!(tokens("I don't know"), vec!["I", " ", "don't", " ", "know"]);
        assert_eq!(tokens("'quoted'"), vec!["'", "quoted", "'"]);
    }

    #[test]
    fn segments_join_back_to_both_texts() {
        let (draft, fin) = ("我想用写完输入，hegic code 也行", "我想用豆包输入，HagiCode 也行");
        let segs = verify_segments(draft, fin);
        assert_eq!(segs.iter().map(|s| s.draft.as_str()).collect::<String>(), draft);
        assert_eq!(segs.iter().map(|s| s.fin.as_str()).collect::<String>(), fin);
    }

    #[test]
    fn json_uses_taijies_shape() {
        let segs = verify_segments("我想用写完输入", "我想用豆包输入");
        let v: Value = serde_json::from_str(&segments_json(&segs)).unwrap();
        assert_eq!(v, json!([["eq", "我想用", "我想用"], ["chg", "写完", "豆包"], ["eq", "输入", "输入"]]));
    }
}
