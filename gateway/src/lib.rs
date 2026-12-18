//! 拼说 Gateway 核心(库)。
//!
//! G1 做后端登记、能力发现、健康检查、超时与降级。G2 在其上加前端 gRPC 服务(`frontend` 模块),
//! G3 的语音会话同样直接使用这里的句柄。
//!
//! 主要入口:
//! - [`GatewayConfig`]:读取和校验 TOML 配置。
//! - [`Gateway::start`]:登记后端、启动后台任务,并返回句柄。
//! - [`Gateway::snapshot`] 与 [`Gateway::subscribe`]:查询能力状态和路由,订阅变化。
//! - [`Gateway::backend_for`]:取得某能力对应后端的客户端句柄;[`BackendHandle::call`] 带超时调用。
//! - [`FrontendListener::bind`] 与 [`FrontendListener::serve`]:绑定前端地址并提供 ClientService;
//!   [`FrontendServer::shutdown`] 释放全部会话并停止服务。
//!
//! 日志与错误信息只包含状态、地址、能力名和错误码,不包含识别文字或拼音内容。

mod audio;
mod backend;
mod config;
mod discovery;
mod error;
mod export;
mod frontend;
mod gateway;
mod lexicon;
mod resources;
mod restart;
mod route;
mod status;
mod traffic;
mod vocabulary;
mod vocabulary_fuzzy;
#[cfg(test)]
mod vocabulary_replay;

pub use config::{
    BackendAddress, BackendConfig, ConfigError, GatewayConfig, GatewaySection, InjectMode, ListenAddress,
    DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_DISCOVER_TIMEOUT_MS, DEFAULT_HEALTH_INTERVAL_MS, DEFAULT_REQUEST_TIMEOUT_MS,
    DEFAULT_RETRY_INITIAL_MS, DEFAULT_RETRY_MAX_MS, DEFAULT_SPEECH_FINAL_TIMEOUT_MS,
};
pub use discovery::DiscoveryReport;
pub use error::{CallError, GatewayError};
pub use frontend::{
    evaluate_file as evaluate_speech_corpus, replay_selections, EvalReport, FrontendError, FrontendListener,
    FrontendServer, ReplayEntry, ReplayLane, ReplayRanks,
};
pub use gateway::{BackendHandle, Gateway};
pub use lexicon::{run_offline as lexicon_offline, OfflineAction, OfflineError};
pub use status::{
    BackendStatus, Capability, CapabilityStatus, Hosting, Location, ServiceState, Snapshot,
    StatusReason,
};
