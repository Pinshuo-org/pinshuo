//! User settings for symbol conversion: full-width/half-width, Chinese/English punctuation. The matching file is written by the floating toolbar of the UI helper process
//! (`frontends/ui/src/toolbar.rs`). The frontend reads it on every symbol conversion, so a switch on the toolbar takes effect on the next key.
//! Conversion rules and file contents: see `crates/pinshuo-symbols`.

use pinshuo_symbols::{SymbolMode, PUNCTUATION_FILE, SYMBOL_WIDTH_FILE};

use crate::config_files::read_config_file;

/// The symbol mode in effect now. With no file, or if it cannot be read, the default applies (half-width, English punctuation, i.e. no conversion).
pub fn current_symbol_mode() -> SymbolMode {
    SymbolMode::from_files(
        read_config_file(SYMBOL_WIDTH_FILE).as_deref(),
        read_config_file(PUNCTUATION_FILE).as_deref(),
    )
}
