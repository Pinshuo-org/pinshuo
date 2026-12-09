//! 符号转换:全角/半角、中文/英文标点。纯逻辑,不依赖任何输入法框架,也不读文件(读取由调用方给内容)。
//!
//! 两个互相独立的开关,都是用户设置,存成配置目录(`~/.config/pinshuo/`,Windows 是 `%APPDATA%\pinshuo`)里的单词文件,
//! 悬浮工具栏上的两个按钮写它们,前端在按符号键时读它们:
//!
//! | 文件 | 内容 | 默认 |
//! | --- | --- | --- |
//! | [`SYMBOL_WIDTH_FILE`] `symbol-width` | `half`(半角)、`full`(全角) | `half` |
//! | [`PUNCTUATION_FILE`] `punctuation` | `english`(英文标点)、`chinese`(中文标点) | `english` |
//!
//! 默认值保持原来的行为:没有组合时符号键原样交还应用。
//!
//! 转换规则([`SymbolMode::convert`],键是 X11 keysym,可打印的 ASCII 符号 keysym 与字符同值):
//! 1. 中文标点开着,且这个符号有中文对应(`, . ; : ! ? \ ( ) < > [ ] ^ _ ~ $` `` ` `` `'` `"`):用中文标点。
//!    引号成对:`"` 先 “ 后 ”,`'` 先 ‘ 后 ’,用 [`QuoteState`] 记开合。
//! 2. 否则全角开着:换成全角形式(U+FF01 到 U+FF5E,与 ASCII 0x21 到 0x7E 一一对应)。
//! 3. 否则不转换,返回 `None`,键原样交还应用。
//!
//! 只转符号:字母、数字、空格不在这里处理。
//!
//! 已知的局限:中文标点开着时,数字后面的 `.`、`,`(`3.14`、`1,000`)也会转成 `。`、`，`,没有上下文判断。

use std::cell::Cell;

/// 全角/半角设置文件名。
pub const SYMBOL_WIDTH_FILE: &str = "symbol-width";
/// 中文/英文标点设置文件名。
pub const PUNCTUATION_FILE: &str = "punctuation";

/// 符号的宽度。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SymbolWidth {
    #[default]
    Half,
    Full,
}

impl SymbolWidth {
    /// 文件内容的第一个词;只有 `full` 是全角,其余(含空和乱写)是半角。
    pub fn parse(text: &str) -> Self {
        match text.split_whitespace().next() {
            Some(w) if w.eq_ignore_ascii_case("full") => SymbolWidth::Full,
            _ => SymbolWidth::Half,
        }
    }

    /// 写进文件的词。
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

/// 标点的样式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PunctStyle {
    #[default]
    English,
    Chinese,
}

impl PunctStyle {
    /// 文件内容的第一个词;只有 `chinese` 是中文标点,其余是英文标点。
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

/// 两个开关合起来的状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SymbolMode {
    pub width: SymbolWidth,
    pub punct: PunctStyle,
}

/// 成对引号的开合:`"` 和 `'` 各记一个"下一个是开引号"。
#[derive(Debug, Default)]
pub struct QuoteState {
    double_closes_next: Cell<bool>,
    single_closes_next: Cell<bool>,
}

impl QuoteState {
    pub fn new() -> Self {
        Self::default()
    }

    /// 回到"下一个是开引号"。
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

/// 这个 keysym 是不是可打印的 ASCII 符号(标点和符号,不含字母、数字、空格)。
/// 适配层用它判断"只带 Shift 的键"要不要交给控制器:`!`、`?`、`(` 都要 Shift,但它们是符号。
pub fn is_symbol_keysym(sym: u32) -> bool {
    matches!(sym, 0x21..=0x7e) && !(sym as u8).is_ascii_alphanumeric()
}

impl SymbolMode {
    /// 两个设置文件的内容(没有文件是 `None`)。
    pub fn from_files(width: Option<&str>, punct: Option<&str>) -> Self {
        SymbolMode {
            width: width.map(SymbolWidth::parse).unwrap_or_default(),
            punct: punct.map(PunctStyle::parse).unwrap_or_default(),
        }
    }

    /// 两个开关都是默认值:没有任何符号会被转换。
    pub fn is_passthrough(self) -> bool {
        self == SymbolMode::default()
    }

    /// 一个符号键要上屏的文字;不转换就是 `None`(键原样交还应用)。`sym` 不是符号(字母、数字、功能键)恒为 `None`。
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
                assert_eq!(conv(FULL_EN, c), None, "{c}: 字母和数字不转换");
                continue;
            }
            let out = conv(FULL_EN, c).unwrap_or_else(|| panic!("{c} 没有转换"));
            assert_eq!(out.chars().count(), 1);
            assert_eq!(out.chars().next().unwrap() as u32, sym + 0xFEE0, "{c}");
        }
        assert_eq!(conv(FULL_EN, ','), Some("，".into()));
        assert_eq!(conv(FULL_EN, '!'), Some("！".into()));
        assert_eq!(conv(FULL_EN, '('), Some("（".into()));
        assert_eq!(conv(FULL_EN, '@'), Some("＠".into()));
        assert_eq!(conv(FULL_EN, '.'), Some("．".into()), "全角句点不是中文句号");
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
        assert_eq!(conv(FULL_ZH, ','), Some("，".into()), "中文标点优先于全角形式");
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
        assert_eq!(HALF_ZH.convert('"' as u32, &q).as_deref(), Some("“"), "单双引号各记各的");
    }

    #[test]
    fn quote_state_only_moves_when_the_quote_is_converted() {
        let q = QuoteState::new();
        assert_eq!(HALF_EN.convert('"' as u32, &q), None);
        assert_eq!(HALF_ZH.convert('"' as u32, &q).as_deref(), Some("“"), "英文标点时按的引号不算开过");
    }

    #[test]
    fn settings_words_parse_leniently_and_round_trip() {
        assert_eq!(SymbolWidth::parse("full\n"), SymbolWidth::Full);
        assert_eq!(SymbolWidth::parse("  FULL extra"), SymbolWidth::Full);
        assert_eq!(SymbolWidth::parse("half"), SymbolWidth::Half);
        assert_eq!(SymbolWidth::parse(""), SymbolWidth::Half);
        assert_eq!(SymbolWidth::parse("garbage"), SymbolWidth::Half, "只有 full 是全角");
        assert_eq!(PunctStyle::parse("chinese\n"), PunctStyle::Chinese);
        assert_eq!(PunctStyle::parse("english"), PunctStyle::English);
        assert_eq!(PunctStyle::parse("zh"), PunctStyle::English, "只有 chinese 是中文标点");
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
