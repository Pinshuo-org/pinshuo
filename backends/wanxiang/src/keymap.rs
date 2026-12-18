//! Mapping from Windows virtual-key codes to librime key codes (X11 keysyms).
//!
//! The Gateway handles space, digits 1 to 5, paging and the arrow keys itself, and forwards only letters, backspace, Esc, Enter and similar keys to the backend
//! (see `gateway/src/frontend/pinyin.rs`). All of them are still mapped here: the backend does not depend on the Gateway's choices.
//! Keys without a mapping return `None`, corresponding to UNHANDLED in the protocol.

/// librime modifier mask: Shift.
pub const MASK_SHIFT: u32 = 1 << 0;

pub const XK_BACKSPACE: u32 = 0xff08;
pub const XK_TAB: u32 = 0xff09;
pub const XK_RETURN: u32 = 0xff0d;
pub const XK_ESCAPE: u32 = 0xff1b;
pub const XK_HOME: u32 = 0xff50;
pub const XK_LEFT: u32 = 0xff51;
pub const XK_UP: u32 = 0xff52;
pub const XK_RIGHT: u32 = 0xff53;
pub const XK_DOWN: u32 = 0xff54;
pub const XK_PAGE_UP: u32 = 0xff55;
pub const XK_PAGE_DOWN: u32 = 0xff56;
pub const XK_END: u32 = 0xff57;
pub const XK_DELETE: u32 = 0xffff;

/// Maps one key to (librime key code, modifier mask). Shift plus a letter gives the uppercase letter.
pub fn rime_key(virtual_key: u32, shift: bool) -> Option<(u32, u32)> {
    let mask = if shift { MASK_SHIFT } else { 0 };
    let code = match virtual_key {
        // Letters A to Z: without Shift they are lowercase; with Shift they are uppercase, and the mask is set too (consistent with librime frontend convention).
        0x41..=0x5A => {
            return Some(if shift {
                (virtual_key, MASK_SHIFT)
            } else {
                (virtual_key + 0x20, 0)
            })
        }
        // Digit keys: mapped only without Shift (Shift plus a digit gives a symbol that depends on the keyboard layout, so it is not guessed on the frontend's behalf).
        0x30..=0x39 => {
            return if shift { None } else { Some((virtual_key, 0)) };
        }
        0x20 => 0x20,
        0x08 => XK_BACKSPACE,
        0x09 => XK_TAB,
        0x0D => XK_RETURN,
        0x1B => XK_ESCAPE,
        0x21 => XK_PAGE_UP,
        0x22 => XK_PAGE_DOWN,
        0x23 => XK_END,
        0x24 => XK_HOME,
        0x25 => XK_LEFT,
        0x26 => XK_UP,
        0x27 => XK_RIGHT,
        0x28 => XK_DOWN,
        0x2E => XK_DELETE,
        // VK_OEM_7 (the apostrophe key on US keyboards): used in pinyin to separate syllables, e.g. xi'an.
        0xDE if !shift => 0x27,
        _ => return None,
    };
    Some((code, mask))
}

/// Whether this key can start a composition. Only letters can; other keys are returned to the frontend when there is no composition.
pub fn starts_composition(virtual_key: u32) -> bool {
    (0x41..=0x5A).contains(&virtual_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_lowercase_without_shift() {
        assert_eq!(rime_key(0x41, false), Some((b'a' as u32, 0)));
        assert_eq!(rime_key(0x5A, false), Some((b'z' as u32, 0)));
    }

    #[test]
    fn shift_letters_are_uppercase_with_mask() {
        assert_eq!(rime_key(0x4E, true), Some((b'N' as u32, MASK_SHIFT)));
    }

    #[test]
    fn editing_keys_map_to_keysyms() {
        assert_eq!(rime_key(0x08, false), Some((XK_BACKSPACE, 0)));
        assert_eq!(rime_key(0x0D, false), Some((XK_RETURN, 0)));
        assert_eq!(rime_key(0x1B, false), Some((XK_ESCAPE, 0)));
        assert_eq!(rime_key(0x25, false), Some((XK_LEFT, 0)));
        assert_eq!(rime_key(0x2E, false), Some((XK_DELETE, 0)));
    }

    #[test]
    fn apostrophe_separates_syllables() {
        assert_eq!(rime_key(0xDE, false), Some((0x27, 0)));
        assert_eq!(rime_key(0xDE, true), None);
    }

    #[test]
    fn digits_without_shift_only() {
        assert_eq!(rime_key(0x31, false), Some((b'1' as u32, 0)));
        assert_eq!(rime_key(0x31, true), None);
    }

    #[test]
    fn unmapped_keys_are_none() {
        assert_eq!(rime_key(0x70, false), None); // F1
        assert_eq!(rime_key(0xFE, false), None);
    }

    #[test]
    fn only_letters_start_composition() {
        assert!(starts_composition(0x41));
        assert!(!starts_composition(0x20));
        assert!(!starts_composition(0x08));
        assert!(!starts_composition(0x31));
    }
}
