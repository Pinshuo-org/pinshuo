//! Windows 虚拟键码到 librime 键码(X11 keysym)的映射。
//!
//! Gateway 自己处理空格、数字 1 到 5、翻页和上下键,只把字母、退格、Esc、回车等转发给后端
//! (见 `gateway/src/frontend/pinyin.rs`)。这里仍把它们都映射出来:后端不依赖 Gateway 的取舍。
//! 没有映射的键返回 `None`,对应协议里的 UNHANDLED。

/// librime 的修饰键掩码:Shift。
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

/// 一个按键映射成 (librime 键码, 修饰键掩码)。Shift 加字母得到大写字母。
pub fn rime_key(virtual_key: u32, shift: bool) -> Option<(u32, u32)> {
    let mask = if shift { MASK_SHIFT } else { 0 };
    let code = match virtual_key {
        // 字母 A 到 Z:不带 Shift 是小写;带 Shift 是大写,掩码也带上(与 librime 前端的惯例一致)。
        0x41..=0x5A => {
            return Some(if shift {
                (virtual_key, MASK_SHIFT)
            } else {
                (virtual_key + 0x20, 0)
            })
        }
        // 数字键:只在没有 Shift 时映射(Shift 加数字的符号随键盘布局变,不替前端猜)。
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
        // VK_OEM_7(美式键盘的撇号):拼音里用来隔开音节,例如 xi'an。
        0xDE if !shift => 0x27,
        _ => return None,
    };
    Some((code, mask))
}

/// 这个键能不能开始一段组合。只有字母可以;其余键在没有组合时交还前端。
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
