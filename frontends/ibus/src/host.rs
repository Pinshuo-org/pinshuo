//! IBus 一侧给核心的适配:定时器和回主线程用 GLib,预编辑、候选表、上屏用 `IBusEngine` 的方法。
//! 一个引擎实例一个 [`IbusHost`]。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use glib::prelude::*;
use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::pinyin::PinyinHost;
use pinshuo_frontend_core::session::GatewaySession;
use pinshuo_frontend_core::types::{CaretRect, PinyinView};
use pinshuo_frontend_core::voice::VoiceHost;

use crate::engine_base::IBusEngine;

/// 核心的定时器:一次性,句柄销毁即取消。已经触发过的定时器不再 `remove`(GLib 会为不存在的 source 报 critical)。
pub fn glib_start_timer(delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
    let fired = Rc::new(Cell::new(false));
    let fired_in_callback = fired.clone();
    let id = glib::timeout_add_local_once(delay, move || {
        fired_in_callback.set(true);
        f();
    });
    TimerHandle::new(move || {
        if !fired.get() {
            id.remove();
        }
    })
}

/// 回主线程:`g_idle_add`,线程安全,总是异步(不会在调用者的栈上重入)。引擎已经销毁后才到的任务由核心自己丢弃
/// (闭包只带控制器的编号,到了主线程再查表,查不到就算了)。
pub fn glib_main_poster() -> MainPoster {
    Arc::new(|f: Box<dyn FnOnce() + Send>| {
        f(); // BREAKAGE-2: 不回主线程,在 gRPC 工作线程上直接执行
    })
}

pub fn log_info(message: &str) {
    glib::g_message!("pinshuo", "{}", message);
}

pub fn log_warn(message: &str) {
    glib::g_warning!("pinshuo", "{}", message);
}

pub struct IbusHost {
    /// 弱引用:引擎拥有状态,状态拥有适配器,强引用会成环。
    engine: glib::WeakRef<IBusEngine>,
    caret: Cell<Option<CaretRect>>,
}

impl IbusHost {
    pub fn new(engine: &IBusEngine) -> Self {
        Self { engine: engine.downgrade(), caret: Cell::new(None) }
    }

    /// IBus 的 `set_cursor_location` 给的矩形。四个值全是 0 视为未知(X11 下是屏幕坐标;是不是全局坐标由 `CardView` 按平台判断)。
    pub fn set_caret(&self, x: i32, y: i32, width: i32, height: i32) {
        if x == 0 && y == 0 && width == 0 && height == 0 {
            self.caret.set(None);
            return;
        }
        self.caret.set(Some(CaretRect { x: x as f32, y: y as f32, width: width as f32, height: height as f32 }));
    }

    pub fn engine(&self) -> Option<IBusEngine> {
        self.engine.upgrade()
    }

    /// 预编辑,语音和拼音共用(同一时间只有一方在画,互斥由会话保证)。`byte_cursor` 是字节偏移。
    pub fn draw_preedit(&self, text: &str, byte_cursor: usize) {
        let Some(engine) = self.engine() else { return };
        if text.is_empty() {
            engine.hide_preedit();
            return;
        }
        let cursor = text.char_indices().take_while(|(i, _)| *i < byte_cursor).count() as u32;
        engine.update_preedit(text, cursor);
    }
}

impl UiHost for IbusHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        glib_start_timer(delay, f)
    }

    fn main_thread_poster(&self) -> MainPoster {
        glib_main_poster()
    }

    fn log_info(&self, message: &str) {
        log_info(message);
    }

    fn log_warn(&self, message: &str) {
        log_warn(message);
    }
}

impl PinyinHost for IbusHost {
    fn render(&self, view: &PinyinView) {
        let Some(engine) = self.engine() else { return };
        // system_ui 为假:界面辅助进程的候选卡片在画预编辑和候选,这里全部收起。
        if !view.composing || !view.system_ui {
            engine.hide_preedit();
            engine.hide_lookup();
            return;
        }
        self.draw_preedit(&view.preedit, (view.cursor as usize).min(view.preedit.len()));
        // 候选表只放 Gateway 给的这一页;翻页和高亮都由 Gateway 决定。
        engine.update_lookup(&view.page.texts, view.page.highlight_in_page);
    }

    fn commit(&self, text: &str) {
        if let Some(engine) = self.engine() {
            engine.commit_text(text);
        }
    }

    fn caret_rect(&self) -> Option<CaretRect> {
        self.caret.get()
    }
}

/// 语音一侧的适配器。预编辑和上屏经同一个 [`IbusHost`](同一个引擎实例),另外要读写会话的"拼音是否在组合"和面板代数。
/// 单独成一个类型:`PinyinHost` 和 `VoiceHost` 都有 `commit`,分开后调用不会歧义。
pub struct IbusVoiceHost {
    base: Rc<IbusHost>,
    session: Rc<GatewaySession>,
}

impl IbusVoiceHost {
    pub fn new(base: Rc<IbusHost>, session: Rc<GatewaySession>) -> Self {
        Self { base, session }
    }
}

impl UiHost for IbusVoiceHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        glib_start_timer(delay, f)
    }

    fn main_thread_poster(&self) -> MainPoster {
        glib_main_poster()
    }

    fn log_info(&self, message: &str) {
        log_info(message);
    }

    fn log_warn(&self, message: &str) {
        log_warn(message);
    }
}

impl VoiceHost for IbusVoiceHost {
    fn pinyin_composing(&self) -> bool {
        self.session.pinyin_composing()
    }

    fn show_preedit(&self, text: &str) {
        self.base.draw_preedit(text, text.len());
        if let Some(engine) = self.base.engine() {
            engine.hide_lookup();
        }
        self.session.bump_panel_epoch();
    }

    fn clear_preedit(&self) {
        self.show_preedit("");
    }

    fn commit(&self, text: &str) {
        if let Some(engine) = self.base.engine() {
            engine.commit_text(text);
        }
    }
}
