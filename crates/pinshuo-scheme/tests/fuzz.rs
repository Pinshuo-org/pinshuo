//! The parser on arbitrary input: it never panics, its pieces always cover the input exactly, and well-formed input
//! reads back as the codes it was typed from. The generator is a seeded xorshift (no dev-dependency), so a failure
//! reproduces with the same seed.

use pinshuo_scheme::{display, parse, Piece, DELIMITER, FLYPY};

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        // xorshift64*: deterministic, good enough for test inputs.
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Characters the fuzzer draws from: mostly key letters, plus the apostrophe, uppercase, digits, space, and
/// multi-byte characters.
const ALPHABET: &[char] = &[
    'a',
    'b',
    'c',
    'd',
    'e',
    'f',
    'g',
    'h',
    'i',
    'j',
    'k',
    'l',
    'm',
    'n',
    'o',
    'p',
    'q',
    'r',
    's',
    't',
    'u',
    'v',
    'w',
    'x',
    'y',
    'z',
    'a',
    'e',
    'n',
    'g',
    '\'',
    'A',
    'Z',
    '1',
    ' ',
    'ü',
    '中',
    '\u{1F600}',
];

fn random_input(rng: &mut XorShift) -> String {
    let len = rng.below(25);
    (0..len)
        .map(|_| ALPHABET[rng.below(ALPHABET.len())])
        .collect()
}

/// The pieces cover the input in order, with no gaps or overlaps, on character boundaries, and each syllable's keys
/// are a code of the table that shows the syllable's pinyin.
fn check_invariants(input: &str) {
    let pieces = parse(&FLYPY, input);
    let mut next = 0;
    for (i, piece) in pieces.iter().enumerate() {
        let range = match piece {
            Piece::Syllable { keys, pinyin } => {
                assert_eq!(
                    FLYPY.lookup(&input[keys.clone()]),
                    Some(*pinyin),
                    "input {input:?}"
                );
                keys.clone()
            }
            Piece::Partial { keys } | Piece::Invalid { keys } => keys.clone(),
            Piece::Delimiter { at } => {
                assert_eq!(input.as_bytes()[*at], DELIMITER as u8, "input {input:?}");
                *at..*at + 1
            }
        };
        assert_eq!(range.start, next, "no gap before piece {i} of {input:?}");
        assert!(range.end > range.start, "no empty piece in {input:?}");
        assert!(
            input.is_char_boundary(range.start) && input.is_char_boundary(range.end),
            "{input:?}"
        );
        if let Piece::Partial { .. } = piece {
            // A partial ends its segment: the next piece is an apostrophe, a character that is not a key, or the end.
            let ends_segment = match pieces.get(i + 1) {
                None | Some(Piece::Delimiter { .. }) => true,
                Some(Piece::Invalid { keys }) => !input.as_bytes()[keys.start].is_ascii_lowercase(),
                Some(_) => false,
            };
            assert!(ends_segment, "partial not at segment end in {input:?}");
        }
        next = range.end;
    }
    assert_eq!(next, input.len(), "the pieces cover {input:?}");
    // Display never panics on any input.
    let _ = display(&FLYPY, input);
}

#[test]
fn random_input_never_panics_and_is_always_covered() {
    for seed in [1u64, 7, 0x9E37_79B9_7F4A_7C15, 0x2026_1219] {
        let mut rng = XorShift(seed);
        for _ in 0..3000 {
            let input = random_input(&mut rng);
            check_invariants(&input);
        }
    }
}

#[test]
fn codes_joined_by_apostrophes_read_back_as_the_same_codes() {
    // A code that a longer code starts with is still being typed at the end of its segment, so only the others are
    // read back as complete syllables.
    let complete: Vec<&str> = FLYPY
        .entries()
        .iter()
        .map(|(code, _)| *code)
        .filter(|code| {
            !FLYPY
                .entries()
                .iter()
                .any(|(o, _)| o.len() > code.len() && o.starts_with(*code))
        })
        .collect();
    assert!(complete.len() > 300, "most codes are complete on their own");
    let mut rng = XorShift(42);
    for _ in 0..1000 {
        let n = 1 + rng.below(6);
        let picks: Vec<&str> = (0..n)
            .map(|_| complete[rng.below(complete.len())])
            .collect();
        let input = picks.join("'");
        let syllables: Vec<&str> = parse(&FLYPY, &input)
            .into_iter()
            .filter_map(|p| match p {
                Piece::Syllable { keys, .. } => Some(&input[keys]),
                _ => None,
            })
            .collect();
        assert_eq!(syllables, picks, "input {input:?}");
        check_invariants(&input);
    }
}
