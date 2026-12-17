//! 热键和修饰键的判断。纯函数,不碰 libibus 的状态。

use std::ffi::CString;

use crate::ffi::*;


/// 这个键(按下)不交给拼音控制器,交还应用:带 Ctrl、Alt、Super,或带 Shift 但不是符号。
/// 只带 Shift 的符号(`!`、`?`、`(`)要交给控制器:全角/半角、中文标点的转换要看到它们。
pub fn blocks_pinyin(keyval: u32, state: u32) -> bool {
    state & CHORD_MASK != 0 || (state & IBUS_SHIFT_MASK != 0 && !pinshuo_frontend_core::pinyin::is_symbol_key(keyval))
}

/// 面板输入(决策 0046)组合中按段跳转的键:只带 Ctrl 的 ←、→(NumLock、CapsLock 等锁定位不算)。其他带 Ctrl 的键仍交还应用。
pub fn is_segment_jump(keyval: u32, state: u32) -> bool {
    const KEY_LEFT: u32 = 0xff51;
    const KEY_RIGHT: u32 = 0xff53;
    state & (IBUS_SHIFT_MASK | CHORD_MASK) == IBUS_CONTROL_MASK && matches!(keyval, KEY_LEFT | KEY_RIGHT)
}

/// 选择卡里带这些修饰键的数字和方向键按 Other 处理。
pub const CHORD_MASK: u32 = IBUS_CONTROL_MASK | IBUS_MOD1_MASK | IBUS_SUPER_MASK;

/// 语音热键本身以外的修饰键按住时,热键不触发(与 fcitx5 一侧一致)。
pub fn disallowed_modifiers_for_voice(key: u32) -> u32 {
    let mut mask = 0;
    if key != IBUS_KEY_SHIFT_L && key != IBUS_KEY_SHIFT_R {
        mask |= IBUS_SHIFT_MASK;
    }
    if key != IBUS_KEY_CONTROL_L && key != IBUS_KEY_CONTROL_R {
        mask |= IBUS_CONTROL_MASK;
    }
    if key != IBUS_KEY_ALT_L && key != IBUS_KEY_ALT_R {
        mask |= IBUS_MOD1_MASK;
    }
    if key != IBUS_KEY_SUPER_L && key != IBUS_KEY_SUPER_R {
        mask |= IBUS_SUPER_MASK;
    }
    mask
}

/// 键名 → IBus keyval。名字为空用默认的右 Alt;名字不认识时也用右 Alt,并通过 `warn` 说一声。
/// `lookup` 是名字到 keyval 的函数(真实的是 `ibus_keyval_from_name`,测试里可以换)。
pub fn resolve_voice_key(name: &str, lookup: impl Fn(&str) -> u32, warn: impl Fn(&str)) -> u32 {
    if name.is_empty() {
        return IBUS_KEY_ALT_R;
    }
    let key = lookup(name);
    if key == IBUS_KEY_VOID_SYMBOL {
        warn(&format!(
            "pinshuo: invalid voice key '{name}' ({} or the {} file); using Alt_R",
            pinshuo_frontend_core::voice_key::VOICE_KEY_ENV,
            pinshuo_frontend_core::voice_key::VOICE_KEY_FILE
        ));
        return IBUS_KEY_ALT_R;
    }
    key
}

/// `ibus_keyval_from_name`。名字里有 NUL 的不可能是键名。
pub fn keyval_from_name(name: &str) -> u32 {
    match CString::new(name) {
        // SAFETY: 参数是有效的 C 字符串。
        Ok(c) => unsafe { ibus_keyval_from_name(c.as_ptr()) },
        Err(_) => IBUS_KEY_VOID_SYMBOL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn only_plain_ctrl_left_and_right_are_segment_jumps() {
        assert!(is_segment_jump(0xff51, IBUS_CONTROL_MASK));
        assert!(is_segment_jump(0xff53, IBUS_CONTROL_MASK | 0x2 /* Lock */ | 0x10 /* NumLock */));
        assert!(!is_segment_jump(0xff51, IBUS_CONTROL_MASK | IBUS_SHIFT_MASK));
        assert!(!is_segment_jump(0xff51, IBUS_CONTROL_MASK | IBUS_MOD1_MASK));
        assert!(!is_segment_jump(0xff51, 0));
        assert!(!is_segment_jump(0xff52, IBUS_CONTROL_MASK));
        assert!(!is_segment_jump(0x61, IBUS_CONTROL_MASK));
    }

    #[test]
    fn shift_alone_lets_symbols_through_to_the_controller() {
        // Shift+1 = '!'、Shift+/ = '?'、Shift+9 = '(':符号,放行
        for sym in [0x21u32, 0x3f, 0x28, 0x5f, 0x7e] {
            assert!(!blocks_pinyin(sym, IBUS_SHIFT_MASK), "{sym:#x}");
        }
        // Shift+n = 'N'、Shift+Tab、Shift+方向键:不是符号,交还应用(与原来一致)
        for sym in [0x4eu32, 0x6e, 0xff09, 0xff51, 0xff0d, 0x31] {
            assert!(blocks_pinyin(sym, IBUS_SHIFT_MASK), "{sym:#x}");
        }
        // 没有修饰键:都交给控制器
        for sym in [0x21u32, 0x6e, 0xff0d] {
            assert!(!blocks_pinyin(sym, 0), "{sym:#x}");
        }
    }

    #[test]
    fn ctrl_alt_and_super_always_block_even_symbols() {
        for mask in [IBUS_CONTROL_MASK, IBUS_MOD1_MASK, IBUS_SUPER_MASK, IBUS_SHIFT_MASK | IBUS_CONTROL_MASK] {
            assert!(blocks_pinyin(0x21, mask), "{mask:#x}");
            assert!(blocks_pinyin(0x2c, mask), "{mask:#x}");
        }
    }

    #[test]
    fn the_voice_key_itself_is_not_a_blocking_modifier() {
        let all = IBUS_SHIFT_MASK | IBUS_CONTROL_MASK | IBUS_MOD1_MASK | IBUS_SUPER_MASK;
        assert_eq!(disallowed_modifiers_for_voice(IBUS_KEY_ALT_R), all & !IBUS_MOD1_MASK);
        assert_eq!(disallowed_modifiers_for_voice(IBUS_KEY_ALT_L), all & !IBUS_MOD1_MASK);
        assert_eq!(disallowed_modifiers_for_voice(IBUS_KEY_SHIFT_R), all & !IBUS_SHIFT_MASK);
        assert_eq!(disallowed_modifiers_for_voice(IBUS_KEY_CONTROL_L), all & !IBUS_CONTROL_MASK);
        assert_eq!(disallowed_modifiers_for_voice(IBUS_KEY_SUPER_R), all & !IBUS_SUPER_MASK);
        assert_eq!(disallowed_modifiers_for_voice(0xff13 /* Pause */), all);
    }

    #[test]
    fn an_empty_name_is_the_default_without_a_warning() {
        let warned = RefCell::new(Vec::new());
        let key = resolve_voice_key("", |_| panic!("no lookup for an empty name"), |m| warned.borrow_mut().push(m.to_string()));
        assert_eq!(key, IBUS_KEY_ALT_R);
        assert!(warned.borrow().is_empty());
    }

    #[test]
    fn a_known_name_is_used() {
        let key = resolve_voice_key("Shift_R", |n| if n == "Shift_R" { IBUS_KEY_SHIFT_R } else { IBUS_KEY_VOID_SYMBOL }, |_| panic!("no warning"));
        assert_eq!(key, IBUS_KEY_SHIFT_R);
    }

    #[test]
    fn an_unknown_name_falls_back_to_alt_r_and_says_so() {
        let warned = RefCell::new(Vec::new());
        let key = resolve_voice_key("NoSuch", |_| IBUS_KEY_VOID_SYMBOL, |m| warned.borrow_mut().push(m.to_string()));
        assert_eq!(key, IBUS_KEY_ALT_R);
        assert_eq!(warned.borrow().len(), 1);
        assert!(warned.borrow()[0].contains("NoSuch") && warned.borrow()[0].contains("PINSHUO_VOICE_KEY"));
    }

    #[test]
    fn real_libibus_names() {
        assert_eq!(keyval_from_name("Alt_R"), IBUS_KEY_ALT_R);
        assert_eq!(keyval_from_name("nul\0name"), IBUS_KEY_VOID_SYMBOL);
    }
}
