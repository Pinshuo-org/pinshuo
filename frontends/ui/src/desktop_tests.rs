//! Windows 真实桌面验证(全部 `#[ignore]`):拉起不带 offscreen 的辅助进程,经命名管道发候选卡片、悬浮工具栏和托盘状态,
//! 然后按 `PINSHUO_DESKTOP_HOLD_SECS`(默认 45)保持连接,让外面的脚本(`tests/desktop-windows.ps1`)检查窗口样式、
//! 前台窗口有没有被抢、点击是否穿透、托盘右键,并截图。必须在交互式桌面会话里跑,窗口会出现在屏幕上。
//!
//! 运行:`cargo test desktop_ -- --ignored --nocapture`(先 `cargo build`)。

use super::*;
use pinshuo_proto::client::{BackendStatus, Capability, CapabilityStatus, HostLocation, HostingMode, ServiceState, StatusReason};
use pinshuo_proto::ui::{GatewayLink, Placement, Rect, ServiceOverview, Toolbar};

fn overview() -> ServiceOverview {
    let capability = |which: Capability| CapabilityStatus { capability: which as i32, state: ServiceState::Available as i32, reason: StatusReason::None as i32, detail: String::new(), usable: true };
    ServiceOverview {
        gateway: GatewayLink::Connected as i32,
        capabilities: vec![capability(Capability::Pinyin), capability(Capability::Speech)],
        backends: vec![BackendStatus {
            backend_id: "doubao".into(),
            engine_id: "doubao".into(),
            capabilities: vec![Capability::Speech as i32],
            connected: true,
            state: ServiceState::Available as i32,
            reason: StatusReason::None as i32,
            detail: String::new(),
            hosting: HostingMode::Container as i32,
            location: HostLocation::Local as i32,
            resources: None,
            traffic: None,
        }],
        detail: String::new(),
        export: None,
    }
}

#[tokio::test]
#[ignore]
async fn desktop_overlay_toolbar_and_tray_on_a_real_windows_desktop() {
    let hold: u64 = std::env::var("PINSHUO_DESKTOP_HOLD_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(45);
    let pipe = PathBuf::from(format!(r"\\.\pipe\pinshuo-ui-desktop-test-{}", std::process::id()));
    let cfg = tempfile::tempdir().unwrap();
    let log = std::env::var_os("PINSHUO_DESKTOP_LOG").map(PathBuf::from).unwrap_or_else(|| cfg.path().join("helper.log"));
    let mut child = Command::new(app_binary())
        .arg("--listen")
        .arg(&pipe)
        .env_remove("QT_QPA_PLATFORM") // 真实桌面,不是 offscreen
        .env("APPDATA", cfg.path()) // 不碰真实的配置目录
        .env("PINSHUO_VOICE_SOUND", "off")
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .expect("无法启动 pinshuo-ui");
    struct Kill(Child);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut guard = Kill(child);

    let deadline = Instant::now() + Duration::from_secs(30);
    while tokio::net::windows::named_pipe::ClientOptions::new().open(&pipe).is_err() {
        assert!(Instant::now() < deadline, "辅助进程 30 秒内没有开始监听");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let path = pipe.clone();
    let channel = Endpoint::try_from("http://[::]:50051")
        .unwrap()
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { Ok::<_, std::io::Error>(TokioIo::new(connect_local(&path).await?)) }
        }))
        .await
        .expect("连不上辅助进程");
    let (tx, rx) = mpsc::channel(16);
    let mut hello_message = hello(UI_PROTOCOL_VERSION);
    if let Some(frontend_message::Message::Hello(h)) = hello_message.message.as_mut() {
        h.frontend_id = "tsf".into();
        h.platform = Platform::Windows as i32;
    }
    tx.send(hello_message).await.unwrap();
    let mut client = UiServiceClient::new(channel);
    let mut inbound = client.session(ReceiverStream::new(rx)).await.expect("Session 打不开").into_inner();
    expect_hello(&mut inbound).await;

    // PINSHUO_DESKTOP_SEND:逗号分隔,默认全发。出问题时用它二分是哪条消息。
    let send = std::env::var("PINSHUO_DESKTOP_SEND").unwrap_or_else(|_| "toolbar,overview,placement,scene".into());
    let wants = |name: &str| send.split(',').any(|s| s.trim() == name);
    if wants("toolbar") {
    tx.send(FrontendMessage { message: Some(frontend_message::Message::Toolbar(Toolbar { active: true, badge: String::new(), busy_label: String::new() })) }).await.unwrap();
    }
    if wants("overview") {
    tx.send(FrontendMessage { message: Some(frontend_message::Message::Overview(overview())) }).await.unwrap();
    }
    if wants("placement") {
    tx.send(FrontendMessage { message: Some(frontend_message::Message::Placement(Placement { caret_known: true, caret: Some(Rect { x: 300.0, y: 300.0, width: 2.0, height: 22.0 }), output_name: String::new() })) }).await.unwrap();
    }
    if wants("scene") {
    tx.send(scene_message(card_scene(1))).await.unwrap();
    }
    println!("DESKTOP_READY");

    // 保持连接(流关闭会让辅助进程收起界面),同时读掉它发来的消息。
    let until = Instant::now() + Duration::from_secs(hold);
    let mut reported = false;
    while Instant::now() < until {
        if let Ok(message) = tokio::time::timeout(Duration::from_millis(500), inbound.message()).await {
            println!("DESKTOP_MESSAGE {message:?}");
        }
        if !reported {
            if let Some(status) = guard.0.try_wait().unwrap() {
                println!("DESKTOP_HELPER_EXITED {status:?}");
                reported = true;
            }
        }
    }
    println!("DESKTOP_DONE");
}
