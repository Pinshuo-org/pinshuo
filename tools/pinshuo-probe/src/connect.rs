//! 连接后端:`unix:/绝对路径` 或 `tcp:主机:端口`(和 Gateway、假后端的地址写法一致)。

use std::path::PathBuf;
use std::str::FromStr;

use hyper_util::rt::TokioIo;
use tokio::net::{TcpStream, UnixStream};
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use crate::ProbeError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Unix(PathBuf),
    Tcp(String),
}

impl FromStr for Target {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(path) = s.strip_prefix("unix:") {
            if !path.starts_with('/') {
                return Err("unix: 后面要跟绝对路径".to_string());
            }
            Ok(Target::Unix(PathBuf::from(path)))
        } else if let Some(addr) = s.strip_prefix("tcp:") {
            match addr.rsplit_once(':') {
                Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => {
                    Ok(Target::Tcp(addr.to_string()))
                }
                _ => Err("tcp: 后面要跟 主机:端口".to_string()),
            }
        } else {
            Err("地址写成 unix:/绝对路径 或 tcp:主机:端口".to_string())
        }
    }
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Unix(path) => write!(f, "unix:{}", path.display()),
            Target::Tcp(addr) => write!(f, "tcp:{addr}"),
        }
    }
}

pub async fn connect(target: &Target) -> Result<Channel, ProbeError> {
    let result = match target {
        Target::Tcp(addr) => {
            // IPv6 的方括号写法已经在 addr 里;http:// 只是 tonic 要的占位。
            let uri = format!("http://{addr}");
            let addr = addr.clone();
            Endpoint::from_shared(uri)
                .map_err(|e| ProbeError::Connect(e.to_string()))?
                .connect_with_connector(service_fn(move |_: Uri| {
                    let addr = addr.clone();
                    async move {
                        let stream = TcpStream::connect(addr).await?;
                        stream.set_nodelay(true)?;
                        Ok::<_, std::io::Error>(TokioIo::new(stream))
                    }
                }))
                .await
        }
        Target::Unix(path) => {
            let path = path.clone();
            Endpoint::from_static("http://pinshuo.probe")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let path = path.clone();
                    async move { UnixStream::connect(path).await.map(TokioIo::new) }
                }))
                .await
        }
    };
    result.map_err(|e| ProbeError::Connect(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_both_address_forms() {
        assert_eq!("unix:/run/x.sock".parse(), Ok(Target::Unix("/run/x.sock".into())));
        assert_eq!("tcp:127.0.0.1:5000".parse(), Ok(Target::Tcp("127.0.0.1:5000".into())));
        for bad in ["", "127.0.0.1:5000", "unix:relative", "tcp:host", "tcp::80", "tcp:h:99999"] {
            assert!(bad.parse::<Target>().is_err(), "{bad}");
        }
    }
}
