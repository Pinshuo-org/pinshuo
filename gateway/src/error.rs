//! Error types for the Gateway.

use std::time::Duration;

use crate::config::ConfigError;
use crate::status::{Capability, StatusReason};

/// Errors from starting the Gateway and getting backend handles.
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    /// Invalid configuration.
    #[error(transparent)]
    Config(#[from] ConfigError),

    /// Two or more backends declare the same capability. Reported at startup; if it appears at runtime, the capability is not routed and its state is conflict.
    #[error("capability '{capability}' conflict: backends {backends} all declare it. Each capability may be provided by only one backend; keep just one in the configuration")]
    Conflict {
        capability: Capability,
        backends: String,
    },

    /// The capability is currently unavailable; no backend handle can be obtained.
    #[error("capability '{capability}' unavailable ({reason:?}): {detail}")]
    Unavailable {
        capability: Capability,
        reason: StatusReason,
        detail: String,
    },
}

/// Errors from calling a backend with a timeout.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    /// The request did not return within the configured timeout. The backend's capability has been marked unavailable.
    #[error("backend {backend} request timed out (after {after:?})")]
    Timeout { backend: String, after: Duration },

    /// The backend returned a gRPC error. Only the status code is kept, not the text the backend returned.
    #[error("backend {backend} returned gRPC error {code:?}")]
    Status { backend: String, code: tonic::Code },
}
