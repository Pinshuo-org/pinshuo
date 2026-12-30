//! Connects to the management service of the running Gateway (decision 0041).
//!
//! Address sources, first match wins: `--gateway`, the environment variable `PINSHUO_GATEWAY_ADDR` (the same one the frontend uses), `gateway-addr` in the config directory, `$PINSHUO_RUN_DIR/gateway.sock`,
//! `$XDG_RUNTIME_DIR/pinshuo/gateway.sock` (the default location used by `deploy/pinshuo.sh`). Syntax: `unix:/absolute/path`, or `ip:port` with `127.0.0.1` or a private IPv4 address (decision 0086).
//! Not finding an address, or failing to connect, is not an error: the caller falls back to the file.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hyper_util::rt::TokioIo;
use pinshuo_proto::admin::admin_service_client::AdminServiceClient;
use tokio::runtime::Runtime;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

/// Connect timeout: this is a local socket, so a successful connect is immediate; a failed connect must not hold up the command.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// Limit for one request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Unix(PathBuf),
    Tcp(String),
}

/// Parses `unix:/absolute/path`, `127.0.0.1:port` or a private IPv4 `address:port` (the same form as the frontend's `PINSHUO_GATEWAY_ADDR`).
pub fn parse(raw: &str) -> Result<Target, String> {
    let raw = raw.trim();
    if let Some(path) = raw.strip_prefix("unix:") {
        return if path.starts_with('/') {
            Ok(Target::Unix(PathBuf::from(path)))
        } else {
            Err(format!("{raw:?} is invalid: unix: must be followed by an absolute path"))
        };
    }
    match raw.parse::<SocketAddrV4>() {
        Ok(a) if a.port() != 0 && (*a.ip() == Ipv4Addr::LOCALHOST || a.ip().is_private()) => Ok(Target::Tcp(a.to_string())),
        _ => Err(format!(
            "{raw:?} is invalid: must be unix:/absolute/path, 127.0.0.1:port or a private IPv4 address:port"
        )),
    }
}

/// Finds the address by priority. A wrong `flag`, environment variable or `gateway-addr` file is an error (never silently ignored);
/// when there is no address at all, `Ok(None)`. The file is the one the macOS setup script writes into the config directory.
pub fn target(flag: Option<&str>, config_dir: Option<&Path>) -> Result<Option<Target>, String> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let file = || {
        let text = std::fs::read_to_string(config_dir?.join("gateway-addr")).ok()?;
        text.lines().next().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string)
    };
    if let Some(raw) = flag
        .map(str::to_string)
        .or_else(|| var("PINSHUO_GATEWAY_ADDR"))
        .or_else(file)
    {
        return parse(&raw).map(Some);
    }
    let sock = |dir: PathBuf| Some(Target::Unix(dir.join("gateway.sock")));
    if let Some(dir) = var("PINSHUO_RUN_DIR") {
        return Ok(sock(PathBuf::from(dir)));
    }
    Ok(var("XDG_RUNTIME_DIR").and_then(|dir| sock(PathBuf::from(dir).join("pinshuo"))))
}

/// A connected management service. It carries its own single-threaded runtime: the command line is synchronous, and each command sends only a few requests.
pub struct Remote {
    pub rt: Runtime,
    pub client: AdminServiceClient<Channel>,
}

impl Remote {
    /// Failure to connect (no Gateway, socket missing, timeout) is `None`.
    pub fn connect(target: &Target) -> Option<Remote> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let channel = rt.block_on(async {
            tokio::time::timeout(CONNECT_TIMEOUT, connect(target))
                .await
                .ok()?
                .ok()
        })?;
        Some(Remote {
            rt,
            client: AdminServiceClient::new(channel),
        })
    }
}

async fn connect(target: &Target) -> Result<Channel, tonic::transport::Error> {
    let endpoint = |uri: String| {
        Endpoint::from_shared(uri)
            .expect("the fixed address form is valid")
            .timeout(REQUEST_TIMEOUT)
    };
    match target {
        Target::Tcp(addr) => {
            let addr = addr.clone();
            endpoint(format!("http://{addr}"))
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
        Target::Unix(path) => {
            let path = path.clone();
            endpoint("http://pinshuo.gateway".into())
                .connect_with_connector(service_fn(move |_: Uri| {
                    let path = path.clone();
                    async move {
                        tokio::net::UnixStream::connect(path)
                            .await
                            .map(TokioIo::new)
                    }
                }))
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gateway_addr_file_is_read_from_the_config_directory() {
        let dir = std::env::temp_dir().join(format!("pinshuo-cli-addr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("gateway-addr"), "127.0.0.1:50151\n").unwrap();
        // The environment variable ranks above the file, so skip the check when the caller's shell sets it.
        if std::env::var_os("PINSHUO_GATEWAY_ADDR").is_none() {
            assert_eq!(target(None, Some(&dir)), Ok(Some(Target::Tcp("127.0.0.1:50151".into()))));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn addresses_are_written_like_the_frontends_do() {
        assert_eq!(
            parse("unix:/run/user/1000/pinshuo/gateway.sock"),
            Ok(Target::Unix("/run/user/1000/pinshuo/gateway.sock".into()))
        );
        assert_eq!(
            parse("127.0.0.1:50051"),
            Ok(Target::Tcp("127.0.0.1:50051".into()))
        );
        for bad in [
            "",
            "unix:relative.sock",
            "localhost:50051",
            "127.0.0.1:0",
            "127.0.0.1:x",
            "0.0.0.0:1",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
