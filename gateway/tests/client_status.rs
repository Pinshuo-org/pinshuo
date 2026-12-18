//! 后端状态和状态监视(`GetCapabilities.backends`、`WatchStatus`)的测试:`cargo test -p pinshuo-gateway --test client_status`。
//!
//! 后端是进程内真的 gRPC 假后端(pinshuo-backend-fake),前端是真的 Gateway 前端服务,客户端走回环 TCP。
//! `WatchStatus` 不需要会话:所有用例都没有打开会话。所有等待都有上限(`WAIT`),超时即失败。

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_backend_fake::{start as start_fake_server, FakeConfig, FakeServer, ListenAddr as FakeListen};
use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{self as pb, GetCapabilitiesRequest, WatchStatusRequest};
use pinshuo_proto::Capability as EngineCapability;
use tonic::transport::{Channel, Endpoint};
use tonic::Streaming;

const WAIT: Duration = Duration::from_secs(10);

type Client = ClientServiceClient<Channel>;

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未完成:{what}"))
}

async fn start_fake(engine_id: &str, capabilities: &[EngineCapability]) -> (FakeServer, String) {
    let config = FakeConfig {
        engine_id: engine_id.to_string(),
        capabilities: capabilities.to_vec(),
        ..FakeConfig::default()
    };
    let server = bounded(
        "启动假后端",
        start_fake_server(FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))), config),
    )
    .await
    .expect("假后端应能启动");
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("回环 TCP 监听应返回 tcp 地址");
    };
    (server, format!("tcp:127.0.0.1:{}", addr.port()))
}

struct Frontend {
    server: FrontendServer,
    addr: SocketAddr,
}

async fn start_frontend(backends: &[(&str, String)]) -> Frontend {
    let declared: Vec<(&str, String, &str)> = backends.iter().map(|(id, address)| (*id, address.clone(), "")).collect();
    start_frontend_declared(&declared).await
}

/// 第三项是附加在该后端配置末尾的 TOML 行(例如 hosting、location 的声明)。
async fn start_frontend_declared(backends: &[(&str, String, &str)]) -> Frontend {
    let mut text = String::from("[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n");
    for (id, address, extra) in backends {
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"{address}\"\n\
             request_timeout_ms = 300\nconnect_timeout_ms = 300\n\
             health_interval_ms = 50\nretry_initial_ms = 50\nretry_max_ms = 200\n{extra}\n"
        ));
    }
    let config = GatewayConfig::from_toml_str(&text).expect("测试配置应有效");
    let gateway = bounded("Gateway 启动", Gateway::start(config)).await.expect("Gateway 应能启动");
    let listener = FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
        .await
        .expect("前端应能绑定回环端口");
    let addr = listener.local_addr().expect("TCP 监听有地址");
    Frontend { server: listener.serve(Arc::new(gateway)), addr }
}

async fn connect(addr: SocketAddr) -> Client {
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("端点地址有效");
    let channel = bounded("连接前端", endpoint.connect()).await.expect("前端应可连接");
    ClientServiceClient::new(channel)
}

fn backend<'a>(backends: &'a [pb::BackendStatus], id: &str) -> &'a pb::BackendStatus {
    backends
        .iter()
        .find(|b| b.backend_id == id)
        .unwrap_or_else(|| panic!("状态里没有后端 {id}:{backends:?}"))
}

async fn next_overview(stream: &mut Streaming<pb::StatusOverview>) -> pb::StatusOverview {
    bounded("等 StatusOverview", stream.message())
        .await
        .expect("流不应出错")
        .expect("流不应已经结束")
}

/// 读到满足条件的状态为止(中间的状态被合并或经过过渡态都不影响结论),最多 `WAIT`。
async fn overview_until(
    stream: &mut Streaming<pb::StatusOverview>,
    ready: impl Fn(&pb::StatusOverview) -> bool,
) -> pb::StatusOverview {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let overview = next_overview(stream).await;
        if ready(&overview) {
            return overview;
        }
        assert!(tokio::time::Instant::now() < deadline, "{WAIT:?} 内状态未满足条件;最后状态 {overview:?}");
    }
}

#[tokio::test]
async fn backends_report_the_declared_hosting_and_location() {
    let (a, a_addr) = start_fake("fake-a", &[EngineCapability::Pinyin]).await;
    let (b, b_addr) = start_fake("fake-b", &[EngineCapability::Speech]).await;
    let frontend = start_frontend_declared(&[
        // 声明了容器和本地。
        ("boxed", a_addr, "hosting = \"container\"\nlocation = \"local\"\n"),
        // 什么都没声明:托管方式未知,回环地址推为本地。
        ("bare", b_addr, ""),
    ])
    .await;
    let mut client = connect(frontend.addr).await;

    let response = bounded("GetCapabilities", client.get_capabilities(GetCapabilitiesRequest {}))
        .await
        .expect("GetCapabilities 应成功")
        .into_inner();
    let boxed = backend(&response.backends, "boxed");
    assert_eq!(boxed.hosting, pb::HostingMode::Container as i32);
    assert_eq!(boxed.location, pb::HostLocation::Local as i32);
    let bare = backend(&response.backends, "bare");
    assert_eq!(bare.hosting, pb::HostingMode::Unspecified as i32, "没声明就不猜");
    assert_eq!(bare.location, pb::HostLocation::Local as i32, "回环地址一定在本机");

    // WatchStatus 推送的完整状态带同样的信息。
    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {}))
        .await
        .expect("WatchStatus 应成功")
        .into_inner();
    let overview = next_overview(&mut stream).await;
    assert_eq!(backend(&overview.backends, "boxed").hosting, pb::HostingMode::Container as i32);
    assert_eq!(backend(&overview.backends, "bare").hosting, pb::HostingMode::Unspecified as i32);
    drop((a, b));
}

#[tokio::test]
async fn a_process_backend_with_a_declared_remote_location_is_reported_as_such() {
    // 远程后端:连不上也照常登记,位置和托管方式来自声明(回环地址不允许声明为远程,所以用一个不会解析的主机名)。
    let addr = "tcp:asr.invalid:50051".to_string();
    let frontend = start_frontend_declared(&[("proc", addr, "hosting = \"process\"\nlocation = \"remote\"\n")]).await;
    let mut client = connect(frontend.addr).await;
    let response = bounded("GetCapabilities", client.get_capabilities(GetCapabilitiesRequest {}))
        .await
        .expect("GetCapabilities 应成功")
        .into_inner();
    let proc = backend(&response.backends, "proc");
    assert_eq!(proc.hosting, pb::HostingMode::Process as i32);
    assert_eq!(proc.location, pb::HostLocation::Remote as i32);
    assert!(!proc.connected);
}

#[tokio::test]
async fn get_capabilities_lists_every_registered_backend() {
    let (pinyin, pinyin_addr) = start_fake("fake-pinyin", &[EngineCapability::Pinyin]).await;
    let (speech, speech_addr) = start_fake("fake-speech", &[EngineCapability::Speech]).await;
    let frontend = start_frontend(&[("alpha", pinyin_addr), ("beta", speech_addr)]).await;
    let mut client = connect(frontend.addr).await;

    let response = bounded("GetCapabilities", client.get_capabilities(GetCapabilitiesRequest {}))
        .await
        .expect("GetCapabilities 应成功")
        .into_inner();
    assert_eq!(response.capabilities.len(), 2);
    assert_eq!(response.backends.len(), 2);
    let alpha = backend(&response.backends, "alpha");
    assert!(alpha.connected);
    assert_eq!(alpha.engine_id, "fake-pinyin");
    assert_eq!(alpha.capabilities, vec![pb::Capability::Pinyin as i32]);
    assert_eq!(alpha.state, pb::ServiceState::Available as i32);
    let beta = backend(&response.backends, "beta");
    assert!(beta.connected);
    assert_eq!(beta.capabilities, vec![pb::Capability::Speech as i32]);

    bounded("关闭前端", frontend.server.shutdown()).await.expect("前端应能关闭");
    bounded("关闭假后端", pinyin.shutdown()).await.expect("假后端应能关闭");
    bounded("关闭假后端", speech.shutdown()).await.expect("假后端应能关闭");
}

#[tokio::test]
async fn watch_status_needs_no_session_and_follows_a_backend_going_down() {
    let (pinyin, pinyin_addr) = start_fake("fake-pinyin", &[EngineCapability::Pinyin]).await;
    let (speech, speech_addr) = start_fake("fake-speech", &[EngineCapability::Speech]).await;
    let frontend = start_frontend(&[("alpha", pinyin_addr), ("beta", speech_addr)]).await;
    let mut client = connect(frontend.addr).await;

    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {}))
        .await
        .expect("WatchStatus 不需要会话")
        .into_inner();
    // 开流先推一次完整状态:两种能力、两个后端,全部可用。
    let first = overview_until(&mut stream, |o| o.backends.iter().all(|b| b.connected) && o.backends.len() == 2).await;
    assert_eq!(first.protocol_version, pinshuo_proto::CLIENT_PROTOCOL_VERSION);
    assert_eq!(first.capabilities.len(), 2);
    assert!(first.capabilities.iter().all(|c| c.usable));

    // 语音后端停掉:语音能力不可用,beta 显示未连接,alpha 不受影响。
    bounded("关闭假后端", speech.shutdown()).await.expect("假后端应能关闭");
    let down = overview_until(&mut stream, |o| o.backends.iter().any(|b| b.backend_id == "beta" && !b.connected)).await;
    let beta = backend(&down.backends, "beta");
    assert_eq!(beta.state, pb::ServiceState::Unavailable as i32);
    assert!(backend(&down.backends, "alpha").connected);
    let speech_status = down
        .capabilities
        .iter()
        .find(|c| c.capability == pb::Capability::Speech as i32)
        .expect("状态里有语音能力");
    assert!(!speech_status.usable, "语音后端停掉后语音能力应不可用:{speech_status:?}");
    let pinyin_status = down
        .capabilities
        .iter()
        .find(|c| c.capability == pb::Capability::Pinyin as i32)
        .expect("状态里有拼音能力");
    assert!(pinyin_status.usable);

    bounded("关闭前端", frontend.server.shutdown()).await.expect("前端应能关闭");
    bounded("关闭假后端", pinyin.shutdown()).await.expect("假后端应能关闭");
}

/// Gateway 不在线时流本身就是信号:前端服务关掉后,已开的流必须结束或报错,不能一直挂着。
#[tokio::test]
async fn watch_status_ends_when_the_gateway_goes_away() {
    let (fake, addr) = start_fake("fake", &[EngineCapability::Pinyin, EngineCapability::Speech]).await;
    let frontend = start_frontend(&[("only", addr)]).await;
    let mut client = connect(frontend.addr).await;
    let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {}))
        .await
        .expect("WatchStatus 应成功")
        .into_inner();
    next_overview(&mut stream).await;

    bounded("关闭前端", frontend.server.shutdown()).await.expect("前端应能关闭");
    let ended = bounded("流应结束", async {
        loop {
            match stream.message().await {
                Ok(Some(_)) => continue, // 关闭前已排队的状态
                Ok(None) | Err(_) => return,
            }
        }
    })
    .await;
    let _ = ended;
    bounded("关闭假后端", fake.shutdown()).await.expect("假后端应能关闭");
}

mod export_status {
    use super::*;
    use hyper_util::rt::TokioIo;
    use pinshuo_proto::ingest::export_service_client::ExportServiceClient;
    use pinshuo_proto::ingest::PullRequest;
    use tokio::net::UnixStream;
    use tower::service_fn;

    async fn start_with_export(dir: &std::path::Path, backend_address: &str) -> Frontend {
        let text = format!(
            "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n\
             export_listen = \"unix:{}\"\nexport_buffer_events = 100\n\n\
             [[backend]]\nid = \"a\"\naddress = \"{backend_address}\"\nrequest_timeout_ms = 300\nconnect_timeout_ms = 300\n\
             health_interval_ms = 50\nretry_initial_ms = 50\nretry_max_ms = 200\n",
            dir.join("export.sock").display()
        );
        let config = GatewayConfig::from_toml_str(&text).expect("测试配置应有效");
        let export = config.gateway.export_listen.clone().expect("配置里有 export_listen");
        let gateway = bounded("Gateway 启动", Gateway::start(config)).await.expect("Gateway 应能启动");
        let listener = FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
            .await
            .expect("前端应能绑定回环端口");
        let listener = listener.with_export(&export).await.expect("导出监听应能绑定");
        let addr = listener.local_addr().expect("TCP 监听有地址");
        Frontend { server: listener.serve(Arc::new(gateway)), addr }
    }

    #[tokio::test]
    async fn without_export_the_status_has_no_export_section() {
        let (_fake, address) = start_fake("fake-a", &[EngineCapability::Pinyin]).await;
        let frontend = start_frontend(&[("a", address)]).await;
        let mut client = connect(frontend.addr).await;
        let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {})).await.unwrap().into_inner();
        assert_eq!(next_overview(&mut stream).await.export, None, "没开导出就不带,和旧的 Gateway 一样");
    }

    #[tokio::test]
    async fn export_occupancy_is_in_the_status_and_follows_the_collector() {
        let dir = tempfile::tempdir().unwrap();
        let (_fake, address) = start_fake("fake-a", &[EngineCapability::Pinyin]).await;
        let frontend = start_with_export(dir.path(), &address).await;
        let mut client = connect(frontend.addr).await;
        let mut stream = bounded("WatchStatus", client.watch_status(WatchStatusRequest {})).await.unwrap().into_inner();

        let first = next_overview(&mut stream).await.export.expect("开了导出就带 export");
        assert_eq!((first.buffered_events, first.capacity_events, first.total_events), (0, 100, 0));
        assert_eq!(first.capacity_bytes, 16 << 20, "字节上限取默认值");
        assert!(!first.collector_seen && !first.collector_active);

        // 收集服务来拉一次:状态在下一个刷新节拍(5 秒)里变成"在线"。
        let path = dir.path().join("export.sock");
        let channel = bounded(
            "连接导出服务",
            Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(move |_: tonic::codegen::http::Uri| {
                let path = path.clone();
                async move { UnixStream::connect(path).await.map(TokioIo::new) }
            })),
        )
        .await
        .expect("应能连上导出服务");
        let mut export = ExportServiceClient::new(channel);
        bounded("Pull", export.pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 10, wait_ms: 0 }))
            .await
            .expect("Pull 应成功");

        let seen = overview_until(&mut stream, |o| o.export.as_ref().is_some_and(|e| e.collector_active)).await;
        assert!(seen.export.unwrap().collector_seen);
    }
}
