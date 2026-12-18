//! 前端传输层:绑定监听地址(回环 TCP 或 Unix socket),接受连接,把每条连接标上连接编号。
//!
//! - 连接编号(`ConnId`)通过 tonic 的 `Connected` 机制放进每个请求的扩展里,OpenSession 用它记下会话属于哪条连接。
//! - 连接关闭(`TrackedIo` 被丢弃)时,该连接上打开的全部会话随之释放(`session::connection_closed`)。
//! - Unix socket 文件的权限设为 0600,只有本用户可以连接;路径已存在时不覆盖。
//! - 关闭服务:先释放全部会话(拼音组合在后端 reset),再停止接受连接;
//!   有宽限期等待在途请求,超时后中止。socket 文件在关闭时删除。

use std::io;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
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

/// 关闭时等待在途请求和连接结束的时间。超过后中止服务任务。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

/// 已绑定的前端监听。绑定与服务分开,使启动失败可以在 Gateway 启动之前报告。
pub struct FrontendListener {
    listener: Listener,
    /// 决策事件导出服务(决策 0049)的监听,单独一个地址,只在配置了 `export_listen` 时有。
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
    /// 按配置绑定。地址被占用、路径已存在、父目录缺失时直接返回错误,不换地址、不删除已有文件。
    pub async fn bind(address: &ListenAddress) -> Result<Self, FrontendError> {
        Ok(Self {
            listener: bind_listener(address).await?,
            export: None,
        })
    }

    /// 再绑定导出服务的监听(决策 0049)。规则同 [`FrontendListener::bind`]:被占用、路径已存在、父目录缺失都直接返回错误。
    /// 失败时撤销已绑定的前端 socket 文件,不留下没有服务的入口。只有 Gateway 配置里有 `export_listen`
    /// (导出缓冲存在)时,[`FrontendListener::serve`] 才会启动这个服务。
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

    /// TCP 时返回实际绑定的地址(端口为 0 时可得到系统分配的端口)。Unix socket 返回 None。
    pub fn local_addr(&self) -> Option<SocketAddr> {
        match &self.listener {
            Listener::Tcp { address, .. } => Some(*address),
            Listener::Unix { .. } => None,
        }
    }

    /// Unix socket 的路径。TCP 返回 None。
    pub fn socket_path(&self) -> Option<&Path> {
        match &self.listener {
            Listener::Unix { path, .. } => Some(path),
            Listener::Tcp { .. } => None,
        }
    }

    /// 导出服务的 TCP 地址;没绑定导出服务或它是 Unix socket 时返回 None。
    pub fn export_local_addr(&self) -> Option<SocketAddr> {
        match &self.export {
            Some(Listener::Tcp { address, .. }) => Some(*address),
            _ => None,
        }
    }

    /// 导出服务的 Unix socket 路径;没绑定导出服务或它是 TCP 时返回 None。
    pub fn export_socket_path(&self) -> Option<&Path> {
        match &self.export {
            Some(Listener::Unix { path, .. }) => Some(path),
            _ => None,
        }
    }

    /// 开始服务。Gateway 的所有权交给服务;关闭服务时由 [`FrontendServer::shutdown`] 释放会话。
    pub fn serve(self, gateway: Arc<Gateway>) -> FrontendServer {
        let core = Core::new(gateway);
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        // 管理服务(决策 0041)和客户端服务挂在同一个监听上,连接的权限也一样。
        let service = Services {
            client: ClientServiceServer::new(ClientServiceImpl::new(core.clone())),
            admin: AdminServiceServer::new(AdminServiceImpl::new(core.lexicon.clone(), core.gateway.clone())),
        };
        let socket_path = self.socket_path().map(Path::to_path_buf);
        let local_addr = self.local_addr();
        let export_socket_path = self.export_socket_path().map(Path::to_path_buf);
        let export_local_addr = self.export_local_addr();
        // 导出服务(决策 0049):配置了地址、缓冲也存在才启动。地址绑了但缓冲不在(没写 export_listen)时不服务,
        // 监听随之关闭;socket 文件仍由 FrontendServer 删除。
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
                // 关闭 Nagle(TCP_NODELAY):tonic 的 serve_with_incoming 不替我们设。不关的话,一个应答的头、数据、尾
                // 分成几个小段发出,后一段要等前一段的 ACK,碰上对端的延迟确认就多出约 40 毫秒,每个按键都如此。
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
    // symlink_metadata 也能发现悬空的符号链接,它们同样算作"已存在"。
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
    // 只有本用户可以连接。失败时撤销刚建的 socket,不留下权限不明的文件。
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

/// 运行中的前端服务。
pub struct FrontendServer {
    core: Arc<Core>,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), tonic::transport::Error>>>,
    socket_path: Option<PathBuf>,
    local_addr: Option<SocketAddr>,
    /// 导出服务(决策 0049)的关闭信号和任务。
    export: Option<(oneshot::Sender<()>, JoinHandle<Result<(), tonic::transport::Error>>)>,
    export_socket_path: Option<PathBuf>,
    export_local_addr: Option<SocketAddr>,
}

impl FrontendServer {
    /// TCP 时返回实际地址。Unix socket 返回 None。
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.local_addr
    }

    /// Unix socket 的路径。TCP 返回 None。
    pub fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    /// 导出服务的 TCP 地址;没开导出或它是 Unix socket 时返回 None。
    pub fn export_local_addr(&self) -> Option<SocketAddr> {
        self.export_local_addr
    }

    /// 导出服务的 Unix socket 路径;没开导出或它是 TCP 时返回 None。
    pub fn export_socket_path(&self) -> Option<&Path> {
        self.export_socket_path.as_deref()
    }

    /// 服务所用的 Gateway。
    pub fn gateway(&self) -> &Arc<Gateway> {
        &self.core.gateway
    }

    /// 关闭服务:释放全部会话,停止接受连接,等待在途请求(有宽限期),删除 socket 文件。
    pub async fn shutdown(mut self) -> Result<(), FrontendError> {
        self.core.begin_close();
        for session in self.core.take_all() {
            session::release(&self.core, &session).await;
        }
        // 个人词库(决策 0037):退出前把还没落盘的改动写掉。写文件不占运行时线程;失败只是状态,不挡关闭。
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
                // 宽限期内在途连接没有结束(例如事件流还开着),中止服务任务。
                Err(_) => task.abort(),
            }
        }
        self.remove_socket();
        result
    }

    fn remove_socket(&self) {
        for path in self.socket_path.iter().chain(self.export_socket_path.iter()) {
            // 文件已不存在(例如被外部删除)时忽略;socket 只是本进程创建的临时文件。
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for FrontendServer {
    /// 没有调用 shutdown 就丢弃时:停止服务并删除 socket 文件。会话由连接断开路径释放。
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

/// 在后台运行导出服务(决策 0049)。它不属于任何会话,连接用普通的流,不记连接编号。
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

/// 一个监听上挂的两个服务。
struct Services {
    client: ClientServiceServer<ClientServiceImpl>,
    admin: AdminServiceServer<AdminServiceImpl>,
}

/// 在后台运行 tonic 服务,直到 `shutdown` 被触发。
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

/// 把接受到的连接包成 `TrackedIo`,每条连接分到一个新的连接编号。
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

/// 包装一条连接:记下连接编号,连接被丢弃时释放它打开的会话。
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
