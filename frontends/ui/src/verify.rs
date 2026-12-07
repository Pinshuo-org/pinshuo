//! 校验动画用的字词级对比:语音结束时把草稿和最终文字比一下,告诉界面哪些字被改了。
//! 移植自台阶输入法 `scripts/taijie-voice-hud` 的 `verify_segments()`:
//! 英文按整词比,中文逐字比(台阶装了 jieba 时中文按词比,这里不依赖分词器,逐字);
//! 夹在两处改动之间的单个相同字当噪声并入改动;两段文字几乎没有共同点时算整段替换。
//! 纯逻辑,不依赖 Qt。文字只在内存里,不写日志。

use serde_json::{json, Value};

/// 一段对比结果:相同,或被改(草稿里的部分、最终文字里的部分,任何一边可以为空)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub same: bool,
    pub draft: String,
    pub fin: String,
}

/// 草稿和最终文字加起来超过这个字数就不逐字对比(整段替换),免得二次方的对比拖慢界面。
const MAX_TOTAL_CHARS: usize = 4000;
/// 相同的字占两段文字总字数的比例低于它,就算整段替换。
const MIN_SHARED_RATIO: f64 = 0.4;

fn is_han(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c) || ('\u{3400}'..='\u{4dbf}').contains(&c)
}

/// 用词写的文字(拉丁、希腊、西里尔……)里的字母和数字。中日韩和全角字符不算,它们逐字比。
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() && (c as u32) < 0x2E80
}

/// 切成对比用的单元:一串字母数字是一个词(撇号后面跟字母时并入,如 don't),其余每个字符一个单元。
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

/// 两个单元序列的相同块 (a 起点, b 起点, 长度),按先后排列。
/// 做法和 Python difflib 一样:先找最长的相同块(并列取靠前的),再对它左右两边递归。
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

/// a[alo..ahi] 与 b[blo..bhi] 里最长的相同块;并列时取在 a 里最靠前、再在 b 里最靠前的。
fn longest_block(a: &[String], b: &[String], alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
    let (mut best_i, mut best_j, mut best_k) = (alo, blo, 0);
    // run[j] = 以 a[i-1]、b[j-1] 结尾的相同块长度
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

/// 草稿被校验改了什么:按阅读顺序的片段。草稿或最终文字为空,或太长,就是一整段替换。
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

    // 相同块之间的空隙是改动。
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

    // 夹在两处改动之间的单个相同字是噪声,并入改动;相邻的改动合成一段。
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

/// 改动的段数(界面的标题"已校正 N 处")。
pub fn change_count(segments: &[Segment]) -> usize {
    segments.iter().filter(|s| !s.same).count()
}

/// 界面用的 JSON:`[["eq"|"chg", 草稿部分, 最终部分], ...]`,和台阶的格式一样。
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

    // 下面两个用例来自台阶的 tests/dual-speech.test.py。
    #[test]
    fn english_is_compared_by_word_and_chinese_by_character() {
        let segs = verify_segments("please open the hegic code project", "please open the HagiCode project");
        assert_eq!(rows(&segs), vec![("eq", "please open the ", "please open the "), ("chg", "hegic code", "HagiCode"), ("eq", " project", " project")]);
        let segs = verify_segments("我想用写完输入", "我想用豆包输入");
        assert_eq!(rows(&segs), vec![("eq", "我想用", "我想用"), ("chg", "写完", "豆包"), ("eq", "输入", "输入")]);
    }

    #[test]
    fn a_wrong_trailing_character_is_one_change() {
        // 台阶装了分词器时整词替换("服物"→"服务");没有分词器就逐字,只换最后一个字。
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
        // 我[想]用 -> 我[要]用 之间只隔一个相同的"用"字:改动 想→要 与 末尾改动之间的单字并入。
        let segs = verify_segments("甲乙丙丁戊己庚辛", "甲X丙Y戊Z庚辛");
        // 乙→X、丁→Y、己→Z 之间夹着单个相同的"丙""戊",都并入同一段改动。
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
        let (draft, fin) = ("我想用写完输入,hegic code 也行", "我想用豆包输入,HagiCode 也行");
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
