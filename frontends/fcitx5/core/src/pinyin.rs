//! Pinyin for one input context: the core's `PinyinController` plus the shell adapter.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::image_paste;
use pinshuo_frontend_core::input_context;
use pinshuo_frontend_core::pinyin::{is_symbol_key, PinyinController};
use pinshuo_frontend_core::session::{SessionTable, WarnFn};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_proto::client as pb;

use crate::card::Card;
use crate::host::{PluginShared, ShellHost};
use crate::FRONTEND_ID;

/// Modifier bits (same as the header and fcitx5's KeyState). Combinations with these keys are handed back to the application.
pub const MOD_SHIFT: u32 = 0x01;
pub const MOD_CTRL: u32 = 0x04;
pub const MOD_ALT: u32 = 0x08;
pub const MOD_SUPER: u32 = 0x40;

/// Keys that jump between segments during a panel-input composition (decision 0046): only Ctrl with ← or →. Other Ctrl keys are still handed back to the application.
pub fn is_segment_jump(sym: u32, raw_states: u32, is_release: bool) -> bool {
    const KEY_LEFT: u32 = 0xff51;
    const KEY_RIGHT: u32 = 0xff53;
    !is_release
        && raw_states & (MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER) == MOD_CTRL
        && matches!(sym, KEY_LEFT | KEY_RIGHT)
}

/// This key event is not passed to the pinyin controller (handed straight back to the application).
pub fn blocks_pinyin(sym: u32, raw_states: u32, is_release: bool) -> bool {
    is_release
        || raw_states & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0
        || (raw_states & MOD_SHIFT != 0 && !is_symbol_key(sym))
}

pub struct Pinyin {
    // Field order is the drop order: the controller is dropped before the adapters it uses.
    controller: PinyinController,
    _host: Rc<ShellHost>,
    /// Kind of the focused field, a value of `InputFieldKind` (set by `set_context`); the picture trigger refuses a sensitive field (ADR 0067).
    field_kind: Cell<i32>,
}

impl Pinyin {
    pub fn new(
        plugin: Arc<PluginShared>,
        client: &Rc<Client>,
        ic_key: usize,
        ic_user: *mut std::ffi::c_void,
    ) -> Self {
        let host = ShellHost::new(plugin, ic_user);
        let warn_host = host.clone();
        let warn: WarnFn = Rc::new(move |message: &str| warn_host.log_warn(message));
        let session = SessionTable::acquire(ic_key, client, &warn);
        let controller = match UiClient::shared(FRONTEND_ID) {
            Some(ui) => PinyinController::with_card(session, host.clone(), {
                let card_host = host.clone();
                move |redraw| Box::new(Card(CardView::new(card_host, Some(ui), move || redraw())))
            }),
            None => PinyinController::new(session, host.clone()),
        };
        Self {
            controller,
            _host: host,
            field_kind: Cell::new(pb::InputFieldKind::Unspecified as i32),
        }
    }

    /// Release events, keys with Ctrl, Alt or Super, and keys with Shift that are not symbols are handed back to the application (consistent with Gateway's UNHANDLED convention, and no request is sent);
    /// everything else is routed to the controller. Shift-only symbols (`!`, `?`, `(`) also go to the controller: the full-width/half-width and Chinese punctuation conversion needs to see them.
    pub fn key(&self, sym: u32, raw_states: u32, is_release: bool) -> bool {
        image_paste::note_key(sym, raw_states, is_release);
        if self.image_trigger(sym, raw_states, is_release) {
            return true;
        }
        if is_segment_jump(sym, raw_states, is_release) {
            // Only useful within a panel-input composition; when the controller is not in such a composition this returns false and the key is handed back to the application.
            return self.controller.key_with_ctrl(sym);
        }
        if blocks_pinyin(sym, raw_states, is_release) {
            return false;
        }
        self.controller.key(sym)
    }

    /// ADR 0067 step 1: Ctrl+Alt+I puts the picture named by `PINSHUO_IMAGE_TEST_FILE` on the clipboard and shows a notice. Off (returns false, the key goes to the application) when the
    /// variable is unset, in a sensitive field, and when there is no display to talk to. The writer runs on its own thread; this never waits for it.
    fn image_trigger(&self, sym: u32, raw_states: u32, is_release: bool) -> bool {
        if !image_paste::is_trigger(sym, raw_states, is_release) {
            return false;
        }
        let Some(path) = image_paste::test_file_from_env() else {
            return false;
        };
        let display = image_paste::display_from_env();
        if self.field_kind.get() == pb::InputFieldKind::Sensitive as i32
            || display == image_paste::Display::None
        {
            return false;
        }
        image_paste::offer_in_background(path, display);
        true
    }

    pub fn pick(&self, row: i32) {
        self.controller.pick_row(row);
    }

    pub fn reset(&self) {
        self.controller.reset_by_application();
    }

    pub fn set_active(&self, active: bool) {
        if !active {
            self.controller.release();
        }
        self.controller.set_engine_active(active);
    }

    /// Input context (decision 0022): called by the shell when focus and surrounding text change. `kind` is a value of `InputFieldKind`;
    /// `surrounding` being `None` means the application gave no surrounding text. When collection (`PINSHUO_CONTEXT`) is off, only sensitive fields send anything:
    /// a type-only context (decision 0037), so Gateway does not learn this composition; other fields clear the context and send nothing.
    pub fn set_context(
        &self,
        app_id: &str,
        kind: i32,
        surrounding: Option<&str>,
        cursor_chars: usize,
    ) {
        let kind = pb::InputFieldKind::try_from(kind).unwrap_or(pb::InputFieldKind::Unspecified);
        self.field_kind.set(kind as i32);
        if !input_context::enabled() {
            self.controller
                .set_input_context(input_context::kind_only(kind));
            return;
        }
        self.controller.set_input_context(input_context::build(
            app_id,
            kind,
            surrounding,
            cursor_chars,
        ));
    }

    pub fn caret_moved(&self) {
        self.controller.caret_moved();
    }

    pub fn open_settings(&self) {
        self.controller.open_settings("");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_alone_lets_symbols_through_but_not_letters_or_function_keys() {
        for sym in [0x21u32, 0x3f, 0x28, 0x5f, 0x7e] {
            assert!(!blocks_pinyin(sym, MOD_SHIFT, false), "{sym:#x}");
        }
        for sym in [0x4eu32, 0x6e, 0x31, 0xff09, 0xff51, 0xff0d] {
            assert!(blocks_pinyin(sym, MOD_SHIFT, false), "{sym:#x}");
        }
    }

    #[test]
    fn only_plain_ctrl_left_and_right_are_segment_jumps() {
        assert!(is_segment_jump(0xff51, MOD_CTRL, false));
        assert!(
            is_segment_jump(0xff53, MOD_CTRL | 0x10, false),
            "lock bits such as NumLock are not modifiers"
        );
        assert!(!is_segment_jump(0xff51, MOD_CTRL | MOD_SHIFT, false));
        assert!(!is_segment_jump(0xff51, MOD_CTRL | MOD_ALT, false));
        assert!(!is_segment_jump(0xff51, 0, false));
        assert!(!is_segment_jump(0xff51, MOD_CTRL, true), "release is not handled");
        assert!(!is_segment_jump(0xff52, MOD_CTRL, false), "Ctrl+Up is not a jump");
        assert!(!is_segment_jump(0x61, MOD_CTRL, false), "Ctrl+A is handed back to the application");
    }

    #[test]
    fn ctrl_alt_super_and_releases_always_block() {
        for mask in [MOD_CTRL, MOD_ALT, MOD_SUPER, MOD_SHIFT | MOD_CTRL] {
            assert!(blocks_pinyin(0x21, mask, false), "{mask:#x}");
        }
        assert!(blocks_pinyin(0x2c, 0, true), "release is handed back to the application");
        assert!(!blocks_pinyin(0x2c, 0, false));
        assert!(!blocks_pinyin(0x6e, 0, false), "a letter without modifiers goes to the controller");
    }
}
