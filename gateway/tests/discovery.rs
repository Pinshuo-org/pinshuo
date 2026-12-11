//! 自动登记(`gateway.discover`,决策 0029)的测试:`cargo test -p pinshuo-gateway --test discovery`。
//!
//! 后端是进程内真的 gRPC 服务(假后端),都监听在同一个临时目录里的 `<id>.sock` 上,Gateway 只被告知这个目录。
//! 覆盖:扫描后登记、按声明的优先级生成列表、没有答复的套接字被跳过、手写的 `[[backend]]` 和手写的列表优先、
//! 配置校验。所有等待都有上限。

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use pinshuo_backend_fake::{start as start_fake_server, FakeConfig, FakeServer, ListenAddr as FakeListen};
use pinshuo_gateway::{Capability, ConfigError, Gateway, GatewayConfig, GatewayError, ServiceState};
use pinshuo_proto::Capability as Declared;

const WAIT: Duration = Duration::from_secs(10);

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未完成:{what}"))
}

/// 在目录里起一台假后端,套接字叫 `<id>.sock`。
async fn fake(dir: &Path, id: &str, capabilities: &[Declared], priorities: &[(Declared, u32)]) -> FakeServer {
    let config = FakeConfig {
        engine_id: id.to_string(),
        capabilities: capabilities.to_vec(),
        priorities: priorities.to_vec(),
        ..FakeConfig::default()
    };
    let listen = FakeListen::Unix(dir.join(format!("{id}.sock")));
    bounded("启动假后端", start_fake_server(listen, config))
        .await
        .expect("假后端应能启动")
}

fn config(dir: &Path, extra_gateway: &str, backends: &str) -> GatewayConfig {
    // 监听地址放在另一个目录,Gateway 本身不绑定它,这里只用来过配置校验。
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = {:?}\ndiscover_timeout_ms = 400\n{extra_gateway}\n{backends}",
        dir.display().to_string()
    );
    GatewayConfig::from_toml_str(&text).expect("测试配置应有效")
}

async fn start(config: GatewayConfig) -> Gateway {
    bounded("启动 Gateway", Gateway::start(config))
        .await
        .expect("Gateway 应能启动")
}

fn ids(gateway: &Gateway) -> Vec<String> {
    let mut ids: Vec<String> = gateway.config().backend.iter().map(|b| b.id.clone()).collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn registers_every_answering_socket_and_orders_the_lists_by_declared_priority() {
    let dir = tempfile::tempdir().unwrap();
    let both = [Declared::Pinyin, Declared::Speech];
    // 拼音:beta(5) < alpha(没写,100) < gamma(200);语音:gamma(1) < alpha(没写,100);beta 不声明语音。
    let _alpha = fake(dir.path(), "alpha", &both, &[]).await;
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[(Declared::Pinyin, 5)]).await;
    let _gamma = fake(
        dir.path(),
        "gamma",
        &both,
        &[(Declared::Pinyin, 200), (Declared::Speech, 1)],
    )
    .await;

    let gateway = start(config(dir.path(), "", "")).await;

    assert_eq!(ids(&gateway), ["alpha", "beta", "gamma"]);
    let section = &gateway.config().gateway;
    assert_eq!(section.pinyin_engines, ["beta", "alpha", "gamma"]);
    assert_eq!(section.speech_engines, ["gamma", "alpha"]);
    assert!(section.multi_pinyin() && section.multi_speech());
    let report = gateway.discovery();
    assert_eq!(report.registered, ["alpha", "beta", "gamma"]);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    assert_eq!(report.pinyin_engines.as_deref(), Some(&section.pinyin_engines[..]));

    // 能力状态走的是补全后的配置:两个能力都有多个后端,没有单一路由,但都可用。
    let snapshot = gateway.snapshot();
    for capability in [Capability::Pinyin, Capability::Speech] {
        let status = snapshot.capability(capability).expect("快照应包含每种能力");
        assert_eq!(status.state, ServiceState::Available, "{capability}: {status:?}");
        assert_eq!(status.route, None, "{capability}");
    }
}

#[tokio::test]
async fn a_socket_nobody_answers_on_is_skipped_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let _live = fake(dir.path(), "live", &[Declared::Pinyin], &[]).await;
    // 套接字文件还在,监听的进程没了:连接被拒绝。
    drop(std::os::unix::net::UnixListener::bind(dir.path().join("dead.sock")).unwrap());
    // 有人监听但从不处理连接:连接能建立,读声明超时。
    let _silent = std::os::unix::net::UnixListener::bind(dir.path().join("silent.sock")).unwrap();

    let gateway = start(config(dir.path(), "", "")).await;

    assert_eq!(ids(&gateway), ["live"]);
    let skipped: Vec<&str> = gateway.discovery().skipped.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(skipped, ["dead", "silent"]);
    assert_eq!(gateway.config().gateway.pinyin_engines, ["live"]);
    assert!(gateway.config().gateway.speech_engines.is_empty());
}

#[tokio::test]
async fn a_hand_written_backend_wins_over_the_socket_with_the_same_id() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;

    let backends = format!(
        "[[backend]]\nid = \"alpha\"\naddress = \"unix:{}\"\nhosting = \"container\"\nrequest_timeout_ms = 1234\n",
        dir.path().join("alpha.sock").display()
    );
    let gateway = start(config(dir.path(), "", &backends)).await;

    assert_eq!(ids(&gateway), ["alpha", "beta"]);
    let alpha = gateway.config().backend.iter().find(|b| b.id == "alpha").unwrap();
    assert_eq!(alpha.request_timeout_ms, 1234, "手写的调节项应保留");
    assert_eq!(gateway.discovery().registered, ["beta"], "alpha 是手写的,不算新登记");
    // 手写的后端也参与自动生成的列表。
    assert_eq!(gateway.config().gateway.pinyin_engines, ["alpha", "beta"]);
}

#[tokio::test]
async fn a_hand_written_engine_list_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let both = [Declared::Pinyin, Declared::Speech];
    let _alpha = fake(dir.path(), "alpha", &both, &[]).await;
    let _beta = fake(dir.path(), "beta", &both, &[(Declared::Pinyin, 1)]).await;

    let gateway = start(config(dir.path(), "pinyin_engines = [\"alpha\"]", "")).await;

    assert_eq!(gateway.config().gateway.pinyin_engines, ["alpha"], "写了的列表以写的为准");
    assert_eq!(gateway.discovery().pinyin_engines, None);
    assert_eq!(gateway.config().gateway.speech_engines, ["alpha", "beta"], "没写的那个照常生成");
    // 只用一个拼音后端:路由到它,不是多后端。
    let status = gateway.snapshot().capability(Capability::Pinyin).cloned().unwrap();
    assert_eq!(status.route.as_deref(), Some("alpha"));
}

#[tokio::test]
async fn a_hand_written_list_may_name_a_discovered_backend() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    // 解析配置时 alpha 还没登记;自动登记之后再查引用,所以这样写是合法的。
    let gateway = start(config(dir.path(), "pinyin_engines = [\"alpha\"]", "")).await;
    assert_eq!(gateway.config().gateway.pinyin_engines, ["alpha"]);
}

#[tokio::test]
async fn naming_a_backend_that_is_not_there_fails_after_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let result = bounded(
        "启动 Gateway",
        Gateway::start(config(dir.path(), "pinyin_engines = [\"zzz\"]", "")),
    )
    .await;
    let Err(GatewayError::Config(error)) = result else {
        panic!("应该因为引用了不存在的后端而失败");
    };
    assert!(error.to_string().contains("gateway.pinyin_engines"), "{error}");
}

#[tokio::test]
async fn an_empty_directory_without_backends_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let result = bounded("启动 Gateway", Gateway::start(config(dir.path(), "", ""))).await;
    let Err(GatewayError::Config(error)) = result else {
        panic!("没有任何后端时应报配置错误");
    };
    assert!(error.to_string().contains("gateway.discover"), "{error}");
}

#[test]
fn config_validation_around_discover() {
    // 开了自动登记,可以一个 [[backend]] 都不写;没开则仍然必须写。
    let on = "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = \"/run/pinshuo\"\n";
    let config = GatewayConfig::from_toml_str(on).expect("开了自动登记可以没有 [[backend]]");
    assert!(config.backend.is_empty());
    let off = "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\n";
    assert!(matches!(GatewayConfig::from_toml_str(off), Err(ConfigError::NoBackends)));

    let relative = "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = \"run/pinshuo\"\n";
    let error = GatewayConfig::from_toml_str(relative).unwrap_err();
    assert!(error.to_string().contains("gateway.discover"), "{error}");

    let zero = format!("{on}discover_timeout_ms = 0\n");
    let error = GatewayConfig::from_toml_str(&zero).unwrap_err();
    assert!(error.to_string().contains("discover_timeout_ms"), "{error}");
}

#[tokio::test]
async fn without_discover_nothing_changes() {
    let dir = tempfile::tempdir().unwrap();
    let alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\n[[backend]]\nid = \"alpha\"\naddress = \"unix:{}\"\n",
        dir.path().join("alpha.sock").display()
    );
    let gateway = start(GatewayConfig::from_toml_str(&text).unwrap()).await;
    assert_eq!(ids(&gateway), ["alpha"], "没开自动登记就不扫描目录");
    assert_eq!(gateway.discovery().directory, None);
    drop(alpha);
}
