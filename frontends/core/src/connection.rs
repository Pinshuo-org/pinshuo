//! 前端到 Gateway 的唯一连接:一个惰性的 tonic `Channel`,加上"带截止时间的同步调用"。对应 C++ 的 `gateway-connection.*`。
//!
//! 线程模型:进程里有一个共享的 tokio 多线程运行时(`runtime()`),主线程用 `block_on(timeout(..))` 同步等待,
//! 所以主线程最多等一个超时长度(与 C++ 版 gRPC 截止时间同一个保证)。事件流任务也跑在这个运行时上。
//! 不能在这个运行时的线程上调用同步方法(`block_on` 会 panic):适配层只在框架主线程上调用。

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{GetCapabilitiesRequest, GetCapabilitiesResponse};
use tokio::runtime::{Builder, Runtime};
use tonic::transport::{Channel, Endpoint};
use tonic::{Request, Response, Status};

use crate::address::GatewayAddress;

/// 进程内共享的运行时。第一次用到时才创建。
pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("pinshuo-grpc")
            .enable_all()
            .build()
            .expect("cannot start the pinshuo async runtime")
    })
}

/// 在主线程上同步等一次 gRPC 调用,最多 `timeout`。超时返回 `DeadlineExceeded`(与 gRPC 状态码 4 同值)。
pub(crate) fn call_with_deadline<T>(
    timeout: Duration,
    fut: impl Future<Output = Result<Response<T>, Status>>,
) -> Result<T, Status> {
    // timeout() 要在运行时上下文里创建(它建一个定时器),所以包进 async 块再 block_on。
    match runtime().block_on(async move { tokio::time::timeout(timeout, fut).await }) {
        Ok(Ok(response)) => Ok(response.into_inner()),
        Ok(Err(status)) => Err(status),
        Err(_) => Err(Status::deadline_exceeded("deadline exceeded")),
    }
}

/// 给请求带上截止时间头(`grpc-timeout`),Gateway 可据此放弃已经没人等的工作。
/// 注意:tonic 服务端在到期时会自己回 `CANCELLED`(1),与客户端的 `DEADLINE_EXCEEDED`(4)谁先到不确定,
/// 所以 [`Client`](crate::client::Client) 的调用不用它(日志里的状态码要确定);长连接的流式调用和轮询可以用。
pub(crate) fn request_with_deadline<T>(message: T, timeout: Duration) -> Request<T> {
    let mut request = Request::new(message);
    request.set_timeout(timeout);
    request
}

#[derive(Clone)]
pub struct Connection {
    channel: Channel,
}

impl Connection {
    /// 创建惰性 channel。连接不会在这里建立:Gateway 还没起来也不会失败,按键时再连。
    pub fn new(address: &GatewayAddress) -> Result<Self, String> {
        let _guard = runtime().enter();
        let channel = if let Some(path) = address.target.strip_prefix("unix:") {
            unix_channel(path)?
        } else {
            let endpoint = Endpoint::from_shared(format!("http://{}", address.target))
                .map_err(|e| format!("bad gateway endpoint: {e}"))?
                .connect_timeout(Duration::from_secs(2));
            endpoint.connect_lazy()
        };
        Ok(Self { channel })
    }

    pub(crate) fn stub(&self) -> ClientServiceClient<Channel> {
        ClientServiceClient::new(self.channel.clone())
    }

    /// 发起一次 `GetCapabilities`,超时为 `timeout`。失败给出一句说明(不含识别文字)。
    pub fn get_capabilities(&self, timeout: Duration) -> Result<GetCapabilitiesResponse, String> {
        let mut stub = self.stub();
        call_with_deadline(
            timeout,
            stub.get_capabilities(Request::new(GetCapabilitiesRequest::default())),
        )
        .map_err(|status| {
            format!(
                "GetCapabilities failed with gRPC status {}: {}",
                status.code() as i32,
                status.message()
            )
        })
    }
}

#[cfg(unix)]
fn unix_channel(path: &str) -> Result<Channel, String> {
    use hyper_util::rt::TokioIo;
    use tonic::codegen::http::Uri;

    let path = std::path::PathBuf::from(path);
    // Endpoint 只是占位,真正的连接由 connector 完成。
    Ok(
        Endpoint::from_static("http://pinshuo.local").connect_with_connector_lazy(
            tower::service_fn(move |_: Uri| {
                let path = path.clone();
                async move {
                    tokio::net::UnixStream::connect(path)
                        .await
                        .map(TokioIo::new)
                }
            }),
        ),
    )
}

#[cfg(not(unix))]
fn unix_channel(_path: &str) -> Result<Channel, String> {
    Err(
        "unix: gateway addresses are not supported on this platform; use 127.0.0.1:port"
            .to_string(),
    )
}
