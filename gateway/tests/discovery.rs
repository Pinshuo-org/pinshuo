//! 自动登记(`gateway.discover`,决策 0029)和周期重扫(决策 0035)的测试:`cargo test -p pinshuo-gateway --test discovery`。
//!
//! 后端是进程内真的 gRPC 服务(假后端),都监听在同一个临时目录里的 `<id>.sock` 上,Gateway 只被告知这个目录。
//! 覆盖:启动时扫描后登记、按声明的优先级生成列表、没有答复的套接字被跳过、手写的 `[[backend]]` 和手写的列表优先、
//! 配置校验、启动之后出现的后端被周期重扫登记、套接字消失和回来、间隔为 0 时不再扫描。
//! 所有等待都有上限。

use std::future::Future;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Duration;

use pinshuo_backend_fake::{start as start_fake_server, FakeConfig, FakeServer, ListenAddr as FakeListen};
use pinshuo_gateway::{Capability, ConfigError, Gateway, GatewayConfig, GatewayError, ServiceState};
use pinshuo_proto::Capability as Declared;

const WAIT: Duration = Duration::from_secs(10);
/// 周期重扫的间隔(测试里用 100 毫秒)。探测超时 400 毫秒。
const SCAN_INTERVAL_MS: u64 = 100;

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未完成:{what}"))
}

/// 等条件成立,最多 `WAIT`。
async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let poll = async {
        while !ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    bounded(what, poll).await;
}

/// 让周期重扫跑几轮(每轮之间 100 毫秒,探测超时 400 毫秒)。
async fn let_scans_run() {
    tokio::time::sleep(Duration::from_millis(900)).await;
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

fn config_with_interval(dir: &Path, interval_ms: u64, extra_gateway: &str, backends: &str) -> GatewayConfig {
    // 监听地址放在另一个目录,Gateway 本身不绑定它,这里只用来过配置校验。
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:1\"\ndiscover = {:?}\ndiscover_timeout_ms = 400\ndiscover_interval_ms = {interval_ms}\n{extra_gateway}\n{backends}",
        dir.display().to_string()
    );
    GatewayConfig::from_toml_str(&text).expect("测试配置应有效")
}

/// 启动时扫描一次,之后不再扫描(间隔为 0)。
fn config(dir: &Path, extra_gateway: &str, backends: &str) -> GatewayConfig {
    config_with_interval(dir, 0, extra_gateway, backends)
}

/// 启动时扫描一次,之后每 100 毫秒重扫。
fn rescanning(dir: &Path, extra_gateway: &str, backends: &str) -> GatewayConfig {
    config_with_interval(dir, SCAN_INTERVAL_MS, extra_gateway, backends)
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

fn available(gateway: &Gateway, id: &str) -> bool {
    gateway
        .snapshot()
        .backend(id)
        .is_some_and(|backend| backend.state == ServiceState::Available)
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
    // 列表不写进配置,由登记表推导。
    assert!(gateway.config().gateway.pinyin_engines.is_empty());
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["beta", "alpha", "gamma"]);
    assert_eq!(gateway.engine_list(Capability::Speech), ["gamma", "alpha"]);
    assert!(gateway.multi_pinyin() && gateway.multi_speech());
    let report = gateway.discovery();
    assert_eq!(report.registered, ["alpha", "beta", "gamma"]);
    assert!(report.skipped.is_empty(), "{:?}", report.skipped);
    // 报告里记下启动那一刻推导出的列表。
    assert_eq!(report.pinyin_engines.as_deref(), Some(&["beta", "alpha", "gamma"].map(String::from)[..]));

    // 能力状态:两个能力都有多个后端,没有单一路由,但都可用。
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
    drop(UnixListener::bind(dir.path().join("dead.sock")).unwrap());
    // 有人监听但从不处理连接:连接能建立,读声明超时。
    let _silent = UnixListener::bind(dir.path().join("silent.sock")).unwrap();

    let gateway = start(config(dir.path(), "", "")).await;

    assert_eq!(ids(&gateway), ["live"]);
    let skipped: Vec<&str> = gateway.discovery().skipped.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(skipped, ["dead", "silent"]);
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["live"]);
    assert!(gateway.engine_list(Capability::Speech).is_empty());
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
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha", "beta"]);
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
    assert_eq!(gateway.engine_list(Capability::Speech), ["alpha", "beta"], "没写的那个照常生成");
    // 只用一个拼音后端:路由到它,不是多后端。
    let status = gateway.capability(Capability::Pinyin);
    assert_eq!(status.route.as_deref(), Some("alpha"));
    assert!(!gateway.multi_pinyin());
}

#[tokio::test]
async fn a_hand_written_list_may_name_a_discovered_backend() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    // 解析配置时 alpha 还没登记;自动登记之后再查引用,所以这样写是合法的。
    let gateway = start(config(dir.path(), "pinyin_engines = [\"alpha\"]", "")).await;
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha"]);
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

#[tokio::test]
async fn two_pinyin_declarers_with_discover_and_no_list_start_without_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;

    // 没写列表时,两个拼音后端不算冲突:列表由它们推导,启动成功。
    let gateway = start(config(dir.path(), "", "")).await;

    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha", "beta"]);
    assert!(gateway.multi_pinyin());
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

    // 扫描间隔:没写是 5000 毫秒;0 表示关闭周期重扫;超过一小时的拒绝。
    let config = GatewayConfig::from_toml_str(on).unwrap();
    assert_eq!(config.gateway.discover_interval_ms, 5000);
    let off_interval = format!("{on}discover_interval_ms = 0\n");
    assert_eq!(GatewayConfig::from_toml_str(&off_interval).unwrap().gateway.discover_interval_ms, 0);
    let normal = format!("{on}discover_interval_ms = 100\n");
    assert_eq!(GatewayConfig::from_toml_str(&normal).unwrap().gateway.discover_interval_ms, 100);
    let too_long = format!("{on}discover_interval_ms = 3600001\n");
    let error = GatewayConfig::from_toml_str(&too_long).unwrap_err();
    assert!(error.to_string().contains("discover_interval_ms"), "{error}");
}

#[tokio::test]
async fn a_late_backend_joins_the_list_in_the_same_order_as_an_all_online_start() {
    let pinyin = [Declared::Pinyin];
    // 参照:三个后端一起在线启动。
    let reference = tempfile::tempdir().unwrap();
    let _r1 = fake(reference.path(), "alpha", &pinyin, &[]).await;
    let _r2 = fake(reference.path(), "beta", &pinyin, &[(Declared::Pinyin, 5)]).await;
    let _r3 = fake(reference.path(), "gamma", &pinyin, &[(Declared::Pinyin, 200)]).await;
    let all_online = start(config(reference.path(), "", "")).await.engine_list(Capability::Pinyin);
    assert_eq!(all_online, ["beta", "alpha", "gamma"]);

    // 同样的后端,alpha 先上线,gamma 比 beta 先出现(到达顺序和优先级顺序都不一样)。
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &pinyin, &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha"]);

    let _gamma = fake(dir.path(), "gamma", &pinyin, &[(Declared::Pinyin, 200)]).await;
    until("gamma 进入列表", || gateway.engine_list(Capability::Pinyin) == ["alpha", "gamma"]).await;
    let _beta = fake(dir.path(), "beta", &pinyin, &[(Declared::Pinyin, 5)]).await;
    until("列表与全部在线启动时一致", || gateway.engine_list(Capability::Pinyin) == all_online).await;
}

#[tokio::test]
async fn a_late_speech_socket_is_probed_and_registered() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;
    assert!(gateway.engine_list(Capability::Speech).is_empty());

    let _late = fake(dir.path(), "late", &[Declared::Speech], &[]).await;

    until("late 被登记", || gateway.registered_ids() == ["alpha", "late"]).await;
    until("语音列表包含 late", || gateway.engine_list(Capability::Speech) == ["late"]).await;
    // 启动时的报告只记启动那一刻:late 出现在之后,不在里面。
    assert_eq!(gateway.discovery().registered, ["alpha"]);
}

#[tokio::test]
async fn repeated_scans_and_a_restarted_backend_leave_one_slot_per_id() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;

    let beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    until("beta 登记并上线", || gateway.registered_ids() == ["alpha", "beta"] && available(&gateway, "beta")).await;

    // 多轮扫描之后,每个 id 仍然只有一个槽位。
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "beta"]);

    // beta 重启:套接字先消失再回来。重启不会新开槽位。
    beta.shutdown().await.unwrap();
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    until("beta 重新上线", || available(&gateway, "beta")).await;
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "beta"]);
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha", "beta"]);
}

#[tokio::test]
async fn a_socket_that_never_answers_is_retried_and_registered_once_it_answers() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;

    // late 有套接字,有人监听但从不处理连接:探测会超时,之后的扫描会再试。
    let silent = UnixListener::bind(dir.path().join("late.sock")).unwrap();
    // stale 是一个普通文件,不是套接字:永远不会变成槽位。
    std::fs::write(dir.path().join("stale.sock"), b"").unwrap();
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha"], "没有答复的套接字和普通文件都不登记");

    // 答复了:换成真的假后端,套接字路径相同(假后端启动时会清掉旧的套接字文件)。
    drop(silent);
    let _late = fake(dir.path(), "late", &[Declared::Pinyin], &[]).await;
    until("late 答复后被登记", || gateway.registered_ids() == ["alpha", "late"]).await;
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "late"], "普通文件 stale 从不成为槽位");
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha", "late"]);
}

#[tokio::test]
async fn a_removed_socket_keeps_its_slot_and_recovers_when_the_socket_returns() {
    let dir = tempfile::tempdir().unwrap();
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    let gateway = start(rescanning(dir.path(), "", "")).await;
    let beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    until("beta 登记并上线", || gateway.registered_ids() == ["alpha", "beta"] && available(&gateway, "beta")).await;

    // beta 的套接字文件被删掉(进程退出时也会这样)。
    beta.shutdown().await.unwrap();
    assert!(!dir.path().join("beta.sock").exists());
    until("beta 显示为不可用", || !available(&gateway, "beta")).await;
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "beta"], "套接字不见了,槽位保留");

    // 套接字回来:同一个槽位恢复,不会再登记一次。
    let _beta = fake(dir.path(), "beta", &[Declared::Pinyin], &[]).await;
    until("beta 恢复可用", || available(&gateway, "beta")).await;
    let_scans_run().await;
    assert_eq!(gateway.registered_ids(), ["alpha", "beta"]);
}

#[tokio::test]
async fn a_hand_written_backend_with_the_same_id_is_never_replaced_by_a_scan() {
    let dir = tempfile::tempdir().unwrap();
    // 手写的 alpha 指向 alpha.sock,这时还没有人监听,所以启动时只有它一个后端。
    let backends = format!(
        "[[backend]]\nid = \"alpha\"\naddress = \"unix:{}\"\nhosting = \"container\"\nrequest_timeout_ms = 1234\n",
        dir.path().join("alpha.sock").display()
    );
    let gateway = start(rescanning(dir.path(), "", &backends)).await;

    // 套接字出现之后,扫描看见 alpha.sock,但它已经由手写的配置登记,既不探测也不替换。
    let _alpha = fake(dir.path(), "alpha", &[Declared::Pinyin], &[]).await;
    until("手写的 alpha 连上", || available(&gateway, "alpha")).await;
    let_scans_run().await;

    assert_eq!(gateway.registered_ids(), ["alpha"], "同一个 id 只有一个槽位");
    assert!(gateway.discovery().registered.is_empty());
    let alpha = gateway.config().backend.iter().find(|b| b.id == "alpha").unwrap();
    assert_eq!(alpha.request_timeout_ms, 1234, "手写的调节项保留");
}

#[tokio::test]
async fn with_interval_zero_nothing_is_scanned_after_startup_and_explicit_lists_stay() {
    let dir = tempfile::tempdir().unwrap();
    let both = [Declared::Pinyin, Declared::Speech];
    let _alpha = fake(dir.path(), "alpha", &both, &[]).await;
    let gateway = start(config(dir.path(), "pinyin_engines = [\"alpha\"]\nspeech_engines = [\"alpha\"]", "")).await;
    assert_eq!(gateway.config().gateway.discover_interval_ms, 0);

    // 启动之后出现的后端:间隔为 0 时不扫描,也就不登记。
    let _late = fake(dir.path(), "late", &both, &[]).await;
    let_scans_run().await;

    assert_eq!(gateway.registered_ids(), ["alpha"], "间隔为 0 时不再扫描");
    assert_eq!(gateway.engine_list(Capability::Pinyin), ["alpha"], "写了的列表不变");
    assert_eq!(gateway.engine_list(Capability::Speech), ["alpha"], "写了的列表不变");
    assert!(!gateway.multi_pinyin() && !gateway.multi_speech());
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
