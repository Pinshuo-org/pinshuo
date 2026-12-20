//! Translation directions for voice translation (decision 0066): the table of languages a direction may name, and reading and writing of a direction and of the list of directions.
//!
//! A direction is `<source>-<target>`: two different language codes from [`LANGUAGES`], such as `zh-en`. The table holds, for each code, the full name that goes into the instruction of the translation
//! flow ("English", "Chinese"). Only Chinese and English are in it: the owner wants no other language yet (2026-12-20). Adding one is a table entry, a measurement and a decision.
//!
//! Reading is loose (case and surrounding space are ignored, entries that are not directions are dropped) and writing is strict (decision 0038); the rules for the settings are in `settings.rs`.

/// A language a direction may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// Lower-case ISO 639-1 code, as written in a direction.
    pub code: &'static str,
    /// The full English name that goes into the instruction of the flow ("Translate the following text into <name>.").
    pub name: &'static str,
}

/// The languages a direction may name.
pub const LANGUAGES: &[Language] = &[Language { code: "zh", name: "Chinese" }, Language { code: "en", name: "English" }];

/// The list of directions when nothing is set: every pair of languages in the table, Chinese to English first.
pub const DEFAULT_DIRECTIONS: &str = "zh-en,en-zh";

/// The word for "translation is off", the first choice of the toolbar button.
pub const OFF: &str = "off";

/// The language with this code (case-insensitive).
pub fn language(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.code.eq_ignore_ascii_case(code.trim()))
}

/// One direction: from `source` to `target`, which are different.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Direction {
    pub source: &'static Language,
    pub target: &'static Language,
}

impl Direction {
    /// The canonical form, `zh-en`.
    pub fn code(&self) -> String {
        format!("{}-{}", self.source.code, self.target.code)
    }
}

/// Reads one direction. `None` when it is not two different known codes joined by `-`. Case and surrounding space are ignored.
pub fn parse_direction(text: &str) -> Option<Direction> {
    let (source, target) = text.trim().split_once('-')?;
    let (source, target) = (language(source)?, language(target)?);
    (source != target).then_some(Direction { source, target })
}

/// Reads a list of directions separated by commas, plus signs or whitespace. Returns the valid ones (de-duplicated, order kept) and the words that were dropped.
pub fn parse_directions(text: &str) -> (Vec<Direction>, Vec<String>) {
    let mut found: Vec<Direction> = Vec::new();
    let mut bad = Vec::new();
    for word in text.split(|c: char| c == ',' || c == '+' || c.is_whitespace()).filter(|w| !w.is_empty()) {
        match parse_direction(word) {
            Some(direction) if !found.contains(&direction) => found.push(direction),
            Some(_) => {}
            None => bad.push(word.to_string()),
        }
    }
    (found, bad)
}

/// The canonical text of a list: codes joined by commas.
pub fn join(directions: &[Direction]) -> String {
    directions.iter().map(Direction::code).collect::<Vec<_>>().join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_direction_names_two_different_known_languages() {
        let d = parse_direction(" ZH-en ").unwrap();
        assert_eq!((d.source.code, d.target.name, d.code().as_str()), ("zh", "English", "zh-en"));
        assert!(parse_direction("zh-zh").is_none(), "a language is not translated into itself");
        assert!(parse_direction("zh-fr").is_none(), "French is not in the table");
        assert!(parse_direction("zhen").is_none());
        assert!(parse_direction("zh-en-zh").is_none());
        assert!(parse_direction("off").is_none());
    }

    #[test]
    fn a_list_drops_what_is_not_a_direction_and_keeps_the_order() {
        let (found, bad) = parse_directions("en-zh, ZH-EN fr-en en-zh+zh-en");
        assert_eq!(join(&found), "en-zh,zh-en");
        assert_eq!(bad, vec!["fr-en".to_string()]);
    }

    #[test]
    fn the_default_list_is_every_pair_in_the_table() {
        let (found, bad) = parse_directions(DEFAULT_DIRECTIONS);
        assert!(bad.is_empty());
        assert_eq!(found.len(), LANGUAGES.len() * (LANGUAGES.len() - 1));
    }
}
