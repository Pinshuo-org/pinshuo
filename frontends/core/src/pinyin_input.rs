//! 拼音输入方式:设置项 `pinyin-input`(决策 0046)。
//!
//! 来源:配置目录里的 `pinyin-input` 文件(`$XDG_CONFIG_HOME/pinshuo/pinyin-input`,没有时用 `~/.config/pinshuo/pinyin-input`),
//! 第一个词是:
//! - `classic`(默认):一次按键一次同步往返,预编辑在应用里,与以前完全一样;
//! - `panel`:面板输入。按键本地回显(决策 0021),分段条在候选卡片上,自动按字切块,点一个字只改这一块(决策 0046)。
//!
//! 没有文件、读不了、认不出的内容都是 `classic`。每次开始一段组合之前重新读取,改了下一段组合就生效;
//! 组合进行中不切换。`panel` 还要求候选卡片可用、输入框不是敏感输入框,不满足时这一段组合按 `classic` 走。

use crate::config_files::read_config_file;

/// 配置目录里的设置文件名。
pub const PINYIN_INPUT_FILE: &str = "pinyin-input";

/// 文件内容(第一个词)是不是 "panel"(区分大小写,与 `pinshuo-config` 的取值表一致)。纯函数,测试用。
pub fn is_panel(file_text: &str) -> bool {
    file_text.split_whitespace().next() == Some("panel")
}

/// 此刻设置是否要求面板输入(只看设置,不看卡片是否可用)。
pub fn panel_requested() -> bool {
    read_config_file(PINYIN_INPUT_FILE)
        .is_some_and(|text| is_panel(text.lines().next().unwrap_or("")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_word_panel_selects_the_panel() {
        assert!(is_panel("panel\n"));
        assert!(is_panel("  panel extra"));
        assert!(!is_panel(""));
        assert!(!is_panel("Panel"));
        assert!(!is_panel("classic"));
        assert!(!is_panel("panels"));
        assert!(!is_panel("my panel"), "只看第一个词");
    }
}
