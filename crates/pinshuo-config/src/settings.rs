//! 设置项表和读写。每个设置项对应配置目录里的一个文件(格式见 `frontends/ui/src/settings.rs` 开头的表)。
//!
//! - 读:宽松,和前端一致。没有文件、是空的、认不出的内容都按默认值,只是 [`Source`] 会说明是哪一种。
//! - 写:严格。值不在合法范围就拒绝,不写文件;写进去的永远是规范写法加换行。
//! - 默认值不写文件:`unset` 删除文件,效果等于默认。

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ConfigError;
use crate::paths;

/// 设置项的取值种类。
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    /// 几个固定的词里选一个。`ignore_case`:读文件时不分大小写(前端对这几项就是不分的)。
    Choice {
        choices: &'static [&'static str],
        default: &'static str,
        ignore_case: bool,
    },
    /// 一个不含空白的词,如 X11 键名。没有文件就是默认值。
    Word { default: &'static str },
    /// 逗号分隔的自由文字,如屏幕偏好。没有文件就是空。
    Text,
    /// 单行文字。保留内部的空格和标点。
    Line,
    /// 程序标识的列表:逗号分隔的一行文字(规范写法同 `Text`),匹配时不分大小写。
    Apps,
    /// 引擎 id 的列表(逗号、加号或空白分隔,id 只含 ASCII 字母、数字、`_`、`-`)。空列表 = 没有偏好,Gateway 用全部引擎。
    /// `speech`:语音引擎,旧名字 `local` 按 `sensevoice` 算。
    Engines { speech: bool },
    /// 一天里的固定时刻列表:逗号分隔的 `HH:MM`(本地时间),最多 [`MAX_TIMES`] 个,规范写法升序、去重、补零。空 = 关闭。
    Times,
}

/// `Kind::Times` 最多几个时刻。Gateway 读时也按这个数截断(`gateway/src/restart.rs`)。
pub const MAX_TIMES: usize = 4;

/// 一个设置项。
#[derive(Debug, Clone, Copy)]
pub struct Setting {
    /// 命令行里的名字,同时是配置目录里的文件名。
    pub key: &'static str,
    /// 环境变量(非空时前端优先用它,不写文件)。只做说明,本库不读。
    pub env: Option<&'static str>,
    pub kind: Kind,
    /// 一句话说明。
    pub summary: &'static str,
}

const ON_OFF: &[&str] = &["on", "off"];

pub const VOICE_SUFFIX_ENABLED: Setting = Setting {
    key: "voice-suffix-enabled",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "语音上屏时追加括号后缀(on、off)",
};

pub const VOICE_SUFFIX_TEXT: Setting = Setting {
    key: "voice-suffix-text",
    env: None,
    kind: Kind::Line,
    summary: "语音后缀内容,不用写括号,留空不追加",
};

pub const VOICE_SUFFIX_BLACKLIST: Setting = Setting {
    key: "voice-suffix-blacklist",
    env: None,
    kind: Kind::Apps,
    summary: "不追加语音后缀的程序:逗号分隔的程序标识(如 qq,不分大小写);空 = 所有程序都追加",
};

pub const ENGINE_RESTART_TIMES: Setting = Setting {
    key: "engine-restart-times",
    env: None,
    kind: Kind::Times,
    summary: "上游引擎定时重启的时刻,本地时间 HH:MM,逗号分隔,最多 4 个,如 04:00;空 = 不定时重启(决策 0051)",
};

pub const ENGINE_RESTART_ENGINES: Setting = Setting {
    key: "engine-restart-engines",
    env: None,
    kind: Kind::Engines { speech: false },
    summary: "参与定时重启的引擎 id,如 wanxiang,sensevoice;空 = 所有接入了监督程序的引擎(决策 0051)",
};

/// 全部设置项,按设置面板的分组排列。
pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "voice-key",
        env: Some("PINSHUO_VOICE_KEY"),
        kind: Kind::Word { default: "Alt_R" },
        summary: "按住说话的键(X11 键名,如 Alt_R、Shift_R、Pause)",
    },
    Setting {
        key: "voice-size",
        env: Some("PINSHUO_VOICE_SIZE"),
        kind: Kind::Choice {
            choices: &["small", "medium", "large"],
            default: "small",
            ignore_case: true,
        },
        summary: "语音面板的大小",
    },
    Setting {
        key: "voice-position",
        env: Some("PINSHUO_VOICE_POSITION"),
        kind: Kind::Choice {
            choices: &["upper-middle", "middle", "lower-middle"],
            default: "upper-middle",
            ignore_case: false,
        },
        summary: "语音面板在屏幕上的位置",
    },
    Setting {
        key: "voice-screen",
        env: Some("PINSHUO_VOICE_SCREENS"),
        kind: Kind::Text,
        summary: "语音面板放在哪块屏:逗号分隔,数字是第几块(从 1 起),其他是输出名,取第一个连着的;空 = 主屏",
    },
    VOICE_SUFFIX_ENABLED,
    VOICE_SUFFIX_TEXT,
    VOICE_SUFFIX_BLACKLIST,
    Setting {
        key: "voice-sound-start",
        env: None,
        kind: Kind::Choice {
            choices: ON_OFF,
            default: "on",
            ignore_case: true,
        },
        summary: "开始录音时的提示音(on、off)",
    },
    Setting {
        key: "voice-sound-done",
        env: None,
        kind: Kind::Choice {
            choices: ON_OFF,
            default: "on",
            ignore_case: true,
        },
        summary: "录音结束时的提示音(on、off)",
    },
    Setting {
        key: "voice-sound-style",
        env: None,
        kind: Kind::Choice {
            choices: &[
                "woodblock",
                "sine",
                "drop",
                "bell",
                "bubble",
                "marimba",
                "tick",
                "glass",
                "soft-fifth",
            ],
            default: "woodblock",
            ignore_case: false,
        },
        summary: "提示音的音色",
    },
    Setting {
        key: "voice-sound-volume",
        env: None,
        kind: Kind::Choice {
            choices: &["low", "medium", "high"],
            default: "medium",
            ignore_case: false,
        },
        summary: "提示音的音量",
    },
    Setting {
        key: "toolbar",
        env: None,
        kind: Kind::Choice {
            choices: ON_OFF,
            default: "on",
            ignore_case: true,
        },
        summary: "悬浮工具栏(on、off)",
    },
    Setting {
        key: "symbol-width",
        env: None,
        kind: Kind::Choice {
            choices: &["half", "full"],
            default: "half",
            ignore_case: true,
        },
        summary: "符号的宽度:half 半角、full 全角",
    },
    Setting {
        key: "punctuation",
        env: None,
        kind: Kind::Choice {
            choices: &["english", "chinese"],
            default: "english",
            ignore_case: true,
        },
        summary: "标点的样式:english 英文标点、chinese 中文标点",
    },
    Setting {
        key: "pinyin-input",
        env: None,
        kind: Kind::Choice {
            choices: &["classic", "panel"],
            default: "classic",
            ignore_case: false,
        },
        summary: "拼音输入方式:classic 逐键同步、预编辑在应用里;panel 面板输入(本地回显、自动切块、点字修改,要候选卡片)",
    },
    Setting {
        key: "candidate-ui",
        env: None,
        kind: Kind::Choice {
            choices: &["custom", "system"],
            default: "custom",
            ignore_case: false,
        },
        summary: "拼音候选窗:custom 用拼说自己的候选卡片、system 只用输入法框架自带的",
    },
    Setting {
        key: "candidate-theme",
        env: None,
        kind: Kind::Choice {
            choices: &["system", "dai", "indigo", "amber", "rouge", "moss"],
            default: "system",
            ignore_case: false,
        },
        summary: "候选卡片的配色主题:system 跟随系统,或五套之一",
    },
    Setting {
        key: "candidate-scheme",
        env: None,
        kind: Kind::Choice {
            choices: &["auto", "light", "dark"],
            default: "auto",
            ignore_case: false,
        },
        summary: "候选卡片的明暗:auto 跟随系统",
    },
    Setting {
        key: "speech-engines",
        env: Some("PINSHUO_SPEECH_ENGINES"),
        kind: Kind::Engines { speech: true },
        summary: "语音识别引擎的偏好,如 doubao,sensevoice;空 = 用 Gateway 配置的全部引擎",
    },
    Setting {
        key: "pinyin-engines",
        env: Some("PINSHUO_PINYIN_ENGINES"),
        kind: Kind::Engines { speech: false },
        summary: "拼音后端的偏好,如 doubao,wanxiang;空 = 用 Gateway 配置的全部拼音后端",
    },
    ENGINE_RESTART_TIMES,
    ENGINE_RESTART_ENGINES,
];

/// 按名字找设置项。
pub fn find(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// 生效的值是从哪来的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// 文件里写了合法的值。
    File,
    /// 没有文件,或文件是空的。
    Default,
    /// 文件里有内容但认不出,前端按默认值处理。
    InvalidFile,
}

/// 一个设置项此刻的值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    /// 生效的值(规范写法;列表用逗号连接,空列表是空串)。
    pub value: String,
    pub source: Source,
}

/// 引擎 id 的分隔符,与前端 `speech_engines`/`pinyin_engines` 一致。
fn is_engine_separator(c: char) -> bool {
    c == ',' || c == '+' || c.is_whitespace()
}

fn valid_engine_id(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 拆引擎列表:返回合法 id(去重、保持顺序)和被丢掉的非法词。
fn split_engines(text: &str, speech: bool) -> (Vec<String>, Vec<String>) {
    let mut ids: Vec<String> = Vec::new();
    let mut bad = Vec::new();
    for token in text.split(is_engine_separator).filter(|t| !t.is_empty()) {
        if !valid_engine_id(token) {
            bad.push(token.to_string());
            continue;
        }
        let id = if speech && token == "local" {
            "sensevoice"
        } else {
            token
        };
        if !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_string());
        }
    }
    (ids, bad)
}

fn first_word(text: &str) -> Option<&str> {
    text.split_whitespace().next()
}

impl Setting {
    /// 默认值的文字(列表和自由文字的默认是空串)。
    pub fn default_value(&self) -> &'static str {
        match self.kind {
            Kind::Choice { default, .. } | Kind::Word { default } => default,
            Kind::Text | Kind::Apps | Kind::Line | Kind::Engines { .. } | Kind::Times => "",
        }
    }

    /// 合法写法的说明,出错信息和 `config list` 用。
    pub fn expected(&self) -> String {
        match self.kind {
            Kind::Choice { choices, .. } => format!("取 {} 之一", choices.join("、")),
            Kind::Word { .. } => "一个不含空白的词".to_string(),
            Kind::Text => "逗号分隔的屏幕序号或输出名(一行)".to_string(),
            Kind::Apps => "逗号分隔的程序标识(一行),不分大小写".to_string(),
            Kind::Line => "单行文字".to_string(),
            Kind::Engines { .. } => {
                "引擎 id 列表,用逗号、加号或空白分隔,id 只含字母、数字、_、-".to_string()
            }
            Kind::Times => format!("本地时间 HH:MM,逗号分隔,最多 {MAX_TIMES} 个(如 04:00,16:30)"),
        }
    }

    /// 文件内容 → 此刻的值。`None` 是没有文件。
    pub fn effective(&self, file_text: Option<&str>) -> Effective {
        let default = |source| Effective {
            value: self.default_value().to_string(),
            source,
        };
        let Some(text) = file_text else {
            return default(Source::Default);
        };
        match self.kind {
            Kind::Choice {
                choices,
                ignore_case,
                ..
            } => match first_word(text) {
                None => default(Source::Default),
                Some(word) => {
                    let hit = choices.iter().find(|c| {
                        if ignore_case {
                            c.eq_ignore_ascii_case(word)
                        } else {
                            **c == word
                        }
                    });
                    match hit {
                        Some(c) => Effective {
                            value: (*c).to_string(),
                            source: Source::File,
                        },
                        None => default(Source::InvalidFile),
                    }
                }
            },
            Kind::Word { .. } => match first_word(text) {
                None => default(Source::Default),
                Some(word) => Effective {
                    value: word.to_string(),
                    source: Source::File,
                },
            },
            Kind::Line => match text.trim() {
                "" => default(Source::Default),
                line if line.contains(char::is_control) => default(Source::InvalidFile),
                line => Effective {
                    value: line.to_owned(),
                    source: Source::File,
                },
            },
            Kind::Text | Kind::Apps => {
                let value = normalize_text(text);
                if value.is_empty() {
                    default(Source::Default)
                } else {
                    Effective {
                        value,
                        source: Source::File,
                    }
                }
            }
            Kind::Times => {
                let (times, bad) = split_times(text);
                // 读时宽松:认得出的时刻照用,一个都认不出才按默认(并标成坏文件)。
                if times.is_empty() {
                    default(if bad.is_empty() {
                        Source::Default
                    } else {
                        Source::InvalidFile
                    })
                } else {
                    Effective {
                        value: times.join(","),
                        source: Source::File,
                    }
                }
            }
            Kind::Engines { speech } => {
                let (ids, bad) = split_engines(text, speech);
                if ids.is_empty() {
                    default(if bad.is_empty() {
                        Source::Default
                    } else {
                        Source::InvalidFile
                    })
                } else {
                    Effective {
                        value: ids.join(","),
                        source: Source::File,
                    }
                }
            }
        }
    }

    /// 校验用户给的值,返回要写进文件的规范写法(不含换行)。
    pub fn normalize(&self, input: &str) -> Result<String, ConfigError> {
        let bad = |this: &Setting| ConfigError::InvalidValue {
            key: this.key,
            value: input.to_string(),
            expected: this.expected(),
        };
        match self.kind {
            Kind::Choice {
                choices,
                ignore_case,
                ..
            } => {
                let word = input.trim();
                choices
                    .iter()
                    .find(|c| {
                        if ignore_case {
                            c.eq_ignore_ascii_case(word)
                        } else {
                            **c == word
                        }
                    })
                    .map(|c| (*c).to_string())
                    .ok_or_else(|| bad(self))
            }
            Kind::Word { .. } => {
                let word = input.trim();
                if word.is_empty() || word.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    Err(bad(self))
                } else {
                    Ok(word.to_string())
                }
            }
            Kind::Line => {
                if input.contains(char::is_control) || input.trim().is_empty() {
                    return Err(bad(self));
                }
                Ok(input.trim().to_owned())
            }
            Kind::Text | Kind::Apps => {
                if input.contains(['\n', '\r']) {
                    return Err(bad(self));
                }
                let value = normalize_text(input);
                if value.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(value)
                }
            }
            Kind::Times => {
                let (times, invalid) = split_times(input);
                if times.is_empty() || !invalid.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(times.join(","))
                }
            }
            Kind::Engines { speech } => {
                let (ids, invalid) = split_engines(input, speech);
                if ids.is_empty() || !invalid.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(ids.join(","))
                }
            }
        }
    }
}

/// 时刻列表:逗号或空白分隔的 `H:MM` / `HH:MM`。返回(规范写法 `HH:MM` 的升序去重列表,不合法的项)。
/// 合法的超过 [`MAX_TIMES`] 个时,多出来的算不合法(写入时拒绝;读时 Gateway 只取前几个)。
fn split_times(text: &str) -> (Vec<String>, Vec<String>) {
    let mut minutes: Vec<u16> = Vec::new();
    let mut invalid = Vec::new();
    for item in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|i| !i.is_empty())
    {
        let parsed = item.split_once(':').and_then(|(hour, minute)| {
            if hour.is_empty() || hour.len() > 2 || minute.len() != 2 {
                return None;
            }
            let (hour, minute) = (hour.parse::<u16>().ok()?, minute.parse::<u16>().ok()?);
            (hour < 24 && minute < 60).then_some(hour * 60 + minute)
        });
        match parsed {
            Some(value) => minutes.push(value),
            None => invalid.push(item.to_string()),
        }
    }
    minutes.sort_unstable();
    minutes.dedup();
    if minutes.len() > MAX_TIMES {
        invalid.extend(
            minutes
                .split_off(MAX_TIMES)
                .iter()
                .map(|m| format!("{:02}:{:02}", m / 60, m % 60)),
        );
    }
    let times = minutes
        .iter()
        .map(|m| format!("{:02}:{:02}", m / 60, m % 60))
        .collect();
    (times, invalid)
}

/// 逗号分隔的自由文字:去两端空白,丢掉空项,用逗号连接。
fn normalize_text(text: &str) -> String {
    text.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// 配置目录里的设置文件。
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// 用进程环境里的配置目录(见 [`paths::config_dir`])。
    pub fn from_env() -> Result<Self, ConfigError> {
        paths::config_dir()
            .map(Self::new)
            .ok_or(ConfigError::NoDirectory {
                what: "配置目录",
                hint: "设置 XDG_CONFIG_HOME 或 HOME(Windows 是 APPDATA),或用 --config-dir 指定",
            })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, setting: &Setting) -> PathBuf {
        self.dir.join(setting.key)
    }

    /// 文件的内容;没有文件返回 `None`。非法 UTF-8 按替换字符读(设置文件是文本)。
    pub fn read_raw(&self, setting: &Setting) -> Result<Option<String>, ConfigError> {
        match fs::read(self.path(setting)) {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(ConfigError::Io {
                path: self.path(setting),
                source,
            }),
        }
    }

    /// 此刻的值。
    pub fn get(&self, setting: &Setting) -> Result<Effective, ConfigError> {
        Ok(setting.effective(self.read_raw(setting)?.as_deref()))
    }

    /// 校验后写入,返回写进去的规范写法。
    pub fn set(&self, setting: &Setting, input: &str) -> Result<String, ConfigError> {
        let value = setting.normalize(input)?;
        crate::write_atomic(&self.path(setting), &format!("{value}\n"))?;
        Ok(value)
    }

    /// 删除文件,回到默认。原来有文件返回 `true`。
    pub fn unset(&self, setting: &Setting) -> Result<bool, ConfigError> {
        match fs::remove_file(self.path(setting)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(ConfigError::Io {
                path: self.path(setting),
                source,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(key: &str) -> &'static Setting {
        find(key).unwrap()
    }

    #[test]
    fn keys_are_unique_and_defaults_are_legal() {
        for (i, a) in SETTINGS.iter().enumerate() {
            for b in &SETTINGS[i + 1..] {
                assert_ne!(a.key, b.key);
            }
            if let Kind::Choice {
                choices, default, ..
            } = a.kind
            {
                assert!(choices.contains(&default), "{} 的默认值不在选项里", a.key);
            }
        }
    }

    #[test]
    fn choice_reads_leniently_and_writes_strictly() {
        let w = s("symbol-width");
        assert_eq!(w.effective(None).source, Source::Default);
        assert_eq!(w.effective(None).value, "half");
        assert_eq!(w.effective(Some("  FULL extra\n")).value, "full");
        assert_eq!(w.effective(Some("   \n")).source, Source::Default);
        let junk = w.effective(Some("wide"));
        assert_eq!(
            (junk.value.as_str(), junk.source),
            ("half", Source::InvalidFile)
        );
        assert_eq!(w.normalize(" Full ").unwrap(), "full");
        assert!(w.normalize("wide").is_err());
        assert!(w.normalize("").is_err());
        // candidate-ui 区分大小写,与前端一致。
        let ui = s("candidate-ui");
        assert_eq!(ui.effective(Some("System")).source, Source::InvalidFile);
        assert!(ui.normalize("System").is_err());
        assert_eq!(ui.normalize("system").unwrap(), "system");
    }

    #[test]
    fn engines_parse_like_the_frontend() {
        let sp = s("speech-engines");
        assert_eq!(
            sp.normalize("doubao + local, doubao").unwrap(),
            "doubao,sensevoice"
        );
        assert_eq!(s("pinyin-engines").normalize("local").unwrap(), "local");
        assert!(sp.normalize("").is_err(), "清空用 unset");
        assert!(sp.normalize("a,b/c").is_err());
        assert_eq!(sp.effective(Some("a b,,a")).value, "a,b");
        assert_eq!(sp.effective(Some("a/b")).source, Source::InvalidFile);
        assert_eq!(sp.effective(None).value, "");
    }

    #[test]
    fn word_and_text_rules() {
        let k = s("voice-key");
        assert_eq!(k.effective(None).value, "Alt_R");
        assert_eq!(k.effective(Some(" Pause x")).value, "Pause");
        assert!(k.normalize("Alt R").is_err());
        assert!(k.normalize("").is_err());
        let scr = s("voice-screen");
        assert_eq!(scr.normalize(" HDMI-A-1 ,, 2 ").unwrap(), "HDMI-A-1,2");
        assert!(scr.normalize("a\nb").is_err());
        assert_eq!(scr.effective(None).value, "");
    }

    #[test]
    fn voice_suffix_blacklist_is_a_normalized_comma_list() {
        let list = s("voice-suffix-blacklist");
        assert_eq!(list.effective(None).value, "");
        assert_eq!(list.normalize(" qq , Telegram,,").unwrap(), "qq,Telegram");
        assert_eq!(list.effective(Some("qq, wechat\n")).value, "qq,wechat");
        assert!(list.normalize("  ").is_err());
        assert!(list.normalize("a\nb").is_err());
    }

    #[test]
    fn voice_suffix_keeps_punctuation_and_internal_spaces() {
        let suffix = s("voice-suffix-text");
        assert_eq!(s("voice-suffix-enabled").effective(None).value, "off");
        assert_eq!(suffix.effective(None).value, "");
        assert_eq!(suffix.effective(Some("　 \n")).value, "");
        let text = "Voice,  拼说";
        assert_eq!(suffix.normalize(&format!(" {text} ")).unwrap(), text);
        assert_eq!(suffix.effective(Some(&format!("{text}\n"))).value, text);
        for bad in ["a\nb", "a\rb", "a\0b"] {
            assert!(suffix.normalize(bad).is_err());
            assert_eq!(suffix.effective(Some(bad)).source, Source::InvalidFile);
        }
    }

    #[test]
    fn restart_times_are_a_normalized_sorted_list() {
        let times = s("engine-restart-times");
        assert_eq!(times.normalize("4:00").unwrap(), "04:00");
        assert_eq!(
            times.normalize("16:30, 04:00 ,04:00").unwrap(),
            "04:00,16:30"
        );
        for bad in [
            "",
            "24:00",
            "12:60",
            "12:5",
            "noon",
            "04:00,xx",
            "01:00,02:00,03:00,04:00,05:00",
        ] {
            assert!(times.normalize(bad).is_err(), "{bad:?}");
        }
        // 读时宽松:认得出的照用,一个都认不出按默认。
        assert_eq!(
            times.effective(Some("16:30,xx,4:00\n")).value,
            "04:00,16:30"
        );
        assert_eq!(times.effective(Some("xx\n")).value, "");
        assert_eq!(times.effective(Some("xx\n")).source, Source::InvalidFile);
        assert_eq!(times.effective(None).source, Source::Default);
    }

    #[test]
    fn restart_engines_use_the_engine_list_rules() {
        let engines = s("engine-restart-engines");
        assert_eq!(
            engines.normalize("wanxiang + sensevoice").unwrap(),
            "wanxiang,sensevoice"
        );
        assert!(engines.normalize("bad!").is_err());
        assert_eq!(engines.effective(None).value, "");
    }

    #[test]
    fn store_round_trip_and_unset() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::new(d.path().join("nested/pinshuo"));
        let w = s("punctuation");
        assert_eq!(store.get(w).unwrap().source, Source::Default);
        assert_eq!(store.set(w, "Chinese").unwrap(), "chinese");
        assert_eq!(
            std::fs::read_to_string(store.dir().join("punctuation")).unwrap(),
            "chinese\n"
        );
        assert_eq!(store.get(w).unwrap().value, "chinese");
        assert!(store.set(w, "klingon").is_err());
        assert_eq!(store.get(w).unwrap().value, "chinese", "拒绝的值不改文件");
        assert!(store.unset(w).unwrap());
        assert!(!store.unset(w).unwrap());
        assert_eq!(store.get(w).unwrap().source, Source::Default);
        // 临时文件不留下。
        let left: Vec<_> = std::fs::read_dir(store.dir()).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// 取值表和 pinshuo-symbols 的解析、写出对得上:两边的词不能各写各的。
    #[test]
    fn symbol_settings_agree_with_the_symbols_crate() {
        use pinshuo_symbols::{PunctStyle, SymbolWidth};
        for word in ["half", "full"] {
            assert_eq!(SymbolWidth::parse(word).word(), word);
            assert!(s("symbol-width").normalize(word).is_ok());
        }
        for word in ["english", "chinese"] {
            assert_eq!(PunctStyle::parse(word).word(), word);
            assert!(s("punctuation").normalize(word).is_ok());
        }
        assert_eq!(s("symbol-width").key, pinshuo_symbols::SYMBOL_WIDTH_FILE);
        assert_eq!(s("punctuation").key, pinshuo_symbols::PUNCTUATION_FILE);
    }
}
