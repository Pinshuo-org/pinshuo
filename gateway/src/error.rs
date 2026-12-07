//! Gateway 的错误类型。

use std::time::Duration;

use crate::config::ConfigError;
use crate::status::{Capability, StatusReason};

/// 启动和取得后端句柄时的错误。
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// 配置无效。
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// 两个以上后端声明了同一能力。启动时报告;运行中出现时该能力不路由,状态为冲突。
    #[error("能力「{capability}」声明冲突:后端 {backends} 都声明了它。每种能力只能由一个后端提供,请在配置里只保留一个")]
    Conflict {
        capability: Capability,
        backends: String,
    },

    /// 该能力当前不可用,无法取得后端句柄。
    #[error("能力「{capability}」不可用({reason:?}):{detail}")]
    Unavailable {
        capability: Capability,
        reason: StatusReason,
        detail: String,
    },
}

/// 带超时调用后端时的错误。
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// 请求超过配置的超时仍未返回。该后端的能力已被标为不可用。
    #[error("后端 {backend} 请求超时(超过 {after:?})")]
    Timeout { backend: String, after: Duration },

    /// 后端返回了 gRPC 错误。只保留状态码,不保留后端返回的文字。
    #[error("后端 {backend} 返回 gRPC 错误 {code:?}")]
    Status { backend: String, code: tonic::Code },
}
