//! 监听地址、进程内启动和关闭。
//!
//! 监听地址只接受两种写法:`unix:/绝对路径` 与 `tcp:127.0.0.1:端口`(只允许回环地址)。
//! 其他写法直接报错,不回退到别的传输。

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

/// 假后端的监听地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenAddr {
    /// Unix socket 路径,必须是绝对路径,父目录必须存在,路径本身必须不存在。
    Unix(PathBuf),
    /// 回环 TCP 地址。端口为 0 时由系统分配,实际地址见 [`FakeServer::addr`]。
    Tcp(SocketAddr),
}

impl ListenAddr {
    /// 语义检查:绝对路径与父目录、回环地址。启动前调用。
    pub fn validate(&self) -> Result<(), FakeError> {
        match self {
            ListenAddr::Unix(path) => validate_unix_path(path),
            ListenAddr::Tcp(addr) => {
                if addr.ip().is_loopback() {
                    Ok(())
                } else {
                    Err(FakeError::Config(format!(
                        "tcp 监听只允许回环地址,收到 {}",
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
            "unix 监听路径必须是绝对路径(unix:/路径)".to_string(),
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        FakeError::Config("unix 监听路径没有父目录".to_string())
    })?;
    if !parent.is_dir() {
        return Err(FakeError::Config(format!(
            "unix 监听路径的父目录不存在: {}",
            parent.display()
        )));
    }
    if path.exists() {
        return Err(FakeError::Config(format!(
            "unix 监听路径已存在,不会覆盖: {}",
            path.display()
        )));
    }
    Ok(())
}

impl FromStr for ListenAddr {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let addr = if let Some(path) = s.strip_prefix("unix:") {
            ListenAddr::Unix(PathBuf::from(path))
        } else if let Some(sock) = s.strip_prefix("tcp:") {
            let addr: SocketAddr = sock
                .parse()
                .map_err(|_| format!("tcp 地址无效(需要 tcp:127.0.0.1:端口): {s}"))?;
            ListenAddr::Tcp(addr)
        } else {
            return Err(format!(
                "监听地址无效,只接受 unix:/路径 或 tcp:127.0.0.1:端口,收到: {s}"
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

/// 正在运行的假后端。丢弃它会关闭服务;需要确认关闭完成时调用 [`FakeServer::shutdown`]。
pub struct FakeServer {
    engine: Arc<Engine>,
    addr: ListenAddr,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), tonic::transport::Error>>>,
}

impl FakeServer {
    /// 实际监听的地址(端口 0 时已分配为真实端口)。
    pub fn addr(&self) -> &ListenAddr {
        &self.addr
    }

    /// 最近一次收到的词表和 SetVocabulary 被调用的次数(包括被拒绝的,测试用)。
    pub fn vocabulary(&self) -> (Vec<String>, u32) {
        self.engine.vocabulary()
    }

    /// 拼音调用的统计:收到多少个键、重置几次、后端里现在放着什么(测试用)。
    pub fn pinyin_stats(&self) -> crate::engine::PinyinStats {
        self.engine.pinyin_stats()
    }

    /// 等待服务结束,例如故障注入的断开时间到了。服务正常运行时会一直等待。
    pub async fn wait_closed(&mut self) -> Result<(), FakeError> {
        match self.task.take() {
            Some(task) => join(task).await,
            None => Ok(()),
        }
    }

    /// 请求关闭并等待结束。Unix socket 文件在此之前被删除。
    pub async fn shutdown(mut self) -> Result<(), FakeError> {
        if let Some(stop) = self.stop.take() {
            // 接收端已经结束时发送失败是正常的,忽略。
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

/// 在当前 tokio 运行时里启动假后端。配置或地址无效时直接返回错误。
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
                // 关闭 Nagle(TCP_NODELAY):tonic 的 serve_with_incoming 不替我们设。不关的话,一个应答的头、数据、尾分成几个
                // 小段发出,后一段要等前一段的 ACK,碰上对端的延迟确认,长组合(几百个字母)的每个按键都多出几十毫秒。
                // Gateway 自己的监听和连后端的连接早就这样做了(`gateway/src/frontend/transport.rs`、`gateway/src/backend.rs`)。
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

/// 运行服务直到关闭信号、断开时间到,或传输错误。结束后删除 socket 文件。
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
        // 发送端被丢弃也视为关闭。
        let _ = stop.await;
    });
    let result = match disconnect_after {
        None => serving.await,
        Some(after) => tokio::select! {
            r = serving => r,
            // 断开:丢弃服务future,监听和全部连接随之关闭。
            _ = tokio::time::sleep(after) => Ok(()),
        },
    };
    if let Some(path) = socket {
        let _ = std::fs::remove_file(path);
    }
    result
}
