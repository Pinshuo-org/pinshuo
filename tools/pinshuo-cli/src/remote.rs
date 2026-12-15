//! 连运行中的 Gateway 的管理服务(决策 0041)。
//!
//! 地址的来源,先到先得:`--gateway`,环境变量 `PINSHUO_GATEWAY_ADDR`(前端用的同一个),`$PINSHUO_RUN_DIR/gateway.sock`,
//! `$XDG_RUNTIME_DIR/pinshuo/gateway.sock`(`deploy/pinshuo.sh` 的默认位置)。写法:`unix:/绝对路径` 或 `127.0.0.1:端口`。
//! 找不到地址、连不上都不是错误:调用方改走文件。

use std::path::PathBuf;
use std::time::Duration;

use hyper_util::rt::TokioIo;
use pinshuo_proto::admin::admin_service_client::AdminServiceClient;
use tokio::runtime::Runtime;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

/// 连接超时:本机 socket,连得上是立刻的,连不上不要拖住命令。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// 一次请求的上限。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Unix(PathBuf),
    Tcp(String),
}

/// 解析 `unix:/绝对路径` 或 `127.0.0.1:端口`(与前端的 `PINSHUO_GATEWAY_ADDR` 同形)。
pub fn parse(raw: &str) -> Result<Target, String> {
    let raw = raw.trim();
    if let Some(path) = raw.strip_prefix("unix:") {
        return if path.starts_with('/') {
            Ok(Target::Unix(PathBuf::from(path)))
        } else {
            Err(format!("{raw:?} 不合法:unix: 后要写绝对路径"))
        };
    }
    match raw.strip_prefix("127.0.0.1:").map(str::parse::<u16>) {
        Some(Ok(port)) if port != 0 => Ok(Target::Tcp(format!("127.0.0.1:{port}"))),
        _ => Err(format!(
            "{raw:?} 不合法:要写 unix:/绝对路径 或 127.0.0.1:端口"
        )),
    }
}

/// 按优先级找地址。`flag` 和环境变量写错了是错误(不悄悄忽略),都没有时 `Ok(None)`。
pub fn target(flag: Option<&str>) -> Result<Option<Target>, String> {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    if let Some(raw) = flag
        .map(str::to_string)
        .or_else(|| var("PINSHUO_GATEWAY_ADDR"))
    {
        return parse(&raw).map(Some);
    }
    let sock = |dir: PathBuf| Some(Target::Unix(dir.join("gateway.sock")));
    if let Some(dir) = var("PINSHUO_RUN_DIR") {
        return Ok(sock(PathBuf::from(dir)));
    }
    Ok(var("XDG_RUNTIME_DIR").and_then(|dir| sock(PathBuf::from(dir).join("pinshuo"))))
}

/// 已连上的管理服务。自带一个单线程运行时:命令行是同步的,每个命令只发几个请求。
pub struct Remote {
    pub rt: Runtime,
    pub client: AdminServiceClient<Channel>,
}

impl Remote {
    /// 连不上(没有 Gateway、socket 不在、超时)是 `None`。
    pub fn connect(target: &Target) -> Option<Remote> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let channel = rt.block_on(async {
            tokio::time::timeout(CONNECT_TIMEOUT, connect(target))
                .await
                .ok()?
                .ok()
        })?;
        Some(Remote {
            rt,
            client: AdminServiceClient::new(channel),
        })
    }
}

async fn connect(target: &Target) -> Result<Channel, tonic::transport::Error> {
    let endpoint = |uri: String| {
        Endpoint::from_shared(uri)
            .expect("固定写法的地址有效")
            .timeout(REQUEST_TIMEOUT)
    };
    match target {
        Target::Tcp(addr) => {
            let addr = addr.clone();
            endpoint(format!("http://{addr}"))
                .connect_with_connector(service_fn(move |_: Uri| {
                    let addr = addr.clone();
                    async move {
                        let stream = tokio::net::TcpStream::connect(addr).await?;
                        stream.set_nodelay(true)?;
                        Ok::<_, std::io::Error>(TokioIo::new(stream))
                    }
                }))
                .await
        }
        Target::Unix(path) => {
            let path = path.clone();
            endpoint("http://pinshuo.gateway".into())
                .connect_with_connector(service_fn(move |_: Uri| {
                    let path = path.clone();
                    async move {
                        tokio::net::UnixStream::connect(path)
                            .await
                            .map(TokioIo::new)
                    }
                }))
                .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_written_like_the_frontends_do() {
        assert_eq!(
            parse("unix:/run/user/1000/pinshuo/gateway.sock"),
            Ok(Target::Unix("/run/user/1000/pinshuo/gateway.sock".into()))
        );
        assert_eq!(
            parse("127.0.0.1:50051"),
            Ok(Target::Tcp("127.0.0.1:50051".into()))
        );
        for bad in [
            "",
            "unix:relative.sock",
            "localhost:50051",
            "127.0.0.1:0",
            "127.0.0.1:x",
            "0.0.0.0:1",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
