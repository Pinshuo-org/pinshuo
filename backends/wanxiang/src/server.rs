//! Listen address, in-process start and shutdown. (The listen address syntax and validation match the fake backend.)
//!
//! Listen addresses accept only two forms: `unix:/absolute/path` and `tcp:127.0.0.1:port` (loopback addresses only).
//! Any other form is an immediate error; there is no fallback to another transport.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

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

use crate::engine::Engine;
use crate::error::WanxiangError;
use crate::service::Service;

/// Listen address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenAddr {
    /// Unix socket path. Must be absolute, its parent directory must exist, and the path itself must not exist.
    Unix(PathBuf),
    /// Loopback TCP address. When the port is 0 the system assigns one; the actual address is in [`WanxiangServer::addr`].
    Tcp(SocketAddr),
}

impl ListenAddr {
    /// Semantic checks: absolute path and parent directory, loopback address. Called before startup.
    pub fn validate(&self) -> Result<(), WanxiangError> {
        match self {
            ListenAddr::Unix(path) => validate_unix_path(path),
            ListenAddr::Tcp(addr) => {
                if addr.ip().is_loopback() {
                    Ok(())
                } else {
                    Err(WanxiangError::Config(format!(
                        "tcp listen only allows loopback addresses, got {}",
                        addr.ip()
                    )))
                }
            }
        }
    }
}

fn validate_unix_path(path: &Path) -> Result<(), WanxiangError> {
    if !path.is_absolute() {
        return Err(WanxiangError::Config(
            "unix listen path must be an absolute path (unix:/path)".to_string(),
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        WanxiangError::Config("unix listen path has no parent directory".to_string())
    })?;
    if !parent.is_dir() {
        return Err(WanxiangError::Config(format!(
            "parent directory of the unix listen path does not exist: {}",
            parent.display()
        )));
    }
    // A stale socket (no process listening) does not count as in use; it is removed at startup. A live listener and other files are never overwritten.
    if path.exists() && !is_stale_socket(path) {
        return Err(WanxiangError::Config(format!(
            "unix listen path already exists and will not be overwritten: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Stale socket: a socket file that cannot be connected to (no process listening). If the previous process was killed (OOM, kill -9), there was no chance to delete it.
/// If it can be connected to (a process is listening), it is not a socket, or it cannot be checked, this returns false, and the caller will not delete it.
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
                .map_err(|_| format!("invalid tcp address (needs tcp:127.0.0.1:port): {s}"))?;
            ListenAddr::Tcp(addr)
        } else {
            return Err(format!(
                "invalid listen address; only unix:/path or tcp:127.0.0.1:port is accepted, got: {s}"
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

/// A running Wanxiang backend. Dropping it shuts the service down; to confirm that shutdown has completed, call [`WanxiangServer::shutdown`].
pub struct WanxiangServer {
    addr: ListenAddr,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), tonic::transport::Error>>>,
}

impl WanxiangServer {
    /// The address actually listened on (when the port was 0, the real assigned port).
    pub fn addr(&self) -> &ListenAddr {
        &self.addr
    }

    /// Waits for the service to end (when the transport is interrupted). Keeps waiting while the service runs normally.
    pub async fn wait_closed(&mut self) -> Result<(), WanxiangError> {
        match self.task.take() {
            Some(task) => join(task).await,
            None => Ok(()),
        }
    }

    /// Requests shutdown and waits for it to finish. The Unix socket file is deleted before this returns.
    pub async fn shutdown(mut self) -> Result<(), WanxiangError> {
        if let Some(stop) = self.stop.take() {
            // It is normal for the send to fail if the receiver has already ended; ignore it.
            let _ = stop.send(());
        }
        match self.task.take() {
            Some(task) => join(task).await,
            None => Ok(()),
        }
    }
}

async fn join(task: JoinHandle<Result<(), tonic::transport::Error>>) -> Result<(), WanxiangError> {
    task.await
        .map_err(WanxiangError::Join)?
        .map_err(WanxiangError::Transport)
}

/// Starts the service on the current tokio runtime. Returns an error immediately if the address is invalid.
/// The engine may not be ready yet: health reports "starting", and becomes ready once the IME is attached.
pub async fn start(listen: ListenAddr, engine: Arc<Engine>) -> Result<WanxiangServer, WanxiangError> {
    listen.validate()?;

    let router = Server::builder().add_service(EngineServiceServer::new(Service::new(engine)));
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
                // Disable Nagle (TCP_NODELAY): tonic's serve_with_incoming does not set it for us. Without it, one reply's header, data and trailer are split into several
                // small segments; each later segment waits for the ACK of the previous one, and with the peer's delayed ACK, every key press in a long composition (hundreds of letters) gains tens of milliseconds.
                // The Gateway's own listener and its backend connections already do this (`gateway/src/frontend/transport.rs`, `gateway/src/backend.rs`).
                TcpListenerStream::new(listener).map(|accepted| {
                    accepted.and_then(|stream| {
                        stream.set_nodelay(true)?;
                        Ok(stream)
                    })
                }),
                stop_rx,
                None,
            ));
            (ListenAddr::Tcp(bound), task)
        }
    };
    Ok(WanxiangServer {
        addr,
        stop: Some(stop_tx),
        task: Some(task),
    })
}

/// Runs the service until a shutdown signal or a transport error. Deletes the socket file when it ends.
async fn serve<I, IO, IE>(
    router: Router,
    incoming: I,
    stop: oneshot::Receiver<()>,
    socket: Option<PathBuf>,
) -> Result<(), tonic::transport::Error>
where
    I: Stream<Item = Result<IO, IE>> + Send + 'static,
    IO: AsyncRead + AsyncWrite + Connected + Unpin + Send + 'static,
    IE: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let result = router
        .serve_with_incoming_shutdown(incoming, async {
            // Dropping the sender also counts as shutdown.
            let _ = stop.await;
        })
        .await;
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
