//! 用户设置:语音面板的大小、放在哪块屏、两个提示音的开关。
//! 台阶把它们存成配置目录里的单词文件、由设置界面写(`taijie-settings`);这里同样存成文件,不做设置界面:
//! 文件在 `$XDG_CONFIG_HOME/pinshuo/`(默认 `~/.config/pinshuo/`),环境变量非空时优先于文件。
//!
//! | 文件(`~/.config/pinshuo/`) | 环境变量 | 内容 |
//! | --- | --- | --- |
//! | `voice-size` | `PINSHUO_VOICE_SIZE` | `small`(默认)、`medium`、`large` |
//! | `voice-screen` | `PINSHUO_VOICE_SCREENS` | 屏幕偏好:逗号分隔,数字是第几块屏(从 1 起,看 `--list-screens`),其他是输出名;取第一个连着的 |
//! | `voice-sound-start`、`voice-sound-done` | `PINSHUO_VOICE_SOUND`(`off`、`start`、`done`) | `off` 关;没有文件或别的内容是开 |
//!
//! 语音面板每次出现时重读,改了下一次说话就生效。纯逻辑,不依赖 Qt。

use std::path::{Path, PathBuf};

/// 配置目录:`$XDG_CONFIG_HOME/pinshuo`,没有就 `~/.config/pinshuo`。
pub fn config_dir() -> Option<PathBuf> {
    let home = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(home.join("pinshuo"))
}

/// 文件的第一个词(去掉两端空白);没有文件、读不了、是空的都是 None。
pub fn read_word(base: Option<&Path>, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(base?.join(name)).ok()?;
    text.split_whitespace().next().map(str::to_owned)
}

/// 整个文件的文字,去掉两端空白;没有或读不了是空串。
fn read_text(base: Option<&Path>, name: &str) -> String {
    base.and_then(|b| std::fs::read_to_string(b.join(name)).ok()).map(|t| t.trim().to_owned()).unwrap_or_default()
}

/// 大小名对应的档位:0 小、1 中、2 大;认不出是 None。
pub fn size_index(name: &str) -> Option<i32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "small" | "0" => Some(0),
        "medium" | "mid" | "1" => Some(1),
        "large" | "big" | "2" => Some(2),
        _ => None,
    }
}

/// 语音面板的大小档位:环境变量(是个大小才算)、再是文件、再是小。
pub fn voice_size(env: Option<&str>, base: Option<&Path>) -> i32 {
    env.and_then(size_index).or_else(|| read_word(base, "voice-size").and_then(|w| size_index(&w))).unwrap_or(0)
}

/// 屏幕偏好的原文:环境变量非空就用它,否则是 `voice-screen` 文件的内容,都没有是空串。
pub fn voice_screens(env: Option<&str>, base: Option<&Path>) -> String {
    match env {
        Some(e) if !e.trim().is_empty() => e.trim().to_owned(),
        _ => read_text(base, "voice-screen"),
    }
}

/// 偏好里的各项:逗号分隔,忽略空白,丢掉空项。
pub fn parse_preference(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

/// 第一个对得上的屏幕的下标。全是数字的项是屏幕列表里的位置(从 1 起),其他项是输出名(要完全相同);对不上的跳过。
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

/// `--list-screens` 的一行:序号、输出名、大小;第一块是主屏。
pub fn format_screen_row(number: usize, name: &str, width: i32, height: i32, primary: bool) -> String {
    format!("{number:>2}  {name:<10}  {width}x{height}{}", if primary { "  (primary)" } else { "" })
}

/// 提示音有效的设置值(`sound::enabled` 认的那种):环境变量有就用它;
/// 否则看两个开关文件,哪个写了 `off` 哪个关。都开(或都没有文件)是 None。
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
    fn size_names_and_defaults() {
        assert_eq!(size_index(" Medium "), Some(1));
        assert_eq!(size_index("LARGE"), Some(2));
        assert_eq!(size_index("garbage"), None);
        assert_eq!(voice_size(None, None), 0);
    }

    #[test]
    fn size_environment_wins_over_the_file_but_only_when_it_is_a_size() {
        let d = dir_with(&[("voice-size", "large\n")]);
        assert_eq!(voice_size(None, Some(d.path())), 2);
        assert_eq!(voice_size(Some("medium"), Some(d.path())), 1);
        assert_eq!(voice_size(Some("nonsense"), Some(d.path())), 2, "不是大小的环境变量不挡文件");
        let bad = dir_with(&[("voice-size", "huge")]);
        assert_eq!(voice_size(None, Some(bad.path())), 0);
    }

    #[test]
    fn screens_environment_wins_when_non_empty() {
        let d = dir_with(&[("voice-screen", " HDMI-A-1 , 2 \n")]);
        assert_eq!(voice_screens(None, Some(d.path())), "HDMI-A-1 , 2");
        assert_eq!(voice_screens(Some("eDP-1"), Some(d.path())), "eDP-1");
        assert_eq!(voice_screens(Some("   "), Some(d.path())), "HDMI-A-1 , 2", "空白的环境变量不算设了");
        assert_eq!(voice_screens(None, None), "");
    }

    #[test]
    fn preference_is_comma_separated_and_ignores_blanks() {
        assert_eq!(parse_preference(" HDMI-A-1 ,, 2 , "), names(&["HDMI-A-1", "2"]));
        assert!(parse_preference("").is_empty());
        assert!(parse_preference(" , ").is_empty());
    }

    // 下面几条对应台阶 tests/voice-screen.test.py 里的选屏规则。
    #[test]
    fn the_first_entry_that_matches_a_connected_screen_wins() {
        let screens = names(&["eDP-1", "HDMI-A-1", "DP-3"]);
        assert_eq!(choose_screen(&parse_preference("HDMI-A-1"), &screens), Some(1));
        assert_eq!(choose_screen(&parse_preference("DP-9, DP-3, eDP-1"), &screens), Some(2), "没连着的跳过");
        assert_eq!(choose_screen(&parse_preference("3"), &screens), Some(2), "数字是从 1 起的位置");
        assert_eq!(choose_screen(&parse_preference("1"), &screens), Some(0));
    }

    #[test]
    fn entries_that_match_nothing_leave_the_choice_to_the_compositor() {
        let screens = names(&["eDP-1", "HDMI-A-1"]);
        assert_eq!(choose_screen(&parse_preference("0, 3, 99, DP-9"), &screens), None);
        assert_eq!(choose_screen(&[], &screens), None);
        assert_eq!(choose_screen(&parse_preference("hdmi-a-1"), &screens), None, "输出名要完全相同");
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
        assert_eq!(sound_setting(None, Some(none.path())), None, "没有文件是都开");
        let start_off = dir_with(&[("voice-sound-start", "off\n")]);
        assert_eq!(sound_setting(None, Some(start_off.path())).as_deref(), Some("done"));
        let done_off = dir_with(&[("voice-sound-done", "OFF")]);
        assert_eq!(sound_setting(None, Some(done_off.path())).as_deref(), Some("start"));
        let both = dir_with(&[("voice-sound-start", "off"), ("voice-sound-done", "off")]);
        assert_eq!(sound_setting(None, Some(both.path())).as_deref(), Some("off"));
        let on = dir_with(&[("voice-sound-start", "on"), ("voice-sound-done", "garbage")]);
        assert_eq!(sound_setting(None, Some(on.path())), None, "只有 off 是关");
        assert_eq!(sound_setting(Some("off"), Some(on.path())).as_deref(), Some("off"), "环境变量优先");
    }
}
