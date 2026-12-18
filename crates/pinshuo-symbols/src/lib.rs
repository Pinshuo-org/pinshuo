//! Symbol conversion: full-width/half-width, Chinese/English punctuation. Pure logic, independent of any IME framework, and does not read files (the caller supplies the contents).
//!
//! Two independent switches, both user settings, stored as one-word files in the config directory (`~/.config/pinshuo/`, on Windows `%APPDATA%\pinshuo`).
//! The two buttons on the floating toolbar write them, and the frontend reads them when a symbol key is pressed:
//!
//! | File | Contents | Default |
//! | --- | --- | --- |
//! | [`SYMBOL_WIDTH_FILE`] `symbol-width` | `half` (half-width), `full` (full-width) | `half` |
//! | [`PUNCTUATION_FILE`] `punctuation` | `english` (English punctuation), `chinese` (Chinese punctuation) | `english` |
//!
//! The default values keep the original behavior: with no combination, a symbol key is handed back to the application unchanged.
//!
//! Conversion rules ([`SymbolMode::convert`]; keys are X11 keysyms, and printable ASCII symbol keysyms have the same value as the character):
//! 1. Chinese punctuation is on, and this symbol has a Chinese counterpart (`, . ; : ! ? \ ( ) < > [ ] ^ _ ~ $` `` ` `` `'` `"`): use Chinese punctuation.
//!    Quotes pair up: `"` opens with “ and closes with ”; `'` opens with ‘ and closes with ’. [`QuoteState`] records open/close.
//! 2. Otherwise, if full-width is on: convert to the full-width form (U+FF01 to U+FF5E, one-to-one with ASCII 0x21 to 0x7E).
//! 3. Otherwise, no conversion: returns `None`, and the key is handed back to the application unchanged.
//!
//! Only symbols are converted: letters, digits and spaces are not handled here.
//!
//! Known limitation: with Chinese punctuation on, `.` and `,` after digits (`3.14`, `1,000`) are also converted to `。` and `，`; there is no context check.

use std::cell::Cell;

/// File name for the full-width/half-width setting.
pub const SYMBOL_WIDTH_FILE: &str = "symbol-width";
/// File name for the Chinese/English punctuation setting.
pub const PUNCTUATION_FILE: &str = "punctuation";

/// Width of a symbol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SymbolWidth {
    #[default]
    Half,
    Full,
}

impl SymbolWidth {
    /// The first word of the file contents; only `full` is full-width, anything else (including empty or garbled) is half-width.
    pub fn parse(text: &str) -> Self {
        match text.split_whitespace().next() {
            Some(w) if w.eq_ignore_ascii_case("full") => SymbolWidth::Full,
            _ => SymbolWidth::Half,
        }
    }

    /// The word written to the file.
    pub fn word(self) -> &'static str {
        match self {
            SymbolWidth::Half => "half",
            SymbolWidth::Full => "full",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            SymbolWidth::Half => SymbolWidth::Full,
            SymbolWidth::Full => SymbolWidth::Half,
        }
    }
}

/// Style of punctuation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PunctStyle {
    #[default]
    English,
    Chinese,
}

impl PunctStyle {
    /// The first word of the file contents; only `chinese` is Chinese punctuation, anything else is English punctuation.
    pub fn parse(text: &str) -> Self {
        match text.split_whitespace().next() {
            Some(w) if w.eq_ignore_ascii_case("chinese") => PunctStyle::Chinese,
            _ => PunctStyle::English,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            PunctStyle::English => "english",
            PunctStyle::Chinese => "chinese",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            PunctStyle::English => PunctStyle::Chinese,
            PunctStyle::Chinese => PunctStyle::English,
        }
    }
}

/// The state of both switches combined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SymbolMode {
    pub width: SymbolWidth,
    pub punct: PunctStyle,
}

/// Open/close state of paired quotes: each of `"` and `'` records a "next one is an opening quote".
#[derive(Debug, Default)]
pub struct QuoteState {
    double_closes_next: Cell<bool>,
    single_closes_next: Cell<bool>,
}

impl QuoteState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns to "the next one is an opening quote".
    pub fn reset(&self) {
        self.double_closes_next.set(false);
        self.single_closes_next.set(false);
    }

    fn pair(cell: &Cell<bool>, open: &'static str, close: &'static str) -> &'static str {
        let closing = cell.get();
        cell.set(!closing);
        if closing {
            close
        } else {
            open
        }
    }
}

/// Whether this keysym is a printable ASCII symbol (punctuation and symbols; excludes letters, digits and space).
/// The adapter layer uses this to decide whether a "Shift-only key" goes to the controller: `!`, `?`, `(` all need Shift, but they are symbols.
pub fn is_symbol_keysym(sym: u32) -> bool {
    matches!(sym, 0x21..=0x7e) && !(sym as u8).is_ascii_alphanumeric()
}

impl SymbolMode {
    /// Contents of the two setting files (`None` if there is no file).
    pub fn from_files(width: Option<&str>, punct: Option<&str>) -> Self {
        SymbolMode {
            width: width.map(SymbolWidth::parse).unwrap_or_default(),
            punct: punct.map(PunctStyle::parse).unwrap_or_default(),
        }
    }

    /// Both switches at their defaults: no symbol is converted.
    pub fn is_passthrough(self) -> bool {
        self == SymbolMode::default()
    }

    /// The text to commit for a symbol key; `None` if it is not converted (the key is handed back to the application unchanged). If `sym` is not a symbol (letter, digit, function key), it is always `None`.
    pub fn convert(self, sym: u32, quotes: &QuoteState) -> Option<String> {
        if !is_symbol_keysym(sym) {
            return None;
        }
        let ch = sym as u8 as char;
        if self.punct == PunctStyle::Chinese {
            if let Some(text) = chinese(ch, quotes) {
                return Some(text.to_owned());
            }
        }
        if self.width == SymbolWidth::Full {
            return char::from_u32(sym + 0xFEE0).map(String::from);
        }
        None
    }
}

fn chinese(ch: char, quotes: &QuoteState) -> Option<&'static str> {
    Some(match ch {
        ',' => "，",
        '.' => "。",
        ';' => "；",
        ':' => "：",
        '!' => "！",
        '?' => "？",
        '\\' => "、",
        '(' => "（",
        ')' => "）",
        '<' => "《",
        '>' => "》",
        '[' => "【",
        ']' => "】",
        '^' => "……",
        '_' => "——",
        '~' => "～",
        '$' => "￥",
        '`' => "·",
        '"' => QuoteState::pair(&quotes.double_closes_next, "“", "”"),
        '\'' => QuoteState::pair(&quotes.single_closes_next, "‘", "’"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF_EN: SymbolMode = SymbolMode { width: SymbolWidth::Half, punct: PunctStyle::English };
    const FULL_EN: SymbolMode = SymbolMode { width: SymbolWidth::Full, punct: PunctStyle::English };
    const HALF_ZH: SymbolMode = SymbolMode { width: SymbolWidth::Half, punct: PunctStyle::Chinese };
    const FULL_ZH: SymbolMode = SymbolMode { width: SymbolWidth::Full, punct: PunctStyle::Chinese };

    fn conv(mode: SymbolMode, ch: char) -> Option<String> {
        mode.convert(ch as u32, &QuoteState::new())
    }

    #[test]
    fn the_default_leaves_every_key_alone() {
        assert!(SymbolMode::default().is_passthrough());
        for sym in 0u32..0x110 {
            assert_eq!(HALF_EN.convert(sym, &QuoteState::new()), None, "{sym:#x}");
        }
    }

    #[test]
    fn symbol_keysyms_are_ascii_punctuation_only() {
        for sym in 0x21u32..=0x7e {
            let c = sym as u8 as char;
            assert_eq!(is_symbol_keysym(sym), !c.is_ascii_alphanumeric(), "{c}");
        }
        for sym in [0x20u32, 0x7f, 0xff08, 0xff0d, 0xffe1, 0xffb1, 0xa5] {
            assert!(!is_symbol_keysym(sym), "{sym:#x}");
        }
    }

    #[test]
    fn full_width_maps_every_ascii_symbol_to_its_fullwidth_form() {
        for sym in 0x21u32..=0x7e {
            let c = sym as u8 as char;
            if c.is_ascii_alphanumeric() {
                assert_eq!(conv(FULL_EN, c), None, "{c}: letters and digits are not converted");
                continue;
            }
            let out = conv(FULL_EN, c).unwrap_or_else(|| panic!("{c} was not converted"));
            assert_eq!(out.chars().count(), 1);
            assert_eq!(out.chars().next().unwrap() as u32, sym + 0xFEE0, "{c}");
        }
        assert_eq!(conv(FULL_EN, ','), Some("，".into()));
        assert_eq!(conv(FULL_EN, '!'), Some("！".into()));
        assert_eq!(conv(FULL_EN, '('), Some("（".into()));
        assert_eq!(conv(FULL_EN, '@'), Some("＠".into()));
        assert_eq!(conv(FULL_EN, '.'), Some("．".into()), "the full-width period is not the Chinese full stop");
    }

    #[test]
    fn full_width_never_touches_letters_digits_or_space() {
        for c in ['a', 'Z', '0', '9', ' '] {
            assert_eq!(conv(FULL_EN, c), None, "{c:?}");
        }
    }

    #[test]
    fn chinese_punctuation_maps_the_usual_keys() {
        let table = [
            (',', "，"), ('.', "。"), (';', "；"), (':', "："), ('!', "！"), ('?', "？"), ('\\', "、"), ('(', "（"), (')', "）"),
            ('<', "《"), ('>', "》"), ('[', "【"), (']', "】"), ('^', "……"), ('_', "——"), ('~', "～"), ('$', "￥"), ('`', "·"),
        ];
        for (c, want) in table {
            assert_eq!(conv(HALF_ZH, c).as_deref(), Some(want), "{c}");
        }
    }

    #[test]
    fn chinese_punctuation_leaves_unmapped_symbols_alone_when_half_width() {
        for c in ['@', '#', '%', '&', '*', '+', '-', '=', '/', '|', '{', '}'] {
            assert_eq!(conv(HALF_ZH, c), None, "{c}");
        }
    }

    #[test]
    fn full_width_fills_in_what_chinese_punctuation_does_not_cover() {
        assert_eq!(conv(FULL_ZH, '@'), Some("＠".into()));
        assert_eq!(conv(FULL_ZH, '-'), Some("－".into()));
        assert_eq!(conv(FULL_ZH, ','), Some("，".into()), "Chinese punctuation takes precedence over the full-width form");
        assert_eq!(conv(FULL_ZH, '.'), Some("。".into()));
    }

    #[test]
    fn quotes_alternate_open_and_close() {
        let q = QuoteState::new();
        let out: Vec<_> = (0..4).map(|_| HALF_ZH.convert('"' as u32, &q).unwrap()).collect();
        assert_eq!(out, ["“", "”", "“", "”"]);
        let out: Vec<_> = (0..3).map(|_| HALF_ZH.convert('\'' as u32, &q).unwrap()).collect();
        assert_eq!(out, ["‘", "’", "‘"]);
        q.reset();
        assert_eq!(HALF_ZH.convert('\'' as u32, &q).as_deref(), Some("‘"));
        assert_eq!(HALF_ZH.convert('"' as u32, &q).as_deref(), Some("“"), "single and double quotes each keep their own state");
    }

    #[test]
    fn quote_state_only_moves_when_the_quote_is_converted() {
        let q = QuoteState::new();
        assert_eq!(HALF_EN.convert('"' as u32, &q), None);
        assert_eq!(HALF_ZH.convert('"' as u32, &q).as_deref(), Some("“"), "a quote pressed under English punctuation does not count as opened");
    }

    #[test]
    fn settings_words_parse_leniently_and_round_trip() {
        assert_eq!(SymbolWidth::parse("full\n"), SymbolWidth::Full);
        assert_eq!(SymbolWidth::parse("  FULL extra"), SymbolWidth::Full);
        assert_eq!(SymbolWidth::parse("half"), SymbolWidth::Half);
        assert_eq!(SymbolWidth::parse(""), SymbolWidth::Half);
        assert_eq!(SymbolWidth::parse("garbage"), SymbolWidth::Half, "only full is full-width");
        assert_eq!(PunctStyle::parse("chinese\n"), PunctStyle::Chinese);
        assert_eq!(PunctStyle::parse("english"), PunctStyle::English);
        assert_eq!(PunctStyle::parse("zh"), PunctStyle::English, "only chinese is Chinese punctuation");
        for w in [SymbolWidth::Half, SymbolWidth::Full] {
            assert_eq!(SymbolWidth::parse(w.word()), w);
            assert_eq!(w.toggled().toggled(), w);
            assert_ne!(w.toggled(), w);
        }
        for p in [PunctStyle::English, PunctStyle::Chinese] {
            assert_eq!(PunctStyle::parse(p.word()), p);
            assert_eq!(p.toggled().toggled(), p);
            assert_ne!(p.toggled(), p);
        }
    }

    #[test]
    fn missing_files_mean_the_defaults() {
        assert_eq!(SymbolMode::from_files(None, None), SymbolMode::default());
        assert_eq!(SymbolMode::from_files(Some("full"), None), FULL_EN);
        assert_eq!(SymbolMode::from_files(None, Some("chinese")), HALF_ZH);
        assert_eq!(SymbolMode::from_files(Some("full"), Some("chinese")), FULL_ZH);
    }
}
