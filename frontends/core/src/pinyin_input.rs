//! Pinyin input mode: setting `pinyin-input` (decision 0046 / ADR 0046).
//!
//! Source: the `pinyin-input` file in the configuration directory (`$XDG_CONFIG_HOME/pinshuo/pinyin-input`, or `~/.config/pinshuo/pinyin-input` when unset),
//! where the first word is:
//! - `classic` (default): one synchronous round trip per key press; preedit is in the application, exactly as before;
//! - `panel`: panel input. Key presses are echoed locally (decision 0021 / ADR 0021), the segment bar is on the candidate card, text is split into per-character blocks automatically, and clicking one character changes only that block (decision 0046 / ADR 0046).
//!
//! A missing or unreadable file, or unrecognized content, means `classic`. It is re-read before each composition segment starts, so a change takes effect with the next segment;
//! it does not switch during a composition in progress. `panel` also requires the candidate card to be available and the input field not to be a sensitive field; if not met, the segment uses `classic`.

use crate::config_files::read_config_file;

/// Name of the settings file in the configuration directory.
pub const PINYIN_INPUT_FILE: &str = "pinyin-input";

/// Whether the file content (the first word) is "panel" (case-sensitive, consistent with the value table of `pinshuo-config`). Pure function, for tests.
pub fn is_panel(file_text: &str) -> bool {
    file_text.split_whitespace().next() == Some("panel")
}

/// Whether the setting currently requests panel input (only the setting is considered, not whether the card is available).
pub fn panel_requested() -> bool {
    read_config_file(PINYIN_INPUT_FILE)
        .is_some_and(|text| is_panel(text.lines().next().unwrap_or("")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_word_panel_selects_the_panel() {
        assert!(is_panel("panel\n"));
        assert!(is_panel("  panel extra"));
        assert!(!is_panel(""));
        assert!(!is_panel("Panel"));
        assert!(!is_panel("classic"));
        assert!(!is_panel("panels"));
        assert!(!is_panel("my panel"), "only the first word counts");
    }
}
