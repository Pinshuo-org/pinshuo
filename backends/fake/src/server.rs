//! Listen addresses, in-process start and shutdown.
//!
//! A listen address accepts only two forms: `unix:/absolute/path` and `tcp:127.0.0.1:port` (loopback addresses only).
//! Other forms are rejected with an error and never fall back to another transport.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::engine::engine_service_server::EngineServiceServer;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::{TcpListenerStream, UnixListenerStream};
use tokio_stream::StreamExt;
use tokio_stream::Stream;
use tonic::transport::server::{Connected, Router};
use tonic::transport::Server;

use crate::config::FakeConfig;
use crate::engine::Engine;
use crate::error::FakeError;
use crate::service::Service;

/// Listen address of the fake backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenAddr {
    /// Unix socket path. Must be absolute, its parent directory must exist, and the path itself must not exist.
    Unix(PathBuf),
    /// Loopback TCP address. With port 0 the system assigns one; the actual address is in [`FakeServer::addr`].
    Tcp(SocketAddr),
}

impl ListenAddr {
    /// Semantic checks: absolute path and parent directory, loopback address. Called before starting.
    pub fn validate(&self) -> Result<(), FakeError> {
        match self {
            ListenAddr::Unix(path) => validate_unix_path(path),
            ListenAddr::Tcp(addr) => {
                if addr.ip().is_loopback() {
                    Ok(())
                } else {
                    Err(FakeError::Config(format!(
                        "tcp listener only accepts loopback addresses, got {}",
                        addr.ip()
                    )))
                }
            }
        }
    }
}

fn validate_unix_path(path: &Path) -> Result<(), FakeError> {
    if !path.is_absolute() {
        return Err(FakeError::Config(
            "unix listen path must be absolute (unix:/path)".to_string(),
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        FakeError::Config("unix listen path has no parent directory".to_string())
    })?;
    if !parent.is_dir() {
        return Err(FakeError::Config(format!(
            "parent directory of unix listen path does not exist: {}",
            parent.display()
        )));
    }
    // A leftover socket (no process listening) does not count as in use and is removed at startup; a live listener and other files are never overwritten.
    if path.exists() && !is_stale_socket(path) {
        return Err(FakeError::Config(format!(
            "unix listen path already exists and will not be overwritten: {}",
            path.display()
        )));
    }
    Ok(())
}

/// A leftover socket: a socket file that refuses connections (no process is listening). It was not removed when the previous run was killed (OOM, kill -9).
/// If a connection succeeds (a process is listening), the path is not a socket, or the file cannot be examined, this returns false and the caller does not delete it.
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

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let addr = if let Some(path) = s.strip_prefix("unix:") {
            ListenAddr::Unix(PathBuf::from(path))
        } else if let Some(sock) = s.strip_prefix("tcp:") {
            let addr: SocketAddr = sock
                .parse()
                .map_err(|_| format!("invalid tcp address (expected tcp:127.0.0.1:port): {s}"))?;
            ListenAddr::Tcp(addr)
        } else {
            return Err(format!(
                "invalid listen address; only unix:/path or tcp:127.0.0.1:port are accepted, got: {s}"
            ));
        };
        addr.validate().map_err(|e| e.to_string())?;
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

/// The running fake backend. Dropping it shuts the service down; to wait until shutdown has finished, call [`FakeServer::shutdown`].
pub struct FakeServer {
    engine: Arc<Engine>,
    addr: ListenAddr,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), tonic::transport::Error>>>,
}

impl FakeServer {
    /// Actual listen address (with port 0, the real assigned port).
    pub fn addr(&self) -> &ListenAddr {
        &self.addr
    }

    /// The most recently received vocabulary, and how many times SetVocabulary was called (including rejected calls; for tests).
    pub fn vocabulary(&self) -> (Vec<String>, u32) {
        self.engine.vocabulary()
    }

    /// Pinyin call statistics: how many keys were received, how many resets, and what the backend currently holds (for tests).
    pub fn pinyin_stats(&self) -> crate::engine::PinyinStats {
        self.engine.pinyin_stats()
    }

    /// Waits for the service to end, for example when a fault-injected disconnect time arrives. Waits indefinitely while the service runs normally.
    pub async fn wait_closed(&mut self) -> Result<(), FakeError> {
        match self.task.take() {
            Some(task) => join(task).await,
            None => Ok(()),
        }
    }

    /// Requests shutdown and waits for it to finish. The Unix socket file is deleted before this returns.
    pub async fn shutdown(mut self) -> Result<(), FakeError> {
        if let Some(stop) = self.stop.take() {
            // Ignoring the send failure is normal when the receiver has already finished.
            let _ = stop.send(());
        }
        match self.task.take() {
            Some(task) => join(task).await,
            None => Ok(()),
        }
    }
}

async fn join(task: JoinHandle<Result<(), tonic::transport::Error>>) -> Result<(), FakeError> {
    task.await.map_err(FakeError::Join)?.map_err(FakeError::Transport)
}

/// Starts the fake backend on the current tokio runtime. Returns an error right away if the config or address is invalid.
pub async fn start(listen: ListenAddr, config: FakeConfig) -> Result<FakeServer, FakeError> {
    config.validate()?;
    listen.validate()?;

    let engine = Arc::new(Engine::new(config.clone()));
    let router = Server::builder().add_service(EngineServiceServer::new(Service::new(
        engine.clone(),
        &config.faults,
    )));
    let disconnect_after = config.faults.disconnect_after;
    let (stop_tx, stop_rx) = oneshot::channel();

    let (addr, task) = match listen {
        ListenAddr::Unix(path) => {
            if is_stale_socket(&path) {
                eprintln!("removing stale socket with no listener {}", path.display());
                std::fs::remove_file(&path)?;
            }
            let listener = UnixListener::bind(&path)?;
            let task = tokio::spawn(serve(
                router,
                UnixListenerStream::new(listener),
                disconnect_after,
                stop_rx,
                Some(path.clone()),
            ));
            (ListenAddr::Unix(path), task)
        }
        ListenAddr::Tcp(addr) => {
            let listener = TcpListener::bind(addr).await?;
            let bound = listener.local_addr()?;
            let task = tokio::spawn(serve(
                router,
                // Disable Nagle (TCP_NODELAY): tonic's serve_with_incoming does not set it for us. Without it, one response's header, body and trailer go out as several small segments,
                // and each later segment waits for the ACK of the earlier one. With the peer's delayed ACK, every keypress in a long composition (hundreds of letters) gains tens of milliseconds.
                // The Gateway's own listener and its connections to the backend have always done this (`gateway/src/frontend/transport.rs`, `gateway/src/backend.rs`).
                TcpListenerStream::new(listener).map(|accepted| {
                    accepted.and_then(|stream| {
                        stream.set_nodelay(true)?;
                        Ok(stream)
                    })
                }),
                disconnect_after,
                stop_rx,
                None,
            ));
            (ListenAddr::Tcp(bound), task)
        }
    };
    Ok(FakeServer {
        engine,
        addr,
        stop: Some(stop_tx),
        task: Some(task),
    })
}

/// Runs the service until the shutdown signal, the disconnect time, or a transport error. Deletes the socket file when it ends.
async fn serve<I, IO, IE>(
    router: Router,
    incoming: I,
    disconnect_after: Option<Duration>,
    stop: oneshot::Receiver<()>,
    socket: Option<PathBuf>,
) -> Result<(), tonic::transport::Error>
where
    I: Stream<Item = Result<IO, IE>> + Send + 'static,
    IO: AsyncRead + AsyncWrite + Connected + Unpin + Send + 'static,
    IE: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let serving = router.serve_with_incoming_shutdown(incoming, async {
        // A dropped sender also counts as shutdown.
        let _ = stop.await;
    });
    let result = match disconnect_after {
        None => serving.await,
        Some(after) => tokio::select! {
            r = serving => r,
            // Disconnect: drop the service future, which closes the listener and all connections.
            _ = tokio::time::sleep(after) => Ok(()),
        },
    };
    if let Some(path) = socket {
        let _ = std::fs::remove_file(path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener as StdUnixListener;

    fn temp_path(name: &str) -> PathBuf {
        // Socket paths have a length limit (about 108 bytes), so put them in a short temporary directory.
        let dir = std::env::temp_dir().join(format!("pw{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn a_leftover_socket_nobody_listens_on_is_stale_and_passes_validation() {
        let path = temp_path("stale.sock");
        let _ = std::fs::remove_file(&path);
        drop(StdUnixListener::bind(&path).unwrap()); // drop the listener; the file remains
        assert!(path.exists());
        assert!(is_stale_socket(&path));
        assert!(validate_unix_path(&path).is_ok());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_socket_with_a_live_listener_is_never_overwritten() {
        let path = temp_path("live.sock");
        let _ = std::fs::remove_file(&path);
        let _listener = StdUnixListener::bind(&path).unwrap();
        assert!(!is_stale_socket(&path));
        assert!(validate_unix_path(&path).is_err());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_regular_file_is_never_overwritten() {
        let path = temp_path("plain.sock");
        std::fs::write(&path, b"x").unwrap();
        assert!(!is_stale_socket(&path));
        assert!(validate_unix_path(&path).is_err());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_missing_path_is_not_stale_and_passes_validation() {
        let path = temp_path("missing.sock");
        let _ = std::fs::remove_file(&path);
        assert!(!is_stale_socket(&path));
        assert!(validate_unix_path(&path).is_ok());
    }
}
