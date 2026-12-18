//! Pronunciation: compares multi-engine speech texts by how alike they sound (pure functions; no network or sessions).
//!
//! Two uses:
//! - **Merging homophones** (decision 0007 item 4 already said so; decision 0032 added the implementation): normalized texts are converted to toneless pinyin before comparison,
//!   so results that differ only in homophone characters, such as `在/再` and `做/作`, count as the same, and the person is no longer asked to choose between two nearly identical cards.
//! - **Near-sound cost**: during alignment and voting, common accent confusions such as `z/zh` and `an/ang` cost less than completely different characters,
//!   so "heard a near sound" and "heard a different word" can be shown in different colors in the UI.
//!
//! Only toneless pinyin is used. For polyphonic characters the crate's first reading is taken: a misreading at most fails to merge two results that were homophones (as before),
//! and never merges results with different sounds. Recognized text is handled only in memory and is not logged.

use pinyin::ToPinyin;

/// One comparison unit: a Chinese character carries its toneless pinyin; other characters (English, digits, kana, etc.) have only the character itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unit {
    pub ch: char,
    pub syllable: Option<&'static str>,
}

impl Unit {
    pub fn of(ch: char) -> Unit {
        Unit {
            ch,
            syllable: ch.to_pinyin().map(|p| p.plain()),
        }
    }

    /// Homophones (same pinyin, or the same character when there is no pinyin).
    pub fn same_sound(&self, other: &Unit) -> bool {
        match (self.syllable, other.syllable) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.ch == other.ch,
            _ => false,
        }
    }
}

/// Splits a piece of normalized text (see `speech_merge::normalize`) into units.
pub(crate) fn units(normalized: &str) -> Vec<Unit> {
    normalized.chars().map(Unit::of).collect()
}

/// Sound key: homophones have the same key. Spaces are added between syllables so that `xi an` and `xian` are not confused.
pub(crate) fn sound_key(normalized: &str) -> String {
    let mut key = String::with_capacity(normalized.len() * 2);
    for unit in units(normalized) {
        match unit.syllable {
            Some(s) => {
                key.push_str(s);
                key.push(' ');
            }
            None => key.push(unit.ch),
        }
    }
    key
}

const INITIALS: [&str; 21] = [
    "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "r", "z",
    "c", "s",
];
/// Initials that are easily confused with each other when heard.
const FUZZY_INITIALS: [(&str, &str); 6] = [("zh", "z"), ("ch", "c"), ("sh", "s"), ("l", "n"), ("f", "h"), ("r", "l")];
/// Finals that are easily confused with each other when heard.
const FUZZY_FINALS: [(&str, &str); 5] = [("an", "ang"), ("en", "eng"), ("in", "ing"), ("ian", "iang"), ("uan", "uang")];

fn split(syllable: &str) -> (&str, &str) {
    for initial in INITIALS {
        if let Some(rest) = syllable.strip_prefix(initial) {
            return (initial, rest);
        }
    }
    ("", syllable)
}

fn fuzzy(table: &[(&str, &str)], a: &str, b: &str) -> bool {
    table.iter().any(|&(x, y)| (a == x && b == y) || (a == y && b == x))
}

/// Substitution cost of two units: 0 for homophones, 0.4 for one near-sound, 0.7 when both the initial and the final are near-sounds, 1 for completely different.
pub(crate) fn substitution_cost(a: &Unit, b: &Unit) -> f32 {
    if a.same_sound(b) {
        return 0.0;
    }
    let (Some(sa), Some(sb)) = (a.syllable, b.syllable) else {
        return 1.0;
    };
    let ((ia, fa), (ib, fb)) = (split(sa), split(sb));
    let initial = ia == ib || fuzzy(&FUZZY_INITIALS, ia, ib);
    let final_ = fa == fb || fuzzy(&FUZZY_FINALS, fa, fb);
    match (initial, final_) {
        (true, true) => {
            if ia == ib || fa == fb {
                0.4
            } else {
                0.7
            }
        }
        _ => 1.0,
    }
}

/// Kind of difference: the UI shows homophones in a light color and real pronunciation differences in a strong color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Homophones (different characters).
    Homophone,
    /// Near-sound (an accent-confusion kind).
    Near,
    /// Pronunciation differs.
    Distinct,
}

/// Groups a substitution cost into a category.
pub(crate) fn kind_of(cost: f32) -> Kind {
    if cost <= 0.0 {
        Kind::Homophone
    } else if cost < 0.8 {
        Kind::Near
    } else {
        Kind::Distinct
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn homophones_share_a_sound_key() {
        assert_eq!(sound_key("在"), sound_key("再"));
        assert_eq!(sound_key("做饭"), sound_key("作饭"));
        assert_ne!(sound_key("在"), sound_key("是"));
    }

    #[test]
    fn syllable_boundaries_do_not_merge() {
        // xi an (西安) and xian (先) are not the same key.
        assert_ne!(sound_key("西安"), sound_key("先"));
    }

    #[test]
    fn non_chinese_characters_compare_as_themselves() {
        assert_eq!(sound_key("abc3"), "abc3");
        assert_ne!(sound_key("abc"), sound_key("abd"));
    }

    #[test]
    fn substitution_costs_rank_by_how_alike_they_sound() {
        let c = |a: char, b: char| substitution_cost(&Unit::of(a), &Unit::of(b));
        assert_eq!(c('在', '再'), 0.0);
        // zhi / zi: the initials are near-sounds.
        assert!((c('知', '资') - 0.4).abs() < 1e-6);
        // xin / xing: the finals are near-sounds.
        assert!((c('新', '星') - 0.4).abs() < 1e-6);
        // Completely different.
        assert_eq!(c('在', '山'), 1.0);
        // A Chinese character and an English letter.
        assert_eq!(c('在', 'a'), 1.0);
        assert_eq!(c('a', 'a'), 0.0);
    }

    #[test]
    fn kinds_follow_cost() {
        assert_eq!(kind_of(0.0), Kind::Homophone);
        assert_eq!(kind_of(0.4), Kind::Near);
        assert_eq!(kind_of(0.7), Kind::Near);
        assert_eq!(kind_of(1.0), Kind::Distinct);
    }
}
