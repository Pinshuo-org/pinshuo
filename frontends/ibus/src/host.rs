//! The IBus side's adapter for the core: timers and returning to the main thread use GLib; preedit, the candidate table and commit use `IBusEngine` methods.
//! One [`IbusHost`] per engine instance.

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
use pinshuo_proto::client::InputFieldKind;

use crate::engine_base::IBusEngine;

/// Core timer: one-shot; destroying the handle cancels it. A timer that has already fired is not `remove`d again (GLib reports a critical for a source that does not exist).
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

/// Back to the main thread: `g_idle_add`, thread-safe, always asynchronous (never re-enters on the caller's stack). Tasks that arrive after the engine is destroyed are dropped by the core itself
/// (the closure carries only the controller's id and looks it up on the main thread; if it is not found, the task is dropped).
pub fn glib_main_poster() -> MainPoster {
    Arc::new(|f: Box<dyn FnOnce() + Send>| {
        glib::idle_add_once(f);
    })
}

pub fn log_info(message: &str) {
    glib::g_message!("pinshuo", "{}", message);
}

pub fn log_warn(message: &str) {
    glib::g_warning!("pinshuo", "{}", message);
}

pub struct IbusHost {
    /// Weak reference: the engine owns the state and the state owns the adapter, so a strong reference would form a cycle.
    engine: glib::WeakRef<IBusEngine>,
    caret: Cell<Option<CaretRect>>,
    /// The focused field is a password or private one (`set_content_type`).
    sensitive: Cell<bool>,
}

impl IbusHost {
    pub fn new(engine: &IBusEngine) -> Self {
        Self { engine: engine.downgrade(), caret: Cell::new(None), sensitive: Cell::new(false) }
    }

    /// Rectangle given by IBus's `set_cursor_location`. All four values being 0 means unknown (on X11 these are screen coordinates; whether they are global coordinates is decided per platform by `CardView`).
    pub fn set_caret(&self, x: i32, y: i32, width: i32, height: i32) {
        if x == 0 && y == 0 && width == 0 && height == 0 {
            self.caret.set(None);
            return;
        }
        self.caret.set(Some(CaretRect { x: x as f32, y: y as f32, width: width as f32, height: height as f32 }));
    }

    pub fn set_sensitive(&self, sensitive: bool) {
        self.sensitive.set(sensitive);
    }

    pub fn engine(&self) -> Option<IBusEngine> {
        self.engine.upgrade()
    }

    /// Preedit, shared by voice and pinyin (only one side draws at a time; the session guarantees the exclusion). `byte_cursor` is a byte offset.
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
        // system_ui is false: the UI helper's candidate card draws the preedit and candidates, so everything here is hidden.
        if !view.composing || !view.system_ui {
            engine.hide_preedit();
            engine.hide_lookup();
            return;
        }
        self.draw_preedit(&view.preedit, (view.cursor as usize).min(view.preedit.len()));
        // The candidate table holds only the page the Gateway sent; paging and highlighting are both decided by the Gateway.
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

/// Adapter for the voice side. Preedit and commit go through the same [`IbusHost`] (the same engine instance); it also reads and writes the session's "pinyin is composing" flag and the panel generation.
/// A separate type: `PinyinHost` and `VoiceHost` both have `commit`, so keeping them apart avoids ambiguous calls.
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

    /// Decision 0037 addendum: voice stays out of password and private fields.
    fn field_kind(&self) -> InputFieldKind {
        if self.base.sensitive.get() {
            InputFieldKind::Sensitive
        } else {
            InputFieldKind::Unspecified
        }
    }
}

/// Timers, the way back to the main thread and logging for what is not tied to one engine instance (continuous recording, decision 0078).
pub struct GlibHost;

impl UiHost for GlibHost {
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
