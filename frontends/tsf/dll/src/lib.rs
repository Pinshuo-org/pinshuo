//! 拼说 TSF 文本服务(Rust 实现,实验)。DLL 会被加载进每个用 TSF 的应用,
//! 所以:静态链接运行库、不依赖 gRPC 和 protobuf、不开后台线程、panic 不跨出 COM 边界。
#![cfg_attr(not(windows), allow(dead_code))]

pub mod keys;
pub mod text;

#[cfg(windows)]
mod client;
#[cfg(windows)]
mod com;
#[cfg(windows)]
mod service;
#[cfg(windows)]
mod window;
