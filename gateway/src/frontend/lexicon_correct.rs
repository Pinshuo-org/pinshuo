//! 句内修正(决策 0044):融合出来的整句候选里,字母和个人词库条目一致、写法不同的一段,换成词库的写法。
//!
//! 例:预编辑 `dongbeihuanyingni`,引擎投票的结果是 `冬北欢迎你`,词库里 `dongbei → 东北` 选过几次。
//! 修正得到 `东北欢迎你`,作为**新候选**放在 `冬北欢迎你` 之后;词库得分不低于首位阈值时才取代它。
//!
//! 判定看用户**敲过的字母**:词库条目的字母必须原样出现在当前预编辑里,而且前后都落在候选的字边界上、
//! 覆盖的字数等于条目文字的字数。所以是"同样的字母上,你以前选的是另一个写法",不是按读音相近去猜(语音那边的
//! 0036 才需要近音匹配)。候选文字按无声调拼音换算字边界,多音字取 crate 的第一个读音:读错只会不修正,不会改错。
//!
//! 纯逻辑,不碰会话和后端;只改文字,不改投票结果的顺序。日志里不出现词库的文字。

use pinyin::ToPinyin;

use super::pinyin::PAGE_SIZE;
use super::pinyin_merge::Merged;
use super::pinyin_multi::letters;
use crate::lexicon::{Lexicon, Span};

/// 每次组合最多加几个修正候选。
pub(super) const CORRECTION_LIMIT: usize = 3;

/// 一个修正的结果:新文字,和用到的条目里最低的得分。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Corrected {
    pub text: String,
    pub score: f64,
}

/// 候选文字和预编辑字母的对齐:每个字从第几个字母开始(最后多一项,等于字母总数)。
struct Aligned {
    chars: Vec<char>,
    starts: Vec<usize>,
}

/// 候选里每个字都要有拼音,而且拼音连起来正好是预编辑的字母;否则不对齐(含英文、符号、多音字读错),不修正。
fn align(candidate: &str, wanted: &str) -> Option<Aligned> {
    let mut chars = Vec::new();
    let mut starts = Vec::new();
    let mut joined = String::new();
    for c in candidate.chars() {
        let syllable = letters(c.to_pinyin()?.plain());
        if syllable.is_empty() {
            return None;
        }
        starts.push(joined.len());
        joined.push_str(&syllable);
        chars.push(c);
    }
    starts.push(joined.len());
    (joined == wanted).then_some(Aligned { chars, starts })
}

/// 用 `spans`(得分从高到低)修正一个整句候选。没有可改的返回 `None`。
/// 高分条目先占位;已经是词库写法的一段也占位,不让低分条目改它。
pub(super) fn correct(candidate: &str, wanted: &str, spans: &[Span]) -> Option<Corrected> {
    let aligned = align(candidate, wanted)?;
    let mut used = vec![false; aligned.chars.len()];
    let mut edits: Vec<(usize, usize, &str)> = Vec::new();
    let mut score = f64::INFINITY;
    for span in spans {
        if span.letters.is_empty() {
            continue;
        }
        let want_chars = span.text.chars().count();
        let mut from = 0;
        while let Some(rel) = wanted[from..].find(span.letters.as_str()) {
            let at = from + rel;
            from = at + 1;
            let end = at + span.letters.len();
            let (Some(i), Some(j)) = (
                aligned.starts.iter().position(|&s| s == at),
                aligned.starts.iter().position(|&s| s == end),
            ) else {
                continue;
            };
            if j <= i || j - i != want_chars || used[i..j].iter().any(|u| *u) {
                continue;
            }
            used[i..j].fill(true);
            if aligned.chars[i..j].iter().copied().eq(span.text.chars()) {
                continue;
            }
            edits.push((i, j, span.text.as_str()));
            score = score.min(span.score);
        }
    }
    if edits.is_empty() {
        return None;
    }
    edits.sort_by_key(|(i, _, _)| *i);
    let mut text = String::new();
    let mut at = 0;
    for (i, j, replacement) in edits {
        text.extend(&aligned.chars[at..i]);
        text.push_str(replacement);
        at = j;
    }
    text.extend(&aligned.chars[at..]);
    Some(Corrected { text, score })
}

/// 在融合并重排之后、截断之前调用:给第 1 页里的整句候选各加一个修正候选。
/// 修正候选放在原候选之后;只有原候选是第一项、并且修正用到的条目得分都不低于首位阈值时,才排到它前面。
/// 补入的候选(没有引擎来源)不再被修正;引擎已经给出同样文字的不重复加。
pub(super) fn apply(lexicon: &Lexicon, preedit: &str, merged: &mut Vec<Merged>, now: u64) {
    let settings = lexicon.settings();
    if !settings.correct {
        return;
    }
    let wanted = letters(preedit);
    if wanted.is_empty() {
        return;
    }
    let total = wanted.len() as u32;
    let spans = lexicon.spans_in(&wanted, now);
    if spans.is_empty() {
        return;
    }
    let mut made: Vec<(usize, Merged)> = Vec::new();
    for (i, m) in merged.iter().enumerate().take(PAGE_SIZE) {
        if m.is_injected() || m.consumed != total {
            continue;
        }
        let Some(done) = correct(&m.text, &wanted, &spans) else {
            continue;
        };
        let duplicate = merged
            .iter()
            .any(|x| x.consumed == total && x.text == done.text)
            || made.iter().any(|(_, x)| x.text == done.text);
        if duplicate {
            continue;
        }
        made.push((i, Merged::lexicon(done.text, total, done.score)));
        if made.len() >= CORRECTION_LIMIT {
            break;
        }
    }
    // 从后往前插,前面的下标不受影响。
    for (i, candidate) in made.into_iter().rev() {
        let at = if i == 0 && candidate.score >= settings.first_threshold {
            0
        } else {
            i + 1
        };
        merged.insert(at, candidate);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(letters: &str, text: &str, score: f64) -> Span {
        Span {
            letters: letters.to_string(),
            text: text.to_string(),
            score,
        }
    }

    #[test]
    fn replaces_the_same_letters_written_another_way() {
        let spans = [span("dongbei", "东北", 3.0)];
        let done = correct("冬北欢迎你", "dongbeihuanyingni", &spans).expect("应修正");
        assert_eq!(done.text, "东北欢迎你");
        assert_eq!(done.score, 3.0);
    }

    #[test]
    fn works_in_the_middle_and_at_the_end() {
        let spans = [span("huanying", "欢迎", 3.0), span("ni", "你们", 3.0)];
        // `ni` 只覆盖一个字,条目是两个字,字数对不上,不改;`huanying` 在中间,改。
        let done = correct("东北换影你", "dongbeihuanyingni", &spans).expect("应修正");
        assert_eq!(done.text, "东北欢迎你");
        let tail = correct(
            "北京欢迎泥们",
            "beijinghuanyingnimen",
            &[span("nimen", "你们", 3.0)],
        )
        .expect("应修正");
        assert_eq!(tail.text, "北京欢迎你们");
    }

    #[test]
    fn already_written_that_way_is_left_alone() {
        let spans = [span("dongbei", "东北", 3.0)];
        assert_eq!(correct("东北欢迎你", "dongbeihuanyingni", &spans), None);
    }

    #[test]
    fn letters_must_sit_on_character_boundaries() {
        // `ongbei` 在字母上出现,但不在字的边界上。
        let spans = [span("ongbei", "东北", 3.0)];
        assert_eq!(correct("冬北欢迎你", "dongbeihuanyingni", &spans), None);
    }

    #[test]
    fn character_count_must_match_the_entry() {
        // 条目是三个字,而这段字母在候选里只有两个字。
        let spans = [span("dongbei", "东北大", 3.0)];
        assert_eq!(correct("冬北欢迎你", "dongbeihuanyingni", &spans), None);
    }

    #[test]
    fn candidates_that_do_not_line_up_are_skipped() {
        let spans = [span("dongbei", "东北", 3.0)];
        // 含英文;读音和预编辑对不上(这里候选是别的字母的句子)。
        assert_eq!(correct("冬北ok", "dongbeiok", &spans), None);
        assert_eq!(correct("冬北欢迎你", "dongbeihuanyingma", &spans), None);
        assert_eq!(correct("", "dongbei", &spans), None);
    }

    #[test]
    fn higher_score_wins_an_overlap_and_the_score_is_the_lowest_used() {
        let spans = [
            span("dongbeihuanying", "东北欢迎", 6.0),
            span("beihuan", "背欢", 2.0),
            span("ni", "尼", 2.5),
        ];
        // `ni` 是一个字,条目也是一个字:可以改。`beihuan` 和已占位的 `东北欢迎` 重叠,不改。
        let done = correct("冬北欢迎你", "dongbeihuanyingni", &spans).expect("应修正");
        assert_eq!(done.text, "东北欢迎尼");
        assert_eq!(done.score, 2.5);
    }

    #[test]
    fn umlaut_letters_line_up() {
        let spans = [span("lvse", "绿色", 3.0)];
        let done = correct("旅社好", "lvsehao", &spans);
        // 旅社 读 lv she,不是 lv se:对不齐,不修正。
        assert_eq!(done, None);
        let done = correct("虑色好", "lvsehao", &spans).expect("应修正");
        assert_eq!(done.text, "绿色好");
    }
}
