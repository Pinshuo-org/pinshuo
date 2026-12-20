//! Keywords of a gallery picture and their pinyin (decision 0067, item 3).
//!
//! A keyword is matched in two ways when the person types: by its characters (the committed candidate or the text in the composition equals it), and by pinyin (the letters typed so far equal its full pinyin or its initials).
//! The pinyin is **derived when the keyword is saved** and stored with it, so the Gateway needs no pinyin table and the match is a plain string compare ([`Keyword::matches_text`], [`Keyword::matches_letters`]).
//!
//! - A Chinese character gives all of its readings (toneless, `ü` written as `v`, as the pinyin composition is); the readings of a keyword are the combinations, at most [`MAX_VARIANTS`] of them (the combination of the first readings comes first).
//! - A run of ASCII letters or digits is one unit that stands for itself, in lowercase, in the full pinyin and in the initials; so an English keyword is also matched as it is typed.
//! - Any other character (punctuation, emoji, kana) has no pinyin and is left out of it.
//! - The person can add a spelling by hand (`还没=haimei/huanmei`); it goes into the full pinyin only (without a syllable table its initials are not guessed).
//!
//! The initials match only from [`MIN_INITIALS`] letters and only as a whole word, never as a prefix, so a short input does not pull pictures in. These limits are a starting point to be measured (decision 0067, not verified).

#[cfg(feature = "gallery")]
use pinyin::ToPinyinMulti;

/// Pictures may have at most this many keywords.
pub const MAX_KEYWORDS: usize = 16;
/// A keyword is at most this many characters.
pub const MAX_KEYWORD_CHARS: usize = 20;
/// At most this many readings (and initials) are kept for one keyword.
pub const MAX_VARIANTS: usize = 16;
/// The initials of a keyword are matched only when at least this many letters were typed.
pub const MIN_INITIALS: usize = 2;
/// The longest manual spelling, in letters.
const MAX_SPELLING: usize = 64;

/// A keyword with its pinyin forms. Built by [`Keyword::parse`] (from what the person typed) or read from the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keyword {
    /// The characters the person typed, as they are shown.
    pub text: String,
    /// Spellings added by hand (lowercase `a-z`), also in `pinyin`.
    pub manual: Vec<String>,
    /// Full pinyin readings, syllables joined, toneless: `bianhua`.
    pub pinyin: Vec<String>,
    /// Initials of each reading: `bh`.
    pub initials: Vec<String>,
}

/// Why a keyword is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeywordError {
    Empty,
    TooLong,
    /// Whitespace or control characters inside the word.
    BadCharacter,
    /// The part after `=` is not letters `a-z`.
    BadSpelling,
    TooMany,
}

impl std::fmt::Display for KeywordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "a keyword must not be empty"),
            Self::TooLong => write!(f, "a keyword is at most {MAX_KEYWORD_CHARS} characters"),
            Self::BadCharacter => write!(f, "a keyword must not contain spaces or control characters"),
            Self::BadSpelling => write!(f, "a spelling must be letters a-z (apostrophes and spaces are ignored)"),
            Self::TooMany => write!(f, "a picture has at most {MAX_KEYWORDS} keywords"),
        }
    }
}

impl std::error::Error for KeywordError {}

/// Turns a typed spelling into the composition's letters: lowercase `a-z`, `ü` as `v`, apostrophes and spaces dropped. `None` if anything else is in it or nothing is left.
pub fn normalize_spelling(input: &str) -> Option<String> {
    let mut out = String::new();
    for c in input.chars() {
        match c {
            c if c.is_ascii_alphabetic() => out.push(c.to_ascii_lowercase()),
            'ü' | 'Ü' => out.push('v'),
            '\'' | '’' => {}
            c if c.is_whitespace() => {}
            _ => return None,
        }
    }
    (!out.is_empty() && out.len() <= MAX_SPELLING).then_some(out)
}

impl Keyword {
    /// Reads `word` or `word=spelling[/spelling…]` and derives the pinyin.
    #[cfg(feature = "gallery")]
    pub fn parse(spec: &str) -> Result<Self, KeywordError> {
        let (word, spellings) = match spec.split_once('=') {
            Some((w, s)) => (w, Some(s)),
            None => (spec, None),
        };
        let text = word.trim();
        if text.is_empty() {
            return Err(KeywordError::Empty);
        }
        if text.chars().count() > MAX_KEYWORD_CHARS {
            return Err(KeywordError::TooLong);
        }
        if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(KeywordError::BadCharacter);
        }
        let mut manual: Vec<String> = Vec::new();
        for part in spellings.into_iter().flat_map(|s| s.split('/')) {
            if part.trim().is_empty() {
                continue;
            }
            let spelling = normalize_spelling(part).ok_or(KeywordError::BadSpelling)?;
            if !manual.contains(&spelling) {
                manual.push(spelling);
            }
        }
        Ok(Self::build(text.to_owned(), manual))
    }

    /// Derives the pinyin forms again (used when the index is read: the stored forms are trusted, but a hand edit that dropped them is repaired).
    #[cfg(feature = "gallery")]
    pub(crate) fn build(text: String, manual: Vec<String>) -> Self {
        let (mut pinyin, initials) = derive(&text);
        for spelling in &manual {
            if !pinyin.contains(spelling) {
                pinyin.push(spelling.clone());
            }
        }
        Self { text, manual, pinyin, initials }
    }

    /// A keyword with the forms exactly as the index stores them (the Gateway, which has no pinyin table, reads them this way).
    pub fn stored(text: String, manual: Vec<String>, pinyin: Vec<String>, initials: Vec<String>) -> Self {
        Self { text, manual, pinyin, initials }
    }

    /// The keyword as the person types it back: `word` or `word=spelling/spelling`.
    pub fn spec(&self) -> String {
        if self.manual.is_empty() {
            self.text.clone()
        } else {
            format!("{}={}", self.text, self.manual.join("/"))
        }
    }

    /// The characters match: equal ignoring ASCII case.
    pub fn matches_text(&self, text: &str) -> bool {
        !text.is_empty() && self.text.eq_ignore_ascii_case(text)
    }

    /// The typed pinyin letters (already lowercase `a-z`) equal a full reading, or equal the initials of a reading when at least [`MIN_INITIALS`] were typed.
    pub fn matches_letters(&self, letters: &str) -> bool {
        if letters.is_empty() {
            return false;
        }
        self.pinyin.iter().any(|p| p == letters) || (letters.chars().count() >= MIN_INITIALS && self.initials.iter().any(|i| i == letters))
    }
}

/// Parses a list of specs: trims, drops blanks, removes keywords that repeat (ignoring ASCII case), and refuses more than [`MAX_KEYWORDS`]. The first error wins.
#[cfg(feature = "gallery")]
pub fn parse_list<'a>(specs: impl IntoIterator<Item = &'a str>) -> Result<Vec<Keyword>, KeywordError> {
    let mut out: Vec<Keyword> = Vec::new();
    for spec in specs {
        if spec.trim().is_empty() {
            continue;
        }
        let keyword = Keyword::parse(spec)?;
        if let Some(same) = out.iter_mut().find(|k| k.text.eq_ignore_ascii_case(&keyword.text)) {
            // The same word twice: the later spelling list wins when it has one.
            if !keyword.manual.is_empty() {
                *same = keyword;
            }
            continue;
        }
        out.push(keyword);
    }
    if out.len() > MAX_KEYWORDS {
        return Err(KeywordError::TooMany);
    }
    Ok(out)
}

#[cfg(feature = "gallery")]
/// One unit of a keyword: the ways it can be pronounced and the initial each way gives.
struct Unit {
    readings: Vec<(String, String)>,
}

#[cfg(feature = "gallery")]
fn units(text: &str) -> Vec<Unit> {
    let mut out: Vec<Unit> = Vec::new();
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut Vec<Unit>| {
        if !run.is_empty() {
            let word = std::mem::take(run).to_ascii_lowercase();
            out.push(Unit { readings: vec![(word.clone(), word)] });
        }
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            run.push(c);
            continue;
        }
        flush(&mut run, &mut out);
        let Some(multi) = c.to_pinyin_multi() else { continue };
        let mut readings: Vec<(String, String)> = Vec::new();
        for reading in multi {
            let plain: String = reading.plain().chars().map(|ch| if ch == 'ü' { 'v' } else { ch }).collect();
            let initial: String = plain.chars().take(1).collect();
            if !readings.iter().any(|(p, _)| *p == plain) {
                readings.push((plain, initial));
            }
        }
        if !readings.is_empty() {
            out.push(Unit { readings });
        }
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(feature = "gallery")]
/// All readings of `text` (capped) as (full pinyin, initials) lists, each without repeats.
#[cfg(feature = "gallery")]
fn derive(text: &str) -> (Vec<String>, Vec<String>) {
    let mut variants: Vec<(String, String)> = vec![(String::new(), String::new())];
    let mut any = false;
    for unit in units(text) {
        any = true;
        let mut next: Vec<(String, String)> = Vec::new();
        'outer: for (full, initials) in &variants {
            for (p, i) in &unit.readings {
                next.push((format!("{full}{p}"), format!("{initials}{i}")));
                if next.len() >= MAX_VARIANTS {
                    break 'outer;
                }
            }
        }
        variants = next;
    }
    if !any {
        return (Vec::new(), Vec::new());
    }
    let mut full: Vec<String> = Vec::new();
    let mut initials: Vec<String> = Vec::new();
    for (p, i) in variants {
        if !full.contains(&p) {
            full.push(p);
        }
        if !initials.contains(&i) {
            initials.push(i);
        }
    }
    (full, initials)
}

#[cfg(all(test, feature = "gallery"))]
mod tests {
    use super::*;

    #[test]
    fn a_chinese_keyword_gets_full_pinyin_and_initials() {
        let k = Keyword::parse("变化").unwrap();
        assert!(k.pinyin.contains(&"bianhua".to_owned()));
        assert!(k.initials.contains(&"bh".to_owned()));
        assert!(k.matches_text("变化"));
        assert!(k.matches_letters("bianhua"));
        assert!(k.matches_letters("bh"));
    }

    #[test]
    fn a_character_with_several_readings_keeps_all_of_them() {
        let k = Keyword::parse("还没").unwrap();
        assert!(k.pinyin.contains(&"haimei".to_owned()), "{:?}", k.pinyin);
        assert!(k.pinyin.contains(&"huanmei".to_owned()), "{:?}", k.pinyin);
        // the combination of the first readings comes first
        assert_eq!(k.pinyin[0], "haimei");
        assert!(k.pinyin.len() <= MAX_VARIANTS && k.initials.len() <= MAX_VARIANTS);
    }

    #[test]
    fn a_long_keyword_with_many_heteronyms_stays_within_the_cap() {
        let k = Keyword::parse("还行长数得了乐").unwrap();
        assert!(k.pinyin.len() <= MAX_VARIANTS);
        assert!(k.initials.len() <= MAX_VARIANTS);
        assert!(!k.pinyin.is_empty());
    }

    #[test]
    fn u_umlaut_is_written_as_v_like_the_composition() {
        let k = Keyword::parse("女").unwrap();
        assert!(k.pinyin.contains(&"nv".to_owned()));
        assert!(k.matches_letters("nv"));
        let k = Keyword::parse("绿色").unwrap();
        assert!(k.matches_letters("lvse"));
    }

    #[test]
    fn initials_match_only_from_two_letters_and_only_as_a_whole() {
        let k = Keyword::parse("猫").unwrap();
        assert!(k.matches_letters("mao"));
        assert!(!k.matches_letters("m"), "one letter never matches by initials");
        let k = Keyword::parse("变化").unwrap();
        assert!(!k.matches_letters("b"));
        assert!(!k.matches_letters("bian"), "a part of the full pinyin is not a match");
        assert!(!k.matches_letters("bianh"));
        let k = Keyword::parse("晚安哦").unwrap();
        assert!(k.matches_letters("wao"));
        assert!(!k.matches_letters("wa"), "a prefix of the initials is not a match");
    }

    #[test]
    fn an_english_keyword_stands_for_itself() {
        let k = Keyword::parse("OK").unwrap();
        assert!(k.matches_text("ok"));
        assert!(k.matches_text("OK"));
        assert!(k.matches_letters("ok"));
        let k = Keyword::parse("猫cat").unwrap();
        assert!(k.pinyin.contains(&"maocat".to_owned()));
        assert!(k.initials.contains(&"mcat".to_owned()));
    }

    #[test]
    fn characters_without_pinyin_are_left_out_of_it() {
        let k = Keyword::parse("好😀").unwrap();
        assert_eq!(k.pinyin, vec!["hao".to_owned()]);
        let k = Keyword::parse("😀").unwrap();
        assert!(k.pinyin.is_empty() && k.initials.is_empty());
        assert!(k.matches_text("😀"));
        assert!(!k.matches_letters("ab"));
    }

    #[test]
    fn a_hand_written_spelling_is_added_to_the_full_pinyin_only() {
        let k = Keyword::parse("鸡你太美=jntm/ji ni tai mei").unwrap();
        assert_eq!(k.manual, vec!["jntm".to_owned(), "jinitaimei".to_owned()]);
        assert!(k.matches_letters("jntm"));
        assert!(k.matches_letters("jinitaimei"));
        assert_eq!(k.spec(), "鸡你太美=jntm/jinitaimei");
        assert_eq!(Keyword::parse(&k.spec()).unwrap(), k);
        assert_eq!(Keyword::parse("好=ha3o"), Err(KeywordError::BadSpelling));
    }

    #[test]
    fn bad_keywords_are_refused_with_a_reason() {
        assert_eq!(Keyword::parse("   "), Err(KeywordError::Empty));
        assert_eq!(Keyword::parse("a b"), Err(KeywordError::BadCharacter));
        assert_eq!(Keyword::parse(&"字".repeat(MAX_KEYWORD_CHARS + 1)), Err(KeywordError::TooLong));
        assert!(Keyword::parse(&"字".repeat(MAX_KEYWORD_CHARS)).is_ok());
    }

    #[test]
    fn a_list_drops_blanks_and_repeats_and_has_a_limit() {
        let list = parse_list(["猫", " ", "Cat", "cat", "猫"]).unwrap();
        let texts: Vec<_> = list.iter().map(|k| k.text.as_str()).collect();
        assert_eq!(texts, ["猫", "Cat"]);
        let many: Vec<String> = (0..=MAX_KEYWORDS).map(|n| format!("词{n}")).collect();
        assert_eq!(parse_list(many.iter().map(String::as_str)), Err(KeywordError::TooMany));
    }
}
