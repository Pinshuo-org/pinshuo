//! End-to-end tray tests: start the real helper process (Qt offscreen + software rendering) and send `ServiceOverview` over the UI protocol,
//! and check what the tray shows right now (`tray-state.json`, which QML writes once content settles). The offscreen platform has no system tray,
//! so Wayland tests check the real StatusNotifierItem over an isolated D-Bus session and send `ContextMenu` (right-click) and `Activate` (left-click, no effect) to the icon, as a desktop would,
//! and check the status panel's open, live update, close and settings entry (weston falls back to no overlay, sway uses layer-shell); run by the container's overlay target.
//! The pure state-model logic is in `overview.rs`, the icon in `tray.rs`. Needs the Qt runtime, so it runs in a container.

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
        let child = command.spawn().expect("cannot start pinshuo-ui");
        let helper = Helper { child, socket, shots, _dir: dir };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !helper.socket.exists() {
            assert!(Instant::now() < deadline, "helper did not start listening within 20 seconds");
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
            .expect("cannot connect to the helper")
    }

    /// Open a session as the frontend. Returns the sender, the receive stream, and the `tray` capability from Hello.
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
        let mut inbound = client.session(ReceiverStream::new(rx)).await.expect("cannot open Session").into_inner();
        let tray = match inbound.message().await.unwrap().unwrap().message.unwrap() {
            helper_message::Message::Hello(h) => h.features.expect("Hello is missing features").tray,
            other => panic!("expected HelperHello, got {other:?}"),
        };
        (tx, inbound, tray)
    }
}

fn app_binary() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    let path = target.join("debug").join("pinshuo-ui");
    assert!(path.exists(), "cannot find {}; run cargo build first", path.display());
    path
}

/// Wait until the tray state meets the condition (the state file is rewritten after content settles).
async fn wait_state(dir: &Path, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let path = dir.join("tray-state.json");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            if ok(&v) {
                return v;
            }
        }
        assert!(Instant::now() < deadline, "tray did not become '{what}' within 12 seconds: {}", std::fs::read_to_string(&path).unwrap_or_default());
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
        lifecycle_hooks: None,
    }
}

#[tokio::test]
async fn the_tray_follows_the_frontend_and_the_gateway() {
    let helper = Helper::spawn(&[]).await;

    // No frontend yet: the tray still exists, so the frontend is not connected.
    let state = wait_state(&helper.shots, "frontend not connected", |v| v["tooltip"] == "拼说：前端未连接").await;
    assert_eq!(state["level"], "unknown");
    assert_eq!(state["enabled"], true);
    assert!(row_texts(&state)[0].contains("前端：未连接"), "{state}");

    // Frontend connected, nothing sent yet: Gateway is still being checked.
    let (tx, inbound, tray) = helper.open().await;
    assert!(tray, "the helper must report the tray capability, or the frontend will not send state");
    let state = wait_state(&helper.shots, "frontend connected", |v| v["tooltip"] == "拼说：正在检查 Gateway").await;
    assert_eq!(state["level"], "unknown");

    // Gateway online, both backends running.
    tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&helper.shots, "all normal", |v| v["level"] == "ok").await;
    assert_eq!(state["tooltip"], "拼说：正常，2 个后端在运行");
    let rows = row_texts(&state);
    assert!(rows.contains(&"Gateway：在线".to_string()), "{rows:?}");
    assert!(rows.contains(&"拼音：可用".to_string()), "{rows:?}");
    assert!(rows.contains(&"豆包：运行中（用于语音） · 容器 · 本地".to_string()), "{rows:?}");
    assert!(rows.contains(&"Fun-ASR：运行中（用于语音） · 容器 · 本地".to_string()), "{rows:?}");

    // One backend went down: yellow, listed one by one.
    let mut partly = healthy();
    partly.backends[1] = backend("funasr", false, ServiceState::Unavailable, StatusReason::Unreachable);
    tx.send(overview_message(partly)).await.unwrap();
    let state = wait_state(&helper.shots, "a backend is not running", |v| v["level"] == "warn").await;
    assert_eq!(state["tooltip"], "拼说：1/2 个后端在运行");
    assert!(row_texts(&state).contains(&"Fun-ASR：未运行（连不上） · 容器 · 本地".to_string()), "{state}");

    // Gateway unreachable: red, old capabilities and backends are no longer shown.
    tx.send(overview_message(ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: "连不上 Gateway".into(), ..healthy() })).await.unwrap();
    let state = wait_state(&helper.shots, "Gateway unreachable", |v| v["level"] == "down").await;
    assert_eq!(state["tooltip"], "拼说：Gateway 连不上");
    let rows = row_texts(&state);
    assert_eq!(rows, vec!["前端：已连接".to_string(), "Gateway：连不上，正在重连（连不上 Gateway）".to_string()]);

    // A new session replaces the tray state first; when it disconnects, the original still-connected session takes over again.
    let (another_tx, another_inbound, _) = helper.open().await;
    another_tx.send(overview_message(healthy())).await.unwrap();
    wait_state(&helper.shots, "second session reports online", |v| v["level"] == "ok").await;
    drop(another_tx);
    drop(another_inbound);
    wait_state(&helper.shots, "back to the still-online frontend", |v| v["level"] == "down").await;

    // Frontend gone (exited or crashed): the old Gateway state is no longer shown.
    drop(tx);
    drop(inbound);
    let state = wait_state(&helper.shots, "frontend not connected", |v| v["tooltip"] == "拼说：前端未连接").await;
    assert_eq!(state["level"], "unknown");
    assert!(!row_texts(&state).iter().any(|r| r.contains("Gateway：连不上")), "old state must be cleared: {state}");
}

#[tokio::test]
async fn the_environment_switch_turns_the_tray_off() {
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY", "off")]).await;
    let (_tx, _inbound, tray) = helper.open().await;
    assert!(!tray, "the tray must not claim the tray capability when it is turned off");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!helper.shots.join("tray-state.json").exists(), "the tray UI must not load when the tray is turned off");
}

fn panel_rows(state: &Value) -> Vec<String> {
    state["panel"]["rows"].as_array().unwrap().iter().map(|r| r["text"].as_str().unwrap().to_string()).collect()
}

fn panel_dots(state: &Value) -> Vec<String> {
    state["panel"]["rows"].as_array().unwrap().iter().map(|r| r["color"].as_str().unwrap().to_string()).collect()
}

/// When PINSHUO_UI_TEST_SHOTS=<dir> is set, keep the rendered panel images for visual inspection (rendering is async, so wait a bit before copying).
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

/// Status panel open (test switch PINSHUO_UI_TRAY_PANEL=open; the offscreen platform has no tray, so the icon cannot be clicked):
/// the panel and the native menu read the same state; each row has text and a matching colored dot; it refreshes in place when the state changes, and clears the old backend state when the Gateway disconnects.
#[tokio::test]
async fn the_status_panel_follows_the_frontend_and_the_gateway() {
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY_PANEL", "open")]).await;

    // Frontend not connected yet: the panel is open, which means the frontend is not connected; grey dot.
    let state = wait_state(&helper.shots, "panel shows frontend not connected", |v| v["panel"]["visible"] == true && v["tooltip"] == "拼说：前端未连接").await;
    assert_eq!(state["panel"]["opens"], 1, "{state}");
    assert_eq!(state["panel"]["summary"], "拼说：前端未连接");
    assert_eq!(panel_rows(&state), row_texts(&state), "panel and tray must show the same state");
    assert!(panel_dots(&state).iter().all(|c| c == GRAY), "{state}");
    assert_eq!(state["panel"]["headerDot"], GRAY);
    assert_eq!(state["panel"]["mood"], "unknown", "the unknown mood is used when the frontend is not connected: {state}");
    assert_eq!(state["panel"]["moodReady"], true, "the title-area image should load (it is in qrc): {state}");
    // The small illustrations before each link's name (the frontend and Gateway links) and the gear on the settings button must both load.
    assert_eq!(state["panel"]["glyphs"]["want"], 2, "{state}");
    assert_eq!(state["panel"]["glyphs"]["ready"], 2, "the link illustrations should load (they are in qrc): {state}");
    assert_eq!(state["panel"]["glyphs"]["settings"], true, "{state}");
    // The two buttons in the panel (✕, 打开设置…) must be reachable by keyboard, not only by mouse area.
    assert_eq!(state["panel"]["tabStops"], serde_json::json!({ "close": true, "settings": true }), "{state}");
    keep_shot(&helper.shots, "tray-panel-unknown.png");

    // Frontend connected, Gateway online, both backends running: all green; the text includes the frontend, Gateway, pinyin, speech and each provider.
    let (tx, inbound, tray) = helper.open().await;
    assert!(tray);
    tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&helper.shots, "panel all green", |v| v["panel"]["level"] == "ok" && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 6)).await;
    let rows = panel_rows(&state);
    for wanted in ["前端：已连接", "Gateway：在线", "拼音：可用", "语音：可用", "豆包：运行中（用于语音） · 容器 · 本地", "Fun-ASR：运行中（用于语音） · 容器 · 本地"] {
        assert!(rows.contains(&wanted.to_string()), "panel is missing '{wanted}':{rows:?}");
    }
    assert_eq!(rows, row_texts(&state));
    assert!(panel_dots(&state).iter().all(|c| c == GREEN), "{state}");
    assert_eq!(state["panel"]["summary"], "拼说：正常，2 个后端在运行");
    assert_eq!(state["panel"]["headerDot"], GREEN);
    assert_eq!(state["panel"]["mood"], "ok", "{state}");
    assert_eq!(state["panel"]["moodReady"], true, "{state}");
    let glyphs = &state["panel"]["glyphs"];
    assert!(glyphs["want"].as_u64().unwrap_or(0) >= 4, "frontend, Gateway, pinyin and speech links should all have illustrations: {state}");
    assert_eq!(glyphs["ready"], glyphs["want"], "{state}");
    assert!(helper.shots.join("tray-panel.png").exists(), "the panel should render tray-panel.png");
    keep_shot(&helper.shots, "tray-panel-ok.png");

    // A backend went down: with the panel open it turns yellow in place (overall degraded), and the offline row turns red with the reason written out; no reopening needed.
    let mut partly = healthy();
    partly.backends[1] = backend("funasr", false, ServiceState::Unavailable, StatusReason::Unreachable);
    tx.send(overview_message(partly)).await.unwrap();
    let state = wait_state(&helper.shots, "panel turns yellow", |v| v["panel"]["level"] == "warn").await;
    let rows = panel_rows(&state);
    keep_shot(&helper.shots, "tray-panel-warn.png");
    let funasr = rows.iter().position(|r| r == "Fun-ASR：未运行（连不上） · 容器 · 本地").unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(panel_dots(&state)[funasr], RED, "{state}");
    assert_eq!(panel_dots(&state).iter().filter(|c| *c == GREEN).count(), 5, "the other five rows are still green: {state}");
    assert_eq!(state["panel"]["opens"], 1, "a state update must not reopen the panel");
    assert_eq!(state["panel"]["headerDot"], YELLOW);
    assert_eq!(state["panel"]["mood"], "warn", "{state}");
    assert_eq!(state["panel"]["moodReady"], true, "{state}");

    // Capability unavailable: that row is red.
    let mut down = healthy();
    down.capabilities[1] = capability(Capability::Speech, ServiceState::Unavailable, StatusReason::Failed, "");
    tx.send(overview_message(down)).await.unwrap();
    let state = wait_state(&helper.shots, "speech red", |v| v["panel"]["rows"].as_array().is_some_and(|r| r.iter().any(|r| r["text"].as_str().is_some_and(|t| t.starts_with("语音：不可用"))))).await;
    let speech = panel_rows(&state).iter().position(|r| r.starts_with("语音：不可用")).unwrap();
    assert_eq!(panel_dots(&state)[speech], RED, "{state}");

    // Gateway unreachable: the old capabilities and backends in the panel are cleared at once, leaving only the frontend and Gateway rows, in red.
    tx.send(overview_message(ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: "连不上 Gateway".into(), ..healthy() })).await.unwrap();
    let state = wait_state(&helper.shots, "panel shows Gateway disconnected", |v| v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 2)).await;
    assert_eq!(panel_rows(&state), vec!["前端：已连接".to_string(), "Gateway：连不上，正在重连（连不上 Gateway）".to_string()], "{state}");
    assert_eq!(panel_dots(&state)[1], RED);
    assert_eq!(state["panel"]["headerDot"], RED);
    assert_eq!(state["panel"]["mood"], "down", "{state}");
    assert_eq!(state["panel"]["moodReady"], true, "{state}");
    keep_shot(&helper.shots, "tray-panel-gateway-down.png");

    // Recovers after reconnecting.
    tx.send(overview_message(healthy())).await.unwrap();
    wait_state(&helper.shots, "recovered after reconnecting", |v| v["panel"]["level"] == "ok" && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 6)).await;

    // Frontend gone: the panel goes back to frontend not connected, with no old state.
    drop(tx);
    drop(inbound);
    let state = wait_state(&helper.shots, "frontend not connected", |v| v["panel"]["summary"] == "拼说：前端未连接").await;
    assert!(!panel_rows(&state).iter().any(|r| r.contains("Gateway：在线")), "old state must be cleared: {state}");
    assert!(panel_dots(&state).iter().all(|c| c == GRAY));
    assert_eq!(state["panel"]["visible"], true);
}

/// Link diagram: backends hang under the capability they serve. A backend serving two capabilities is drawn in both places but counted as one row in the state;
/// a backend under no capability (never connected, capability unknown) goes into "其他后端" and still gets a row.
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
        lifecycle_hooks: None,
    }))
    .await
    .unwrap();
    let state = wait_state(&helper.shots, "link diagram", |v| v["panel"]["level"] == "warn" && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 7)).await;
    assert_eq!(panel_rows(&state), row_texts(&state), "each state counts as one row, in the same order as the tray: {state}");
    let dots = panel_dots(&state);
    let at = |text: &str| panel_rows(&state).iter().position(|r| r.starts_with(text)).unwrap_or_else(|| panic!("missing '{text}':{state}"));
    assert_eq!(dots[at("豆包")], GREEN);
    assert_eq!(dots[at("Fun-ASR")], RED);
    assert_eq!(dots[at("mystery")], RED, "unknown backends also appear in the panel: {state}");
    assert_eq!(dots[at("语音")], YELLOW);
    assert_eq!(state["panel"]["headerDot"], YELLOW);
    keep_shot(&helper.shots, "tray-panel-chain.png");
}

/// Resource usage: each backend has a meter, with a total in the title area; backends with no readings take no space, and the total states how many backends reported readings.
/// Picture to inspect by eye is tray-panel-usage.png (PINSHUO_UI_TEST_SHOTS).
#[tokio::test]
async fn the_status_panel_shows_what_the_backends_consume() {
    const MIB: u64 = 1024 * 1024;
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY_PANEL", "open")]).await;
    let (tx, _inbound, tray) = helper.open().await;
    assert!(tray);
    let mut doubao = backend("doubao", true, ServiceState::Available, StatusReason::None);
    doubao.capabilities = vec![Capability::Pinyin as i32, Capability::Speech as i32];
    // Has a limit and memory is above 90%: the bar switches to a warning color and shows "内存接近上限".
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
    // No limit and no CPU reading: only the memory figure is written, no bar.
    let mut funasr = backend("funasr", true, ServiceState::Available, StatusReason::None);
    funasr.resources = Some(BackendResources { has_memory: true, memory_bytes: 3 * 1024 * MIB / 2, ..Default::default() });
    // Nothing reported: takes no space.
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
        lifecycle_hooks: None,
    }))
    .await
    .unwrap();
    let state = wait_state(&helper.shots, "resource usage", |v| v["panel"]["total"].as_str().is_some_and(|t| !t.is_empty())).await;
    // Only one backend has a CPU reading; memory is 480 MiB + 1.5 GiB; two of the three backends have readings.
    assert_eq!(state["panel"]["total"], "CPU 230% · 内存 2.0 GiB", "{state}");
    assert_eq!(state["panel"]["totalNote"], "仅 2 / 3 个后端报告了读数", "{state}");
    let rows = panel_rows(&state);
    assert!(rows.iter().any(|r| r.ends_with("容器 · 本地 · CPU 230% · 内存 480 MiB / 512 MiB · 数据 8 MiB · 12 个进程")), "the tray tooltip still reads resource usage: {rows:?}");
    assert_eq!(rows, row_texts(&state), "panel and tray must show the same state");
    keep_shot(&helper.shots, "tray-panel-usage.png");
}

/// Decision event export (decision 0049): the Gateway reports buffer usage and its row includes it; the tray tooltip and panel read the same data; a Gateway without export enabled does not include this item.
#[tokio::test]
async fn the_status_panel_shows_the_decision_export_occupancy_on_the_gateway_row() {
    let helper = Helper::spawn(&[("PINSHUO_UI_TRAY_PANEL", "open")]).await;
    let (tx, _inbound, tray) = helper.open().await;
    assert!(tray);
    tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&helper.shots, "panel all green", |v| v["panel"]["level"] == "ok" && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 6)).await;
    assert!(panel_rows(&state).iter().any(|r| r == "Gateway：在线"), "the Gateway row has no export info when export is off: {state}");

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
    let state = wait_state(&helper.shots, "export usage", |v| v["panel"]["rows"].as_array().is_some_and(|r| r.iter().any(|row| row["text"] == want))).await;
    assert_eq!(panel_rows(&state), row_texts(&state), "面板和托盘必须是同一份状态");
    assert_eq!(state["panel"]["level"], "ok", "export usage is display only and does not change the overall state: {state}");
    keep_shot(&helper.shots, "tray-panel-export.png");
}

/// With the tray switch off, the panel does not appear on its own: right-click the icon to open it.
#[tokio::test]
async fn the_status_panel_stays_closed_until_the_icon_is_right_clicked() {
    let helper = Helper::spawn(&[]).await;
    let state = wait_state(&helper.shots, "tray ready", |v| v["tooltip"] == "拼说：前端未连接").await;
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

/// Tray rig in headless Wayland: the test plays StatusNotifierWatcher, starts the helper, and gets the icon item it registers.
struct TrayRig {
    _conn: zbus::Connection, // keeps the StatusNotifierWatcher connection alive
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
        .await.expect("Qt did not register a tray icon").unwrap();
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
    /// Right-click the icon as the desktop does: Plasma calls ContextMenu(x, y) on a StatusNotifierItem that has no menu.
    async fn right_click(&self) {
        let _: () = self.item.call("ContextMenu", &(0_i32, 0_i32)).await.expect("ContextMenu call failed");
    }

    /// Left-click the icon: StatusNotifierItem's Activate.
    async fn left_click(&self) {
        let _: () = self.item.call("Activate", &(0_i32, 0_i32)).await.expect("Activate call failed");
    }
}

/// The icon itself: the desktop gets a usable icon, and a new one after the Gateway goes offline; the tray no longer exports a native menu (right-click is the status panel); left-clicking the icon does nothing.
#[tokio::test]
#[ignore = "需要无头 Wayland 和独立的 D-Bus 会话"]
async fn wayland_tray_exports_the_icon_without_a_native_menu() {
    let rig = tray_rig().await;
    let (item, helper, tx) = (&rig.item, &rig.helper, &rig.tx);

    tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&helper.shots, "online", |v| v["level"] == "ok").await;
    assert_eq!(state["available"], true);
    let online: IconPixmaps = item.get_property("IconPixmap").await.unwrap();
    assert!(online.iter().any(|(_, _, argb)| argb.iter().any(|byte| *byte != 0)), "the desktop should receive a usable icon");
    let menu_path: OwnedObjectPath = item.get_property("Menu").await.unwrap();
    assert!(!menu_path.as_str().contains("MenuBar"), "the tray should no longer export a native menu: {menu_path}");

    // Left click: no effect (no panel, no settings).
    rig.left_click().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let state = wait_state(&helper.shots, "tray ready", |v| v["level"] == "ok").await;
    assert_eq!(state["panel"]["visible"], false, "left click should not open the panel: {state}");
    assert_eq!(state["panel"]["opens"], 0);
    assert_eq!(state["settingsRequests"], 0, "left click should not open settings");

    tx.send(overview_message(ServiceOverview { gateway: GatewayLink::Unreachable as i32, ..Default::default() })).await.unwrap();
    wait_state(&helper.shots, "offline", |v| v["level"] == "down").await;
    let offline: IconPixmaps = item.get_property("IconPixmap").await.unwrap();
    assert_ne!(offline, online, "the desktop should receive a new icon after the Gateway goes offline");
}

/// Right-click the icon (ContextMenu) to open the status panel: it also opens when there is no tray position (weston has no overlay, sway is layer-shell).
/// The panel and tray share the same state; with it open, if the Gateway disconnects the old backend state is cleared at once; click again to close; reopening after closing shows the current state.
#[tokio::test]
#[ignore = "需要无头 Wayland 和独立的 D-Bus 会话"]
async fn wayland_tray_right_click_toggles_the_status_panel() {
    let rig = tray_rig().await;
    rig.tx.send(overview_message(healthy())).await.unwrap();
    let state = wait_state(&rig.helper.shots, "online", |v| v["level"] == "ok").await;
    assert_eq!(state["panel"]["visible"], false, "the panel should not appear without clicking the icon: {state}");

    // Right-click the icon: the panel opens, with the tray's status rows and colored dots.
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "panel open", |v| v["panel"]["visible"] == true && v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 6)).await;
    assert_eq!(state["panel"]["opens"], 1);
    assert_eq!(panel_rows(&state), row_texts(&state), "面板和托盘必须是同一份状态");
    assert!(panel_dots(&state).iter().all(|c| c == GREEN), "{state}");
    assert!(state["panel"]["width"].as_f64().unwrap() > 200.0 && state["panel"]["height"].as_f64().unwrap() > 150.0, "the panel should have a real size: {state}");
    assert_eq!(state["settingsRequests"], 0, "clicking the icon opens the panel, not settings directly");

    // Gateway disconnects with the panel open: the old pinyin, speech and backend state is gone at once.
    rig.tx.send(overview_message(ServiceOverview { gateway: GatewayLink::Unreachable as i32, detail: "连不上 Gateway".into(), ..healthy() })).await.unwrap();
    let state = wait_state(&rig.helper.shots, "panel shows Gateway disconnected", |v| v["panel"]["rows"].as_array().is_some_and(|r| r.len() == 2)).await;
    assert_eq!(panel_rows(&state), vec!["前端：已连接".to_string(), "Gateway：连不上，正在重连（连不上 Gateway）".to_string()], "{state}");
    assert_eq!(state["panel"]["visible"], true);
    assert_eq!(state["panel"]["opens"], 1);

    // Click again: close.
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "panel closed", |v| v["panel"]["visible"] == false).await;
    assert_eq!(state["panel"]["lastClose"], "toggle");
    assert_eq!(state["panel"]["closes"], 1);

    // State recovers while closed; reopen it to see the current state, not the old one from last time.
    rig.tx.send(overview_message(healthy())).await.unwrap();
    wait_state(&rig.helper.shots, "state recovered", |v| v["level"] == "ok").await;
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "panel reopened", |v| v["panel"]["visible"] == true && v["panel"]["opens"] == 2).await;
    assert_eq!(panel_rows(&state), row_texts(&state));
    assert_eq!(panel_rows(&state).len(), 6, "{state}");
    assert_eq!(state["settingsRequests"], 0);
}

/// Real pointer in sway (layer-shell): without KWin the panel sticks to the bottom-right corner of its output (the fallback when the tray does not report the icon position and the pointer position is unknown); click ✕ to close; click "打开设置…" to open the settings window and hide the panel.
#[tokio::test]
#[ignore = "需要无头 sway 和独立的 D-Bus 会话"]
async fn wayland_tray_panel_buttons_work_with_a_real_pointer() {
    use crate::session_tests::overlay_tests::{sway_json, wait_until, Shot, VirtualPointer, SETTINGS_TITLE};
    let rig = tray_rig().await;
    let mut pointer = VirtualPointer::start();
    rig.tx.send(overview_message(healthy())).await.unwrap();
    wait_state(&rig.helper.shots, "online", |v| v["level"] == "ok").await;
    assert!(!sway_json("get_tree").contains(SETTINGS_TITLE), "settings window exists before any request");

    // Click the icon: the panel appears on screen at the bottom-right, 12 px from the output edges.
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "面板打开", |v| v["panel"]["visible"] == true).await;
    tokio::time::sleep(Duration::from_millis(700)).await; // wait for the compositor to draw the panel
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("no panel on screen");
    let (width, height) = (x1 + 1 - x0, y1 + 1 - y0);
    assert!((width as f64 - state["panel"]["width"].as_f64().unwrap()).abs() <= 2.0, "panel width {width}, state has {}", state["panel"]["width"]);
    assert!((height as f64 - state["panel"]["height"].as_f64().unwrap()).abs() <= 2.0, "panel height {height}, state has {}", state["panel"]["height"]);
    assert!([1280usize, 2560].iter().any(|edge| (x1 + 1 + 12).abs_diff(*edge) <= 2), "right edge should be 12 px from the output edge: right edge {}", x1 + 1);
    assert!((y1 + 1 + 12).abs_diff(720) <= 2, "bottom edge should be 12 px from the output bottom: bottom edge {}", y1 + 1);

    // Click ✕: close.
    let button = |state: &Value, which: &str| {
        let b = &state["panel"][which];
        ((b["x"].as_f64().unwrap() + b["width"].as_f64().unwrap() / 2.0) as usize, (b["y"].as_f64().unwrap() + b["height"].as_f64().unwrap() / 2.0) as usize)
    };
    let (bx, by) = button(&state, "closeButton");
    pointer.click(x0 + bx, y0 + by).await;
    let state = wait_state(&rig.helper.shots, "panel closed after clicking ✕", |v| v["panel"]["visible"] == false).await;
    assert_eq!(state["panel"]["lastClose"], "button");
    assert_eq!(state["settingsRequests"], 0, "clicking ✕ should not open settings");

    // Click the icon to open it again, then click "打开设置…": the settings window appears and the panel hides.
    rig.right_click().await;
    let state = wait_state(&rig.helper.shots, "panel reopened", |v| v["panel"]["visible"] == true && v["panel"]["opens"] == 2).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    let (x0, y0, _, _) = Shot::take().bright_box().expect("no panel on screen");
    let (bx, by) = button(&state, "settingsButton");
    pointer.click(x0 + bx, y0 + by).await;
    wait_until("settings window appears after clicking “打开设置…”", || sway_json("get_tree").contains(SETTINGS_TITLE)).await;
    let state = wait_state(&rig.helper.shots, "settings entry hides the panel", |v| v["panel"]["visible"] == false && v["settingsRequests"] == 1).await;
    assert_eq!(state["panel"]["lastClose"], "settings");
    assert_eq!(sway_json("get_tree").matches(SETTINGS_TITLE).count(), 1);
}
