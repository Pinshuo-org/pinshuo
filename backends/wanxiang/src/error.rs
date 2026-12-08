//! 启动和配置的错误。错误信息只说明原因,不含拼音或候选文字。

use std::fmt;

#[derive(Debug)]
pub enum WanxiangError {
    /// 取值无效或缺依赖(例如 Unix socket 的父目录不存在)。
    Config(String),
    Io(std::io::Error),
    Transport(tonic::transport::Error),
    Join(tokio::task::JoinError),
}

impl fmt::Display for WanxiangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WanxiangError::Config(msg) => write!(f, "配置无效: {msg}"),
            WanxiangError::Io(e) => write!(f, "I/O 错误: {e}"),
            WanxiangError::Transport(e) => write!(f, "传输错误: {e}"),
            WanxiangError::Join(e) => write!(f, "服务任务异常结束: {e}"),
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
