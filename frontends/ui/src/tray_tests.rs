//! 托盘的端到端测试:拉起真正的辅助进程(Qt offscreen + 软件渲染),经界面协议发 `ServiceOverview`,
//! 检查托盘此刻的内容(`tray-state.json`,QML 在内容落定后写下)。offscreen 平台没有系统托盘,
//! Wayland 的测试经隔离的 D-Bus 会话检查实际的 StatusNotifierItem,并像桌面那样对图标发 `ContextMenu`(右键)和 `Activate`(左键,没有效果),
//! 检查状态面板的打开、实时更新、关闭和设置入口(weston 里是没有覆盖层的回退,sway 里是 layer-shell),由容器的 overlay 目标运行。
//! 状态模型的纯逻辑在 `overview.rs`,图标在 `tray.rs`。需要 Qt 运行库,所以在容器里跑。

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::os::unix::fs::PermissionsExt;

use hyper_util::rt::TokioIo;
use pinshuo_proto::client::{BackendResources, BackendStatus, Capability, CapabilityStatus, HostLocation, HostingMode, ServiceState, StatusReason};
use pinshuo_proto::ui::ui_service_client::UiServiceClient;
use pinshuo_proto::ui::{frontend_message, helper_message, FrontendHello, FrontendMessage, GatewayLink, HelperMessage, Platform, ServiceOverview};
use pinshuo_proto::UI_PROTOCOL_VERSION;
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::Streaming;
use tower::service_fn;
use zbus::zvariant::OwnedObjectPath;

struct Helper {
    child: Child,
    socket: PathBuf,
    shots: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Helper {
    async fn spawn(extra_env: &[(&str, &str)]) -> Helper {
        crate::session_tests::require_container();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("ui.sock");
        let config = dir.path().join("config");
        let runtime = dir.path().join("run");
        std::fs::create_dir_all(config.join("pinshuo")).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let shots = dir.path().join("shots");
        std::fs::create_dir_all(&shots).unwrap();
        let mut command = Command::new(app_binary());
        command
            .arg("--listen")
            .arg(&socket)
            .env("PINSHUO_UI_SNAPSHOT_DIR", &shots)
            .env("PINSHUO_UI_SNAPSHOT_MS", "250")
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("PINSHUO_TOOLBAR_POS", "")
            .env_remove("PINSHUO_UI_TRAY")
            .stdin(Stdio::null());
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let child = command.spawn().expect("无法启动 pinshuo-ui");
        let helper = Helper { child, socket, shots, _dir: dir };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !helper.socket.exists() {
            assert!(Instant::now() < deadline, "辅助进程 20 秒内没有开始监听");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        helper
    }

    async fn channel(&self) -> Channel {
        let path = self.socket.clone();
        Endpoint::try_from("http://[::]:50051")
            .unwrap()
            .connect_with_connector(service_fn(move |_: Uri| {
                let path = path.clone();
                async move { Ok::<_, std::io::Error>(TokioIo::new(UnixStream::connect(path).await?)) }
            }))
            .await
            .expect("连不上辅助进程")
    }

    /// 以前端身份开会话。返回发送端、接收流和 Hello 里的 `tray` 能力。
    async fn open(&self) -> (mpsc::Sender<FrontendMessage>, Streaming<HelperMessage>, bool) {
        let (tx, rx) = mpsc::channel(16);
        tx.send(FrontendMessage {
            message: Some(frontend_message::Message::Hello(FrontendHello {
                protocol_version: UI_PROTOCOL_VERSION,
                frontend_id: "tray-test".into(),
                platform: Platform::LinuxX11 as i32,
            })),
        })
        .await
        .unwrap();
        let mut client = UiServiceClient::new(self.channel().await);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.expect("Session 打不开").into_inner();
        let tray = match inbound.message().await.unwrap().unwrap().message.unwrap() {
            helper_message::Message::Hello(h) => h.features.expect("Hello 缺 features").tray,
            other => panic!("期望 HelperHello，收到 {other:?}"),
        };
        (tx, inbound, tray)
    }
}

fn app_binary() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    let path = target.join("debug").join("pinshuo-ui");
    assert!(path.exists(), "找不到 {}；请先 cargo build", path.display());
    path
}

/// 等托盘状态满足条件(状态文件在内容落定后重写)。
async fn wait_state(dir: &Path, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let path = dir.join("tray-state.json");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            if ok(&v) {
                return v;
            }
        }
        assert!(Instant::now() < deadline, "12 秒内托盘没有变成「{what}」：{}", std::fs::read_to_string(&path).unwrap_or_default());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn row_texts(state: &Value) -> Vec<String> {
    state["rows"].as_array().unwrap().iter().map(|r| r["text"].as_str().unwrap().to_string()).collect()
}

fn capability(which: Capability, state: ServiceState, reason: StatusReason, detail: &str) -> CapabilityStatus {
    CapabilityStatus { capability: which as i32, state: state as i32, reason: reason as i32, detail: detail.into(), usable: state != ServiceState::Unavailable }
}

fn backend(id: &str, connected: bool, state: ServiceState, reason: StatusReason) -> BackendStatus {
    BackendStatus {
        backend_id: id.into(),
        engine_id: id.into(),
        capabilities: vec![Capability::Speech as i32],
        connected,
        state: state as i32,
        reason: reason as i32,
        detail: String::new(),
        hosting: HostingMode::Container as i32,
        location: HostLocation::Local as i32,
        resources: None,
        traffic: None,
    }
}

pub(crate) fn overview_message(overview: ServiceOverview) -> FrontendMessage {
    FrontendMessage { message: Some(frontend_message::Message::Overview(overview)) }
}

fn healthy() -> ServiceOverview {
    ServiceOverview {
        gateway: GatewayLink::Connected as i32,
        capabilities: vec![
            capability(Capability::Pinyin, ServiceState::Available, StatusReason::None, ""),
            capability(Capability::Speech, ServiceState::Available, StatusReason::None, ""),
        ],
        backends: vec![
            backend("doubao", true, ServiceState::Available, StatusReason::None),
            backend("funasr", true, ServiceState::Available, StatusReason::None),
        ],
        detail: String::new(),
        export: None,
    }
}

#[tokio::test]
async fn the_tray_follows_the_frontend_and_the_gateway() {
    let helper = Helper::spawn(&[]).await;

    // 还没有前端:托盘照样存在,说明前端没连。
    let state = wait_state(&helper.shots, "前端未连接", |v| v["tooltip"] == "拼说：前端未连接").await;
    assert_eq!(state["level"], "unknown");
    assert_eq!(state["enabled"], true);
    assert!(row_texts(&state)[0].contains("前端：未连接"), "{state}");

    // 前端连上,什么也没发:Gateway 还在检查。
    let (tx, inbound, tray) = helper.open().await;
    assert!(tray, "辅助进程必须报告托盘能力，前端才会发状态");
    let state = wait_state(&helper.shots, "前端已连接", |v| v["tooltip"] == "拼说：正在检查 Gateway").await;
    assert_eq!(state["level"], "unknown");

    // Gateway 在线,两个后端都在跑。
    tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&helper.shots, "一切正常", |v| v["level"] == "ok").await;
    assert_eq!(state["tooltip"], "拼说：正常，2 个后端在运行");
    let rows = row_texts(&state);
    assert!(rows.contains(&"Gateway：在线".to_string()), "{rows:?}");
    assert!(rows.contains(&"拼音：可用".to_string()), "{rows:?}");
    assert!(rows.contains(&"豆包：运行中（用于语音） · 容器 · 本地".to_string()), "{rows:?}");
    assert!(rows.contains(&"Fun-ASR：运行中（用于语音） · 容器 · 本地".to_string()), "{rows:?}");

    // 一个后端掉了:黄色,逐个列出。
    let mut partly = healthy();
    partly.backends[1] = backend("funasr", false, ServiceState::Unavailable, StatusReason::Unreachable);
    tx.send(overview_message(partly)).await.unwrap();
    let state = wait_state(&helper.shots, "有后端没运行", |v| v["level"] == "warn").await;
    assert_eq!(state["tooltip"], "拼说：1/2 个后端在运行");
    assert!(row_texts(&state).contains(&"Fun-ASR：未运行（连不上） · 容器 · 本地".to_string()), "{state}");

    // Gateway 连不上:红色,旧的能力和后端不再显示。
    tx.send(overview_message(ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: "连不上 Gateway".into(), ..healthy() })).await.unwrap();
    let state = wait_state(&helper.shots, "Gateway 连不上", |v| v["level"] == "down").await;
    assert_eq!(state["tooltip"], "拼说：Gateway 连不上");
    let rows = row_texts(&state);
    assert_eq!(rows, vec!["前端：已连接".to_string(), "Gateway：连不上，正在重连（连不上 Gateway）".to_string()]);

    // 新会话先取代托盘状态,断开时回到仍在连接的原会话。
    let (another_tx, another_inbound, _) = helper.open().await;
    another_tx.send(overview_message(healthy())).await.unwrap();
    wait_state(&helper.shots, "第二个会话报告在线", |v| v["level"] == "ok").await;
    drop(another_tx);
    drop(another_inbound);
    wait_state(&helper.shots, "回到仍在线的前端", |v| v["level"] == "down").await;

    // 前端走了(退出或崩溃):不再显示旧的 Gateway 状态。
    drop(tx);
    drop(inbound);
    let state = wait_state(&helper.shots, "前端未连接", |v| v["tooltip"] == "拼说：前端未连接").await;
    assert_eq!(state["level"], "unknown");
    assert!(!row_texts(&state).iter().any(|r| r.contains("Gateway：连不上")), "旧状态必须清掉：{state}");
}

#[tokio::test]
async fn the_environment_switch_turns_the_tray_off() {
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY", "off")]).await;
    let (_tx, _inbound, tray) = helper.open().await;
    assert!(!tray, "托盘关掉时不能声称有托盘能力");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!helper.shots.join("tray-state.json").exists(), "托盘关掉时不应加载托盘界面");
}

fn panel_rows(state: &Value) -> Vec<String> {
    state["panel"]["rows"].as_array().unwrap().iter().map(|r| r["text"].as_str().unwrap().to_string()).collect()
}

fn panel_dots(state: &Value) -> Vec<String> {
    state["panel"]["rows"].as_array().unwrap().iter().map(|r| r["color"].as_str().unwrap().to_string()).collect()
}

/// 设置了 PINSHUO_UI_TEST_SHOTS=<目录> 时,把当前渲染出的面板图留下来肉眼检查(渲染是异步的,等一下再拷)。
fn keep_shot(shots: &Path, name: &str) {
    let Some(dir) = std::env::var_os("PINSHUO_UI_TEST_SHOTS") else { return };
    std::thread::sleep(Duration::from_millis(700));
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::copy(shots.join("tray-panel.png"), Path::new(&dir).join(name));
}

const GREEN: &str = "#3fb950";
const YELLOW: &str = "#e3b341";
const RED: &str = "#f85149";
const GRAY: &str = "#8b949e";

/// 状态面板开着(测试开关 PINSHUO_UI_TRAY_PANEL=open;离屏平台没有托盘,点不了图标):
/// 面板和原生菜单读同一份状态,逐行有文字和对应颜色的色点,状态变了就地刷新,Gateway 断开时清掉旧的后端状态。
#[tokio::test]
async fn the_status_panel_follows_the_frontend_and_the_gateway() {
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY_PANEL", "open")]).await;

    // 前端还没连:面板是开着的,说明前端未连接,灰点。
    let state = wait_state(&helper.shots, "面板显示前端未连接", |v| v["panel"]["visible"] == true && v["tooltip"] == "拼说：前端未连接").await;
    assert_eq!(state["panel"]["opens"], 1, "{state}");
    assert_eq!(state["panel"]["summary"], "拼说：前端未连接");
    assert_eq!(panel_rows(&state), row_texts(&state), "面板和托盘必须是同一份状态");
    assert!(panel_dots(&state).iter().all(|c| c == GRAY), "{state}");
    assert_eq!(state["panel"]["headerDot"], GRAY);
    assert_eq!(state["panel"]["mood"], "unknown", "前端未连接用\"未知\"的神态：{state}");
    assert_eq!(state["panel"]["moodReady"], true, "标题区的形象图应当加载成功（qrc 里有它）：{state}");
    // 链路每一环名字前的小插画(前端、Gateway 两环)和设置按钮上的齿轮都要加载成功。
    assert_eq!(state["panel"]["glyphs"]["want"], 2, "{state}");
    assert_eq!(state["panel"]["glyphs"]["ready"], 2, "链路上的小插画应当加载成功（qrc 里有它）：{state}");
    assert_eq!(state["panel"]["glyphs"]["settings"], true, "{state}");
    // 面板里的两个按钮(✕、打开设置…)要能用键盘走到,不能只有鼠标区域。
    assert_eq!(state["panel"]["tabStops"], serde_json::json!({ "close": true, "settings": true }), "{state}");
    keep_shot(&helper.shots, "tray-panel-unknown.png");

    // 前端连上、Gateway 在线、两个后端都在跑:全绿,文字里有前端、Gateway、拼音、语音和每个 Provider。
    let (tx, inbound, tray) = helper.open().await;
    assert!(tray);
    tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&helper.shots, "面板全绿", |v| v["panel"]["level"] == "ok" && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 6)).await;
    let rows = panel_rows(&state);
    for wanted in ["前端：已连接", "Gateway：在线", "拼音：可用", "语音：可用", "豆包：运行中（用于语音） · 容器 · 本地", "Fun-ASR：运行中（用于语音） · 容器 · 本地"] {
        assert!(rows.contains(&wanted.to_string()), "面板缺「{wanted}」：{rows:?}");
    }
    assert_eq!(rows, row_texts(&state));
    assert!(panel_dots(&state).iter().all(|c| c == GREEN), "{state}");
    assert_eq!(state["panel"]["summary"], "拼说：正常，2 个后端在运行");
    assert_eq!(state["panel"]["headerDot"], GREEN);
    assert_eq!(state["panel"]["mood"], "ok", "{state}");
    assert_eq!(state["panel"]["moodReady"], true, "{state}");
    let glyphs = &state["panel"]["glyphs"];
    assert!(glyphs["want"].as_u64().unwrap_or(0) >= 4, "前端、Gateway、拼音、语音四环都应有插画：{state}");
    assert_eq!(glyphs["ready"], glyphs["want"], "{state}");
    assert!(helper.shots.join("tray-panel.png").exists(), "面板应渲染出 tray-panel.png");
    keep_shot(&helper.shots, "tray-panel-ok.png");

    // 一个后端掉了:面板开着就地变黄(总体降级),掉线的那一行红色并写明原因,不需要重开。
    let mut partly = healthy();
    partly.backends[1] = backend("funasr", false, ServiceState::Unavailable, StatusReason::Unreachable);
    tx.send(overview_message(partly)).await.unwrap();
    let state = wait_state(&helper.shots, "面板变黄", |v| v["panel"]["level"] == "warn").await;
    let rows = panel_rows(&state);
    keep_shot(&helper.shots, "tray-panel-warn.png");
    let funasr = rows.iter().position(|r| r == "Fun-ASR：未运行（连不上） · 容器 · 本地").unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(panel_dots(&state)[funasr], RED, "{state}");
    assert_eq!(panel_dots(&state).iter().filter(|c| *c == GREEN).count(), 5, "其余五行仍是绿色：{state}");
    assert_eq!(state["panel"]["opens"], 1, "状态更新不能重开面板");
    assert_eq!(state["panel"]["headerDot"], YELLOW);
    assert_eq!(state["panel"]["mood"], "warn", "{state}");
    assert_eq!(state["panel"]["moodReady"], true, "{state}");

    // 能力不可用:该行红。
    let mut down = healthy();
    down.capabilities[1] = capability(Capability::Speech, ServiceState::Unavailable, StatusReason::Failed, "");
    tx.send(overview_message(down)).await.unwrap();
    let state = wait_state(&helper.shots, "语音红", |v| v["panel"]["rows"].as_array().is_some_and(|r| r.iter().any(|r| r["text"].as_str().is_some_and(|t| t.starts_with("语音：不可用"))))).await;
    let speech = panel_rows(&state).iter().position(|r| r.starts_with("语音：不可用")).unwrap();
    assert_eq!(panel_dots(&state)[speech], RED, "{state}");

    // Gateway 连不上:面板里旧的能力和后端立刻清掉,只剩前端和 Gateway 两行,红色。
    tx.send(overview_message(ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: "连不上 Gateway".into(), ..healthy() })).await.unwrap();
    let state = wait_state(&helper.shots, "面板显示 Gateway 断开", |v| v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 2)).await;
    assert_eq!(panel_rows(&state), vec!["前端：已连接".to_string(), "Gateway：连不上，正在重连（连不上 Gateway）".to_string()], "{state}");
    assert_eq!(panel_dots(&state)[1], RED);
    assert_eq!(state["panel"]["headerDot"], RED);
    assert_eq!(state["panel"]["mood"], "down", "{state}");
    assert_eq!(state["panel"]["moodReady"], true, "{state}");
    keep_shot(&helper.shots, "tray-panel-gateway-down.png");

    // 重连后恢复。
    tx.send(overview_message(healthy())).await.unwrap();
    wait_state(&helper.shots, "重连后恢复", |v| v["panel"]["level"] == "ok" && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 6)).await;

    // 前端走了:面板回到前端未连接,不再有旧状态。
    drop(tx);
    drop(inbound);
    let state = wait_state(&helper.shots, "前端未连接", |v| v["panel"]["summary"] == "拼说：前端未连接").await;
    assert!(!panel_rows(&state).iter().any(|r| r.contains("Gateway：在线")), "旧状态必须清掉：{state}");
    assert!(panel_dots(&state).iter().all(|c| c == GRAY));
    assert_eq!(state["panel"]["visible"], true);
}

/// 链路图:后端挂在它服务的能力下面。服务两种能力的后端在两处各画一次,但在状态里只算一行;
/// 不挂在任何能力下的后端(还没连上过、不知道能力)放进"其他后端",照样有一行。
#[tokio::test]
async fn the_status_panel_hangs_backends_under_their_capabilities() {
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY_PANEL", "open")]).await;
    let (tx, _inbound, tray) = helper.open().await;
    assert!(tray);
    let mut doubao = backend("doubao", true, ServiceState::Available, StatusReason::None);
    doubao.capabilities = vec![Capability::Pinyin as i32, Capability::Speech as i32];
    let funasr = backend("funasr", false, ServiceState::Unavailable, StatusReason::Unreachable);
    let mut mystery = backend("mystery", false, ServiceState::Unavailable, StatusReason::NotConfigured);
    mystery.capabilities.clear();
    tx.send(overview_message(ServiceOverview {
        gateway: GatewayLink::Connected as i32,
        capabilities: vec![
            capability(Capability::Pinyin, ServiceState::Available, StatusReason::None, ""),
            capability(Capability::Speech, ServiceState::Degraded, StatusReason::SlowResponse, "响应变慢"),
        ],
        backends: vec![doubao, funasr, mystery],
        detail: String::new(),
        export: None,
    }))
    .await
    .unwrap();
    let state = wait_state(&helper.shots, "链路图", |v| v["panel"]["level"] == "warn" && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 7)).await;
    assert_eq!(panel_rows(&state), row_texts(&state), "每个状态只算一行，顺序和托盘一致：{state}");
    let dots = panel_dots(&state);
    let at = |text: &str| panel_rows(&state).iter().position(|r| r.starts_with(text)).unwrap_or_else(|| panic!("缺「{text}」：{state}"));
    assert_eq!(dots[at("豆包")], GREEN);
    assert_eq!(dots[at("Fun-ASR")], RED);
    assert_eq!(dots[at("mystery")], RED, "不认识的后端也在面板里：{state}");
    assert_eq!(dots[at("语音")], YELLOW);
    assert_eq!(state["panel"]["headerDot"], YELLOW);
    keep_shot(&helper.shots, "tray-panel-chain.png");
}

/// 资源占用:每个后端一块计量,标题区有合计;没读数的后端不占位,合计写明有几个后端报告了读数。
/// 肉眼检查的图是 tray-panel-usage.png(PINSHUO_UI_TEST_SHOTS)。
#[tokio::test]
async fn the_status_panel_shows_what_the_backends_consume() {
    const MIB: u64 = 1024 * 1024;
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY_PANEL", "open")]).await;
    let (tx, _inbound, tray) = helper.open().await;
    assert!(tray);
    let mut doubao = backend("doubao", true, ServiceState::Available, StatusReason::None);
    doubao.capabilities = vec![Capability::Pinyin as i32, Capability::Speech as i32];
    // 有上限、内存用到九成以上:条换警示色并写"内存接近上限"。
    doubao.resources = Some(BackendResources {
        has_cpu: true,
        cpu_percent: 230,
        has_memory: true,
        memory_bytes: 480 * MIB,
        memory_limit_bytes: 512 * MIB,
        pids: 12,
        has_disk: true,
        disk_bytes: 8 * MIB,
    });
    // 没有上限、没有 CPU 读数:只写内存数字,不画条。
    let mut funasr = backend("funasr", true, ServiceState::Available, StatusReason::None);
    funasr.resources = Some(BackendResources { has_memory: true, memory_bytes: 3 * 1024 * MIB / 2, ..Default::default() });
    // 完全没报告:不占位。
    let qwen = backend("qwen", true, ServiceState::Available, StatusReason::None);
    tx.send(overview_message(ServiceOverview {
        gateway: GatewayLink::Connected as i32,
        capabilities: vec![
            capability(Capability::Pinyin, ServiceState::Available, StatusReason::None, ""),
            capability(Capability::Speech, ServiceState::Available, StatusReason::None, ""),
        ],
        backends: vec![doubao, funasr, qwen],
        detail: String::new(),
        export: None,
    }))
    .await
    .unwrap();
    let state = wait_state(&helper.shots, "资源占用", |v| v["panel"]["total"].as_str().is_some_and(|t| !t.is_empty())).await;
    // CPU 只有一个后端有读数,内存是 480 MiB + 1.5 GiB;三个后端里两个有读数。
    assert_eq!(state["panel"]["total"], "CPU 230% · 内存 2.0 GiB", "{state}");
    assert_eq!(state["panel"]["totalNote"], "仅 2 / 3 个后端报告了读数", "{state}");
    let rows = panel_rows(&state);
    assert!(rows.iter().any(|r| r.ends_with("容器 · 本地 · CPU 230% · 内存 480 MiB / 512 MiB · 数据 8 MiB · 12 个进程")), "托盘提示照读资源占用：{rows:?}");
    assert_eq!(rows, row_texts(&state), "面板和托盘必须是同一份状态");
    keep_shot(&helper.shots, "tray-panel-usage.png");
}

/// 决策事件导出(决策 0049):Gateway 报告了缓冲占用,Gateway 那一行带上它,托盘提示和面板读同一份;没开导出的 Gateway 不带这一项。
#[tokio::test]
async fn the_status_panel_shows_the_decision_export_occupancy_on_the_gateway_row() {
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY_PANEL", "open")]).await;
    let (tx, _inbound, tray) = helper.open().await;
    assert!(tray);
    tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&helper.shots, "面板全绿", |v| v["panel"]["level"] == "ok" && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 6)).await;
    assert!(panel_rows(&state).iter().any(|r| r == "Gateway：在线"), "没开导出时 Gateway 行不带导出：{state}");

    let mut overview = healthy();
    overview.export = Some(pinshuo_proto::client::ExportStatus {
        buffered_events: 123,
        capacity_events: 5000,
        buffered_bytes: 212 * 1024,
        capacity_bytes: 16 << 20,
        total_events: 480,
        dropped_total: 3,
        collector_seen: true,
        collector_active: true,
    });
    tx.send(overview_message(overview)).await.unwrap();
    let want = "Gateway：在线 · 决策导出 缓冲 123 / 5000 条 · 212 KiB / 16 MiB · 累计 480 条 · 丢弃 3 条 · 收集服务在线";
    let state = wait_state(&helper.shots, "导出占用", |v| v["panel"]["rows"].as_array().is_some_and(|r| r.iter().any(|row| row["text"] == want))).await;
    assert_eq!(panel_rows(&state), row_texts(&state), "面板和托盘必须是同一份状态");
    assert_eq!(state["panel"]["level"], "ok", "导出占用只是展示,不改变整体状态：{state}");
    keep_shot(&helper.shots, "tray-panel-export.png");
}

/// 没有托盘开关时,面板不会自己出现:右键点图标才开。
#[tokio::test]
async fn the_status_panel_stays_closed_until_the_icon_is_right_clicked() {
    let helper = Helper::spawn(&[]).await;
    let state = wait_state(&helper.shots, "托盘就绪", |v| v["tooltip"] == "拼说：前端未连接").await;
    assert_eq!(state["panel"]["visible"], false, "{state}");
    assert_eq!(state["panel"]["opens"], 0);
    assert_eq!(state["settingsRequests"], 0);
}

struct TrayWatcher(mpsc::Sender<(String, String)>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl TrayWatcher {
    async fn register_status_notifier_item(&self, service: String, #[zbus(header)] header: zbus::message::Header<'_>) {
        let item = if service.starts_with('/') {
            (header.sender().unwrap().to_string(), service)
        } else {
            (service, "/StatusNotifierItem".into())
        };
        let _ = self.0.send(item).await;
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool { true }
}

type IconPixmaps = Vec<(i32, i32, Vec<u8>)>;

/// 无头 Wayland 里的托盘装置:测试扮演 StatusNotifierWatcher,拉起辅助进程,取到它注册的图标项。
struct TrayRig {
    _conn: zbus::Connection, // 保持 StatusNotifierWatcher 的连接
    item: zbus::Proxy<'static>,
    helper: Helper,
    tx: mpsc::Sender<FrontendMessage>,
    _inbound: Streaming<HelperMessage>,
}

async fn tray_rig() -> TrayRig {
    let display = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
        .join(std::env::var_os("WAYLAND_DISPLAY").unwrap());
    let (registered, mut items) = mpsc::channel(4);
    let conn = zbus::connection::Builder::session().unwrap()
        .name("org.kde.StatusNotifierWatcher").unwrap()
        .serve_at("/StatusNotifierWatcher", TrayWatcher(registered)).unwrap()
        .build().await.unwrap();
    let helper = Helper::spawn(&[("WAYLAND_DISPLAY", display.to_str().unwrap())]).await;
    let (service, path) = tokio::time::timeout(Duration::from_secs(12), items.recv())
        .await.expect("Qt 没有注册托盘图标").unwrap();
    let item: zbus::Proxy<'static> = zbus::proxy::Builder::new(&conn)
        .destination(service.clone()).unwrap()
        .path(path).unwrap()
        .interface("org.kde.StatusNotifierItem").unwrap()
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build().await.unwrap();
    let (tx, _inbound, tray) = helper.open().await;
    assert!(tray);
    TrayRig { _conn: conn, item, helper, tx, _inbound }
}

impl TrayRig {
    /// 像桌面那样右键点一下图标:Plasma 对没有菜单的 StatusNotifierItem 调用 ContextMenu(x, y)。
    async fn right_click(&self) {
        let _: () = self.item.call("ContextMenu", &(0_i32, 0_i32)).await.expect("ContextMenu 调用失败");
    }

    /// 左键点一下图标:StatusNotifierItem 的 Activate。
    async fn left_click(&self) {
        let _: () = self.item.call("Activate", &(0_i32, 0_i32)).await.expect("Activate 调用失败");
    }
}

/// 图标本身:桌面收到可用的图标,Gateway 离线后换新图标;托盘不再导出原生菜单(右键是状态面板);左键点图标什么也不发生。
#[tokio::test]
#[ignore = "需要无头 Wayland 和独立的 D-Bus 会话"]
async fn wayland_tray_exports_the_icon_without_a_native_menu() {
    let rig = tray_rig().await;
    let (item, helper, tx) = (&rig.item, &rig.helper, &rig.tx);

    tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&helper.shots, "在线", |v| v["level"] == "ok").await;
    assert_eq!(state["available"], true);
    let online: IconPixmaps = item.get_property("IconPixmap").await.unwrap();
    assert!(online.iter().any(|(_, _, argb)| argb.iter().any(|byte| *byte != 0)), "桌面应收到可用的图标");
    let menu_path: OwnedObjectPath = item.get_property("Menu").await.unwrap();
    assert!(!menu_path.as_str().contains("MenuBar"), "托盘不应再导出原生菜单：{menu_path}");

    // 左键:没有任何效果(不开面板,不开设置)。
    rig.left_click().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let state = wait_state(&helper.shots, "托盘就绪", |v| v["level"] == "ok").await;
    assert_eq!(state["panel"]["visible"], false, "左键不应打开面板：{state}");
    assert_eq!(state["panel"]["opens"], 0);
    assert_eq!(state["settingsRequests"], 0, "左键不应打开设置");

    tx.send(overview_message(ServiceOverview { gateway: GatewayLink::Unreachable as i32, ..Default::default() })).await.unwrap();
    wait_state(&helper.shots, "离线", |v| v["level"] == "down").await;
    let offline: IconPixmaps = item.get_property("IconPixmap").await.unwrap();
    assert_ne!(offline, online, "Gateway 离线后桌面应收到新图标");
}

/// 右键点图标(ContextMenu)打开状态面板:没有托盘位置时也能开(weston 没有覆盖层,sway 是 layer-shell)。
/// 面板与托盘状态同一份;开着时 Gateway 断开,旧的后端状态立刻清掉;再点一下关闭;关闭后重开看到的是当前状态。
#[tokio::test]
#[ignore = "需要无头 Wayland 和独立的 D-Bus 会话"]
async fn wayland_tray_right_click_toggles_the_status_panel() {
    let rig = tray_rig().await;
    rig.tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&rig.helper.shots, "在线", |v| v["level"] == "ok").await;
    assert_eq!(state["panel"]["visible"], false, "没点图标时面板不应出现：{state}");

    // 右键点图标:面板打开,内容就是托盘的状态行,各行有色点。
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "面板打开", |v| v["panel"]["visible"] == true && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 6)).await;
    assert_eq!(state["panel"]["opens"], 1);
    assert_eq!(panel_rows(&state), row_texts(&state), "面板和托盘必须是同一份状态");
    assert!(panel_dots(&state).iter().all(|c| c == GREEN), "{state}");
    assert!(state["panel"]["width"].as_f64().unwrap() > 200.0 && state["panel"]["height"].as_f64().unwrap() > 150.0, "面板应有实际大小：{state}");
    assert_eq!(state["settingsRequests"], 0, "点图标是开面板，不是直接开设置");

    // 面板开着时 Gateway 断开:旧的拼音、语音和后端状态立刻没有了。
    rig.tx.send(overview_message(ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: "连不上 Gateway".into(), ..healthy() })).await.unwrap();
    let state = wait_state(&rig.helper.shots, "面板显示 Gateway 断开", |v| v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 2)).await;
    assert_eq!(panel_rows(&state), vec!["前端：已连接".to_string(), "Gateway：连不上，正在重连（连不上 Gateway）".to_string()], "{state}");
    assert_eq!(state["panel"]["visible"], true);
    assert_eq!(state["panel"]["opens"], 1);

    // 再点一下:关闭。
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "面板关闭", |v| v["panel"]["visible"] == false).await;
    assert_eq!(state["panel"]["lastClose"], "toggle");
    assert_eq!(state["panel"]["closes"], 1);

    // 关着的时候状态恢复;再点开,看到的是当前状态,不是上次的旧状态。
    rig.tx.send(overview_message(healthy())).await.unwrap();
    wait_state(&rig.helper.shots, "状态恢复", |v| v["level"] == "ok").await;
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "面板再次打开", |v| v["panel"]["visible"] == true && v["panel"]["opens"] == 2).await;
    assert_eq!(panel_rows(&state), row_texts(&state));
    assert_eq!(panel_rows(&state).len(), 6, "{state}");
    assert_eq!(state["settingsRequests"], 0);
}

/// sway(layer-shell)里用真的指针:没有 KWin 时面板贴在所在输出的右下角(托盘不报告图标位置,取不到指针位置时的兜底);点 ✕ 关闭;点"打开设置…"打开设置窗口并收起面板。
#[tokio::test]
#[ignore = "需要无头 sway 和独立的 D-Bus 会话"]
async fn wayland_tray_panel_buttons_work_with_a_real_pointer() {
    use crate::session_tests::overlay_tests::{sway_json, wait_until, Shot, VirtualPointer, SETTINGS_TITLE};
    let rig = tray_rig().await;
    let mut pointer = VirtualPointer::start();
    rig.tx.send(overview_message(healthy())).await.unwrap();
    wait_state(&rig.helper.shots, "在线", |v| v["level"] == "ok").await;
    assert!(!sway_json("get_tree").contains(SETTINGS_TITLE), "还没请求就有设置窗口");

    // 点图标:屏幕上出现面板,在右下角,离输出边缘 12 像素。
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "面板打开", |v| v["panel"]["visible"] == true).await;
    tokio::time::sleep(Duration::from_millis(700)).await; // 等合成器把面板画出来
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有面板");
    let (width, height) = (x1 + 1 - x0, y1 + 1 - y0);
    assert!((width as f64 - state["panel"]["width"].as_f64().unwrap()).abs() <= 2.0, "面板宽 {width}，状态里是 {}", state["panel"]["width"]);
    assert!((height as f64 - state["panel"]["height"].as_f64().unwrap()).abs() <= 2.0, "面板高 {height}，状态里是 {}", state["panel"]["height"]);
    assert!([1280usize, 2560].iter().any(|edge| (x1 + 1 + 12).abs_diff(*edge) <= 2), "右缘应离输出边缘 12 像素：右缘 {}", x1 + 1);
    assert!((y1 + 1 + 12).abs_diff(720) <= 2, "下沿应离输出下沿 12 像素：下沿 {}", y1 + 1);

    // 点 ✕:关闭。
    let button = |state: &Value, which: &str| {
        let b = &state["panel"][which];
        ((b["x"].as_f64().unwrap() + b["width"].as_f64().unwrap() / 2.0) as usize, (b["y"].as_f64().unwrap() + b["height"].as_f64().unwrap() / 2.0) as usize)
    };
    let (bx, by) = button(&state, "closeButton");
    pointer.click(x0 + bx, y0 + by).await;
    let state = wait_state(&rig.helper.shots, "点 ✕ 后面板关闭", |v| v["panel"]["visible"] == false).await;
    assert_eq!(state["panel"]["lastClose"], "button");
    assert_eq!(state["settingsRequests"], 0, "点 ✕ 不应打开设置");

    // 再点图标打开,点"打开设置…":设置窗口出现,面板收起。
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "面板再次打开", |v| v["panel"]["visible"] == true && v["panel"]["opens"] == 2).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let (x0, y0, _, _) = Shot::take().bright_box().expect("屏幕上没有面板");
    let (bx, by) = button(&state, "settingsButton");
    pointer.click(x0 + bx, y0 + by).await;
    wait_until("点“打开设置…”后设置窗口出现", || sway_json("get_tree").contains(SETTINGS_TITLE)).await;
    let state = wait_state(&rig.helper.shots, "设置入口收起面板", |v| v["panel"]["visible"] == false && v["settingsRequests"] == 1).await;
    assert_eq!(state["panel"]["lastClose"], "settings");
    assert_eq!(sway_json("get_tree").matches(SETTINGS_TITLE).count(), 1);
}
