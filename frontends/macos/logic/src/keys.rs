//! `NSEvent` key-down → what the pinyin controller sees.
//!
//! The frontend core speaks X11 keysyms (fcitx5 and IBus pass them straight through). On macOS a key-down carries a virtual key code (`kVK_*`, layout-independent),
//! the characters it produces with the current layout, and modifier flags. Named keys (Return, arrows, Delete, keypad digits) are matched by key code;
//! everything else by the produced character, so a non-US layout still sends the letters and symbols the user sees.
//!
//! Which keys go back to the application (same rules as `blocks_pinyin` in the IBus frontend, plus Caps Lock):
//! - Command, Control or Option held: shortcuts and Option symbols belong to the application.
//! - Caps Lock on: Latin input, as the system Pinyin input method does.
//! - Shift with anything that is not a printable ASCII symbol (`!`, `?`, `(` need Shift and must reach the punctuation conversion; Shift+letter, Shift+Tab, Shift+arrows do not).
//! - Keys with no keysym here (function keys, Help, media keys) and characters outside printable ASCII.

use pinshuo_frontend_core::pinyin::is_symbol_key;

/// `NSEventModifierFlags` bits (AppKit, stable since 10.0).
pub mod flags {
    pub const CAPS_LOCK: u64 = 1 << 16;
    pub const SHIFT: u64 = 1 << 17;
    pub const CONTROL: u64 = 1 << 18;
    pub const OPTION: u64 = 1 << 19;
    pub const COMMAND: u64 = 1 << 20;
    /// Set for keypad keys and also for the arrow keys.
    pub const NUMERIC_PAD: u64 = 1 << 21;
    /// Set for the Fn key and also for arrows, Home, End, Page Up/Down and Forward Delete; never a reason to pass a key back.
    pub const FUNCTION: u64 = 1 << 23;
}

/// Virtual key codes (`kVK_*` in Carbon's `Events.h`), the ones that have a keysym here.
pub mod key_code {
    pub const RETURN: u16 = 0x24;
    pub const TAB: u16 = 0x30;
    pub const SPACE: u16 = 0x31;
    pub const DELETE: u16 = 0x33; // Backspace
    pub const ESCAPE: u16 = 0x35;
    pub const SHIFT_L: u16 = 0x38;
    pub const SHIFT_R: u16 = 0x3C;
    pub const KEYPAD_ENTER: u16 = 0x4C;
    pub const HOME: u16 = 0x73;
    pub const PAGE_UP: u16 = 0x74;
    pub const FORWARD_DELETE: u16 = 0x75;
    pub const END: u16 = 0x77;
    pub const PAGE_DOWN: u16 = 0x79;
    pub const LEFT: u16 = 0x7B;
    pub const RIGHT: u16 = 0x7C;
    pub const DOWN: u16 = 0x7D;
    pub const UP: u16 = 0x7E;
    /// Keypad 0 to 9 (not contiguous: 8 and 9 come after 0x5A).
    pub const KEYPAD_DIGITS: [u16; 10] =
        [0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C];
}

/// X11 keysyms the core understands (the same numbers as `frontends/core/src/pinyin.rs`).
pub mod keysym {
    pub const SPACE: u32 = 0x20;
    pub const BACKSPACE: u32 = 0xff08;
    pub const TAB: u32 = 0xff09;
    pub const RETURN: u32 = 0xff0d;
    pub const ESCAPE: u32 = 0xff1b;
    pub const HOME: u32 = 0xff50;
    pub const LEFT: u32 = 0xff51;
    pub const UP: u32 = 0xff52;
    pub const RIGHT: u32 = 0xff53;
    pub const DOWN: u32 = 0xff54;
    pub const PAGE_UP: u32 = 0xff55;
    pub const PAGE_DOWN: u32 = 0xff56;
    pub const END: u32 = 0xff57;
    pub const KP_ENTER: u32 = 0xff8d;
    pub const KP_0: u32 = 0xffb0;
    pub const DELETE: u32 = 0xffff;
}

/// The virtual key code of the voice key and the `NSEventModifierFlags` bit that says it is down, for a key name of the `voice-key` setting
/// (X11 names). Only modifiers can be held on macOS; an empty or unsupported name means right Option.
/// IMK events carry no left/right device bits, so the key code tells the sides apart. Releasing one side while the other is held reads as still down.
pub fn voice_modifier(name: &str) -> (u16, u64) {
    match name {
        "Alt_L" => (58, 0x8_0000),
        "Control_R" => (62, 0x4_0000),
        "Shift_R" => (60, 0x2_0000),
        "Super_R" | "Meta_R" => (54, 0x10_0000),
        _ => (61, 0x8_0000),
    }
}

/// One key-down as the IMK glue reads it from `NSEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacKey {
    /// `-[NSEvent keyCode]`.
    pub key_code: u16,
    /// `-[NSEvent characters]`: what the key types with the current layout and modifiers.
    pub characters: String,
    /// `-[NSEvent modifierFlags]`.
    pub flags: u64,
}

impl MacKey {
    pub fn new(key_code: u16, characters: &str, flags: u64) -> Self {
        Self {
            key_code,
            characters: characters.to_string(),
            flags,
        }
    }
}

/// Where a key-down goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// To the pinyin controller with this keysym; the controller still decides whether it is consumed.
    Pinyin(u32),
    /// Back to the application untouched.
    App,
}

/// Keysym of a named key, by key code.
fn named_keysym(code: u16) -> Option<u32> {
    use self::key_code as k;
    Some(match code {
        k::RETURN => keysym::RETURN,
        k::TAB => keysym::TAB,
        k::SPACE => keysym::SPACE,
        k::DELETE => keysym::BACKSPACE,
        k::ESCAPE => keysym::ESCAPE,
        k::KEYPAD_ENTER => keysym::KP_ENTER,
        k::HOME => keysym::HOME,
        k::PAGE_UP => keysym::PAGE_UP,
        k::FORWARD_DELETE => keysym::DELETE,
        k::END => keysym::END,
        k::PAGE_DOWN => keysym::PAGE_DOWN,
        k::LEFT => keysym::LEFT,
        k::RIGHT => keysym::RIGHT,
        k::DOWN => keysym::DOWN,
        k::UP => keysym::UP,
        _ => {
            let digit = k::KEYPAD_DIGITS.iter().position(|&c| c == code)?;
            keysym::KP_0 + digit as u32
        }
    })
}

/// Keysym of the typed character: printable ASCII only (Latin-1 keysyms equal the code point; the core has nothing to do with other characters).
fn character_keysym(characters: &str) -> Option<u32> {
    let mut chars = characters.chars();
    let c = chars.next()?;
    if chars.next().is_some() || !(' '..='~').contains(&c) {
        return None;
    }
    Some(c as u32)
}

/// Decides where a key-down goes. Pure function; see the module description for the rules.
pub fn route(key: &MacKey) -> Route {
    if key.flags & (flags::COMMAND | flags::CONTROL | flags::OPTION) != 0
        || key.flags & flags::CAPS_LOCK != 0
    {
        return Route::App;
    }
    let Some(sym) = named_keysym(key.key_code).or_else(|| character_keysym(&key.characters)) else {
        return Route::App;
    };
    if key.flags & flags::SHIFT != 0 && !is_symbol_key(sym) {
        return Route::App;
    }
    Route::Pinyin(sym)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSI_N: u16 = 0x2D;
    const ANSI_1: u16 = 0x12;
    const ANSI_SLASH: u16 = 0x2C;

    fn r(code: u16, chars: &str, flags: u64) -> Route {
        route(&MacKey::new(code, chars, flags))
    }

    #[test]
    fn letters_digits_and_punctuation_go_to_pinyin() {
        assert_eq!(r(ANSI_N, "n", 0), Route::Pinyin('n' as u32));
        assert_eq!(r(ANSI_1, "1", 0), Route::Pinyin('1' as u32));
        assert_eq!(r(0x2B, ",", 0), Route::Pinyin(',' as u32));
        assert_eq!(r(0x27, "'", 0), Route::Pinyin('\'' as u32));
    }

    #[test]
    fn named_keys_by_key_code_whatever_the_characters() {
        // Return types "\r", Delete types "\u{7f}", arrows type private-use characters: the key code decides.
        assert_eq!(r(key_code::RETURN, "\r", 0), Route::Pinyin(keysym::RETURN));
        assert_eq!(
            r(key_code::DELETE, "\u{7f}", 0),
            Route::Pinyin(keysym::BACKSPACE)
        );
        assert_eq!(
            r(key_code::ESCAPE, "\u{1b}", 0),
            Route::Pinyin(keysym::ESCAPE)
        );
        assert_eq!(r(key_code::SPACE, " ", 0), Route::Pinyin(keysym::SPACE));
        assert_eq!(r(key_code::TAB, "\t", 0), Route::Pinyin(keysym::TAB));
        let arrow = flags::NUMERIC_PAD | flags::FUNCTION;
        assert_eq!(
            r(key_code::DOWN, "\u{f701}", arrow),
            Route::Pinyin(keysym::DOWN)
        );
        assert_eq!(
            r(key_code::PAGE_DOWN, "\u{f72d}", flags::FUNCTION),
            Route::Pinyin(keysym::PAGE_DOWN)
        );
        assert_eq!(
            r(key_code::FORWARD_DELETE, "\u{f728}", flags::FUNCTION),
            Route::Pinyin(keysym::DELETE)
        );
        assert_eq!(
            r(key_code::KEYPAD_ENTER, "\u{3}", flags::NUMERIC_PAD),
            Route::Pinyin(keysym::KP_ENTER)
        );
    }

    #[test]
    fn keypad_digits_are_keypad_keysyms() {
        assert_eq!(
            r(0x52, "0", flags::NUMERIC_PAD),
            Route::Pinyin(keysym::KP_0)
        );
        assert_eq!(
            r(0x5B, "8", flags::NUMERIC_PAD),
            Route::Pinyin(keysym::KP_0 + 8)
        );
        assert_eq!(
            r(0x5C, "9", flags::NUMERIC_PAD),
            Route::Pinyin(keysym::KP_0 + 9)
        );
    }

    #[test]
    fn shortcuts_and_option_symbols_go_to_the_app() {
        assert_eq!(r(ANSI_N, "n", flags::COMMAND), Route::App);
        assert_eq!(r(ANSI_N, "\u{e}", flags::CONTROL), Route::App);
        assert_eq!(r(ANSI_N, "˜", flags::OPTION), Route::App);
        assert_eq!(r(key_code::RETURN, "\r", flags::COMMAND), Route::App);
    }

    #[test]
    fn caps_lock_is_latin_input() {
        assert_eq!(r(ANSI_N, "N", flags::CAPS_LOCK), Route::App);
        assert_eq!(r(key_code::RETURN, "\r", flags::CAPS_LOCK), Route::App);
    }

    #[test]
    fn shift_only_lets_symbols_through() {
        assert_eq!(
            r(ANSI_N, "N", flags::SHIFT),
            Route::App,
            "Shift+letter goes to the app"
        );
        assert_eq!(
            r(key_code::TAB, "\u{19}", flags::SHIFT),
            Route::App,
            "Shift+Tab goes to the app"
        );
        assert_eq!(
            r(
                key_code::LEFT,
                "\u{f702}",
                flags::SHIFT | flags::NUMERIC_PAD | flags::FUNCTION
            ),
            Route::App
        );
        assert_eq!(r(ANSI_1, "!", flags::SHIFT), Route::Pinyin('!' as u32));
        assert_eq!(r(ANSI_SLASH, "?", flags::SHIFT), Route::Pinyin('?' as u32));
    }

    #[test]
    fn keys_without_a_keysym_go_to_the_app() {
        assert_eq!(r(0x7A, "\u{f704}", flags::FUNCTION), Route::App, "F1");
        assert_eq!(r(0x0A, "§", 0), Route::App, "non-ASCII character");
        assert_eq!(r(0x00, "", 0), Route::App, "dead key: no characters");
        assert_eq!(r(0x00, "ab", 0), Route::App, "more than one character");
    }
}

#[cfg(test)]
mod voice_modifier_tests {
    use super::voice_modifier;

    #[test]
    fn right_control_is_the_default_and_right_option_can_still_be_chosen() {
        assert_eq!(voice_modifier(""), (61, 0x8_0000));
        assert_eq!(voice_modifier("F13"), (61, 0x8_0000));
        assert_eq!(voice_modifier("Alt_R"), (61, 0x8_0000));
        assert_eq!(voice_modifier("Control_R"), (62, 0x4_0000));
    }
}
