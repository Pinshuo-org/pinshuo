//! 拼说语音适配后端(backends/asr)。
//!
//! taijie-ime 一族的语音识别服务(讯飞、本地 SenseVoice、Azure、Qwen3-ASR、Fun-ASR,豆包也有同样的接口)
//! 在用户运行时目录里各开一个 Unix socket,讲同一套 JSON 行接口:`status`、`speech.press`、`speech.release`、
//! `speech.poll`、`speech.ack`、`speech.cancel`(见 `doubao-input-service/doubao-input-service/references/socket-api.md`)。
//! 本后端把其中一个服务按 `protocol/engine/engine.proto` 暴露为只有语音能力的后端。一个服务一个进程,
//! 用 `--engine-id` 区分,Gateway 配置里各登记一项。
//!
//! 与服务的约定:会话属于连接,所以每段语音单独开一条连接,直到确认、取消或失败;连接断开等于取消。

mod audio;
pub mod config;
pub mod level;
pub mod listen;
pub mod remote;
pub mod service;

pub use config::Config;
pub use service::Service;
