//! 一个输入上下文里的拼音:核心的 `PinyinController` 加壳适配。

use std::rc::Rc;
use std::sync::Arc;

use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::client::Client;
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::pinyin::PinyinController;
use pinshuo_frontend_core::session::{SessionTable, WarnFn};
use pinshuo_frontend_core::ui_client::UiClient;

use crate::card::Card;
use crate::host::{PluginShared, ShellHost};
use crate::FRONTEND_ID;

/// 修饰键位(与头文件、fcitx5 的 KeyState 相同)。带这些键的组合键交还应用。
pub const MOD_SHIFT: u32 = 0x01;
pub const MOD_CTRL: u32 = 0x04;
pub const MOD_ALT: u32 = 0x08;
pub const MOD_SUPER: u32 = 0x40;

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

    /// 抬起事件和带 Shift、Ctrl、Alt、Super 的键交还应用(与 Gateway 的 UNHANDLED 约定一致,且不发请求);
    /// 其余交给控制器按键分流。
    pub fn key(&self, sym: u32, raw_states: u32, is_release: bool) -> bool {
        if is_release || raw_states & (MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_SUPER) != 0 {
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

    pub fn caret_moved(&self) {
        self.controller.caret_moved();
    }

    pub fn open_settings(&self) {
        self.controller.open_settings("");
    }
}
