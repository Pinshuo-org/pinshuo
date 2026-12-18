//! The only connection from the frontend to the Gateway: a lazy tonic `Channel`, plus "synchronous calls with a deadline". Corresponds to the C++ `gateway-connection.*`.
//!
//! Threading model: the process has one shared tokio multi-threaded runtime (`runtime()`); the main thread waits synchronously with `block_on(timeout(..))`,
//! so the main thread waits at most one timeout length (the same guarantee as the gRPC deadline in the C++ version). Event-stream tasks also run on this runtime.
//! Synchronous methods must not be called on this runtime's threads (`block_on` would panic): the adapter layer calls them only on the framework's main thread.

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{GetCapabilitiesRequest, GetCapabilitiesResponse};
use tokio::runtime::{Builder, Runtime};
use tonic::transport::{Channel, Endpoint};
use tonic::{Request, Response, Status};

use crate::address::GatewayAddress;

/// Process-wide shared runtime. Created the first time it is used.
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

/// Synchronously waits on the main thread for one gRPC call, at most `timeout`. On timeout returns `DeadlineExceeded` (same value as gRPC status code 4).
pub(crate) fn call_with_deadline<T>(
    timeout: Duration,
    fut: impl Future<Output = Result<Response<T>, Status>>,
) -> Result<T, Status> {
    // timeout() must be created inside the runtime context (it creates a timer), so it is wrapped in an async block before block_on.
    match runtime().block_on(async move { tokio::time::timeout(timeout, fut).await }) {
        Ok(Ok(response)) => Ok(response.into_inner()),
        Ok(Err(status)) => Err(status),
        Err(_) => Err(Status::deadline_exceeded("deadline exceeded")),
    }
}

/// Attaches a deadline header (`grpc-timeout`) to the request, so the Gateway can abandon work that nobody is waiting for.
/// Note: the tonic server itself returns `CANCELLED` (1) when the deadline expires, and which of that and the client's `DEADLINE_EXCEEDED` (4) arrives first is not certain,
/// so [`Client`](crate::client::Client) calls do not use it (the status code in logs must be certain); long-lived streaming calls and polling can use it.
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
    /// Creates a lazy channel. No connection is made here: it does not fail if the Gateway is not running yet; the connection is made on the next key press.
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

    /// Issues one `GetCapabilities` call with timeout `timeout`. On failure, gives a one-line explanation (contains no recognized text).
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
    // The Endpoint is only a placeholder; the real connection is made by the connector.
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
