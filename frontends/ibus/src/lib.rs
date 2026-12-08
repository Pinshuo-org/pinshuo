//! 拼说的 IBus 前端(决策 0004、0020):引擎进程 `ibus-engine-pinshuo` 的库部分。
//!
//! 框架无关的逻辑(会话、拼音状态机、界面辅助进程客户端)在 `pinshuo-frontend-core`;这里只做 IBus 一侧:
//! 手写的 libibus FFI([`ffi`])、把 `IBusEngine` 交给 glib-rs 子类化的薄层([`engine_base`])、
//! 预编辑和候选表怎么画、GLib 定时器和回主线程([`host`])、热键判断([`keys`])、引擎本身([`engine`])。

pub mod engine;
pub mod engine_base;
pub mod ffi;
pub mod host;
pub mod keys;
