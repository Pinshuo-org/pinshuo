//! pinshuo-proxy 的库部分:除传输以外全部平台无关,Linux 上就能跑测试。
//!
//! 分层(与 C++ 版 `frontends/tsf/src/proxy` 和 `frontends/common` 对应):
//! - `controller`:拼音状态机(`PinyinController` + `mapKeySym`)。
//! - `gateway`:Gateway 客户端:同步接口(`Gateway`)加 tonic 实现。
//! - `conn`:一条管道连接的协议处理(`Connection::handle`)。
//! - `server`:主循环:所有连接的所有处理都在一个线程上顺序执行。
//! - `transport`:读写帧的抽象;测试用 TCP 回环,Windows 用命名管道(`winpipe`)。
pub mod addr;
pub mod conn;
pub mod controller;
pub mod gateway;
pub mod log;
pub mod server;
pub mod transport;
pub mod ui;
#[cfg(windows)]
pub mod winpipe;
