//! Startup and configuration errors. Messages state only the cause and never contain recognized text.

use std::fmt;

#[derive(Debug)]
pub enum FakeError {
    /// Invalid value or missing dependency (for example, the parent directory of a Unix socket does not exist).
    Config(String),
    Io(std::io::Error),
    Transport(tonic::transport::Error),
    Join(tokio::task::JoinError),
}

impl fmt::Display for FakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FakeError::Config(msg) => write!(f, "invalid configuration: {msg}"),
            FakeError::Io(e) => write!(f, "I/O error: {e}"),
            FakeError::Transport(e) => write!(f, "transport error: {e}"),
            FakeError::Join(e) => write!(f, "service task ended abnormally: {e}"),
        }
    }
}

impl std::error::Error for FakeError {}

impl From<std::io::Error> for FakeError {
    fn from(e: std::io::Error) -> Self {
        FakeError::Io(e)
    }
}

impl From<tonic::transport::Error> for FakeError {
    fn from(e: tonic::transport::Error) -> Self {
        FakeError::Transport(e)
    }
}
