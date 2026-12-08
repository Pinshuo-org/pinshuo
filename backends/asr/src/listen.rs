//! 监听地址。只接受两种写法:`unix:/绝对路径` 与 `tcp:127.0.0.1:端口`(只允许回环地址)。
//! 其他写法直接报错,不回退到别的传输。

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// 服务的监听地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenAddr {
    /// Unix socket 路径。必须是绝对路径,父目录必须存在,路径本身必须不存在(不覆盖已有文件)。
    Unix(PathBuf),
    /// 回环 TCP 地址。
    Tcp(SocketAddr),
}

impl ListenAddr {
    /// 运行前检查 Unix socket 路径:绝对路径、父目录存在、路径本身不存在。TCP 地址不需要检查。
    pub fn check_available(&self) -> Result<(), String> {
        match self {
            ListenAddr::Unix(path) => check_unix_path(path),
            ListenAddr::Tcp(_) => Ok(()),
        }
    }
}

fn check_unix_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("unix 监听路径必须是绝对路径(unix:/路径)".to_string());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "unix 监听路径没有父目录".to_string())?;
    if !parent.is_dir() {
        return Err(format!("unix 监听路径的父目录不存在: {}", parent.display()));
    }
    if path.exists() {
        return Err(format!("unix 监听路径已存在,不会覆盖: {}", path.display()));
    }
    Ok(())
}

impl FromStr for ListenAddr {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let addr = if let Some(path) = text.strip_prefix("unix:") {
            ListenAddr::Unix(PathBuf::from(path))
        } else if let Some(socket) = text.strip_prefix("tcp:") {
            let addr: SocketAddr = socket
                .parse()
                .map_err(|_| format!("tcp 地址无效(需要 tcp:127.0.0.1:端口): {text}"))?;
            if !addr.ip().is_loopback() {
                return Err(format!("tcp 监听只允许回环地址,收到 {}", addr.ip()));
            }
            ListenAddr::Tcp(addr)
        } else {
            return Err(format!(
                "监听地址无效,只接受 unix:/路径 或 tcp:127.0.0.1:端口,收到: {text}"
            ));
        };
        if let ListenAddr::Unix(path) = &addr {
            if !path.is_absolute() {
                return Err("unix 监听路径必须是绝对路径(unix:/路径)".to_string());
            }
        }
        Ok(addr)
    }
}

impl fmt::Display for ListenAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ListenAddr::Unix(path) => write!(f, "unix:{}", path.display()),
            ListenAddr::Tcp(addr) => write!(f, "tcp:{addr}"),
        }
    }
}
