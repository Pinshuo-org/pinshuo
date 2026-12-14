//! 拼说万象后端(`pinshuo-backend-wanxiang`)。
//!
//! 用 librime 驱动万象拼音方案,按 `protocol/engine/engine.proto` 提供 `EngineService`,只声明拼音能力。
//! 语音相关的 RPC 一律返回 gRPC UNIMPLEMENTED。
//!
//! 分层:
//! - [`ime`]:输入法引擎的抽象 [`Ime`]。真实实现 [`rime::RimeIme`] 经 C 垫片调 librime;
//!   [`mock::MockIme`] 是测试用的确定性替身。
//! - [`engine`]:协议层的会话状态:`session_id` 到 librime 会话的映射、候选快照、结果码的翻译。
//! - [`service`]、[`server`]:gRPC 服务和监听地址。
//!
//! 隐私:拼音、预编辑、候选和上屏文字不写入日志。日志只记数量、状态和固定说明。

pub mod engine;
pub mod error;
pub mod ime;
pub mod keymap;
pub mod mock;
pub mod rime;
pub mod server;
pub mod service;
pub mod software;

pub use engine::{Engine, EngineConfig, Health};
pub use error::WanxiangError;
pub use ime::{Ime, ImeContext};
pub use server::{start, ListenAddr, WanxiangServer};
pub use software::SoftwareInfo;
