//! Chinese / English mode, switched by tapping Shift on its own. In English mode pinyin takes no key: letters and symbols reach the application untouched (voice input is not affected).
//!
//! The mode is one per input method process, shared by every input context, and starts as Chinese. The `mode-switch-key` setting set to `off` disables the switch.
//! Used on the framework's main thread only.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use pinshuo_proto::ui::InputMode;

use crate::config_files::read_config_file;
use crate::voice_key::read_voice_key_name;

pub const SHIFT_L: u32 = 0xffe1;
pub const SHIFT_R: u32 = 0xffe2;
pub const SETTING_FILE: &str = "mode-switch-key";

/// Shift held longer than this is not a tap (it is being used for a mouse selection, or was pressed and reconsidered).
pub const TAP_MAX_HOLD: Duration = Duration::from_millis(500);

/// Recognises a tap: one Shift pressed and released with no other key in between.
#[derive(Default)]
struct ShiftTap {
    armed: Option<(u32, Instant)>,
}

impl ShiftTap {
    fn key(&mut self, sym: u32, release: bool, other_modifiers: bool, now: Instant) -> bool {
        let armed = self.armed.take();
        if other_modifiers || !matches!(sym, SHIFT_L | SHIFT_R) {
            return false;
        }
        if release {
            return armed.is_some_and(|(key, since)| key == sym && now.saturating_duration_since(since) <= TAP_MAX_HOLD);
        }
        // Both Shift keys together are not a tap.
        if armed.is_none_or(|(key, _)| key == sym) {
            self.armed = Some((sym, now));
        }
        false
    }
}

thread_local! {
    static TAP: RefCell<ShiftTap> = RefCell::new(ShiftTap::default());
    static ASCII: Cell<bool> = const { Cell::new(false) };
}

fn enabled() -> bool {
    read_config_file(SETTING_FILE).is_none_or(|text| !text.trim().eq_ignore_ascii_case("off"))
}

/// Whether English mode is on. Turning the setting off also leaves English mode, so nobody is stuck in it.
pub fn is_ascii() -> bool {
    ASCII.get() && enabled()
}

pub(crate) fn set(ascii: bool) {
    ASCII.set(ascii);
}

/// The mode as the floating toolbar shows it; unspecified when the switch is turned off.
pub(crate) fn input_mode() -> InputMode {
    match (enabled(), ASCII.get()) {
        (false, _) => InputMode::Unspecified,
        (true, false) => InputMode::Chinese,
        (true, true) => InputMode::English,
    }
}

/// Feeds one key event, presses and releases of every key. Returns true when it completes a tap that should switch the mode. A Shift that is the voice key never does.
pub(crate) fn tapped(sym: u32, release: bool, other_modifiers: bool) -> bool {
    if !TAP.with_borrow_mut(|tap| tap.key(sym, release, other_modifiers, Instant::now())) || !enabled() {
        return false;
    }
    let voice_key = read_voice_key_name().0;
    !matches!((sym, voice_key.as_str()), (SHIFT_L, "Shift_L") | (SHIFT_R, "Shift_R"))
}

/// The release may never arrive (focus moved while Shift was down): forget the press.
pub(crate) fn reset_tap() {
    TAP.with_borrow_mut(|tap| *tap = ShiftTap::default());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[(u32, bool, bool)]) -> bool {
        let mut tap = ShiftTap::default();
        let now = Instant::now();
        events.iter().fold(false, |_, &(sym, release, other)| tap.key(sym, release, other, now))
    }

    #[test]
    fn only_a_lone_shift_is_a_tap() {
        let a = 0x61;
        assert!(run(&[(SHIFT_L, false, false), (SHIFT_L, true, false)]));
        assert!(run(&[(SHIFT_R, false, false), (SHIFT_R, true, false)]));
        assert!(!run(&[(SHIFT_L, false, false), (a, false, false), (a, true, false), (SHIFT_L, true, false)]), "capital letter");
        assert!(!run(&[(SHIFT_L, false, true), (SHIFT_L, true, true)]), "chord");
        assert!(!run(&[(SHIFT_L, false, false), (SHIFT_R, false, false), (SHIFT_R, true, false)]), "both Shift keys");
        assert!(!run(&[(SHIFT_L, true, false)]), "release without press");
    }

    #[test]
    fn a_long_hold_is_not_a_tap() {
        let mut tap = ShiftTap::default();
        let start = Instant::now();
        tap.key(SHIFT_L, false, false, start);
        assert!(!tap.key(SHIFT_L, true, false, start + TAP_MAX_HOLD + Duration::from_millis(1)));
    }
}
