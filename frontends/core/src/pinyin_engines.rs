//! 每段拼音组合开始时,前端希望 Gateway 使用的拼音后端(多拼音后端时的"引擎开关",见 `docs/decisions/0025`)。
//! 照搬 `speech_engines`:来源是环境变量 `PINSHUO_PINYIN_ENGINES`(非空时优先),否则配置目录里的 `pinyin-engines` 文件
//! (`$XDG_CONFIG_HOME/pinshuo/pinyin-engines`,没有 `XDG_CONFIG_HOME` 时用 `~/.config/pinshuo/pinyin-engines`)。
//! 内容是后端 id(即 `gateway.toml` 里后端的 id),用 `,`、`+` 或空白分隔,例如 `doubao,wanxiang`。
//! 每个按键都重新读取(Gateway 只在一段组合的第一个按键上采纳它),设置改了下一段组合就生效。
//! 没有偏好时返回空表,Gateway 使用全部配置的拼音后端。

use crate::config_files::read_config_file;

pub const PINYIN_ENGINES_ENV: &str = "PINSHUO_PINYIN_ENGINES";
pub const PINYIN_ENGINES_FILE: &str = "pinyin-engines";

fn is_separator(c: char) -> bool {
    matches!(c, ',' | '+' | ' ' | '\t' | '\n' | '\r' | '\u{0b}' | '\u{0c}')
}

/// 把一段文字拆成后端 id:按 `,`、`+` 和空白分隔,丢弃空项,按首次出现去重,保持原顺序。不认识的 id 原样保留。
pub fn parse_pinyin_engines(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for part in text.split(is_separator).filter(|part| !part.is_empty()) {
        if !ids.iter().any(|seen| seen == part) {
            ids.push(part.to_string());
        }
    }
    ids
}

/// 按给定的来源取偏好(测试用):环境变量解析出非空结果时用它;否则用文件内容;都没有返回空表。
pub fn pinyin_engine_preference_from(env: Option<&str>, file: Option<&str>) -> Vec<String> {
    if let Some(env) = env {
        let from_env = parse_pinyin_engines(env);
        if !from_env.is_empty() {
            return from_env;
        }
    }
    file.map(parse_pinyin_engines).unwrap_or_default()
}

/// 读取当前的偏好。
pub fn read_pinyin_engine_preference() -> Vec<String> {
    let env = std::env::var(PINYIN_ENGINES_ENV).ok();
    if let Some(env) = env.as_deref() {
        let from_env = parse_pinyin_engines(env);
        if !from_env.is_empty() {
            return from_env;
        }
    }
    read_config_file(PINYIN_ENGINES_FILE)
        .map(|text| parse_pinyin_engines(&text))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_on_comma_plus_and_whitespace_and_deduplicates() {
        assert_eq!(parse_pinyin_engines("doubao,wanxiang"), ["doubao", "wanxiang"]);
        assert_eq!(parse_pinyin_engines(" a+b \t c\n"), ["a", "b", "c"]);
        assert_eq!(parse_pinyin_engines(",,b,a,b,"), ["b", "a"]);
        assert!(parse_pinyin_engines(" ,+ ").is_empty());
    }

    #[test]
    fn keeps_unknown_ids_as_written() {
        assert_eq!(parse_pinyin_engines("My-Engine_2,sogou"), ["My-Engine_2", "sogou"]);
        // 与语音不同:没有旧名字要改,local 就是 local。
        assert_eq!(parse_pinyin_engines("local"), ["local"]);
    }

    #[test]
    fn the_environment_wins_only_when_it_gives_something() {
        assert_eq!(pinyin_engine_preference_from(Some("a,b"), Some("c")), ["a", "b"]);
        assert_eq!(pinyin_engine_preference_from(Some(" , "), Some("c")), ["c"]);
        assert_eq!(pinyin_engine_preference_from(None, Some("c d")), ["c", "d"]);
        assert!(pinyin_engine_preference_from(None, None).is_empty());
    }
}
