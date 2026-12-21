//! In-sentence correction (decision 0044): within a whole-sentence candidate produced by fusion, a span whose letters match a personal lexicon entry but whose written form differs is replaced by the lexicon's written form.
//!
//! Example: pre-edit `dongbeihuanyingni`, the engine vote gives `冬北欢迎你`, and the lexicon has `dongbei → 东北` chosen several times.
//! The correction gives `东北欢迎你`, placed **as a new candidate** after `冬北欢迎你`; it replaces it only when the lexicon score is not below the top-position threshold.
//!
//! The decision looks at the **letters the user typed**: the lexicon entry's letters must appear verbatim in the current pre-edit, with both ends on character boundaries of the candidate,
//! and the number of characters covered must equal the number of characters in the entry. So it means "on the same letters, you chose a different written form before", not a guess from similar sounds (near-sound matching is for the speech side, see
//! 0036). Candidate text is mapped to character boundaries using toneless pinyin; a polyphonic character takes the crate's first reading. A misreading only causes no correction, never a wrong one.
//!
//! Pure logic: does not touch sessions or backends, and only changes text, not the order of the vote result. The lexicon's text never appears in logs.

use pinyin::ToPinyin;

use super::pinyin::PAGE_SIZE;
use super::pinyin_merge::Merged;
use super::pinyin_multi::letters;
use crate::lexicon::{Lexicon, Span};

/// At most this many correction candidates are added per composition.
pub(super) const CORRECTION_LIMIT: usize = 3;

/// Result of a correction: the new text, and the lowest score among the entries used.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Corrected {
    pub text: String,
    pub score: f64,
}

/// Alignment of candidate text with pre-edit letters: the letter index where each character starts (one extra item at the end, equal to the total letter count).
struct Aligned {
    chars: Vec<char>,
    starts: Vec<usize>,
}

/// Every character in the candidate must have a pinyin, and the pinyins joined together must exactly equal the pre-edit letters; otherwise it is not aligned (this covers English, symbols and misread polyphones) and no correction is made.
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

/// Corrects a whole-sentence candidate using `spans` (sorted by score, high to low). Returns `None` if nothing can be changed.
/// High-scoring entries claim their positions first; a span already in the lexicon's written form also claims its position, so a low-scoring entry cannot change it.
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

/// Called after fusion and reranking, before truncation: adds one correction candidate to each whole-sentence candidate on page 1.
/// Correction candidates go after the original candidates; one is ranked ahead only when the original candidate is first and every entry the correction uses has a score not below the top-position threshold.
/// Injected candidates (no engine source) are no longer corrected; a text the engine already gave is not added again.
pub(super) fn apply(lexicon: &Lexicon, enabled: bool, preedit: &str, merged: &mut Vec<Merged>, now: u64) {
    let settings = lexicon.settings();
    if !enabled {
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
    // Insert from back to front, so the earlier indexes are unaffected.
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
        let done = correct("冬北欢迎你", "dongbeihuanyingni", &spans).expect("should correct");
        assert_eq!(done.text, "东北欢迎你");
        assert_eq!(done.score, 3.0);
    }

    #[test]
    fn works_in_the_middle_and_at_the_end() {
        let spans = [span("huanying", "欢迎", 3.0), span("ni", "你们", 3.0)];
        // `ni` covers only one character but the entry has two, so the counts do not match and it is not changed; `huanying` is in the middle and is changed.
        let done = correct("东北换影你", "dongbeihuanyingni", &spans).expect("should correct");
        assert_eq!(done.text, "东北欢迎你");
        let tail = correct(
            "北京欢迎泥们",
            "beijinghuanyingnimen",
            &[span("nimen", "你们", 3.0)],
        )
        .expect("should correct");
        assert_eq!(tail.text, "北京欢迎你们");
    }

    #[test]
    fn already_written_that_way_is_left_alone() {
        let spans = [span("dongbei", "东北", 3.0)];
        assert_eq!(correct("东北欢迎你", "dongbeihuanyingni", &spans), None);
    }

    #[test]
    fn letters_must_sit_on_character_boundaries() {
        // `ongbei` appears in the letters, but not on a character boundary.
        let spans = [span("ongbei", "东北", 3.0)];
        assert_eq!(correct("冬北欢迎你", "dongbeihuanyingni", &spans), None);
    }

    #[test]
    fn character_count_must_match_the_entry() {
        // The entry has three characters, but this run of letters covers only two characters in the candidate.
        let spans = [span("dongbei", "东北大", 3.0)];
        assert_eq!(correct("冬北欢迎你", "dongbeihuanyingni", &spans), None);
    }

    #[test]
    fn candidates_that_do_not_line_up_are_skipped() {
        let spans = [span("dongbei", "东北", 3.0)];
        // Contains English; the pronunciation does not match the pre-edit (here the candidate is a sentence of different letters).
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
        // `ni` is one character and the entry is one character: can change. `beihuan` overlaps the already-claimed `东北欢迎`, so it is not changed.
        let done = correct("冬北欢迎你", "dongbeihuanyingni", &spans).expect("should correct");
        assert_eq!(done.text, "东北欢迎尼");
        assert_eq!(done.score, 2.5);
    }

    #[test]
    fn umlaut_letters_line_up() {
        let spans = [span("lvse", "绿色", 3.0)];
        let done = correct("旅社好", "lvsehao", &spans);
        // 旅社 is read lv she, not lv se: misaligned, not corrected.
        assert_eq!(done, None);
        let done = correct("虑色好", "lvsehao", &spans).expect("should correct");
        assert_eq!(done.text, "绿色好");
    }
}
