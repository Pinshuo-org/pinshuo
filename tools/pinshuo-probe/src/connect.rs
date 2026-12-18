//! Connects to a backend: `unix:/absolute/path` or `tcp:host:port` (the same syntax as the Gateway and the fake backend).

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
                return Err("unix: must be followed by an absolute path".to_string());
            }
            Ok(Target::Unix(PathBuf::from(path)))
        } else if let Some(addr) = s.strip_prefix("tcp:") {
            match addr.rsplit_once(':') {
                Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => {
                    Ok(Target::Tcp(addr.to_string()))
                }
                _ => Err("tcp: must be followed by host:port".to_string()),
            }
        } else {
            Err("address must be written as unix:/absolute/path or tcp:host:port".to_string())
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
            // The IPv6 bracket form is already handled in addr; http:// is only a placeholder that tonic requires.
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
