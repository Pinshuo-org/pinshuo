//! The voice engine that the frontend asks the Gateway to use each time the voice key is held (the "engine switch" when there are several engines; see `docs/decisions/0007`).
//! Corresponds to the C++ `speech-engines.*`.
//!
//! Source: the environment variable `PINSHUO_SPEECH_ENGINES` (takes priority when non-empty), otherwise the `speech-engines` file in the configuration directory
//! (`$XDG_CONFIG_HOME/pinshuo/speech-engines`, or `~/.config/pinshuo/speech-engines` when `XDG_CONFIG_HOME` is not set).
//! The content is engine ids (i.e. the ids of backends in `gateway.toml`), separated by `,`, `+` or whitespace, e.g. `doubao,sensevoice`.
//! Re-read on every press, so a setting change takes effect on the next press. With no preference an empty table is returned and the Gateway uses all configured engines.
//!
//! Continuous recording can have its own list (`PINSHUO_SPEECH_ENGINES_CONTINUOUS`, then the file `speech-engines-continuous`; decision 0080). Without one it uses the list above.

use crate::config_files::read_config_file;

pub const SPEECH_ENGINES_ENV: &str = "PINSHUO_SPEECH_ENGINES";
pub const SPEECH_ENGINES_FILE: &str = "speech-engines";
pub const CONTINUOUS_ENGINES_ENV: &str = "PINSHUO_SPEECH_ENGINES_CONTINUOUS";
pub const CONTINUOUS_ENGINES_FILE: &str = "speech-engines-continuous";

fn is_separator(c: char) -> bool {
    matches!(
        c,
        ',' | '+' | ' ' | '\t' | '\n' | '\r' | '\u{0b}' | '\u{0c}'
    )
}

/// Splits a text into engine ids: separated by `,`, `+` and whitespace, leading and trailing whitespace trimmed, empty items dropped, de-duplicated by first occurrence, original order kept.
/// Unknown ids are kept as is (backend ids are defined by the user); only trimming and de-duplication are applied. The old name `local` is now `sensevoice`, and is still recognized.
pub fn parse_speech_engines(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for part in text.split(is_separator).filter(|part| !part.is_empty()) {
        let id = if part == "local" { "sensevoice" } else { part };
        if !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_string());
        }
    }
    ids
}

/// Gets the preference from the given sources (for tests): if the environment variable parses to a non-empty result, use it; otherwise use the file content; if neither, return an empty table.
pub fn speech_engine_preference_from(env: Option<&str>, file: Option<&str>) -> Vec<String> {
    if let Some(env) = env {
        let from_env = parse_speech_engines(env);
        if !from_env.is_empty() {
            return from_env;
        }
    }
    file.map(parse_speech_engines).unwrap_or_default()
}

/// Reads one list from its environment variable and file.
fn read_preference(env: &str, file: &str) -> Vec<String> {
    // When the environment variable gives a non-empty result, the file need not be read.
    if let Ok(env) = std::env::var(env) {
        let from_env = parse_speech_engines(&env);
        if !from_env.is_empty() {
            return from_env;
        }
    }
    read_config_file(file)
        .map(|text| parse_speech_engines(&text))
        .unwrap_or_default()
}

/// Reads the current preference for hold to speak.
pub fn read_speech_engine_preference() -> Vec<String> {
    read_preference(SPEECH_ENGINES_ENV, SPEECH_ENGINES_FILE)
}

/// Reads the current preference for continuous recording: its own list, or the hold-to-speak one when it has none.
pub fn read_continuous_engine_preference() -> Vec<String> {
    let own = read_preference(CONTINUOUS_ENGINES_ENV, CONTINUOUS_ENGINES_FILE);
    if own.is_empty() {
        read_speech_engine_preference()
    } else {
        own
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(text: &str) -> Vec<String> {
        parse_speech_engines(text)
    }

    #[test]
    fn splits_on_comma_plus_and_whitespace() {
        assert_eq!(ids("doubao,sensevoice"), ["doubao", "sensevoice"]);
        assert_eq!(ids("doubao+sensevoice"), ["doubao", "sensevoice"]);
        assert_eq!(ids("  doubao \t sensevoice\n"), ["doubao", "sensevoice"]);
        assert_eq!(ids("a, b +c\r\nd"), ["a", "b", "c", "d"]);
    }

    #[test]
    fn drops_empty_items_and_deduplicates_by_first_occurrence() {
        assert_eq!(ids(",,a,,b,"), ["a", "b"]);
        assert_eq!(ids("b,a,b,a"), ["b", "a"]);
        assert!(ids("").is_empty());
        assert!(ids(" ,+ \n").is_empty());
    }

    #[test]
    fn keeps_unknown_ids_as_written() {
        assert_eq!(ids("My-Engine_2,xunfei"), ["My-Engine_2", "xunfei"]);
    }

    #[test]
    fn the_old_name_local_means_sensevoice() {
        assert_eq!(ids("local"), ["sensevoice"]);
        assert_eq!(ids("local,sensevoice"), ["sensevoice"]);
        assert_eq!(ids("doubao,local"), ["doubao", "sensevoice"]);
        assert_eq!(ids("locale"), ["locale"]);
    }

    #[test]
    fn the_environment_wins_only_when_it_gives_something() {
        assert_eq!(
            speech_engine_preference_from(Some("a,b"), Some("c")),
            ["a", "b"]
        );
        assert_eq!(speech_engine_preference_from(Some(" , "), Some("c")), ["c"]);
        assert_eq!(speech_engine_preference_from(None, Some("c d")), ["c", "d"]);
        assert!(speech_engine_preference_from(None, None).is_empty());
        assert!(speech_engine_preference_from(Some(""), Some("")).is_empty());
    }
}
