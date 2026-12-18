//! Gateway 导出服务的地址:`unix:/绝对路径` 或 `tcp:127.0.0.1:端口`(与 Gateway 的 `export_listen` 同一写法)。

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
            return Err(format!("unix: 后面要跟绝对路径,收到 {value:?}"));
        }
        return Ok(Endpoint::Unix(PathBuf::from(path)));
    }
    if let Some(address) = value.strip_prefix("tcp:") {
        let address: SocketAddr = address.parse().map_err(|_| format!("tcp: 后面要跟 IP:端口,收到 {value:?}"))?;
        if !address.ip().is_loopback() {
            return Err("导出服务没有认证,只能连回环地址(127.0.0.1 或 ::1)".to_string());
        }
        return Ok(Endpoint::Tcp(address));
    }
    Err(format!("地址要写成 unix:/绝对路径 或 tcp:127.0.0.1:端口,收到 {value:?}"))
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
