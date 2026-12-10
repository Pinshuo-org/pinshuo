//! 拼说假后端(`pinshuo-backend-fake`)。
//!
//! 实现 `protocol/engine/engine.proto` 的 `EngineService`:确定性的拼音和语音,
//! 可注入延迟、失败和断开。供 Gateway、探测工具、容器端到端和 fcitx5 测试使用。
//!
//! 库 API:[`start`] 在当前 tokio 运行时里启动服务,返回 [`FakeServer`] 句柄。
//! 命令行:`pinshuo-backend-fake`(见 `src/main.rs` 和 `README.md`)。

pub mod config;
pub mod engine;
pub mod error;
pub mod lexicon;
pub mod server;
pub mod service;

pub use config::{FakeConfig, FakeResources, Faults, HealthConfig, HealthState, SpeechConfig};
pub use error::FakeError;
pub use server::{start, FakeServer, ListenAddr};
