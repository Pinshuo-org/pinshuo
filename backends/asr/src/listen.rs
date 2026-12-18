//! Listen address. Only two forms are accepted: `unix:/absolute/path` and `tcp:127.0.0.1:port` (loopback addresses only).
//! Any other form is an error; there is no fallback to another transport.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// The service's listen address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenAddr {
    /// Unix socket path. Must be absolute; the parent directory must exist; the path itself must not exist (existing files are never overwritten).
    Unix(PathBuf),
    /// Loopback TCP address.
    Tcp(SocketAddr),
}

impl ListenAddr {
    /// Check the Unix socket path before running: absolute path, parent directory exists, path itself does not exist. TCP addresses need no check.
    pub fn check_available(&self) -> Result<(), String> {
        match self {
            ListenAddr::Unix(path) => check_unix_path(path),
            ListenAddr::Tcp(_) => Ok(()),
        }
    }
}

fn check_unix_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("unix listen path must be absolute (unix:/path)".to_string());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "unix listen path has no parent directory".to_string())?;
    if !parent.is_dir() {
        return Err(format!("parent directory of the unix listen path does not exist: {}", parent.display()));
    }
    // A leftover socket (last process was killed before it could delete it; nothing is listening) does not count as in use and is removed here; a live listener or any other file is never overwritten.
    if is_stale_socket(path) {
        eprintln!("removing stale socket with no listener {}", path.display());
        std::fs::remove_file(path).map_err(|e| format!("failed to remove stale socket {}: {e}", path.display()))?;
    }
    if path.exists() {
        return Err(format!("unix listen path already exists and will not be overwritten: {}", path.display()));
    }
    Ok(())
}

/// A stale socket: a socket file that cannot be connected to (nothing is listening). Returns false if it can be connected to, is not a socket, or cannot be inspected; the caller never deletes it then.
pub fn is_stale_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let is_socket = std::fs::symlink_metadata(path).map(|m| m.file_type().is_socket()).unwrap_or(false);
    is_socket
        && matches!(
            std::os::unix::net::UnixStream::connect(path),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused
        )
}

impl FromStr for ListenAddr {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let addr = if let Some(path) = text.strip_prefix("unix:") {
            ListenAddr::Unix(PathBuf::from(path))
        } else if let Some(socket) = text.strip_prefix("tcp:") {
            let addr: SocketAddr = socket
                .parse()
                .map_err(|_| format!("invalid tcp address (need tcp:127.0.0.1:port): {text}"))?;
            if !addr.ip().is_loopback() {
                return Err(format!("tcp listen only allows loopback addresses, got {}", addr.ip()));
            }
            ListenAddr::Tcp(addr)
        } else {
            return Err(format!(
                "invalid listen address, only unix:/path or tcp:127.0.0.1:port is accepted, got: {text}"
            ));
        };
        if let ListenAddr::Unix(path) = &addr {
            if !path.is_absolute() {
                return Err("unix listen path must be absolute (unix:/path)".to_string());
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

#[cfg(test)]
mod stale_socket_tests {
    use super::*;
    use std::os::unix::net::UnixListener as StdUnixListener;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pwl{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn a_leftover_socket_nobody_listens_on_is_cleared() {
        let path = temp_path("stale.sock");
        let _ = std::fs::remove_file(&path);
        drop(StdUnixListener::bind(&path).unwrap());
        assert!(check_unix_path(&path).is_ok());
        assert!(!path.exists());
    }

    #[test]
    fn a_live_listener_and_a_regular_file_are_never_overwritten() {
        let live = temp_path("live.sock");
        let _ = std::fs::remove_file(&live);
        let _listener = StdUnixListener::bind(&live).unwrap();
        assert!(check_unix_path(&live).is_err());
        assert!(live.exists());
        std::fs::remove_file(&live).unwrap();

        let plain = temp_path("plain.sock");
        std::fs::write(&plain, b"x").unwrap();
        assert!(check_unix_path(&plain).is_err());
        assert!(plain.exists());
        std::fs::remove_file(&plain).unwrap();
    }
}
