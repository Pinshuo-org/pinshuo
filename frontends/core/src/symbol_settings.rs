//! 符号转换的用户设置:全角/半角、中文/英文标点。对应的文件由界面辅助进程的悬浮工具栏写
//! (`frontends/ui/src/toolbar.rs`),前端在每次要转换符号时读,所以在工具栏上切换后下一个键就生效。
//! 转换规则和文件内容见 `crates/pinshuo-symbols`。

use pinshuo_symbols::{SymbolMode, PUNCTUATION_FILE, SYMBOL_WIDTH_FILE};

use crate::config_files::read_config_file;

/// 此刻生效的符号模式;没有文件、读不了都是默认(半角、英文标点,即不转换)。
pub fn current_symbol_mode() -> SymbolMode {
    SymbolMode::from_files(
        read_config_file(SYMBOL_WIDTH_FILE).as_deref(),
        read_config_file(PUNCTUATION_FILE).as_deref(),
    )
}
