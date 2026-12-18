//! What the adapter layers (fcitx5, IBus) provide to the core: timers, returning to the main thread, logging. Corresponds to the C++ `UiHost` (`frontends/common/src/ui-host.h`).
//!
//! Threading model: the controller and view are used only on the framework's main thread, so they do not require `Send` and use `Rc` and `RefCell`.
//! Background threads (the tokio event-stream tasks) hand closures back to the main thread only through [`MainPoster`].

use std::sync::Arc;
use std::time::Duration;

/// Timer handle: cancelled when dropped.
pub struct TimerHandle {
    cancel: Option<Box<dyn FnOnce()>>,
}

impl TimerHandle {
    /// `cancel` is called once when the handle is dropped (also called if the timer has already fired; adapters must tolerate this).
    pub fn new(cancel: impl FnOnce() + 'static) -> Self {
        Self { cancel: Some(Box::new(cancel)) }
    }

    /// A handle that cancels nothing (used in tests).
    pub fn inert() -> Self {
        Self { cancel: None }
    }
}

impl Drop for TimerHandle {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

/// The function that "runs a closure on the main thread". Can be called from any thread; the adapter may drop the closure if the input context has already been destroyed.
pub type MainPoster = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

pub trait UiHost {
    /// One-shot timer: calls `f` on the main thread after `delay`. The timer is cancelled when the returned handle is dropped.
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle;
    /// Returns a [`MainPoster`]. This method is called on the main thread; things that can only be obtained on the framework's main thread
    /// (for example fcitx5's weak reference to `InputContext`) are obtained here.
    fn main_thread_poster(&self) -> MainPoster;
    /// Logging: includes only the method name, status code and error code, never input content (recognized text, pinyin, candidates).
    fn log_info(&self, message: &str);
    fn log_warn(&self, message: &str);
}
