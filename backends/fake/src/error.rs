//! 启动和配置的错误。错误信息只说明原因,不含识别文字。

use std::fmt;

#[derive(Debug)]
pub enum FakeError {
    /// 取值无效或缺依赖(例如 Unix socket 的父目录不存在)。
    Config(String),
    Io(std::io::Error),
    Transport(tonic::transport::Error),
    Join(tokio::task::JoinError),
}

impl fmt::Display for FakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FakeError::Config(msg) => write!(f, "配置无效: {msg}"),
            FakeError::Io(e) => write!(f, "I/O 错误: {e}"),
            FakeError::Transport(e) => write!(f, "传输错误: {e}"),
            FakeError::Join(e) => write!(f, "服务任务异常结束: {e}"),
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
