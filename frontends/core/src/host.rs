//! 适配层(fcitx5、IBus)要给核心提供的三样东西:定时器、回到主线程、日志。对应 C++ 的 `UiHost`(`frontends/common/src/ui-host.h`)。
//!
//! 线程模型:控制器和视图都只在框架的主线程上使用,所以它们不要求 `Send`,用 `Rc` 和 `RefCell`。
//! 后台线程(tokio 的事件流任务)只通过 [`MainPoster`] 把闭包交回主线程。

use std::sync::Arc;
use std::time::Duration;

/// 定时器句柄:销毁即取消。
pub struct TimerHandle {
    cancel: Option<Box<dyn FnOnce()>>,
}

impl TimerHandle {
    /// `cancel` 在句柄销毁时调用一次(定时器已经触发过也会调用,适配层要容忍)。
    pub fn new(cancel: impl FnOnce() + 'static) -> Self {
        Self { cancel: Some(Box::new(cancel)) }
    }

    /// 什么也不取消的句柄(测试里用)。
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

/// "把闭包交到主线程执行"的函数。可以从任意线程调用;输入上下文已经销毁时适配层可以丢弃闭包。
pub type MainPoster = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

pub trait UiHost {
    /// 一次性定时器:`delay` 之后在主线程上调用 `f`。返回的句柄销毁时取消。
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle;
    /// 返回一个 [`MainPoster`]。本方法在主线程上调用;框架里只能在主线程上取的东西
    /// (例如 fcitx5 的 `InputContext` 弱引用)在这里取。
    fn main_thread_poster(&self) -> MainPoster;
    /// 日志:只含方法名、状态码、错误码,不含输入内容(识别文字、拼音、候选)。
    fn log_info(&self, message: &str);
    fn log_warn(&self, message: &str);
}
