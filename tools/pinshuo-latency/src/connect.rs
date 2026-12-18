//! Connects to the Gateway: `unix:/absolute/path` (Unix only) or `tcp:host:port`. The address syntax matches the Gateway and the probe tool.
//! TCP connections set TCP_NODELAY, as the frontend does; otherwise the measurement would include Nagle delay.

use std::str::FromStr;

use hyper_util::rt::TokioIo;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    #[cfg(unix)]
    Unix(std::path::PathBuf),
    Tcp(String),
}

impl FromStr for Target {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Some(path) = s.strip_prefix("unix:") {
            #[cfg(unix)]
            {
                if !path.starts_with('/') {
                    return Err("unix: must be followed by an absolute path".to_string());
                }
                return Ok(Target::Unix(path.into()));
            }
            #[cfg(not(unix))]
            {
                let _ = path;
                return Err("unix: addresses are not supported on this platform".to_string());
            }
        }
        match s.strip_prefix("tcp:").and_then(|a| a.rsplit_once(':').map(|(h, p)| (a, h, p))) {
            Some((addr, host, port)) if !host.is_empty() && port.parse::<u16>().is_ok() => Ok(Target::Tcp(addr.to_string())),
            _ => Err("address must be written as unix:/absolute/path or tcp:host:port".to_string()),
        }
    }
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(unix)]
            Target::Unix(path) => write!(f, "unix:{}", path.display()),
            Target::Tcp(addr) => write!(f, "tcp:{addr}"),
        }
    }
}

pub async fn connect(target: &Target) -> Result<Channel, String> {
    let result = match target {
        Target::Tcp(addr) => {
            let addr = addr.clone();
            Endpoint::from_shared(format!("http://{addr}"))
                .map_err(|e| e.to_string())?
                .connect_with_connector(service_fn(move |_: Uri| {
                    let addr = addr.clone();
                    async move {
                        let stream = tokio::net::TcpStream::connect(addr).await?;
                        stream.set_nodelay(true)?;
                        Ok::<_, std::io::Error>(TokioIo::new(stream))
                    }
                }))
                .await
        }
        #[cfg(unix)]
        Target::Unix(path) => {
            let path = path.clone();
            Endpoint::from_static("http://pinshuo.latency")
                .connect_with_connector(service_fn(move |_: Uri| {
                    let path = path.clone();
                    async move { tokio::net::UnixStream::connect(path).await.map(TokioIo::new) }
                }))
                .await
        }
    };
    result.map_err(|e| e.to_string())
}
