//! Virtual key → X11 keysym (the set that the proxy's mapKeySym accepts). Pure function, does not depend on Windows, so it can be tested on Linux.
//!
//! Punctuation is translated by position on a US keyboard; on other keyboard layouts punctuation may be wrong, while letters and digits are unaffected (same as the C++ version).

pub const VK_BACK: u32 = 0x08;
pub const VK_TAB: u32 = 0x09;
pub const VK_RETURN: u32 = 0x0D;
pub const VK_SHIFT: u32 = 0x10;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_MENU: u32 = 0x12;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_SPACE: u32 = 0x20;
pub const VK_PRIOR: u32 = 0x21;
pub const VK_NEXT: u32 = 0x22;
pub const VK_END: u32 = 0x23;
pub const VK_HOME: u32 = 0x24;
pub const VK_LEFT: u32 = 0x25;
pub const VK_UP: u32 = 0x26;
pub const VK_RIGHT: u32 = 0x27;
pub const VK_DOWN: u32 = 0x28;
pub const VK_INSERT: u32 = 0x2D;
pub const VK_DELETE: u32 = 0x2E;
pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;
pub const VK_NUMPAD0: u32 = 0x60;
pub const VK_NUMPAD9: u32 = 0x69;
pub const VK_OEM_1: u32 = 0xBA;
pub const VK_OEM_PLUS: u32 = 0xBB;
pub const VK_OEM_COMMA: u32 = 0xBC;
pub const VK_OEM_MINUS: u32 = 0xBD;
pub const VK_OEM_PERIOD: u32 = 0xBE;
pub const VK_OEM_2: u32 = 0xBF;
pub const VK_OEM_3: u32 = 0xC0;
pub const VK_OEM_4: u32 = 0xDB;
pub const VK_OEM_5: u32 = 0xDC;
pub const VK_OEM_6: u32 = 0xDD;
pub const VK_OEM_7: u32 = 0xDE;

/// Keysym range of the standalone modifier keys (Shift_L .. Hyper_R).
pub const KEYSYM_MODIFIER_FIRST: u32 = 0xffe1;
pub const KEYSYM_MODIFIER_LAST: u32 = 0xffec;

/// Bit 24 of `lparam` is the "extended key" flag, bits 16..23 are the scan code. Returns 0 if Pinshuo does not handle this key.
pub fn keysym_from_key(vk: u32, lparam: isize) -> u32 {
    let lp = lparam as usize;
    let extended = lp & (1 << 24) != 0;
    if (b'A' as u32..=b'Z' as u32).contains(&vk) {
        return vk + 0x20;
    }
    if (b'0' as u32..=b'9' as u32).contains(&vk) {
        return vk;
    }
    if (VK_NUMPAD0..=VK_NUMPAD9).contains(&vk) {
        return 0xffb0 + (vk - VK_NUMPAD0);
    }
    match vk {
        VK_SPACE => b' ' as u32,
        VK_BACK => 0xff08,
        VK_TAB => 0xff09,
        VK_RETURN => if extended { 0xff8d } else { 0xff0d },
        VK_ESCAPE => 0xff1b,
        VK_PRIOR => 0xff55,
        VK_NEXT => 0xff56,
        VK_END => 0xff57,
        VK_HOME => 0xff50,
        VK_LEFT => 0xff51,
        VK_UP => 0xff52,
        VK_RIGHT => 0xff53,
        VK_DOWN => 0xff54,
        VK_INSERT => 0xff63,
        VK_DELETE => 0xffff,
        VK_OEM_1 => b';' as u32,
        VK_OEM_PLUS => b'=' as u32,
        VK_OEM_COMMA => b',' as u32,
        VK_OEM_MINUS => b'-' as u32,
        VK_OEM_PERIOD => b'.' as u32,
        VK_OEM_2 => b'/' as u32,
        VK_OEM_3 => b'`' as u32,
        VK_OEM_4 => b'[' as u32,
        VK_OEM_5 => b'\\' as u32,
        VK_OEM_6 => b']' as u32,
        VK_OEM_7 => b'\'' as u32,
        VK_SHIFT => if (lp >> 16) & 0xff == 0x36 { 0xffe2 } else { 0xffe1 },
        VK_CONTROL => if extended { 0xffe4 } else { 0xffe3 },
        VK_MENU => if extended { 0xffea } else { 0xffe9 }, // Right Alt is the voice key; to be used once voice is wired up
        VK_LWIN => 0xffeb,
        VK_RWIN => 0xffec,
        _ => 0,
    }
}

/// The symbol this virtual key types on a US keyboard when Shift is held (`Shift+1` → `!`); returns 0 if it is not a symbol key.
/// Letters are not here: Shift+letter is still a letter, and Pinshuo does not handle it.
pub fn shifted_symbol_keysym(vk: u32) -> u32 {
    let c = match vk {
        0x31 => '!',
        0x32 => '@',
        0x33 => '#',
        0x34 => '$',
        0x35 => '%',
        0x36 => '^',
        0x37 => '&',
        0x38 => '*',
        0x39 => '(',
        0x30 => ')',
        VK_OEM_1 => ':',
        VK_OEM_PLUS => '+',
        VK_OEM_COMMA => '<',
        VK_OEM_MINUS => '_',
        VK_OEM_PERIOD => '>',
        VK_OEM_2 => '?',
        VK_OEM_3 => '~',
        VK_OEM_4 => '{',
        VK_OEM_5 => '|',
        VK_OEM_6 => '}',
        VK_OEM_7 => '"',
        _ => return 0,
    };
    c as u32
}

/// Same as `keysym_from_key`, but with Shift held, symbol keys give the post-Shift symbol (full-width/half-width and Chinese punctuation must show `!`, `?`, `(`).
pub fn keysym_from_key_with_shift(vk: u32, lparam: isize, shift: bool) -> u32 {
    if shift {
        let sym = shifted_symbol_keysym(vk);
        if sym != 0 {
            return sym;
        }
    }
    keysym_from_key(vk, lparam)
}

pub fn is_modifier_keysym(keysym: u32) -> bool {
    (KEYSYM_MODIFIER_FIRST..=KEYSYM_MODIFIER_LAST).contains(&keysym)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_symbols_follow_the_us_layout() {
        assert_eq!(keysym_from_key_with_shift(0x31, 0, true), b'!' as u32);
        assert_eq!(keysym_from_key_with_shift(0x39, 0, true), b'(' as u32);
        assert_eq!(keysym_from_key_with_shift(VK_OEM_2, 0, true), b'?' as u32);
        assert_eq!(keysym_from_key_with_shift(VK_OEM_7, 0, true), b'"' as u32);
        assert_eq!(keysym_from_key_with_shift(VK_OEM_MINUS, 0, true), b'_' as u32);
        // Unchanged without Shift; Shift+letter is still a letter (the caller hands it back to the application because of the non-symbol key with Shift)
        assert_eq!(keysym_from_key_with_shift(0x31, 0, false), b'1' as u32);
        assert_eq!(keysym_from_key_with_shift(VK_OEM_COMMA, 0, false), b',' as u32);
        assert_eq!(keysym_from_key_with_shift(b'A' as u32, 0, true), b'a' as u32);
        assert_eq!(keysym_from_key_with_shift(VK_RETURN, 0, true), 0xff0d);
    }

    #[test]
    fn letters_are_lowercase_keysyms() {
        assert_eq!(keysym_from_key(b'A' as u32, 0), b'a' as u32);
        assert_eq!(keysym_from_key(b'Z' as u32, 0), b'z' as u32);
    }

    #[test]
    fn digits_and_numpad() {
        assert_eq!(keysym_from_key(b'1' as u32, 0), b'1' as u32);
        assert_eq!(keysym_from_key(VK_NUMPAD0, 0), 0xffb0);
        assert_eq!(keysym_from_key(VK_NUMPAD9, 0), 0xffb9);
    }

    #[test]
    fn enter_distinguishes_keypad_by_extended_flag() {
        assert_eq!(keysym_from_key(VK_RETURN, 0), 0xff0d);
        assert_eq!(keysym_from_key(VK_RETURN, 1 << 24), 0xff8d);
    }

    #[test]
    fn modifiers_by_scan_code_and_extended() {
        assert_eq!(keysym_from_key(VK_SHIFT, 0x2a << 16), 0xffe1);
        assert_eq!(keysym_from_key(VK_SHIFT, 0x36 << 16), 0xffe2);
        assert_eq!(keysym_from_key(VK_CONTROL, 0), 0xffe3);
        assert_eq!(keysym_from_key(VK_CONTROL, 1 << 24), 0xffe4);
        assert_eq!(keysym_from_key(VK_MENU, 0), 0xffe9);
        assert_eq!(keysym_from_key(VK_MENU, 1 << 24), 0xffea);
        assert!(is_modifier_keysym(0xffe1) && is_modifier_keysym(0xffec));
        assert!(!is_modifier_keysym(0xffe0) && !is_modifier_keysym(0xffed) && !is_modifier_keysym(b'a' as u32));
    }

    #[test]
    fn punctuation_us_layout() {
        assert_eq!(keysym_from_key(VK_OEM_1, 0), b';' as u32);
        assert_eq!(keysym_from_key(VK_OEM_7, 0), b'\'' as u32);
        assert_eq!(keysym_from_key(VK_OEM_5, 0), b'\\' as u32);
    }

    #[test]
    fn unknown_keys_are_zero() {
        assert_eq!(keysym_from_key(0x70 /* F1 */, 0), 0);
        assert_eq!(keysym_from_key(0, 0), 0);
    }
}
