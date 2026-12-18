//! Key name of "hold to speak". Corresponds to the C++ `voice-key.*`. Each of the two frontends parses it into its own framework's key value (fcitx5's KeySym, IBus's keyval);
//! this module only handles getting the name.
//!
//! Source: the environment variable `PINSHUO_VOICE_KEY` (when non-empty, only it is used), otherwise the `voice-key` file in the configuration directory (`~/.config/pinshuo/voice-key`,
//! written by the "shortcut" page of the settings panel). Names are X11 key names, e.g. `Alt_R`, `Shift_R`, `Pause`.
//! With no setting, an empty string is returned and the frontend uses the default right Alt (`Alt_R`).
//! The frontend runs for a long time, so it cannot read the name only once at load: [`VoiceKeyWatcher`] checks again after a short interval while handling key presses. If the key is changed in the settings panel,
//! the next key press (waiting at most one interval) takes effect, with no restart. The environment variable is fixed when the process starts, so changing it still requires a restart.

use std::time::{Duration, Instant};

use crate::config_files::read_config_file;

pub const VOICE_KEY_ENV: &str = "PINSHUO_VOICE_KEY";
pub const VOICE_KEY_FILE: &str = "voice-key";

const SPACES: [char; 6] = [' ', '\t', '\r', '\n', '\u{0b}', '\u{0c}'];

/// Turns a text into a key name: takes the first whitespace-separated word; returns an empty string if it is all whitespace.
pub fn parse_voice_key_name(text: &str) -> String {
    text.split(SPACES)
        .find(|word| !word.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Gets the key name from the given sources (for tests): if the environment variable is non-empty it is used (even if invalid, the frontend falls back to the default); otherwise the file content; if neither, returns an empty string.
/// Second return value: whether the name came from the environment variable (for logs).
pub fn voice_key_name_from(env: Option<&str>, file: Option<&str>) -> (String, bool) {
    if let Some(env) = env {
        let name = parse_voice_key_name(env);
        if !name.is_empty() {
            return (name, true);
        }
    }
    (file.map(parse_voice_key_name).unwrap_or_default(), false)
}

/// The currently configured key name, and whether it came from the environment variable.
pub fn read_voice_key_name() -> (String, bool) {
    let env = std::env::var(VOICE_KEY_ENV).ok();
    let from_env = voice_key_name_from(env.as_deref(), None);
    if from_env.1 {
        return from_env;
    }
    voice_key_name_from(None, read_config_file(VOICE_KEY_FILE).as_deref())
}

/// Re-reads the key name after an interval, and reports only when the name has changed. Not thread-safe; use it on the thread that handles key presses.
pub struct VoiceKeyWatcher {
    first: bool,
    checked: Instant,
    last: String,
}

impl VoiceKeyWatcher {
    pub const INTERVAL: Duration = Duration::from_millis(1000);

    pub fn new() -> Self {
        Self {
            first: true,
            checked: Instant::now(),
            last: String::new(),
        }
    }

    /// The first call always returns `Some` (giving the key name at startup, possibly an empty string). Afterwards, if less than [`Self::INTERVAL`] has passed since the last check, it returns `None` directly;
    /// once the interval has passed, it re-reads, and returns `Some(new name)` if the key name differs from the one last returned.
    pub fn changed(&mut self) -> Option<String> {
        self.changed_at(Instant::now(), read_voice_key_name)
    }

    /// Same as [`Self::changed`], but the time and the reading method are supplied by the caller (for tests).
    pub fn changed_at(
        &mut self,
        now: Instant,
        read: impl FnOnce() -> (String, bool),
    ) -> Option<String> {
        if !self.first && now.saturating_duration_since(self.checked) < Self::INTERVAL {
            return None;
        }
        let (current, _) = read();
        self.checked = now;
        if !self.first && current == self.last {
            return None;
        }
        self.first = false;
        self.last = current.clone();
        Some(current)
    }
}

impl Default for VoiceKeyWatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_first_word() {
        assert_eq!(parse_voice_key_name("Alt_R"), "Alt_R");
        assert_eq!(parse_voice_key_name("  Pause \n"), "Pause");
        assert_eq!(parse_voice_key_name("Shift_R extra words"), "Shift_R");
        assert_eq!(parse_voice_key_name("\n\tF9\r\n"), "F9");
    }

    #[test]
    fn blank_text_gives_an_empty_name() {
        assert_eq!(parse_voice_key_name(""), "");
        assert_eq!(parse_voice_key_name(" \t\r\n"), "");
    }

    #[test]
    fn the_environment_wins_even_when_the_name_is_bogus() {
        assert_eq!(
            voice_key_name_from(Some("NoSuchKey"), Some("Pause")),
            ("NoSuchKey".to_string(), true)
        );
        assert_eq!(
            voice_key_name_from(Some("   "), Some("Pause")),
            ("Pause".to_string(), false)
        );
        assert_eq!(
            voice_key_name_from(None, Some("Pause")),
            ("Pause".to_string(), false)
        );
        assert_eq!(voice_key_name_from(None, None), (String::new(), false));
    }

    #[test]
    fn the_watcher_reports_the_first_reading_then_only_changes() {
        let mut watcher = VoiceKeyWatcher::new();
        let t0 = Instant::now();
        fn name(s: &'static str) -> impl FnOnce() -> (String, bool) {
            move || (s.to_string(), false)
        }
        // The first call always reports, even if empty.
        assert_eq!(watcher.changed_at(t0, name("")), Some(String::new()));
        // Within the interval: does not read, even if the file has changed.
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(999), name("Pause")),
            None
        );
        // Interval has passed: reads the new name and reports it.
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(1000), name("Pause")),
            Some("Pause".to_string())
        );
        // Interval passed again, name unchanged: does not report.
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(2500), name("Pause")),
            None
        );
        // Changing back to empty is also a change.
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(4000), name("")),
            Some(String::new())
        );
    }

    #[test]
    fn a_skipped_check_does_not_move_the_interval() {
        let mut watcher = VoiceKeyWatcher::new();
        let t0 = Instant::now();
        watcher.changed_at(t0, || ("A".to_string(), false));
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(600), || ("B".to_string(), false)),
            None
        );
        // 1000 ms have passed since the last real check (t0): read and report B.
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(1000), || (
                "B".to_string(),
                false
            )),
            Some("B".to_string())
        );
    }
}
