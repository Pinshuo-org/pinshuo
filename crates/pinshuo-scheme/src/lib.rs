//! Double pinyin (ADR 0063, phase P1): the key table of each scheme, and the parser that reads a keystroke sequence as syllables.
//!
//! A double-pinyin scheme types each syllable with a short key sequence, usually two letters (one key for the initial,
//! one for the final; zero-initial syllables use a vowel key). A [`Scheme`] is the table of those sequences and of the
//! pinyin the engine shows for them (its pre-edit). The tables are generated from the Rime schema file by
//! `tools/double-pinyin-eval/gen_scheme_fixture.py`, never typed by hand. A new scheme is a new generated table module
//! plus one line in [`schemes`].
//!
//! Only flypy (小鹤) is registered. The other Wanxiang schemes come later (owner decision, 2026-12-19).
//!
//! Pure logic: no I/O, no dependencies beyond `std`. The caller passes lowercase letters; an apostrophe ([`DELIMITER`])
//! separates syllables. Case is not folded here.
//!
//! # Parsing rules ([`parse`])
//!
//! - The input is split into segments at apostrophes. Each segment is a run of lowercase letters.
//! - Inside a segment the parser reads left to right and takes the longest key sequence that is a code of the table
//!   ([`Piece::Syllable`]). Codes have one to three keys: most have two, `m` and `n` have one, and `hng` has three.
//! - At the end of a segment (the part still being typed), a code is complete only if no longer code starts with it.
//!   So a trailing `n` is [`Piece::Partial`] (it may become `ng`), while a trailing `ng` is a syllable.
//! - At the end of a segment, keys that are the start of some code are [`Piece::Partial`]: a syllable still being typed.
//! - A key that starts no code is [`Piece::Invalid`] and covers one character.
//! - Full spellings (`ang`, `nihao`) are not codes. They are not read as single syllables; the engine's own handling of
//!   them is different (measured, see `docs/research/double-pinyin-eval.md`), and whether the frontend should accept them
//!   is an open owner decision (ADR 0063, item b).
//!
//! The display of a key sequence ([`display`]) is what the engine's pre-edit shows: syllables joined by apostrophes,
//! with a half-typed or invalid part shown as typed.

use std::ops::Range;

mod flypy;

/// The apostrophe that separates syllables.
pub const DELIMITER: char = '\'';

/// One double-pinyin scheme: its table of key sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scheme {
    id: &'static str,
    name: &'static str,
    /// Sorted by key sequence. Each key sequence is unique, and each shows one pinyin.
    codes: &'static [(&'static str, &'static str)],
}

/// 小鹤双拼 (flypy).
pub const FLYPY: Scheme = Scheme {
    id: "flypy",
    name: "小鹤双拼",
    codes: flypy::CODES,
};

/// Every scheme this crate knows, in display order.
pub fn schemes() -> &'static [Scheme] {
    &[FLYPY]
}

/// The scheme with this id (`flypy`), if the crate has it.
pub fn scheme(id: &str) -> Option<Scheme> {
    schemes().iter().copied().find(|s| s.id == id)
}

/// One piece of a parsed keystroke sequence. Ranges are byte offsets into the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// A complete syllable: the keys that typed it, and the pinyin the engine shows for them.
    Syllable {
        keys: Range<usize>,
        pinyin: &'static str,
    },
    /// Keys at the end of a segment that are the start of a syllable not yet complete. Shown as typed.
    Partial { keys: Range<usize> },
    /// One character that starts no syllable of the scheme. Shown as typed.
    Invalid { keys: Range<usize> },
    /// An apostrophe typed by the user.
    Delimiter { at: usize },
}

impl Scheme {
    /// The scheme id, for example `flypy`.
    pub fn id(&self) -> &'static str {
        self.id
    }

    /// The name shown to the user.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The whole table, sorted by key sequence: `(keys, pinyin the engine shows)`.
    pub fn entries(&self) -> &'static [(&'static str, &'static str)] {
        self.codes
    }

    /// The pinyin the engine shows for exactly this key sequence, or `None` if it is not a code of the scheme.
    pub fn lookup(&self, keys: &str) -> Option<&'static str> {
        self.codes
            .binary_search_by(|&(code, _)| code.cmp(keys))
            .ok()
            .map(|i| self.codes[i].1)
    }

    /// The key sequence that types this syllable, or `None` if the scheme cannot type it.
    ///
    /// The reverse of [`Scheme::lookup`]: `keys_of("ai")` is `ad`. Some dictionary syllables have no key sequence
    /// that shows them (flypy: `ng` and `lo` are shown as `neng` and `luo`), and those return `None`.
    pub fn keys_of(&self, pinyin: &str) -> Option<&'static str> {
        self.codes
            .iter()
            .find(|&&(_, shown)| shown == pinyin)
            .map(|&(code, _)| code)
    }

    /// Longest key sequence in the table.
    fn max_keys(&self) -> usize {
        self.codes
            .iter()
            .map(|(code, _)| code.len())
            .max()
            .unwrap_or(0)
    }

    /// Some code starts with `prefix` (the prefix may be a whole code).
    fn has_prefix(&self, prefix: &str) -> bool {
        let i = self.codes.partition_point(|&(code, _)| code < prefix);
        self.codes
            .get(i)
            .is_some_and(|&(code, _)| code.starts_with(prefix))
    }

    /// Some code is longer than `prefix` and starts with it: typing more keys could still change the syllable.
    fn extends(&self, prefix: &str) -> bool {
        let i = self.codes.partition_point(|&(code, _)| code < prefix);
        self.codes[i..]
            .iter()
            .take_while(|&&(code, _)| code.starts_with(prefix))
            .any(|&(code, _)| code.len() > prefix.len())
    }
}

/// Reads a keystroke sequence as syllables, following the rules in the crate documentation.
///
/// The pieces cover the whole input in order, without gaps or overlaps.
pub fn parse(scheme: &Scheme, input: &str) -> Vec<Piece> {
    let bytes = input.as_bytes();
    let max_keys = scheme.max_keys();
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < input.len() {
        if bytes[pos] == DELIMITER as u8 {
            out.push(Piece::Delimiter { at: pos });
            pos += 1;
        } else if bytes[pos].is_ascii_lowercase() {
            let end = input[pos..]
                .bytes()
                .position(|b| !b.is_ascii_lowercase())
                .map_or(input.len(), |n| pos + n);
            parse_segment(scheme, input, pos..end, max_keys, &mut out);
            pos = end;
        } else {
            let len = input[pos..].chars().next().map_or(1, char::len_utf8);
            out.push(Piece::Invalid {
                keys: pos..pos + len,
            });
            pos += len;
        }
    }
    out
}

/// Parses one run of lowercase letters (a segment: no apostrophe inside it).
fn parse_segment(
    scheme: &Scheme,
    input: &str,
    run: Range<usize>,
    max_keys: usize,
    out: &mut Vec<Piece>,
) {
    let mut i = run.start;
    while i < run.end {
        let rest = &input[i..run.end];
        let longest = (1..=max_keys.min(rest.len())).rev().find_map(|len| {
            let keys = &rest[..len];
            let pinyin = scheme.lookup(keys)?;
            // At the end of the segment the syllable may still grow into a longer code.
            let still_typing = i + len == run.end && scheme.extends(keys);
            (!still_typing).then_some((len, pinyin))
        });
        if let Some((len, pinyin)) = longest {
            out.push(Piece::Syllable {
                keys: i..i + len,
                pinyin,
            });
            i += len;
        } else if scheme.has_prefix(rest) {
            // Whatever is left of the segment is the start of a syllable (it runs to the end of the segment).
            out.push(Piece::Partial { keys: i..run.end });
            i = run.end;
        } else {
            let len = rest.chars().next().map_or(1, char::len_utf8);
            out.push(Piece::Invalid { keys: i..i + len });
            i += len;
        }
    }
}

/// What the engine shows for a keystroke sequence: the complete syllables as pinyin, the rest as typed, with
/// apostrophes between syllables (and between a syllable and a following partial). An explicit apostrophe is shown.
pub fn display(scheme: &Scheme, input: &str) -> String {
    let mut out = String::new();
    // Whether the last piece was a syllable or a partial, so that the next one gets an apostrophe before it.
    let mut after_syllable = false;
    for piece in parse(scheme, input) {
        match piece {
            Piece::Delimiter { .. } => {
                out.push(DELIMITER);
                after_syllable = false;
            }
            Piece::Syllable { pinyin, .. } => {
                if after_syllable {
                    out.push(DELIMITER);
                }
                out.push_str(pinyin);
                after_syllable = true;
            }
            Piece::Partial { keys } => {
                if after_syllable {
                    out.push(DELIMITER);
                }
                out.push_str(&input[keys]);
                after_syllable = true;
            }
            Piece::Invalid { keys } => {
                out.push_str(&input[keys]);
                after_syllable = false;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syllables(input: &str) -> Vec<(&'static str, &str)> {
        parse(&FLYPY, input)
            .into_iter()
            .filter_map(|p| match p {
                Piece::Syllable { keys, pinyin } => Some((pinyin, &input[keys])),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn two_complete_syllables_and_their_display() {
        // nihc: n+i is ni, h+c is hao (the engine shows ni'hao, measured).
        assert_eq!(syllables("nihc"), vec![("ni", "ni"), ("hao", "hc")]);
        assert_eq!(display(&FLYPY, "nihc"), "ni'hao");
        assert_eq!(display(&FLYPY, "ulxm"), "shuang'xian");
    }

    #[test]
    fn zero_initial_codes_and_their_displays() {
        // The twelve zero-initial codes measured on the engine (docs/research/double-pinyin-eval.md section 2).
        for (keys, pinyin) in [
            ("aa", "a"),
            ("oo", "o"),
            ("ee", "e"),
            ("ad", "ai"),
            ("aj", "an"),
            ("ah", "ang"),
            ("ac", "ao"),
            ("ew", "ei"),
            ("ef", "en"),
            ("eg", "eng"),
            ("er", "er"),
            ("oz", "ou"),
        ] {
            assert_eq!(FLYPY.lookup(keys), Some(pinyin), "code {keys}");
            assert_eq!(display(&FLYPY, keys), pinyin, "display {keys}");
        }
    }

    #[test]
    fn half_typed_key_is_partial_and_shown_as_typed() {
        assert_eq!(
            parse(&FLYPY, "nih"),
            vec![
                Piece::Syllable {
                    keys: 0..2,
                    pinyin: "ni"
                },
                Piece::Partial { keys: 2..3 },
            ]
        );
        assert_eq!(display(&FLYPY, "nih"), "ni'h");
        // A single key that is a code of its own (`n`) is still being typed when it ends the input.
        assert_eq!(parse(&FLYPY, "n"), vec![Piece::Partial { keys: 0..1 }]);
        assert_eq!(
            parse(&FLYPY, "ng"),
            vec![Piece::Syllable {
                keys: 0..2,
                pinyin: "neng"
            }]
        );
    }

    #[test]
    fn a_one_key_code_before_another_key_is_complete() {
        // `m` followed by `o` is the code `mo`, not `m` and a half-typed `o`.
        assert_eq!(
            parse(&FLYPY, "mo"),
            vec![Piece::Syllable {
                keys: 0..2,
                pinyin: "mo"
            }]
        );
        // `m` followed by a key that makes no code is the syllable `m`, then a partial.
        assert_eq!(
            parse(&FLYPY, "mx"),
            vec![
                Piece::Syllable {
                    keys: 0..1,
                    pinyin: "m"
                },
                Piece::Partial { keys: 1..2 },
            ]
        );
    }

    #[test]
    fn three_key_code() {
        assert_eq!(
            parse(&FLYPY, "hng"),
            vec![Piece::Syllable {
                keys: 0..3,
                pinyin: "hng"
            }]
        );
        assert_eq!(parse(&FLYPY, "hn"), vec![Piece::Partial { keys: 0..2 }]);
    }

    #[test]
    fn invalid_pair_is_one_invalid_key_then_the_rest() {
        // `bq` is not a code: `b` starts no syllable with `q`, and `q` is a half-typed syllable.
        assert_eq!(
            parse(&FLYPY, "bq"),
            vec![Piece::Invalid { keys: 0..1 }, Piece::Partial { keys: 1..2 },]
        );
        assert_eq!(display(&FLYPY, "bq"), "bq");
    }

    #[test]
    fn apostrophe_separates_and_is_kept_in_the_display() {
        assert_eq!(
            parse(&FLYPY, "ni'hc"),
            vec![
                Piece::Syllable {
                    keys: 0..2,
                    pinyin: "ni"
                },
                Piece::Delimiter { at: 2 },
                Piece::Syllable {
                    keys: 3..5,
                    pinyin: "hao"
                },
            ]
        );
        assert_eq!(display(&FLYPY, "ni'hc"), "ni'hao");
        assert_eq!(display(&FLYPY, "ni'h"), "ni'h");
        // A delimiter does not join two keys: `n'g` is `n` (partial) and `g` (partial).
        assert_eq!(display(&FLYPY, "n'g"), "n'g");
    }

    #[test]
    fn full_spellings_are_not_codes() {
        // Typing `ang` does not give the syllable ang (flypy's code is ah). The engine shows `an'g` for it (measured).
        assert!(!syllables("ang").iter().any(|(pinyin, _)| *pinyin == "ang"));
        assert_eq!(FLYPY.lookup("ang"), None);
    }

    #[test]
    fn non_letters_are_invalid_and_cover_their_bytes() {
        assert_eq!(parse(&FLYPY, "N"), vec![Piece::Invalid { keys: 0..1 }]);
        assert_eq!(parse(&FLYPY, "ü"), vec![Piece::Invalid { keys: 0..2 }]);
        assert_eq!(display(&FLYPY, "A1 "), "A1 ");
        assert_eq!(parse(&FLYPY, ""), vec![]);
    }

    #[test]
    fn reverse_lookup_follows_the_table() {
        assert_eq!(FLYPY.keys_of("ai"), Some("ad"));
        assert_eq!(FLYPY.keys_of("neng"), Some("ng"));
        assert_eq!(FLYPY.keys_of("ng"), None);
        assert_eq!(FLYPY.keys_of("nonsense"), None);
    }

    #[test]
    fn registry_finds_flypy() {
        assert_eq!(scheme("flypy"), Some(FLYPY));
        assert_eq!(scheme("ziranma"), None);
        assert_eq!(FLYPY.name(), "小鹤双拼");
    }

    #[test]
    fn table_is_sorted_and_unique() {
        let codes = FLYPY.entries();
        assert!(
            codes.windows(2).all(|w| w[0].0 < w[1].0),
            "sorted with no repeats"
        );
        assert!(codes
            .iter()
            .all(|(code, _)| !code.is_empty() && code.len() <= 3));
    }
}
