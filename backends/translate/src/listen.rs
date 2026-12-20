//! Listen address: `unix:/absolute/path` or `tcp:127.0.0.1:port` (loopback only), the same two forms as the other backends.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenAddr {
    /// Unix socket path: absolute, the parent directory exists, the path itself does not (a file that is there is never overwritten).
    Unix(PathBuf),
    Tcp(SocketAddr),
}

impl ListenAddr {
    /// Checks a Unix path before serving. A socket with nobody listening (left behind by a killed process) is removed; anything else that is in the way is an error.
    pub fn check_available(&self) -> Result<(), String> {
        let ListenAddr::Unix(path) = self else { return Ok(()) };
        let parent = path.parent().ok_or_else(|| "the unix listen path has no parent directory".to_string())?;
        if !parent.is_dir() {
            return Err(format!("the parent directory of the unix listen path does not exist: {}", parent.display()));
        }
        if is_stale_socket(path) {
            eprintln!("removing stale socket with no listener {}", path.display());
            std::fs::remove_file(path).map_err(|e| format!("failed to remove stale socket {}: {e}", path.display()))?;
        }
        if path.exists() {
            return Err(format!("the unix listen path already exists and will not be overwritten: {}", path.display()));
        }
        Ok(())
    }
}

fn is_stale_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let is_socket = std::fs::symlink_metadata(path).map(|m| m.file_type().is_socket()).unwrap_or(false);
    is_socket && matches!(std::os::unix::net::UnixStream::connect(path), Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused)
}

impl FromStr for ListenAddr {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if let Some(path) = text.strip_prefix("unix:") {
            if !path.starts_with('/') {
                return Err(format!("the unix listen path must be absolute (unix:/path), got: {text}"));
            }
            Ok(ListenAddr::Unix(PathBuf::from(path)))
        } else if let Some(socket) = text.strip_prefix("tcp:") {
            let addr: SocketAddr = socket.parse().map_err(|_| format!("invalid tcp address (need tcp:127.0.0.1:port): {text}"))?;
            if !addr.ip().is_loopback() {
                return Err(format!("tcp listen only allows loopback addresses, got {}", addr.ip()));
            }
            Ok(ListenAddr::Tcp(addr))
        } else {
            Err(format!("invalid listen address, only unix:/path or tcp:127.0.0.1:port is accepted, got: {text}"))
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_forms_parse_and_the_rest_do_not() {
        assert_eq!("unix:/run/x.sock".parse(), Ok(ListenAddr::Unix("/run/x.sock".into())));
        assert!(matches!("tcp:127.0.0.1:5000".parse::<ListenAddr>(), Ok(ListenAddr::Tcp(_))));
        for bad in ["", "/run/x.sock", "unix:x.sock", "tcp:0.0.0.0:5000", "tcp:host:5000", "http://127.0.0.1"] {
            assert!(bad.parse::<ListenAddr>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_file_in_the_way_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sock");
        std::fs::write(&path, b"x").unwrap();
        assert!(ListenAddr::Unix(path.clone()).check_available().is_err());
        assert!(path.exists());
    }
}
