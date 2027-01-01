//! Frontend transport layer: binds the listen address (loopback TCP or Unix socket), accepts connections, and tags each connection with a connection number.
//!
//! - The connection number (`ConnId`) is put into each request's extensions via tonic's `Connected` mechanism; OpenSession uses it to record which connection a session belongs to.
//! - When a connection closes (`TrackedIo` is dropped), all sessions opened on it are released (`session::connection_closed`).
//! - The Unix socket file's permissions are set to 0600 so only this user can connect. A leftover socket with no listener (a process that was killed
//!   before deleting it) is removed and bound again; a socket somebody listens on, or any other file, is never overwritten.
//! - Shutting down the service: first release all sessions (pinyin compositions are reset on the backend), then stop accepting connections;
//!   there is a grace period for in-flight requests, after which they are aborted. The socket file is deleted at shutdown.

use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::{Gateway, ListenAddress};
use pinshuo_proto::admin::admin_service_server::AdminServiceServer;
use pinshuo_proto::client::client_service_server::ClientServiceServer;
use pinshuo_proto::ingest::export_service_server::ExportServiceServer;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::{TcpListenerStream, UnixListenerStream};
use tokio_stream::{Stream, StreamExt};
use tonic::transport::server::Connected;

use super::admin::AdminServiceImpl;
use super::error::FrontendError;
use super::export_service::ExportServiceImpl;
use crate::export::ExportBuffer;
use super::service::ClientServiceImpl;
use super::session::{self, ConnId, Core};

/// Time allowed at shutdown for in-flight requests and connections to finish. After it, the service task is aborted.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// A bound frontend listener. Binding is separate from serving, so a startup failure can be reported before the Gateway starts.
pub struct FrontendListener {
    listener: Listener,
    /// Listener for the decision-event export service (decision 0049): its own address, present only when `export_listen` is configured.
    export: Option<Listener>,
}

enum Listener {
    Unix {
        listener: UnixListener,
        path: PathBuf,
    },
    Tcp {
        listener: TcpListener,
        address: SocketAddr,
    },
}

impl FrontendListener {
    /// Binds per the config. If the address is in use, the path already exists, or the parent directory is missing, returns an error directly, without picking another address.
    /// The only existing file it deletes is a Unix socket nobody is listening on.
    pub async fn bind(address: &ListenAddress) -> Result<Self, FrontendError> {
        Ok(Self {
            listener: bind_listener(address).await?,
            export: None,
        })
    }

    /// Binds the export service's listener (decision 0049). Same rules as [`FrontendListener::bind`]: in use, path already exists, or parent directory missing all return an error directly.
    /// On failure, the frontend socket file already bound is removed, so no entry without a service is left behind. The export service is started by [`FrontendListener::serve`]
    /// only when the Gateway config has `export_listen` (the export buffer exists).
    pub async fn with_export(mut self, address: &ListenAddress) -> Result<Self, FrontendError> {
        match bind_listener(address).await {
            Ok(listener) => {
                self.export = Some(listener);
                Ok(self)
            }
            Err(err) => {
                if let Some(path) = self.socket_path() {
                    let _ = std::fs::remove_file(path);
                }
                Err(err)
            }
        }
    }

    /// For TCP, returns the actual bound address (when the port is 0, the system-assigned port is obtained). Unix socket returns None.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        match &self.listener {
            Listener::Tcp { address, .. } => Some(*address),
            Listener::Unix { .. } => None,
        }
    }

    /// The Unix socket path. TCP returns None.
    pub fn socket_path(&self) -> Option<&Path> {
        match &self.listener {
            Listener::Unix { path, .. } => Some(path),
            Listener::Tcp { .. } => None,
        }
    }

    /// The export service's TCP address; None when the export service is not bound or is a Unix socket.
    pub fn export_local_addr(&self) -> Option<SocketAddr> {
        match &self.export {
            Some(Listener::Tcp { address, .. }) => Some(*address),
            _ => None,
        }
    }

    /// The export service's Unix socket path; None when the export service is not bound or is TCP.
    pub fn export_socket_path(&self) -> Option<&Path> {
        match &self.export {
            Some(Listener::Unix { path, .. }) => Some(path),
            _ => None,
        }
    }

    /// Starts serving. Ownership of the Gateway passes to the service; on shutdown, [`FrontendServer::shutdown`] releases the sessions.
    pub fn serve(self, gateway: Arc<Gateway>) -> FrontendServer {
        self.serve_with(gateway, None)
    }

    /// Like [`FrontendListener::serve`], with a slow step that runs on every final voice text before it is pushed (decision 0066). It runs off the session lock; see `VoiceFinalizer`.
    pub fn serve_with(self, gateway: Arc<Gateway>, finalizer: Option<Arc<dyn super::VoiceFinalizer>>) -> FrontendServer {
        let core = Core::with_finalizer(gateway, finalizer);
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        // The management service (decision 0041) and the client service are mounted on the same listener, so connection permissions are the same for both.
        let service = Services {
            client: ClientServiceServer::new(ClientServiceImpl::new(core.clone())),
            admin: AdminServiceServer::new(AdminServiceImpl::new(core.lexicon.clone(), core.gateway.clone())),
        };
        let socket_path = self.socket_path().map(Path::to_path_buf);
        let local_addr = self.local_addr();
        let export_socket_path = self.export_socket_path().map(Path::to_path_buf);
        let export_local_addr = self.export_local_addr();
        // Export service (decision 0049): started only when an address is configured and the buffer exists. If the address is bound but the buffer is absent (no export_listen), it is not served,
        // and the listener is closed; the socket file is still removed by FrontendServer.
        let export = match (self.export, core.export.clone()) {
            (Some(listener), Some(buffer)) => Some(spawn_export(listener, buffer)),
            _ => None,
        };

        let task = match self.listener {
            Listener::Unix { listener, .. } => {
                let incoming = tracked(UnixListenerStream::new(listener), core.clone());
                spawn_server(service, incoming, shutdown_rx)
            }
            Listener::Tcp { listener, .. } => {
                // Turn off Nagle (TCP_NODELAY): tonic's serve_with_incoming does not set it for us. Without it, a reply's header, data and trailer
                // go out in several small segments; the later one waits for the ACK of the earlier, and with the peer's delayed ACK that adds about 40 ms per keystroke.
                let incoming = tracked(
                    TcpListenerStream::new(listener).map(|accepted| {
                        accepted.and_then(|stream| {
                            stream.set_nodelay(true)?;
                            Ok(stream)
                        })
                    }),
                    core.clone(),
                );
                spawn_server(service, incoming, shutdown_rx)
            }
        };

        FrontendServer {
            core,
            shutdown: Some(shutdown_tx),
            task: Some(task),
            socket_path,
            local_addr,
            export,
            export_socket_path,
            export_local_addr,
        }
    }
}

async fn bind_listener(address: &ListenAddress) -> Result<Listener, FrontendError> {
    match address {
        ListenAddress::Unix(path) => bind_unix(path).await,
        ListenAddress::Tcp(addr) => bind_tcp(*addr).await,
    }
}

async fn bind_unix(path: &Path) -> Result<Listener, FrontendError> {
    // The socket directory outlives a reboot when it is a bind mount, so a socket left by a killed process would otherwise stop every later start.
    if is_stale_socket(path) {
        eprintln!("removing stale socket with no listener {}", path.display());
        std::fs::remove_file(path).map_err(|source| FrontendError::Bind {
            address: path.display().to_string(),
            source,
        })?;
    }
    // symlink_metadata also finds dangling symbolic links; they likewise count as "already exists".
    if std::fs::symlink_metadata(path).is_ok() {
        return Err(FrontendError::SocketPathExists {
            path: path.to_path_buf(),
        });
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(FrontendError::SocketParentMissing {
                path: path.to_path_buf(),
            });
        }
    }
    let listener = UnixListener::bind(path).map_err(|source| FrontendError::Bind {
        address: path.display().to_string(),
        source,
    })?;
    // Only this user can connect. If it fails, the just-created socket is removed, so no file with unknown permissions is left behind.
    if let Err(source) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_file(path);
        return Err(FrontendError::Bind {
            address: path.display().to_string(),
            source,
        });
    }
    Ok(Listener::Unix {
        listener,
        path: path.to_path_buf(),
    })
}

/// A socket file that refuses connections. False when somebody listens on it, when it is not a socket (a symbolic link included), or when it cannot be inspected.
fn is_stale_socket(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
        && matches!(
            std::os::unix::net::UnixStream::connect(path),
            Err(err) if err.kind() == io::ErrorKind::ConnectionRefused
        )
}

async fn bind_tcp(addr: SocketAddr) -> Result<Listener, FrontendError> {
    let listener = TcpListener::bind(addr).await.map_err(|source| {
        if source.kind() == io::ErrorKind::AddrInUse {
            FrontendError::AddressInUse {
                address: addr.to_string(),
            }
        } else {
            FrontendError::Bind {
                address: addr.to_string(),
                source,
            }
        }
    })?;
    let address = listener
        .local_addr()
        .map_err(|source| FrontendError::Bind {
            address: addr.to_string(),
            source,
        })?;
    Ok(Listener::Tcp { listener, address })
}

/// A running frontend service.
pub struct FrontendServer {
    core: Arc<Core>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), tonic::transport::Error>>>,
    socket_path: Option<PathBuf>,
    local_addr: Option<SocketAddr>,
    /// Shutdown signal and task for the export service (decision 0049).
    export: Option<(oneshot::Sender<()>, JoinHandle<Result<(), tonic::transport::Error>>)>,
    export_socket_path: Option<PathBuf>,
    export_local_addr: Option<SocketAddr>,
}

impl FrontendServer {
    /// For TCP, returns the actual address. Unix socket returns None.
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.local_addr
    }

    /// The Unix socket path. TCP returns None.
    pub fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    /// The export service's TCP address; None when export is off or it is a Unix socket.
    pub fn export_local_addr(&self) -> Option<SocketAddr> {
        self.export_local_addr
    }

    /// The export service's Unix socket path; None when export is off or it is TCP.
    pub fn export_socket_path(&self) -> Option<&Path> {
        self.export_socket_path.as_deref()
    }

    /// The Gateway the service uses.
    pub fn gateway(&self) -> &Arc<Gateway> {
        &self.core.gateway
    }

    /// Shuts down the service: releases all sessions, stops accepting connections, waits for in-flight requests (with a grace period), and deletes the socket file.
    pub async fn shutdown(mut self) -> Result<(), FrontendError> {
        self.core.begin_close();
        for session in self.core.take_all() {
            session::release(&self.core, &session).await;
        }
        // Personal lexicon (decision 0037): before exiting, write out changes not yet flushed to disk. Writing the file does not occupy a runtime thread; a failure is only status and does not block shutdown.
        if let Some(lexicon) = self.core.lexicon.clone() {
            let _ = tokio::task::spawn_blocking(move || lexicon.flush()).await;
        }
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some((tx, mut task)) = self.export.take() {
            let _ = tx.send(());
            if tokio::time::timeout(SHUTDOWN_GRACE, &mut task).await.is_err() {
                task.abort();
            }
        }
        let mut result = Ok(());
        if let Some(mut task) = self.task.take() {
            match tokio::time::timeout(SHUTDOWN_GRACE, &mut task).await {
                Ok(joined) => {
                    result = match joined? {
                        Ok(()) => Ok(()),
                        Err(err) => Err(FrontendError::Serve(err)),
                    };
                }
                // Within the grace period, in-flight connections have not finished (e.g. an event stream is still open), so abort the service task.
                Err(_) => task.abort(),
            }
        }
        self.remove_socket();
        result
    }

    fn remove_socket(&self) {
        for path in self.socket_path.iter().chain(self.export_socket_path.iter()) {
            // Ignore if the file is already gone (e.g. deleted externally); the socket is only a temporary file this process created.
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for FrontendServer {
    /// Dropped without calling shutdown: stops the service and deletes the socket file. Sessions are released by the connection-drop path.
    fn drop(&mut self) {
        self.core.begin_close();
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        if let Some((tx, task)) = self.export.take() {
            let _ = tx.send(());
            task.abort();
        }
        self.remove_socket();
    }
}

/// Runs the export service in the background (decision 0049). It belongs to no session; its connections use plain streams and do not record a connection number.
fn spawn_export(
    listener: Listener,
    buffer: Arc<ExportBuffer>,
) -> (oneshot::Sender<()>, JoinHandle<Result<(), tonic::transport::Error>>) {
    let (tx, rx) = oneshot::channel::<()>();
    let service = ExportServiceServer::new(ExportServiceImpl::new(buffer));
    let shutdown = async move {
        let _ = rx.await;
    };
    let task = match listener {
        Listener::Unix { listener, .. } => tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(UnixListenerStream::new(listener), shutdown),
        ),
        Listener::Tcp { listener, .. } => tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(
                    TcpListenerStream::new(listener).map(|accepted| {
                        accepted.and_then(|stream| {
                            stream.set_nodelay(true)?;
                            Ok(stream)
                        })
                    }),
                    shutdown,
                ),
        ),
    };
    (tx, task)
}

/// The two services mounted on one listener.
struct Services {
    client: ClientServiceServer<ClientServiceImpl>,
    admin: AdminServiceServer<AdminServiceImpl>,
}

/// Runs the tonic services in the background until `shutdown` is triggered.
fn spawn_server<T, I>(
    service: Services,
    incoming: I,
    shutdown: oneshot::Receiver<()>,
) -> JoinHandle<Result<(), tonic::transport::Error>>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    I: Stream<Item = io::Result<TrackedIo<T>>> + Send + 'static,
{
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(service.client)
            .add_service(service.admin)
            .serve_with_incoming_shutdown(incoming, async {
                let _ = shutdown.await;
            })
            .await
    })
}

/// Wraps each accepted connection in `TrackedIo`, giving each connection a new connection number.
fn tracked<S, T>(incoming: S, core: Arc<Core>) -> impl Stream<Item = io::Result<TrackedIo<T>>>
where
    S: Stream<Item = io::Result<T>>,
    T: AsyncRead + AsyncWrite + Unpin,
{
    incoming.map(move |accepted| {
        accepted.map(|stream| TrackedIo {
            inner: stream,
            conn: core.next_connection(),
            core: core.clone(),
        })
    })
}

/// Wraps one connection: records its connection number, and releases the sessions it opened when the connection is dropped.
pub(crate) struct TrackedIo<T> {
    inner: T,
    conn: ConnId,
    core: Arc<Core>,
}

impl<T> Drop for TrackedIo<T> {
    fn drop(&mut self) {
        session::connection_closed(&self.core, self.conn);
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for TrackedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TrackedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl<T> Connected for TrackedIo<T> {
    type ConnectInfo = ConnId;

    fn connect_info(&self) -> ConnId {
        self.conn
    }
}
