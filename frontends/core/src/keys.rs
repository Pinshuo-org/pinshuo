//! Which keys a segment's letters are (ADR 0063, P1 step 2): full pinyin (`nihao`, the default and everything that exists today),
//! or keystrokes of a double-pinyin scheme from `pinshuo-scheme` (`nihc` is `ni hao`).
//!
//! The panel chunker asks this type for syllables instead of calling [`crate::syllables`] directly: automatic splitting, one
//! character per syllable, click-to-isolate, the sentence refinement and the syllable-spaced display. Only the splitting
//! differs between the two. Candidates and the engine are not involved here.

use pinshuo_scheme::{Piece, Scheme};

use crate::syllables::{self, Chunk, Split};

/// The keys the letters of a segment are typed with. Chosen when a composition starts; [`KeyScheme::Full`] is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyScheme {
    /// Letters are full pinyin, split by [`syllables`].
    #[default]
    Full,
    /// Letters are keystrokes of this double-pinyin scheme. Each complete syllable is one or more keys, and the ranges of a
    /// split are key ranges.
    Double(Scheme),
}

impl KeyScheme {
    /// Splits the letters into complete syllables and an unfinished tail, as [`syllables::split`] does for full pinyin.
    ///
    /// For a double scheme, the syllables are the complete syllables of [`pinshuo_scheme::parse`]. Everything from the first
    /// piece that is not a complete syllable (a half-typed key, an invalid key, an apostrophe) onwards is the tail.
    pub fn split(self, letters: &str) -> Split {
        match self {
            KeyScheme::Full => syllables::split(letters),
            KeyScheme::Double(scheme) => double_split(&scheme, letters),
        }
    }

    /// Aligns the candidate text with the letters, one character to one syllable (see [`syllables::align`]).
    pub fn align(self, letters: &str, text: &str) -> Option<Vec<Chunk>> {
        match self {
            KeyScheme::Full => syllables::align(letters, text),
            KeyScheme::Double(scheme) => {
                let count = text.chars().count();
                if count == 0 || !syllables::all_han(text) {
                    return None;
                }
                let split = double_split(&scheme, letters);
                if !split.tail.is_empty() || split.syllables.len() != count {
                    return None;
                }
                Some(
                    text.char_indices()
                        .zip(split.syllables)
                        .map(|((start, c), keys)| Chunk {
                            text: start..start + c.len_utf8(),
                            letters: keys,
                        })
                        .collect(),
                )
            }
        }
    }

    /// The letters as the screen shows them: syllables separated by spaces, with an unfinished tail at the end. For a double
    /// scheme the syllables are shown as pinyin (what the engine's pre-edit shows), not as keys.
    pub fn spaced(self, letters: &str) -> String {
        match self {
            KeyScheme::Full => {
                let split = syllables::split(letters);
                let mut parts: Vec<&str> = split
                    .syllables
                    .iter()
                    .map(|r| &letters[r.clone()])
                    .collect();
                if !split.tail.is_empty() {
                    parts.push(&letters[split.tail.clone()]);
                }
                parts.join(" ")
            }
            KeyScheme::Double(scheme) => {
                let mut parts: Vec<&str> = Vec::new();
                for piece in pinshuo_scheme::parse(&scheme, letters) {
                    match piece {
                        Piece::Syllable { pinyin, .. } => parts.push(pinyin),
                        Piece::Partial { keys } | Piece::Invalid { keys } => {
                            parts.push(&letters[keys])
                        }
                        Piece::Delimiter { .. } => {}
                    }
                }
                parts.join(" ")
            }
        }
    }
}

/// The double-pinyin split: complete syllables from the start, and the rest of the letters as the tail (empty if all of it
/// is complete syllables).
fn double_split(scheme: &Scheme, letters: &str) -> Split {
    let mut split = Split::default();
    let mut tail_start = None;
    for piece in pinshuo_scheme::parse(scheme, letters) {
        match piece {
            Piece::Syllable { keys, .. } if tail_start.is_none() => split.syllables.push(keys),
            Piece::Syllable { keys, .. } => tail_start = tail_start.or(Some(keys.start)),
            Piece::Partial { keys } | Piece::Invalid { keys } => {
                tail_start = tail_start.or(Some(keys.start))
            }
            Piece::Delimiter { at } => tail_start = tail_start.or(Some(at)),
        }
    }
    split.tail = tail_start.map_or(letters.len()..letters.len(), |start| start..letters.len());
    split
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_scheme::FLYPY;

    const FLYPY_KEYS: KeyScheme = KeyScheme::Double(FLYPY);

    /// Pinyin syllables of one sentence, and the keys flypy types them with (generated table, `keys_of`).
    const SENTENCE: &[&str] = &[
        "wo", "men", "ming", "tian", "qu", "tu", "shu", "guan", "xue", "xi",
    ];

    fn keys_of_sentence() -> String {
        SENTENCE
            .iter()
            .map(|s| {
                FLYPY
                    .keys_of(s)
                    .expect("flypy types every syllable of the sentence")
            })
            .collect()
    }

    /// The syllables of a split, as pinyin: full letters are their own pinyin, double keys are shown through the table.
    fn pinyin_of(scheme: KeyScheme, letters: &str, split: &Split) -> Vec<String> {
        split
            .syllables
            .iter()
            .map(|r| match scheme {
                KeyScheme::Full => letters[r.clone()].to_owned(),
                KeyScheme::Double(s) => s
                    .lookup(&letters[r.clone()])
                    .expect("a complete syllable is a code")
                    .to_owned(),
            })
            .collect()
    }

    #[test]
    fn the_same_sentence_splits_into_the_same_syllables_in_both_key_schemes() {
        let full: String = SENTENCE.concat();
        let keys = keys_of_sentence();
        let expected: Vec<String> = SENTENCE.iter().map(|s| s.to_string()).collect();
        let full_split = KeyScheme::Full.split(&full);
        let keys_split = FLYPY_KEYS.split(&keys);
        assert_eq!(pinyin_of(KeyScheme::Full, &full, &full_split), expected);
        assert_eq!(pinyin_of(FLYPY_KEYS, &keys, &keys_split), expected);
        assert!(keys_split.tail.is_empty());
    }

    #[test]
    fn a_half_typed_last_key_is_the_tail() {
        let split = FLYPY_KEYS.split("nih");
        assert_eq!(split.syllables, vec![0..2]);
        assert_eq!(split.tail, 2..3);
        assert_eq!(FLYPY_KEYS.spaced("nih"), "ni h");
    }

    #[test]
    fn an_invalid_key_starts_the_tail() {
        // `bq` is not a key pair of flypy: `ni` is complete, the rest is not.
        let split = FLYPY_KEYS.split("nibqhc");
        assert_eq!(split.syllables, vec![0..2]);
        assert_eq!(split.tail, 2..6);
    }

    #[test]
    fn double_keys_align_one_character_to_one_syllable() {
        let chunks = FLYPY_KEYS
            .align("nihc", "你好")
            .expect("two characters, two syllables");
        let letters: Vec<_> = chunks.iter().map(|c| c.letters.clone()).collect();
        assert_eq!(letters, vec![0..2, 2..4]);
        let text: Vec<_> = chunks.iter().map(|c| c.text.clone()).collect();
        assert_eq!(text, vec![0..3, 3..6]);
        // Not aligned: a half-typed tail, a count that does not match, or not all characters.
        assert!(FLYPY_KEYS.align("nih", "你").is_none());
        assert!(FLYPY_KEYS.align("nihc", "你").is_none());
        assert!(FLYPY_KEYS.align("nihc", "你好吗").is_none());
        assert!(FLYPY_KEYS.align("nihc", "你a").is_none());
    }

    #[test]
    fn full_pinyin_is_unchanged() {
        assert_eq!(KeyScheme::Full.spaced("nihao"), "ni hao");
        assert_eq!(KeyScheme::Full.spaced("nihaosh"), "ni hao sh");
        assert_eq!(KeyScheme::default(), KeyScheme::Full);
        assert_eq!(
            KeyScheme::Full.align("xian", "先").map(|c| c.len()),
            Some(1)
        );
    }

    #[test]
    fn double_keys_show_as_pinyin_when_spaced() {
        assert_eq!(FLYPY_KEYS.spaced("nihc"), "ni hao");
        assert_eq!(FLYPY_KEYS.spaced("ulxm"), "shuang xian");
    }
}
