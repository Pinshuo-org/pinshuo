//! 一个输入上下文里的拼音:核心的 `PinyinController` 加壳适配。

use std::rc::Rc;
use std::sync::Arc;

use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::input_context;
use pinshuo_frontend_core::pinyin::{is_symbol_key, PinyinController};
use pinshuo_frontend_core::session::{SessionTable, WarnFn};
use pinshuo_frontend_core::ui_client::UiClient;
use pinshuo_proto::client as pb;

use crate::card::Card;
use crate::host::{PluginShared, ShellHost};
use crate::FRONTEND_ID;

/// 修饰键位(与头文件、fcitx5 的 KeyState 相同)。带这些键的组合键交还应用。
pub const MOD_SHIFT: u32 = 0x01;
pub const MOD_CTRL: u32 = 0x04;
pub const MOD_ALT: u32 = 0x08;
pub const MOD_SUPER: u32 = 0x40;

/// 面板输入(决策 0046)组合中按段跳转的键:只带 Ctrl 的 ←、→。其他带 Ctrl 的键仍交还应用。
pub fn is_segment_jump(sym: u32, raw_states: u32, is_release: bool) -> bool {
    const KEY_LEFT: u32 = 0xff51;
    const KEY_RIGHT: u32 = 0xff53;
    !is_release
        && raw_states & (MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER) == MOD_CTRL
        && matches!(sym, KEY_LEFT | KEY_RIGHT)
}

/// 这个键事件不交给拼音控制器(直接交还应用)。
pub fn blocks_pinyin(sym: u32, raw_states: u32, is_release: bool) -> bool {
    is_release
        || raw_states & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0
        || (raw_states & MOD_SHIFT != 0 && !is_symbol_key(sym))
}

pub struct Pinyin {
    // 字段顺序即销毁顺序:控制器先于它用到的适配器销毁。
    controller: PinyinController,
    _host: Rc<ShellHost>,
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
        }
    }

    /// 抬起事件、带 Ctrl、Alt、Super 的键、带 Shift 但不是符号的键交还应用(与 Gateway 的 UNHANDLED 约定一致,且不发请求);
    /// 其余交给控制器按键分流。只带 Shift 的符号(`!`、`?`、`(`)也交给控制器:全角/半角、中文标点的转换要看到它们。
    pub fn key(&self, sym: u32, raw_states: u32, is_release: bool) -> bool {
        if is_segment_jump(sym, raw_states, is_release) {
            // 只在面板输入的组合中有用;控制器不在这种组合里时返回 false,键交还应用。
            return self.controller.key_with_ctrl(sym);
        }
        if blocks_pinyin(sym, raw_states, is_release) {
            return false;
        }
        self.controller.key(sym)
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

    /// 输入上下文(决策 0022):聚焦和周围文字变化时由壳调用。`kind` 是 `InputFieldKind` 的取值;
    /// `surrounding` 为 `None` 表示应用没有提供周围文字。没有开启采集(`PINSHUO_CONTEXT`)时,只有敏感输入框会发出东西:
    /// 一个只有类型的上下文(决策 0037),让 Gateway 不学这一段组合;其他输入框清空上下文,什么也不发。
    pub fn set_context(
        &self,
        app_id: &str,
        kind: i32,
        surrounding: Option<&str>,
        cursor_chars: usize,
    ) {
        let kind = pb::InputFieldKind::try_from(kind).unwrap_or(pb::InputFieldKind::Unspecified);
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
            "NumLock 等锁定位不算修饰键"
        );
        assert!(!is_segment_jump(0xff51, MOD_CTRL | MOD_SHIFT, false));
        assert!(!is_segment_jump(0xff51, MOD_CTRL | MOD_ALT, false));
        assert!(!is_segment_jump(0xff51, 0, false));
        assert!(!is_segment_jump(0xff51, MOD_CTRL, true), "抬起不处理");
        assert!(!is_segment_jump(0xff52, MOD_CTRL, false), "Ctrl+↑ 不是");
        assert!(!is_segment_jump(0x61, MOD_CTRL, false), "Ctrl+A 交还应用");
    }

    #[test]
    fn ctrl_alt_super_and_releases_always_block() {
        for mask in [MOD_CTRL, MOD_ALT, MOD_SUPER, MOD_SHIFT | MOD_CTRL] {
            assert!(blocks_pinyin(0x21, mask, false), "{mask:#x}");
        }
        assert!(blocks_pinyin(0x2c, 0, true), "抬起交还应用");
        assert!(!blocks_pinyin(0x2c, 0, false));
        assert!(!blocks_pinyin(0x6e, 0, false), "没有修饰键的字母交给控制器");
    }
}
