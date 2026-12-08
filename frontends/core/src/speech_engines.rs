//! 每次按住语音键时,前端希望 Gateway 使用的语音引擎(多引擎时的"引擎切换",见 `docs/decisions/0007`)。
//! 对应 C++ 的 `speech-engines.*`。
//!
//! 来源:环境变量 `PINSHUO_SPEECH_ENGINES`(非空时优先),否则配置目录里的 `speech-engines` 文件
//! (`$XDG_CONFIG_HOME/pinshuo/speech-engines`,没有 `XDG_CONFIG_HOME` 时用 `~/.config/pinshuo/speech-engines`)。
//! 内容是引擎 id(即 `gateway.toml` 里后端的 id),用 `,`、`+` 或空白分隔,例如 `doubao,sensevoice`。
//! 每次按下都重新读取,设置改了下一次按下就生效。没有偏好时返回空表,Gateway 使用全部配置的引擎。

use crate::config_files::read_config_file;

pub const SPEECH_ENGINES_ENV: &str = "PINSHUO_SPEECH_ENGINES";
pub const SPEECH_ENGINES_FILE: &str = "speech-engines";

fn is_separator(c: char) -> bool {
    matches!(
        c,
        ',' | '+' | ' ' | '\t' | '\n' | '\r' | '\u{0b}' | '\u{0c}'
    )
}

/// 把一段文字拆成引擎 id:按 `,`、`+` 和空白分隔,去掉两端空白,丢弃空项,按首次出现去重,保持原顺序。
/// 不认识的 id 原样保留(后端 id 由用户定义),只做 trim 和去重。旧名字 `local` 是现在的 `sensevoice`,照样认。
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

/// 按给定的来源取偏好(测试用):环境变量解析出非空结果时用它;否则用文件内容;都没有返回空表。
pub fn speech_engine_preference_from(env: Option<&str>, file: Option<&str>) -> Vec<String> {
    if let Some(env) = env {
        let from_env = parse_speech_engines(env);
        if !from_env.is_empty() {
            return from_env;
        }
    }
    file.map(parse_speech_engines).unwrap_or_default()
}

/// 读取当前的偏好。
pub fn read_speech_engine_preference() -> Vec<String> {
    let env = std::env::var(SPEECH_ENGINES_ENV).ok();
    // 环境变量给出了非空结果时不必读文件。
    if let Some(env) = env.as_deref() {
        let from_env = parse_speech_engines(env);
        if !from_env.is_empty() {
            return from_env;
        }
    }
    read_config_file(SPEECH_ENGINES_FILE)
        .map(|text| parse_speech_engines(&text))
        .unwrap_or_default()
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
