//! User settings: the voice panel's size, position and screen, and prompt sounds (on/off, sound style, volume).
//! Taijie stores these as single-word files in the config directory, written by its settings panel (`taijie-settings`). Here they are also stored as files; the settings panel is
//! `settings_panel.rs` and `qml/SettingsPanel.qml`, which read and write exactly the files in the table below:
//! Files live in `$XDG_CONFIG_HOME/pinshuo/` (default `~/.config/pinshuo/`); a non-empty environment variable takes priority over the file.
//!
//! | File (`~/.config/pinshuo/`) | Environment variable | Content |
//! | --- | --- | --- |
//! | `voice-size` | `PINSHUO_VOICE_SIZE` | `small` (default), `medium`, `large`, `xlarge` (70% of the screen width) |
//! | `voice-fork-frame` | — | Frame around the fork column under the pointer: `blink` (default), `slow`, `fast`, `steady`, `off` |
//! | `voice-fork-frame-color` | — | `yellow` (default), `green`, `blue`, `red`, `white` |
//! | `voice-fork-prechain` | — | `on` (default), `off`: the fork view chains the columns it is sure of in advance, and keeps one card in ten as a comparison (decision 0095) |
//! | `voice-fork-homophone` | — | `off` (default), `on`: a click on a homophone reading in the fork view also picks it at the other unpicked places |
//! | `voice-position` | `PINSHUO_VOICE_POSITION` | `upper-middle` (default, 12% of the screen height from the top), `middle`, `lower-middle` |
//! | `voice-screen` | `PINSHUO_VOICE_SCREENS` | Screen preference: comma-separated. A number is the screen's position (from 1, see `--list-screens`); anything else is an output name. The first one that is connected is used |
//! | `voice-suffix-enabled`, `voice-suffix-text` | — | Off and empty by default. When the switch is `on` and the single-line text is not empty, the frontend appends the text in full-width parentheses `（text）` when the final speech lands on screen |
//! | `voice-commit-option-suffix`, `voice-commit-option-translate` | — | `on` by default. Whether the choice card offers the suffix and translation switches after its commit button (decision 0090) |
//! | `voice-suffix-blacklist` | — | Empty by default. Comma-separated program ids (such as `qq`; case-insensitive, whole-string match). No suffix is appended when the current program is in the list (only fcitx5 can get the program id) |
//! | `voice-sound-start`, `voice-sound-done` | `PINSHUO_VOICE_SOUND` (`off`, `start`, `done`) | `off` turns them off; no file, or any other content, means on |
//! | `voice-sound-style`, `voice-sound-volume` | — | Sound style name (default `woodblock`), volume `low`/`medium`/`high` (default `medium`); unrecognized content falls back to the default |
//! | `toolbar` | — | `off` turns the floating toolbar off; no file, or any other content, means on (see `toolbar.rs`) |
//! | `symbol-width` | — | Symbol width: `half` (default, half-width) or `full` (full-width). The toolbar's full/half button writes it; the frontend reads it before a symbol key when there is no composition (`crates/pinshuo-symbols`, `frontends/core/src/symbol_settings.rs`). Only `full` means full-width |
//! | `punctuation` | — | Punctuation style: `english` (default) or `chinese` (Chinese punctuation `，。！？` etc., quotes in pairs). The toolbar's punctuation button writes it, read the same way. Only `chinese` means Chinese punctuation |
//! | `candidate-ui` | — | Pinyin candidate window style: `custom` (default) uses Pinshuo's own candidate card; `system` uses only the input method framework's own candidate window. Unrecognized content falls back to the default. The frontend rereads it before each card is sent |
//! | `candidate-theme`, `candidate-scheme` | — | Candidate card colors: theme `system` (default, colors follow the system), one of the five built-in themes (`dai`, `indigo`, `amber`, `rouge`, `moss`) or the id of a custom theme file `themes/<id>.json` in the config directory (decision 0073; each theme has a light and a dark version); light/dark `auto` (default, follows the system), `light` or `dark`. Unrecognized content falls back to the default. The card rereads it each time it appears (`theme.rs`) |
//! | `speech-engines-continuous` | `PINSHUO_SPEECH_ENGINES_CONTINUOUS` (same format) | Engines of continuous recording (decision 0080). Absent means the same as `speech-engines` |
//! | `speech-engines` | `PINSHUO_SPEECH_ENGINES` (separated by commas, plus signs or whitespace) | Preference for speech recognition engines, e.g. `doubao,sensevoice`. No file or no environment variable (or an empty list) means no preference: the Gateway uses all engines it is configured with. The six known ids are written in a fixed order; other ids (backends the user configured in the Gateway) are kept after them |
//! | `pinyin-engines` | `PINSHUO_PINYIN_ENGINES` (same format as above) | Preference for pinyin backends, e.g. `doubao,wanxiang` (decision 0025). No file or no environment variable (or an empty list) means no preference: the Gateway uses all pinyin backends it is configured with. The frontend rereads it on every key press; the Gateway adopts it on the first key of a composition, so a change takes effect with the next composition. Backends shown on the panel are written in display order; other ids are kept after them |
//!
//! The voice panel rereads these each time it appears, so a change takes effect the next time you speak. Pure logic, does not depend on Qt.

use std::path::{Path, PathBuf};

/// Config directory: `$XDG_CONFIG_HOME/pinshuo`, or `~/.config/pinshuo` if that is unset; on Windows it is `%APPDATA%\pinshuo` (the same place the TSF proxy reads symbol settings from).
/// The rules are written once, in `pinshuo-config` (decision 0038); the command-line `pinshuo` and the frontend core use the same copy.
pub fn config_dir() -> Option<PathBuf> {
    pinshuo_config::paths::config_dir()
}

/// The first word of the file (surrounding whitespace removed); no file, unreadable, or empty all give None.
pub fn read_word(base: Option<&Path>, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(base?.join(name)).ok()?;
    text.split_whitespace().next().map(str::to_owned)
}

/// Writes a settings file: writes a temporary file first and then renames it, so a crash never leaves a half-written file. Creates the directory if it is missing (0700).
pub fn write_text_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Whole text of the file, surrounding whitespace removed; no file or unreadable gives an empty string.
fn read_text(base: Option<&Path>, name: &str) -> String {
    base.and_then(|b| std::fs::read_to_string(b.join(name)).ok()).map(|t| t.trim().to_owned()).unwrap_or_default()
}

/// "Push to talk" key: environment variable.
pub const VOICE_KEY_ENV: &str = "PINSHUO_VOICE_KEY";
/// "Push to talk" key: config file, containing an X11 key name. The frontend (`frontends/core/src/voice_key.rs`) reads the same file: it reads once at startup, then rereads it at most one second after each key press, so a change needs no restart.
pub const VOICE_KEY_FILE: &str = "voice-key";
/// Key the frontend uses when there is no setting.
pub const DEFAULT_VOICE_KEY: &str = "Alt_R";

/// The effective "push to talk" key name and whether it came from the environment variable: a non-empty env var is used (its first word); otherwise the file's first word; if neither exists, the default is the right Alt key.
/// The key name is not checked: the frontend decides whether it is valid, and falls back to right Alt if not.
pub fn voice_key(env: Option<&str>, base: Option<&Path>) -> (String, bool) {
    if let Some(word) = env.and_then(|v| v.split_whitespace().next()) {
        return (word.to_owned(), true);
    }
    (read_word(base, VOICE_KEY_FILE).unwrap_or_else(|| DEFAULT_VOICE_KEY.to_owned()), false)
}

/// The values of `voice-fork-frame` and `voice-fork-frame-color`: (name, display name), the default first.
pub const FORK_FRAMES: [(&str, &str); 5] = [("blink", "闪烁"), ("slow", "慢闪"), ("fast", "快闪"), ("steady", "常亮"), ("off", "关闭")];
pub const FORK_FRAME_COLORS: [(&str, &str); 5] = [("yellow", "黄"), ("green", "绿"), ("blue", "蓝"), ("red", "红"), ("white", "白")];

/// The value of one of those two files; the default when it is missing or unknown.
pub fn fork_frame_word(base: Option<&Path>, name: &str, choices: &[(&str, &str)]) -> String {
    choice_word(base, name, &choices.iter().map(|c| c.0).collect::<Vec<_>>(), choices[0].0)
}

/// `voice-fork-prechain`: on unless the file says `off`.
pub fn fork_prechain(base: Option<&Path>) -> bool {
    choice_word(base, "voice-fork-prechain", &["on", "off"], "on") == "on"
}

/// `voice-fork-homophone`: off unless the file says `on`.
pub fn fork_homophone(base: Option<&Path>) -> bool {
    choice_word(base, "voice-fork-homophone", &["off", "on"], "off") == "on"
}

/// Level for a size name: 0 small, 1 medium, 2 large, 3 extra large; unrecognized gives None.
pub fn size_index(name: &str) -> Option<i32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "small" | "0" => Some(0),
        "medium" | "mid" | "1" => Some(1),
        "large" | "big" | "2" => Some(2),
        "xlarge" | "3" => Some(3),
        _ => None,
    }
}

/// Size level of the voice panel: the environment variable (only if it is a valid size), then the file, then small.
pub fn voice_size(env: Option<&str>, base: Option<&Path>) -> i32 {
    env.and_then(size_index).or_else(|| read_word(base, "voice-size").and_then(|w| size_index(&w))).unwrap_or(0)
}

/// Value for a position name: 1 upper-middle, 2 middle, 3 lower-middle (same numbering as `Appearance.fallback_position`); unrecognized gives None. Only the complete name is accepted (surrounding whitespace ignored).
pub fn position_index(name: &str) -> Option<i32> {
    match name.trim() {
        "upper-middle" => Some(1),
        "middle" => Some(2),
        "lower-middle" => Some(3),
        _ => None,
    }
}

/// Position of the voice panel: the environment variable (only if it is a valid position), then the file (whole text); if neither, 0 (the caller falls back to `Appearance`'s fallback position, upper-middle by default).
pub fn voice_position(env: Option<&str>, base: Option<&Path>) -> i32 {
    env.and_then(position_index).or_else(|| position_index(&read_text(base, "voice-position"))).unwrap_or(0)
}

/// The raw screen preference: a non-empty env var is used; otherwise the content of the `voice-screen` file; if neither, an empty string.
pub fn voice_screens(env: Option<&str>, base: Option<&Path>) -> String {
    match env {
        Some(e) if !e.trim().is_empty() => e.trim().to_owned(),
        _ => read_text(base, "voice-screen"),
    }
}

/// Items of the preference: comma-separated, whitespace ignored, empty items dropped.
pub fn parse_preference(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

/// Index of the first matching screen. An item made only of digits is its position in the screen list (from 1); other items are output names (must match exactly); items that match nothing are skipped.
pub fn choose_screen(tokens: &[String], names: &[String]) -> Option<usize> {
    for token in tokens {
        if token.is_ascii() && token.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(n) = token.parse::<usize>() {
                if n >= 1 && n <= names.len() {
                    return Some(n - 1);
                }
            }
        } else if let Some(i) = names.iter().position(|n| n == token) {
            return Some(i);
        }
    }
    None
}

/// One line of `--list-screens`: index, output name, size; the first one is the primary screen.
pub fn format_screen_row(number: usize, name: &str, width: i32, height: i32, primary: bool) -> String {
    format!("{number:>2}  {name:<10}  {width}x{height}{}", if primary { "  (primary)" } else { "" })
}

/// The effective sound setting (the kind that `sound::enabled` accepts): the environment variable is used if set;
/// otherwise the two switch files are checked, and whichever has `off` turns its sound off. Both on (or both files absent) is None.
pub fn sound_setting(env: Option<&str>, base: Option<&Path>) -> Option<String> {
    if let Some(e) = env {
        if !e.trim().is_empty() {
            return Some(e.trim().to_owned());
        }
    }
    let off = |name: &str| read_word(base, name).is_some_and(|w| w.eq_ignore_ascii_case("off"));
    match (off("voice-sound-start"), off("voice-sound-done")) {
        (true, true) => Some("off".into()),
        (true, false) => Some("done".into()),
        (false, true) => Some("start".into()),
        (false, false) => None,
    }
}

/// If the file's first word is in `choices`, it is used; otherwise the default (no file, unreadable, or unrecognized all give the default).
pub fn choice_word(base: Option<&Path>, name: &str, choices: &[&str], default: &str) -> String {
    match read_word(base, name) {
        Some(w) if choices.contains(&w.as_str()) => w,
        _ => default.to_owned(),
    }
}

/// The six ids shown for the speech-engine switches (the speech engine group of the settings panel) when no Gateway backends are available, in this fixed order.
pub const SPEECH_ENGINE_IDS: [&str; 6] = ["doubao", "xunfei", "sensevoice", "azure", "qwen", "funasr"];
pub const SPEECH_ENGINES_ENV: &str = "PINSHUO_SPEECH_ENGINES";
pub const SPEECH_ENGINES_FILE: &str = "speech-engines";
/// The engines of continuous recording when they differ from the ones above (decision 0080).
pub const CONTINUOUS_ENGINES_ENV: &str = "PINSHUO_SPEECH_ENGINES_CONTINUOUS";
pub const CONTINUOUS_ENGINES_FILE: &str = "speech-engines-continuous";
/// The ids shown for the pinyin backend switches (the pinyin engine group of the settings panel) when no Gateway backends are available, in this fixed order (decision 0025).
pub const PINYIN_ENGINE_IDS: [&str; 4] = ["doubao", "sogou", "wanxiang", "xunfei"];
pub const PINYIN_ENGINES_ENV: &str = "PINSHUO_PINYIN_ENGINES";
pub const PINYIN_ENGINES_FILE: &str = "pinyin-engines";
/// Candidate window style: `custom` (default, Pinshuo's own candidate card) or `system` (only the input method framework's own window). The frontend reads it (`frontends/core/src/candidate_ui.rs`).
pub const CANDIDATE_UI_FILE: &str = "candidate-ui";
/// Candidate card theme (`system` or the id of a built-in or custom theme, `pinshuo_config::themes`) and light/dark (`auto`, `light`, `dark`). The helper process reads it itself (`theme.rs`); the frontend does not touch it.
pub const CARD_THEME_FILE: &str = "candidate-theme";
pub const CARD_SCHEME_FILE: &str = "candidate-scheme";

/// Engine ids separated by commas, plus signs or whitespace, in order of appearance, with duplicates and empty items removed. Ids may only contain ASCII letters, digits, `_` and `-`; other items are dropped.
/// Unrecognized ids are kept too (backends the user configured in the Gateway); the caller decides how to use them.
pub fn parse_speech_engines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.split(|c: char| c == ',' || c == '+' || c.is_whitespace()) {
        let valid = !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        // The old name `local` is now `sensevoice`: preferences already written in a user's file or env var still match.
        let token = if token == "local" { "sensevoice" } else { token };
        if valid && !out.iter().any(|t| t == token) {
            out.push(token.to_owned());
        }
    }
    out
}

/// The engine list in the file `speech-engines`; no file, an unreadable file, or an empty list gives None (no preference; the Gateway uses all engines it is configured with).
pub fn speech_engines_file(base: Option<&Path>) -> Option<Vec<String>> {
    let list = parse_speech_engines(&read_text(base, SPEECH_ENGINES_FILE));
    (!list.is_empty()).then_some(list)
}

/// The engine list in the file `speech-engines-continuous`; None means continuous recording follows `speech-engines`.
pub fn continuous_engines_file(base: Option<&Path>) -> Option<Vec<String>> {
    let list = parse_speech_engines(&read_text(base, CONTINUOUS_ENGINES_FILE));
    (!list.is_empty()).then_some(list)
}

/// The pinyin backend list, same format as `parse_speech_engines`, except there is no old name to rename.
pub fn parse_pinyin_engines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.split(|c: char| c == ',' || c == '+' || c.is_whitespace()) {
        let valid = !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if valid && !out.iter().any(|t| t == token) {
            out.push(token.to_owned());
        }
    }
    out
}

/// The backend list in the file `pinyin-engines`; no file, an unreadable file, or an empty list gives None (no preference; the Gateway uses all pinyin backends it is configured with).
pub fn pinyin_engines_file(base: Option<&Path>) -> Option<Vec<String>> {
    let list = parse_pinyin_engines(&read_text(base, PINYIN_ENGINES_FILE));
    (!list.is_empty()).then_some(list)
}

/// Text written to the file, same rules as `format_speech_engines`.
pub fn format_pinyin_engines(list: &[String], shown: &[String]) -> String {
    format_speech_engines(list, shown)
}

/// Text written to the file (no newline): the engines shown on the panel (`shown`, in display order) come first; ids not on the panel are kept after them, in their original order.
pub fn format_speech_engines(list: &[String], shown: &[String]) -> String {
    let known = shown.iter().filter(|id| list.contains(id)).cloned();
    let unknown = list.iter().filter(|x| !shown.contains(x)).cloned();
    known.chain(unknown).collect::<Vec<_>>().join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(d.path().join(name), text).unwrap();
        }
        d
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn voice_key_is_env_then_file_then_right_alt() {
        let d = dir_with(&[("voice-key", "  Pause extra\n")]);
        assert_eq!(voice_key(None, Some(d.path())), ("Pause".to_owned(), false), "first word of the file");
        assert_eq!(voice_key(Some("Shift_R"), Some(d.path())), ("Shift_R".to_owned(), true), "environment variable takes priority");
        assert_eq!(voice_key(Some("  "), Some(d.path())), ("Pause".to_owned(), false), "a whitespace-only env var counts as unset");
        let empty = dir_with(&[("voice-key", "\n")]);
        assert_eq!(voice_key(None, Some(empty.path())), ("Alt_R".to_owned(), false), "empty file uses the default");
        assert_eq!(voice_key(None, None), ("Alt_R".to_owned(), false), "no config dir uses the default");
    }

    #[test]
    fn size_names_and_defaults() {
        assert_eq!(size_index(" Medium "), Some(1));
        assert_eq!(size_index("LARGE"), Some(2));
        assert_eq!(size_index("xlarge"), Some(3));
        assert_eq!(size_index("garbage"), None);
        assert_eq!(voice_size(None, None), 0);
    }

    #[test]
    fn size_environment_wins_over_the_file_but_only_when_it_is_a_size() {
        let d = dir_with(&[("voice-size", "large\n")]);
        assert_eq!(voice_size(None, Some(d.path())), 2);
        assert_eq!(voice_size(Some("medium"), Some(d.path())), 1);
        assert_eq!(voice_size(Some("nonsense"), Some(d.path())), 2, "an env var that is not a size does not block the file");
        let bad = dir_with(&[("voice-size", "huge")]);
        assert_eq!(voice_size(None, Some(bad.path())), 0);
    }

    #[test]
    fn screens_environment_wins_when_non_empty() {
        let d = dir_with(&[("voice-screen", " HDMI-A-1 , 2 \n")]);
        assert_eq!(voice_screens(None, Some(d.path())), "HDMI-A-1 , 2");
        assert_eq!(voice_screens(Some("eDP-1"), Some(d.path())), "eDP-1");
        assert_eq!(voice_screens(Some("   "), Some(d.path())), "HDMI-A-1 , 2", "a whitespace-only env var does not count as set");
        assert_eq!(voice_screens(None, None), "");
    }

    #[test]
    fn preference_is_comma_separated_and_ignores_blanks() {
        assert_eq!(parse_preference(" HDMI-A-1 ,, 2 , "), names(&["HDMI-A-1", "2"]));
        assert!(parse_preference("").is_empty());
        assert!(parse_preference(" , ").is_empty());
    }

    // The cases below match the screen-selection rules in Taijie's tests/voice-screen.test.py.
    #[test]
    fn the_first_entry_that_matches_a_connected_screen_wins() {
        let screens = names(&["eDP-1", "HDMI-A-1", "DP-3"]);
        assert_eq!(choose_screen(&parse_preference("HDMI-A-1"), &screens), Some(1));
        assert_eq!(choose_screen(&parse_preference("DP-9, DP-3, eDP-1"), &screens), Some(2), "unconnected ones are skipped");
        assert_eq!(choose_screen(&parse_preference("3"), &screens), Some(2), "a number is the position, starting at 1");
        assert_eq!(choose_screen(&parse_preference("1"), &screens), Some(0));
    }

    #[test]
    fn entries_that_match_nothing_leave_the_choice_to_the_compositor() {
        let screens = names(&["eDP-1", "HDMI-A-1"]);
        assert_eq!(choose_screen(&parse_preference("0, 3, 99, DP-9"), &screens), None);
        assert_eq!(choose_screen(&[], &screens), None);
        assert_eq!(choose_screen(&parse_preference("hdmi-a-1"), &screens), None, "output names must match exactly");
        assert_eq!(choose_screen(&parse_preference("1"), &[]), None);
    }

    #[test]
    fn a_name_that_is_not_all_ascii_digits_is_a_name() {
        let screens = names(&["²", "2a"]);
        assert_eq!(choose_screen(&parse_preference("²"), &screens), Some(0));
        assert_eq!(choose_screen(&parse_preference("2a"), &screens), Some(1));
    }

    #[test]
    fn screen_list_lines() {
        assert_eq!(format_screen_row(1, "eDP-1", 1920, 1080, true), " 1  eDP-1       1920x1080  (primary)");
        assert_eq!(format_screen_row(2, "HDMI-A-1", 2560, 1440, false), " 2  HDMI-A-1    2560x1440");
    }

    #[test]
    fn sound_switches_map_to_the_player_setting() {
        assert_eq!(sound_setting(None, None), None);
        let none = dir_with(&[]);
        assert_eq!(sound_setting(None, Some(none.path())), None, "no file means both on");
        let start_off = dir_with(&[("voice-sound-start", "off\n")]);
        assert_eq!(sound_setting(None, Some(start_off.path())).as_deref(), Some("done"));
        let done_off = dir_with(&[("voice-sound-done", "OFF")]);
        assert_eq!(sound_setting(None, Some(done_off.path())).as_deref(), Some("start"));
        let both = dir_with(&[("voice-sound-start", "off"), ("voice-sound-done", "off")]);
        assert_eq!(sound_setting(None, Some(both.path())).as_deref(), Some("off"));
        let on = dir_with(&[("voice-sound-start", "on"), ("voice-sound-done", "garbage")]);
        assert_eq!(sound_setting(None, Some(on.path())), None, "only off turns it off");
        assert_eq!(sound_setting(Some("off"), Some(on.path())).as_deref(), Some("off"), "environment variable takes priority");
    }

    #[test]
    fn position_names_and_defaults() {
        assert_eq!(position_index(" middle "), Some(2));
        assert_eq!(position_index("lower-middle"), Some(3));
        assert_eq!(position_index("upper_middle"), None);
        assert_eq!(voice_position(None, None), 0, "unset is 0: the caller uses the default position");
    }

    #[test]
    fn position_environment_wins_over_the_file_but_only_when_it_is_a_position() {
        let d = dir_with(&[("voice-position", "lower-middle\n")]);
        assert_eq!(voice_position(None, Some(d.path())), 3);
        assert_eq!(voice_position(Some("middle"), Some(d.path())), 2);
        assert_eq!(voice_position(Some("top"), Some(d.path())), 3, "an env var that is not a position does not block the file");
        let bad = dir_with(&[("voice-position", "somewhere")]);
        assert_eq!(voice_position(None, Some(bad.path())), 0);
    }

    #[test]
    fn choice_words_fall_back_to_the_default() {
        let d = dir_with(&[("voice-sound-style", "bell extra\n"), ("voice-sound-volume", "LOUD")]);
        assert_eq!(choice_word(Some(d.path()), "voice-sound-style", &["woodblock", "bell"], "woodblock"), "bell");
        assert_eq!(choice_word(Some(d.path()), "voice-sound-volume", &["low", "medium", "high"], "medium"), "medium");
        assert_eq!(choice_word(Some(d.path()), "missing", &["a"], "a"), "a");
        assert_eq!(choice_word(None, "voice-sound-style", &["bell"], "bell"), "bell");
    }

    #[test]
    fn atomic_write_replaces_the_file_and_creates_the_directory() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("nested").join("voice-size");
        write_text_atomic(&path, "large").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "large");
        write_text_atomic(&path, "small").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "small");
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(leftovers.len(), 1, "no temporary file left behind: {leftovers:?}");
    }

    #[test]
    fn speech_engine_names_split_on_comma_plus_and_blanks_and_drop_junk() {
        assert_eq!(parse_speech_engines("doubao+sensevoice, xunfei\tazure\n"), names(&["doubao", "sensevoice", "xunfei", "azure"]));
        assert_eq!(parse_speech_engines("doubao,doubao,, + ,"), names(&["doubao"]), "duplicates and empty items removed");
        assert_eq!(parse_speech_engines("local,doubao,sensevoice"), names(&["sensevoice", "doubao"]), "old name local reads as sensevoice and is deduplicated against the new name");
        assert_eq!(parse_speech_engines("ok_1,my-backend,bad/path,../x，中文"), names(&["ok_1", "my-backend"]), "invalid ids dropped");
        assert!(parse_speech_engines(" \n ,+ ").is_empty());
    }

    #[test]
    fn speech_engine_file_is_none_when_missing_or_empty() {
        let d = dir_with(&[("speech-engines", "sensevoice,doubao\n")]);
        assert_eq!(speech_engines_file(Some(d.path())), Some(names(&["sensevoice", "doubao"])), "file order is read as-is; sorting happens on write");
        let empty = dir_with(&[("speech-engines", " , \n")]);
        assert_eq!(speech_engines_file(Some(empty.path())), None);
        assert_eq!(speech_engines_file(Some(tempfile::tempdir().unwrap().path())), None);
        assert_eq!(speech_engines_file(None), None);
    }

    #[test]
    fn pinyin_engines_parse_like_speech_ones_without_the_old_name_and_read_from_their_own_file() {
        assert_eq!(parse_pinyin_engines("doubao+wanxiang, sogou\tdoubao,,"), names(&["doubao", "wanxiang", "sogou"]));
        assert_eq!(parse_pinyin_engines("local,bad/path"), names(&["local"]), "local is not renamed; invalid ids dropped");
        assert!(parse_pinyin_engines(" ,+ ").is_empty());
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("pinyin-engines"), "wanxiang doubao\n").unwrap();
        assert_eq!(pinyin_engines_file(Some(d.path())), Some(names(&["wanxiang", "doubao"])));
        assert_eq!(pinyin_engines_file(Some(tempfile::tempdir().unwrap().path())), None);
        assert_eq!(format_pinyin_engines(&names(&["sogou", "ghost", "doubao"]), &names(&PINYIN_ENGINE_IDS)), "doubao,sogou,ghost");
    }

    #[test]
    fn speech_engines_are_written_known_ids_first_in_fixed_order_then_unknown_ids_as_given() {
        let fixed = names(&SPEECH_ENGINE_IDS);
        assert_eq!(format_speech_engines(&names(&["funasr", "ghost", "doubao", "sensevoice", "other"]), &fixed), "doubao,sensevoice,funasr,ghost,other");
        assert_eq!(format_speech_engines(&names(&["ghost"]), &fixed), "ghost");
        assert_eq!(format_speech_engines(&names(&SPEECH_ENGINE_IDS), &fixed), "doubao,xunfei,sensevoice,azure,qwen,funasr");
        // The panel shows the Gateway's backends (here sogou is extra and xunfei is missing): the shown ones come first in display order, the rest after.
        let shown = names(&["doubao", "sogou", "funasr"]);
        assert_eq!(format_speech_engines(&names(&["funasr", "xunfei", "sogou"]), &shown), "sogou,funasr,xunfei");
    }
}
