//! The pinyin backend that the frontend asks the Gateway to use at the start of each pinyin composition (the "engine switch" when several pinyin backends exist; see `docs/decisions/0025`).
//! Modeled on `speech_engines`: the source is the environment variable `PINSHUO_PINYIN_ENGINES` (takes priority when non-empty), otherwise the `pinyin-engines` file in the configuration directory
//! (`$XDG_CONFIG_HOME/pinshuo/pinyin-engines`, or `~/.config/pinshuo/pinyin-engines` when `XDG_CONFIG_HOME` is not set).
//! The content is backend ids (i.e. the ids of backends in `gateway.toml`), separated by `,`, `+` or whitespace, e.g. `doubao,wanxiang`.
//! It is re-read on every key press (the Gateway only adopts it on the first key press of a composition), so a setting change takes effect on the next composition.
//! With no preference, an empty table is returned and the Gateway uses all configured pinyin backends.

use crate::config_files::read_config_file;

pub const PINYIN_ENGINES_ENV: &str = "PINSHUO_PINYIN_ENGINES";
pub const PINYIN_ENGINES_FILE: &str = "pinyin-engines";

fn is_separator(c: char) -> bool {
    matches!(c, ',' | '+' | ' ' | '\t' | '\n' | '\r' | '\u{0b}' | '\u{0c}')
}

/// Splits a text into backend ids: separated by `,`, `+` and whitespace, empty items dropped, de-duplicated by first occurrence, original order kept. Unknown ids are kept as is.
pub fn parse_pinyin_engines(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for part in text.split(is_separator).filter(|part| !part.is_empty()) {
        if !ids.iter().any(|seen| seen == part) {
            ids.push(part.to_string());
        }
    }
    ids
}

/// Gets the preference from the given sources (for tests): if the environment variable parses to a non-empty result, use it; otherwise use the file content; if neither, return an empty table.
pub fn pinyin_engine_preference_from(env: Option<&str>, file: Option<&str>) -> Vec<String> {
    if let Some(env) = env {
        let from_env = parse_pinyin_engines(env);
        if !from_env.is_empty() {
            return from_env;
        }
    }
    file.map(parse_pinyin_engines).unwrap_or_default()
}

/// Reads the current preference.
pub fn read_pinyin_engine_preference() -> Vec<String> {
    let env = std::env::var(PINYIN_ENGINES_ENV).ok();
    if let Some(env) = env.as_deref() {
        let from_env = parse_pinyin_engines(env);
        if !from_env.is_empty() {
            return from_env;
        }
    }
    read_config_file(PINYIN_ENGINES_FILE)
        .map(|text| parse_pinyin_engines(&text))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_comma_plus_and_whitespace_and_deduplicates() {
        assert_eq!(parse_pinyin_engines("doubao,wanxiang"), ["doubao", "wanxiang"]);
        assert_eq!(parse_pinyin_engines(" a+b \t c\n"), ["a", "b", "c"]);
        assert_eq!(parse_pinyin_engines(",,b,a,b,"), ["b", "a"]);
        assert!(parse_pinyin_engines(" ,+ ").is_empty());
    }

    #[test]
    fn keeps_unknown_ids_as_written() {
        assert_eq!(parse_pinyin_engines("My-Engine_2,sogou"), ["My-Engine_2", "sogou"]);
        // Unlike voice, there is no old name to migrate here: `local` is just `local`.
        assert_eq!(parse_pinyin_engines("local"), ["local"]);
    }

    #[test]
    fn the_environment_wins_only_when_it_gives_something() {
        assert_eq!(pinyin_engine_preference_from(Some("a,b"), Some("c")), ["a", "b"]);
        assert_eq!(pinyin_engine_preference_from(Some(" , "), Some("c")), ["c"]);
        assert_eq!(pinyin_engine_preference_from(None, Some("c d")), ["c", "d"]);
        assert!(pinyin_engine_preference_from(None, None).is_empty());
    }
}
