//! "按住说话"的键名。对应 C++ 的 `voice-key.*`。两个前端各自把它解析成自己框架的键值(fcitx5 的 KeySym、IBus 的 keyval),
//! 这里只管取到名字。
//!
//! 来源:环境变量 `PINSHUO_VOICE_KEY`(非空时只看它),否则配置目录里的 `voice-key` 文件(`~/.config/pinshuo/voice-key`,
//! 设置面板的"快捷键"页写它)。名字是 X11 键名,如 `Alt_R`、`Shift_R`、`Pause`。
//! 没有设置时返回空串,前端用默认的右 Alt(`Alt_R`)。
//! 前端是长期运行的,所以不能只在加载时读一次:用 [`VoiceKeyWatcher`] 在处理按键时隔一小段时间再看一眼,设置面板里改了键,
//! 下一次按键(最多等一个间隔)就生效,不用重启。环境变量在进程启动时就定了,改它仍然要重启。

use std::time::{Duration, Instant};

use crate::config_files::read_config_file;

pub const VOICE_KEY_ENV: &str = "PINSHUO_VOICE_KEY";
pub const VOICE_KEY_FILE: &str = "voice-key";

const SPACES: [char; 6] = [' ', '\t', '\r', '\n', '\u{0b}', '\u{0c}'];

/// 把一段文字整理成键名:取第一个空白分隔的词;全是空白返回空串。
pub fn parse_voice_key_name(text: &str) -> String {
    text.split(SPACES)
        .find(|word| !word.is_empty())
        .unwrap_or("")
        .to_string()
}

/// 按给定的来源取键名(测试用):环境变量非空就用它(哪怕它无效,由前端回退到默认),否则用文件内容,都没有返回空串。
/// 第二个返回值:名字是不是来自环境变量(用于日志)。
pub fn voice_key_name_from(env: Option<&str>, file: Option<&str>) -> (String, bool) {
    if let Some(env) = env {
        let name = parse_voice_key_name(env);
        if !name.is_empty() {
            return (name, true);
        }
    }
    (file.map(parse_voice_key_name).unwrap_or_default(), false)
}

/// 当前配置的键名,以及它是不是来自环境变量。
pub fn read_voice_key_name() -> (String, bool) {
    let env = std::env::var(VOICE_KEY_ENV).ok();
    let from_env = voice_key_name_from(env.as_deref(), None);
    if from_env.1 {
        return from_env;
    }
    voice_key_name_from(None, read_config_file(VOICE_KEY_FILE).as_deref())
}

/// 隔一段时间重新读一次键名,名字变了才报告。不是线程安全的,放在处理按键的那个线程里用。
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

    /// 第一次调用总是返回 `Some`(给出启动时的键名,可能是空串)。之后距上次检查不到 [`Self::INTERVAL`] 就直接返回 `None`;
    /// 到了就重读,键名和上次返回的不同时返回 `Some(新名字)`。
    pub fn changed(&mut self) -> Option<String> {
        self.changed_at(Instant::now(), read_voice_key_name)
    }

    /// 同 [`Self::changed`],时间和读取方式由调用方给(测试用)。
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
        // 第一次总是报告,哪怕是空串。
        assert_eq!(watcher.changed_at(t0, name("")), Some(String::new()));
        // 不到间隔:不读,哪怕文件已经变了。
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(999), name("Pause")),
            None
        );
        // 到了间隔:读到新名字,报告。
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(1000), name("Pause")),
            Some("Pause".to_string())
        );
        // 又到了间隔,名字没变:不报告。
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(2500), name("Pause")),
            None
        );
        // 改回空串也是一次变化。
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
        // 距上一次真正检查(t0)已过 1000 ms:读取并报告 B。
        assert_eq!(
            watcher.changed_at(t0 + Duration::from_millis(1000), || (
                "B".to_string(),
                false
            )),
            Some("B".to_string())
        );
    }
}
