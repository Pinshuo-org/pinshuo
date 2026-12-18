//! Who draws the pinyin candidate window: the setting "candidate window style" (the "pinyin input" page of the settings panel). Corresponds to the C++ `candidate-ui.*`.
//!
//! Source: the `candidate-ui` file in the configuration directory (`$XDG_CONFIG_HOME/pinshuo/candidate-ui`, or `~/.config/pinshuo/candidate-ui` when `XDG_CONFIG_HOME` is not set),
//! where the first word is:
//! - `custom` (default): Pinshuo's own candidate card (UI helper process); while the card is shown, the system candidate window is not shown;
//! - `system`: no candidate card; only the input framework's own preedit and candidate window are used.
//!
//! A missing or unreadable file, or unrecognized content, means custom. It is re-read before every card is shown, so a change takes effect on the next key.

use crate::config_files::read_config_file;

/// Name of the settings file in the configuration directory.
pub const CANDIDATE_UI_FILE: &str = "candidate-ui";

/// Whether the file content (the first word) is "system" (case-sensitive, consistent with the settings panel). Everything else counts as custom. Pure function, for tests.
pub fn candidate_ui_is_system(file_text: &str) -> bool {
    file_text.split_whitespace().next() == Some("system")
}

/// Whether Pinshuo's own candidate card is used right now (the setting is not system).
pub fn custom_candidates_enabled() -> bool {
    match read_config_file(CANDIDATE_UI_FILE) {
        None => true,
        // Only the first line is read: the first word is in it.
        Some(text) => !candidate_ui_is_system(text.lines().next().unwrap_or("")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_word_system_selects_the_system_candidates() {
        assert!(candidate_ui_is_system("system\n"));
        assert!(candidate_ui_is_system("  system extra"));
        assert!(candidate_ui_is_system("\t system"));
        assert!(!candidate_ui_is_system(""));
        assert!(!candidate_ui_is_system("   \n"));
        assert!(!candidate_ui_is_system("System"));
        assert!(!candidate_ui_is_system("custom"));
        assert!(!candidate_ui_is_system("garbage"));
        assert!(!candidate_ui_is_system("systemic"));
        assert!(!candidate_ui_is_system("my system"), "only the first word counts");
    }
}
