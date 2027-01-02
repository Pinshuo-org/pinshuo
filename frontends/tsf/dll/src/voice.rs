//! The voice key on the DLL side: which key it is, and what its presses mean. Pure functions and a small state machine, tested on Linux.
//!
//! The key is the `voice-key` setting (X11 names, as on Linux and macOS); the default is right Alt. The DLL never asks the proxy what to do with it:
//! it reports "down", "up" and "cancel", and everything else happens in the proxy.

use pinshuo_tsf_ipc::{MOD_ALT, MOD_CTRL, MOD_SHIFT};

use crate::keys::*;

const VK_PAUSE: u32 = 0x13;
const VK_APPS: u32 = 0x5D;
const VK_F1: u32 = 0x70;
/// An unassigned virtual key. It is sent while an Alt voice key is down, so that releasing Alt does not open the application's menu bar.
pub const VK_MASK: u32 = 0xE8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Any,
    /// The extended-key flag of `lparam` (right Alt and right Control).
    Extended(bool),
    /// The scan code of `lparam` (the two Shift keys).
    Scan(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceKey {
    vk: u32,
    side: Side,
    /// The virtual key `GetAsyncKeyState` knows this key by (left and right are separate there).
    pub state_vk: u32,
    /// The modifier bit this key sets by itself; 0 for a key that is not a modifier.
    own_mod: u32,
}

const fn key(vk: u32, side: Side, state_vk: u32, own_mod: u32) -> VoiceKey {
    VoiceKey { vk, side, state_vk, own_mod }
}

pub const RIGHT_ALT: VoiceKey = key(VK_MENU, Side::Extended(true), 0xA5, MOD_ALT);

impl VoiceKey {
    /// An empty or unsupported name means right Alt. The Windows keys are not supported: releasing one opens the Start menu.
    pub fn from_name(name: &str) -> VoiceKey {
        match name {
            "Alt_L" => key(VK_MENU, Side::Extended(false), 0xA4, MOD_ALT),
            "Control_L" => key(VK_CONTROL, Side::Extended(false), 0xA2, MOD_CTRL),
            "Control_R" => key(VK_CONTROL, Side::Extended(true), 0xA3, MOD_CTRL),
            "Shift_L" => key(VK_SHIFT, Side::Scan(0x2a), 0xA0, MOD_SHIFT),
            "Shift_R" => key(VK_SHIFT, Side::Scan(0x36), 0xA1, MOD_SHIFT),
            "Pause" => key(VK_PAUSE, Side::Any, VK_PAUSE, 0),
            "Menu" => key(VK_APPS, Side::Any, VK_APPS, 0),
            _ => match name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
                Some(n @ 1..=24) => key(VK_F1 + n - 1, Side::Any, VK_F1 + n - 1, 0),
                _ => RIGHT_ALT,
            },
        }
    }

    pub fn matches(&self, vk: u32, lparam: isize) -> bool {
        if vk != self.vk {
            return false;
        }
        match self.side {
            Side::Any => true,
            Side::Extended(extended) => (lparam as usize & (1 << 24) != 0) == extended,
            Side::Scan(scan) => ((lparam as usize >> 16) & 0xff) as u32 == scan,
        }
    }

    /// A modifier passes on to the application; any other voice key is consumed.
    pub fn is_modifier(&self) -> bool {
        self.own_mod != 0
    }

    pub fn is_alt(&self) -> bool {
        self.own_mod == MOD_ALT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    None,
    Press,
    Release,
    Cancel,
}

/// Whether the voice key is held, and whether the recording of this hold was already dropped.
#[derive(Default, Debug)]
pub struct Hold {
    held: Option<VoiceKey>,
    cancelled: bool,
}

impl Hold {
    pub fn held(&self) -> Option<VoiceKey> {
        self.held
    }

    /// Every key-down goes through here, both from `OnTestKeyDown` and `OnKeyDown` (either may be missing), so it must be idempotent.
    /// `mods` are the modifiers down now: any besides the key's own makes this a chord, not voice. That includes AltGr, which Windows reports
    /// as left Control plus right Alt.
    pub fn key_down(&mut self, voice_key: VoiceKey, vk: u32, lparam: isize, mods: u32) -> Action {
        if voice_key.matches(vk, lparam) {
            if self.held.is_some() || mods & !voice_key.own_mod != 0 {
                return Action::None; // auto-repeat, or a chord
            }
            self.held = Some(voice_key);
            self.cancelled = false;
            return Action::Press;
        }
        // Another key while the voice key is held: the hold was a modifier chord. Lone modifiers and the menu mask do not count.
        let modifier = matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN | VK_MASK);
        if self.held.is_some() && !self.cancelled && !modifier {
            self.cancelled = true;
            return Action::Cancel;
        }
        Action::None
    }

    pub fn key_up(&mut self, vk: u32, lparam: isize) -> Action {
        match self.held {
            Some(held) if held.matches(vk, lparam) => {
                self.held = None;
                Action::Release
            }
            _ => Action::None,
        }
    }

    /// The release can be lost (another window took the keyboard, the host skips `OnKeyUp`): a timer asks the system whether the key is still down.
    pub fn check(&mut self, still_down: bool) -> Action {
        if self.held.is_some() && !still_down {
            self.held = None;
            return Action::Release;
        }
        Action::None
    }

    /// Focus left or the connection to the proxy broke: nothing more is sent for this hold.
    pub fn reset(&mut self) {
        self.held = None;
        self.cancelled = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXTENDED: isize = 1 << 24;
    const A: u32 = b'A' as u32;

    fn press(hold: &mut Hold) -> Action {
        hold.key_down(RIGHT_ALT, VK_MENU, EXTENDED, MOD_ALT)
    }

    #[test]
    fn hold_and_release_once_even_when_both_callbacks_report_it() {
        let mut hold = Hold::default();
        assert_eq!(press(&mut hold), Action::Press);
        assert_eq!(press(&mut hold), Action::None, "OnKeyDown after OnTestKeyDown, or auto-repeat");
        assert_eq!(hold.key_up(VK_MENU, EXTENDED), Action::Release);
        assert_eq!(hold.key_up(VK_MENU, EXTENDED), Action::None);
    }

    #[test]
    fn left_alt_is_not_the_voice_key_and_altgr_is_left_alone() {
        let mut hold = Hold::default();
        assert_eq!(hold.key_down(RIGHT_ALT, VK_MENU, 0, MOD_ALT), Action::None);
        assert_eq!(hold.key_down(RIGHT_ALT, VK_MENU, EXTENDED, MOD_ALT | MOD_CTRL), Action::None, "AltGr");
        assert_eq!(hold.held(), None);
        assert_eq!(hold.key_up(VK_MENU, EXTENDED), Action::None);
    }

    #[test]
    fn another_key_cancels_once_and_the_release_is_still_reported() {
        let mut hold = Hold::default();
        press(&mut hold);
        assert_eq!(hold.key_down(RIGHT_ALT, VK_MASK, 0, MOD_ALT), Action::None, "the menu mask is not a key");
        assert_eq!(hold.key_down(RIGHT_ALT, VK_SHIFT, 0, MOD_ALT | MOD_SHIFT), Action::None);
        assert_eq!(hold.key_down(RIGHT_ALT, A, 0, MOD_ALT), Action::Cancel);
        assert_eq!(hold.key_down(RIGHT_ALT, A, 0, MOD_ALT), Action::None);
        assert_eq!(hold.key_up(VK_MENU, EXTENDED), Action::Release);
    }

    #[test]
    fn a_lost_release_is_noticed() {
        let mut hold = Hold::default();
        assert_eq!(hold.check(false), Action::None, "nothing held");
        press(&mut hold);
        assert_eq!(hold.check(true), Action::None);
        assert_eq!(hold.check(false), Action::Release);
        assert_eq!(press(&mut hold), Action::Press, "the key is not stuck");
        hold.reset();
        assert_eq!(hold.key_up(VK_MENU, EXTENDED), Action::None);
    }

    #[test]
    fn names_of_the_setting() {
        for name in ["", "Alt_R", "Super_R", "F25", "Nonsense"] {
            assert_eq!(VoiceKey::from_name(name), RIGHT_ALT, "{name}");
        }
        assert!(VoiceKey::from_name("Shift_R").matches(VK_SHIFT, 0x36 << 16));
        assert!(!VoiceKey::from_name("Shift_R").matches(VK_SHIFT, 0x2a << 16));
        assert!(VoiceKey::from_name("Control_R").matches(VK_CONTROL, EXTENDED));
        let f9 = VoiceKey::from_name("F9");
        assert!(f9.matches(0x78, 0) && !f9.is_modifier());
        let mut hold = Hold::default();
        assert_eq!(hold.key_down(f9, 0x78, 0, 0), Action::Press);
    }
}
