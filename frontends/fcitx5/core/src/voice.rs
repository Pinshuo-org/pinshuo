//! 一个输入上下文里的语音。
//!
//! 现状:核心里的语音状态机(`pinshuo_frontend_core::voice`)还是"待移植"的占位,所以这里还没有可以接的控制器。
//! C ABI 已经按它最终的形状定下来了(头文件的"语音"一节):壳已经按这些入口接好,等核心的 `VoiceController` 落地后
//! 只需要改这个文件,壳和头文件不动。接上之前 `pinshuo_voice_wired()` 返回 0,按键一律不拦截。

use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Arc;

use pinshuo_frontend_core::client::Client;

use crate::host::{PluginShared, ShellHost};

pub const WIRED: bool = false;

pub struct Voice {
    _host: Rc<ShellHost>,
}

impl Voice {
    pub fn new(plugin: Arc<PluginShared>, _client: &Rc<Client>, _ic_key: usize, ic_user: *mut c_void) -> Self {
        Self { _host: ShellHost::new(plugin, ic_user) }
    }

    pub fn key(&self, _sym: u32, _raw_sym: u32, _raw_states: u32, _is_release: bool) -> bool {
        false
    }

    pub fn focus_out(&self) {}

    pub fn reset(&self) {}

    pub fn open_settings(&self) {}
}
