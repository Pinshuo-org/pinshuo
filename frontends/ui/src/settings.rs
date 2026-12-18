//! 用户设置:语音面板的大小、位置、放在哪块屏、提示音(开关、音色、音量)。
//! 台阶把它们存成配置目录里的单词文件、由设置面板写(`taijie-settings`);这里同样存成文件,设置面板是
//! `settings_panel.rs` 和 `qml/SettingsPanel.qml`,它读写的就是下表这些文件:
//! 文件在 `$XDG_CONFIG_HOME/pinshuo/`(默认 `~/.config/pinshuo/`),环境变量非空时优先于文件。
//!
//! | 文件(`~/.config/pinshuo/`) | 环境变量 | 内容 |
//! | --- | --- | --- |
//! | `voice-size` | `PINSHUO_VOICE_SIZE` | `small`(默认)、`medium`、`large` |
//! | `voice-position` | `PINSHUO_VOICE_POSITION` | `upper-middle`(默认,距顶 12% 屏高)、`middle`、`lower-middle` |
//! | `voice-screen` | `PINSHUO_VOICE_SCREENS` | 屏幕偏好:逗号分隔,数字是第几块屏(从 1 起,看 `--list-screens`),其他是输出名;取第一个连着的 |
//! | `voice-suffix-enabled`、`voice-suffix-text` | — | 默认关闭、内容为空。开关为 `on` 且单行内容非空时,前端在最终语音上屏时追加 `（内容）` |
//! | `voice-suffix-blacklist` | — | 默认空。逗号分隔的程序标识(如 `qq`,不分大小写、整串相等);当前程序在里面时不追加后缀(只有 fcitx5 能取到程序标识) |
//! | `voice-sound-start`、`voice-sound-done` | `PINSHUO_VOICE_SOUND`(`off`、`start`、`done`) | `off` 关;没有文件或别的内容是开 |
//! | `voice-sound-style`、`voice-sound-volume` | — | 音色名(默认 `woodblock`)、音量 `low`/`medium`/`high`(默认 `medium`);认不出的内容按默认 |
//! | `toolbar` | — | `off` 关悬浮工具栏;没有文件或别的内容是开(见 `toolbar.rs`) |
//! | `symbol-width` | — | 符号的宽度:`half`(默认,半角)、`full`(全角)。悬浮工具栏的"全/半"按钮写它;前端在没有组合时按符号键前读它(`crates/pinshuo-symbols`、`frontends/core/src/symbol_settings.rs`)。只有 `full` 是全角 |
//! | `punctuation` | — | 标点的样式:`english`(默认)、`chinese`(中文标点,`，。！？` 等,引号成对)。悬浮工具栏的"，。"按钮写它,读法同上。只有 `chinese` 是中文标点 |
//! | `pinyin-input` | — | 拼音输入方式:`classic`(默认,在应用里原位预编辑)、`panel`(面板输入:拼音自动切块,在候选卡片上点一个字单独修改,决策 0046)。认不出的内容按默认。前端在每段组合开始前重读,面板输入还要求候选窗样式是 `custom`、输入框不是密码框 |
//! | `candidate-ui` | — | 拼音候选窗样式:`custom`(默认)用拼说自己的候选卡片,`system` 只用输入法框架自带的候选窗。认不出的内容按默认。前端每次发卡片前重读 |
//! | `candidate-theme`、`candidate-scheme` | — | 候选卡片的配色:主题 `system`(默认,配色跟系统)或五套之一(`dai`、`indigo`、`amber`、`rouge`、`moss`,每套有深浅两个版本);明暗 `auto`(默认,跟系统)、`light`、`dark`。认不出的内容按默认。卡片每次出现时重读(`theme.rs`) |
//! | `speech-engines` | `PINSHUO_SPEECH_ENGINES`(逗号、加号或空白分隔) | 语音识别引擎的偏好,如 `doubao,sensevoice`。没有文件、没有环境变量(或列表是空的)= 没有偏好,Gateway 用它配置的全部引擎。固定顺序写入六个已知 id,其余 id(用户自己在 Gateway 配置的后端)保留在后面 |
//! | `pinyin-engines` | `PINSHUO_PINYIN_ENGINES`(写法同上) | 拼音后端的偏好,如 `doubao,wanxiang`(决策 0025)。没有文件、没有环境变量(或列表是空的)= 没有偏好,Gateway 用它配置的全部拼音后端。前端每个按键都重读,Gateway 在一段组合的第一个按键上采纳,改了下一段组合就生效。面板上显示的后端按显示顺序写入,其余 id 保留在后面 |
//!
//! 语音面板每次出现时重读,改了下一次说话就生效。纯逻辑,不依赖 Qt。

use std::path::{Path, PathBuf};

/// 配置目录:`$XDG_CONFIG_HOME/pinshuo`,没有就 `~/.config/pinshuo`;Windows 是 `%APPDATA%\pinshuo`(与 TSF 代理读符号设置的位置一致)。
/// 规则只在 `pinshuo-config` 里写一份(决策 0038),命令行 `pinshuo` 和前端核心用的是同一份。
pub fn config_dir() -> Option<PathBuf> {
    pinshuo_config::paths::config_dir()
}

/// 文件的第一个词(去掉两端空白);没有文件、读不了、是空的都是 None。
pub fn read_word(base: Option<&Path>, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(base?.join(name)).ok()?;
    text.split_whitespace().next().map(str::to_owned)
}

/// 写一个设置文件:先写临时文件再改名,崩溃时不会留下写了一半的文件。目录不存在就建(0700)。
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

/// 整个文件的文字,去掉两端空白;没有或读不了是空串。
fn read_text(base: Option<&Path>, name: &str) -> String {
    base.and_then(|b| std::fs::read_to_string(b.join(name)).ok()).map(|t| t.trim().to_owned()).unwrap_or_default()
}

/// "按住说话"的键:环境变量。
pub const VOICE_KEY_ENV: &str = "PINSHUO_VOICE_KEY";
/// "按住说话"的键:配置文件,内容是 X11 键名。前端(`frontends/core/src/voice_key.rs`)读同一个文件:启动时读一次,之后每次按键最多隔一秒再读,所以改了不用重启。
pub const VOICE_KEY_FILE: &str = "voice-key";
/// 前端没有设置时用的键。
pub const DEFAULT_VOICE_KEY: &str = "Alt_R";

/// 现在生效的"按住说话"键名和它是不是来自环境变量:环境变量非空就用它(第一个词),否则文件的第一个词,都没有是默认的右 Alt。
/// 不检查键名对不对:有效与否由前端判断,无效时它会回到右 Alt。
pub fn voice_key(env: Option<&str>, base: Option<&Path>) -> (String, bool) {
    if let Some(word) = env.and_then(|v| v.split_whitespace().next()) {
        return (word.to_owned(), true);
    }
    (read_word(base, VOICE_KEY_FILE).unwrap_or_else(|| DEFAULT_VOICE_KEY.to_owned()), false)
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

/// 位置名对应的值:1 上中、2 居中、3 下中(与 `Appearance.fallback_position` 同一套编号);认不出是 None。只认完整的名字(两端空白忽略)。
pub fn position_index(name: &str) -> Option<i32> {
    match name.trim() {
        "upper-middle" => Some(1),
        "middle" => Some(2),
        "lower-middle" => Some(3),
        _ => None,
    }
}

/// 语音面板的位置:环境变量(是个位置才算)、再是文件(整个文件的文字),都没有是 0(调用方回到 `Appearance` 的回退位置,默认上中)。
pub fn voice_position(env: Option<&str>, base: Option<&Path>) -> i32 {
    env.and_then(position_index).or_else(|| position_index(&read_text(base, "voice-position"))).unwrap_or(0)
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

/// 文件的第一个词在 `choices` 里就用它,否则是默认值(没有文件、读不了、认不出都是默认值)。
pub fn choice_word(base: Option<&Path>, name: &str, choices: &[&str], default: &str) -> String {
    match read_word(base, name) {
        Some(w) if choices.contains(&w.as_str()) => w,
        _ => default.to_owned(),
    }
}

/// 语音识别引擎的开关(设置面板的"识别引擎"组)在拿不到 Gateway 的后端时显示的六个 id,按这个固定顺序。
pub const SPEECH_ENGINE_IDS: [&str; 6] = ["doubao", "xunfei", "sensevoice", "azure", "qwen", "funasr"];
pub const SPEECH_ENGINES_ENV: &str = "PINSHUO_SPEECH_ENGINES";
pub const SPEECH_ENGINES_FILE: &str = "speech-engines";
/// 拼音后端的开关(设置面板的"拼音引擎"组)在拿不到 Gateway 的后端时显示的 id,按这个固定顺序(决策 0025)。
pub const PINYIN_ENGINE_IDS: [&str; 4] = ["doubao", "sogou", "wanxiang", "xunfei"];
pub const PINYIN_ENGINES_ENV: &str = "PINSHUO_PINYIN_ENGINES";
pub const PINYIN_ENGINES_FILE: &str = "pinyin-engines";
/// 拼音输入方式:`classic`(默认,在应用里原位预编辑)或 `panel`(面板输入,拼音自动切块、在卡片上点字修改,决策 0046)。前端读它(`frontends/core/src/pinyin_input.rs`)。
pub const PINYIN_INPUT_FILE: &str = "pinyin-input";
/// 候选窗样式:`custom`(默认,拼说自己的候选卡片)或 `system`(只用输入法框架自带的)。前端读它(`frontends/core/src/candidate_ui.rs`)。
pub const CANDIDATE_UI_FILE: &str = "candidate-ui";
/// 候选卡片的主题(`system` 或 `theme::CARD_THEMES` 里的 id)和明暗(`auto`、`light`、`dark`)。辅助进程自己读(`theme.rs`),前端不管。
pub const CARD_THEME_FILE: &str = "candidate-theme";
pub const CARD_SCHEME_FILE: &str = "candidate-scheme";

/// 逗号、加号或空白分隔的引擎 id,按出现的顺序,去掉重复和空项。id 只允许 ASCII 字母、数字、`_`、`-`,其余的项丢掉。
/// 不认识的 id 也保留(用户在 Gateway 里配的后端),由调用方决定怎么用。
pub fn parse_speech_engines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.split(|c: char| c == ',' || c == '+' || c.is_whitespace()) {
        let valid = !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        // 旧名字 `local` 是现在的 `sensevoice`:已经写在用户文件或环境变量里的偏好照样认。
        let token = if token == "local" { "sensevoice" } else { token };
        if valid && !out.iter().any(|t| t == token) {
            out.push(token.to_owned());
        }
    }
    out
}

/// 文件 `speech-engines` 里的引擎列表;没有文件、读不了或列表为空都是 None(没有偏好,Gateway 用它配置的全部引擎)。
pub fn speech_engines_file(base: Option<&Path>) -> Option<Vec<String>> {
    let list = parse_speech_engines(&read_text(base, SPEECH_ENGINES_FILE));
    (!list.is_empty()).then_some(list)
}

/// 拼音后端的列表,写法同 `parse_speech_engines`,只是没有旧名字要改。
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

/// 文件 `pinyin-engines` 里的后端列表;没有文件、读不了或列表为空都是 None(没有偏好,Gateway 用它配置的全部拼音后端)。
pub fn pinyin_engines_file(base: Option<&Path>) -> Option<Vec<String>> {
    let list = parse_pinyin_engines(&read_text(base, PINYIN_ENGINES_FILE));
    (!list.is_empty()).then_some(list)
}

/// 写进文件的文字,规则同 `format_speech_engines`。
pub fn format_pinyin_engines(list: &[String], shown: &[String]) -> String {
    format_speech_engines(list, shown)
}

/// 写进文件的文字(不含换行):面板上显示的引擎(`shown`,按显示顺序)在前,不在面板上的 id 保留在后面、按原来的顺序。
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
        assert_eq!(voice_key(None, Some(d.path())), ("Pause".to_owned(), false), "文件的第一个词");
        assert_eq!(voice_key(Some("Shift_R"), Some(d.path())), ("Shift_R".to_owned(), true), "环境变量优先");
        assert_eq!(voice_key(Some("  "), Some(d.path())), ("Pause".to_owned(), false), "空白的环境变量当没有");
        let empty = dir_with(&[("voice-key", "\n")]);
        assert_eq!(voice_key(None, Some(empty.path())), ("Alt_R".to_owned(), false), "空文件用默认");
        assert_eq!(voice_key(None, None), ("Alt_R".to_owned(), false), "没有配置目录用默认");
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

    #[test]
    fn position_names_and_defaults() {
        assert_eq!(position_index(" middle "), Some(2));
        assert_eq!(position_index("lower-middle"), Some(3));
        assert_eq!(position_index("upper_middle"), None);
        assert_eq!(voice_position(None, None), 0, "没设置是 0:由调用方用默认位置");
    }

    #[test]
    fn position_environment_wins_over_the_file_but_only_when_it_is_a_position() {
        let d = dir_with(&[("voice-position", "lower-middle\n")]);
        assert_eq!(voice_position(None, Some(d.path())), 3);
        assert_eq!(voice_position(Some("middle"), Some(d.path())), 2);
        assert_eq!(voice_position(Some("top"), Some(d.path())), 3, "不是位置的环境变量不挡文件");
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
        assert_eq!(leftovers.len(), 1, "没有留下临时文件：{leftovers:?}");
    }

    #[test]
    fn speech_engine_names_split_on_comma_plus_and_blanks_and_drop_junk() {
        assert_eq!(parse_speech_engines("doubao+sensevoice, xunfei\tazure\n"), names(&["doubao", "sensevoice", "xunfei", "azure"]));
        assert_eq!(parse_speech_engines("doubao,doubao,, + ,"), names(&["doubao"]), "重复和空项去掉");
        assert_eq!(parse_speech_engines("local,doubao,sensevoice"), names(&["sensevoice", "doubao"]), "旧名字 local 读作 sensevoice，和新名字去重");
        assert_eq!(parse_speech_engines("ok_1,my-backend,bad/path,../x，中文"), names(&["ok_1", "my-backend"]), "不合规的 id 丢掉");
        assert!(parse_speech_engines(" \n ,+ ").is_empty());
    }

    #[test]
    fn speech_engine_file_is_none_when_missing_or_empty() {
        let d = dir_with(&[("speech-engines", "sensevoice,doubao\n")]);
        assert_eq!(speech_engines_file(Some(d.path())), Some(names(&["sensevoice", "doubao"])), "文件里的顺序照读，写的时候才排");
        let empty = dir_with(&[("speech-engines", " , \n")]);
        assert_eq!(speech_engines_file(Some(empty.path())), None);
        assert_eq!(speech_engines_file(Some(tempfile::tempdir().unwrap().path())), None);
        assert_eq!(speech_engines_file(None), None);
    }

    #[test]
    fn pinyin_engines_parse_like_speech_ones_without_the_old_name_and_read_from_their_own_file() {
        assert_eq!(parse_pinyin_engines("doubao+wanxiang, sogou\tdoubao,,"), names(&["doubao", "wanxiang", "sogou"]));
        assert_eq!(parse_pinyin_engines("local,bad/path"), names(&["local"]), "local 不改名；不合规的 id 丢掉");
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
        // 面板上显示的是 Gateway 的后端(这里多了 sogou、少了 xunfei):显示的按显示顺序在前,其余在后。
        let shown = names(&["doubao", "sogou", "funasr"]);
        assert_eq!(format_speech_engines(&names(&["funasr", "xunfei", "sogou"]), &shown), "sogou,funasr,xunfei");
    }
}
