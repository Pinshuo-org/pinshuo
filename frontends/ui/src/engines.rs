//! 语音引擎的显示名和颜色。颜色和名字取自台阶输入法(taijie-voice-hud 的 ENGINES、PROVIDER_COLORS),
//! Fun-ASR 按拼说的写法。认不出的引擎标识原样显示,颜色用中性灰。

const NEUTRAL: &str = "#9aa0a8";

const TABLE: &[(&str, &str, &str)] = &[
    ("doubao", "豆包", "#6b9aff"),
    ("xunfei", "讯飞", "#ff78b0"),
    ("local", "本地", "#a8dc58"),
    ("azure", "Azure", "#3ecbff"),
    ("qwen", "Qwen3", "#c482ff"),
    ("funasr", "Fun-ASR", "#ffb347"),
];

/// (显示名, 颜色 `#rrggbb`)。
pub fn describe(id: &str) -> (&str, &str) {
    match TABLE.iter().find(|(known, _, _)| *known == id) {
        Some((_, name, color)) => (name, color),
        None => (id, NEUTRAL),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_engines_have_their_names_and_colors() {
        assert_eq!(describe("doubao"), ("豆包", "#6b9aff"));
        assert_eq!(describe("funasr"), ("Fun-ASR", "#ffb347"));
    }

    #[test]
    fn unknown_engine_shows_its_id_in_neutral_grey() {
        assert_eq!(describe("newengine"), ("newengine", NEUTRAL));
        assert_eq!(describe(""), ("", NEUTRAL));
    }
}
