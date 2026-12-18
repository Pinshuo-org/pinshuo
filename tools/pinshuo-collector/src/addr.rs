//! Address of the Gateway export service: `unix:/absolute/path` or `tcp:127.0.0.1:port` (the same form as the Gateway's `export_listen`).

use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

pub fn parse_endpoint(value: &str) -> Result<Endpoint, String> {
    if let Some(path) = value.strip_prefix("unix:") {
        if !path.starts_with('/') {
            return Err(format!("unix: must be followed by an absolute path, got {value:?}"));
        }
        return Ok(Endpoint::Unix(PathBuf::from(path)));
    }
    if let Some(address) = value.strip_prefix("tcp:") {
        let address: SocketAddr = address.parse().map_err(|_| format!("tcp: must be followed by IP:port, got {value:?}"))?;
        if !address.ip().is_loopback() {
            return Err("The export service has no authentication; only loopback addresses (127.0.0.1 or ::1) are allowed".to_string());
        }
        return Ok(Endpoint::Tcp(address));
    }
    Err(format!("address must be written as unix:/absolute/path or tcp:127.0.0.1:port, got {value:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_unix_and_loopback_tcp() {
        assert_eq!(parse_endpoint("unix:/run/pinshuo/export.sock"), Ok(Endpoint::Unix("/run/pinshuo/export.sock".into())));
        assert_eq!(parse_endpoint("tcp:127.0.0.1:7011"), Ok(Endpoint::Tcp("127.0.0.1:7011".parse().unwrap())));
    }

    #[test]
    fn rejects_relative_remote_and_unknown_forms() {
        assert!(parse_endpoint("unix:export.sock").is_err());
        assert!(parse_endpoint("tcp:10.0.0.5:7011").is_err());
        assert!(parse_endpoint("tcp:localhost").is_err());
        assert!(parse_endpoint("/run/pinshuo/export.sock").is_err());
    }
}
