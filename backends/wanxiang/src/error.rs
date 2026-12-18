//! Startup and configuration errors. Error messages state only the cause, and contain no pinyin or candidate text.

use std::fmt;

#[derive(Debug)]
pub enum WanxiangError {
    /// Invalid value or missing dependency (for example, the parent directory of a Unix socket does not exist).
    Config(String),
    Io(std::io::Error),
    Transport(tonic::transport::Error),
    Join(tokio::task::JoinError),
}

impl fmt::Display for WanxiangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WanxiangError::Config(msg) => write!(f, "invalid configuration: {msg}"),
            WanxiangError::Io(e) => write!(f, "I/O error: {e}"),
            WanxiangError::Transport(e) => write!(f, "transport error: {e}"),
            WanxiangError::Join(e) => write!(f, "service task ended abnormally: {e}"),
        }
    }
}

impl std::error::Error for WanxiangError {}

impl From<std::io::Error> for WanxiangError {
    fn from(e: std::io::Error) -> Self {
        WanxiangError::Io(e)
    }
}

impl From<tonic::transport::Error> for WanxiangError {
    fn from(e: tonic::transport::Error) -> Self {
        WanxiangError::Transport(e)
    }
}
