//! Hotkey and modifier checks. Pure functions that do not touch libibus state.

use std::ffi::CString;

use crate::ffi::*;


/// This key (on press) is not given to the pinyin controller but goes back to the app: it has Ctrl, Alt or Super, or Shift but is not a symbol.
/// Shift-only symbols (`!`, `?`, `(`) go to the controller: the full-width/half-width and Chinese punctuation conversion needs to see them.
pub fn blocks_pinyin(keyval: u32, state: u32) -> bool {
    state & CHORD_MASK != 0 || (state & IBUS_SHIFT_MASK != 0 && !pinshuo_frontend_core::pinyin::is_symbol_key(keyval))
}

/// Keys that jump between segments in a composition started from the panel (decision 0046): only Ctrl with ← or → (lock bits such as NumLock and CapsLock do not count). Other Ctrl keys still go back to the app.
pub fn is_segment_jump(keyval: u32, state: u32) -> bool {
    const KEY_LEFT: u32 = 0xff51;
    const KEY_RIGHT: u32 = 0xff53;
    state & (IBUS_SHIFT_MASK | CHORD_MASK) == IBUS_CONTROL_MASK && matches!(keyval, KEY_LEFT | KEY_RIGHT)
}

/// In the choice card, number and arrow keys with these modifiers are handled as Other.
pub const CHORD_MASK: u32 = IBUS_CONTROL_MASK | IBUS_MOD1_MASK | IBUS_SUPER_MASK;

/// The voice hotkey does not fire while a modifier other than itself is held (consistent with the fcitx5 side).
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

/// Key name to IBus keyval. An empty name uses the default right Alt; an unrecognized name also uses right Alt and is reported through `warn`.
/// `lookup` is the name-to-keyval function (the real one is `ibus_keyval_from_name`; tests can substitute it).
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

/// `ibus_keyval_from_name`. A name containing a NUL cannot be a key name.
pub fn keyval_from_name(name: &str) -> u32 {
    match CString::new(name) {
        // SAFETY: the argument is a valid C string.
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
        // Shift+1 = '!', Shift+/ = '?', Shift+9 = '(': symbols, let through to the controller
        for sym in [0x21u32, 0x3f, 0x28, 0x5f, 0x7e] {
            assert!(!blocks_pinyin(sym, IBUS_SHIFT_MASK), "{sym:#x}");
        }
        // Shift+n = 'N', Shift+Tab, Shift+arrow: not symbols, handed back to the app (as before)
        for sym in [0x4eu32, 0x6e, 0xff09, 0xff51, 0xff0d, 0x31] {
            assert!(blocks_pinyin(sym, IBUS_SHIFT_MASK), "{sym:#x}");
        }
        // No modifier keys: all go to the controller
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
