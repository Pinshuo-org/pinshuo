//! 悬浮工具栏的端到端测试:拉起真正的辅助进程(Qt offscreen + 软件渲染),经界面协议发 `Toolbar`,
//! 检查界面状态(`toolbar-state.json`)和渲染出的 `toolbar.png`。位置、拖动、跨屏的纯逻辑在 `toolbar.rs` 的单元测试里;
//! layer-shell 下的真实摆放在 `overlay_tests.rs`(无头 sway)。
//!
//! 设置 PINSHUO_UI_TEST_SHOTS=<目录> 可把 PNG 留下来肉眼检查。需要 Qt 运行库,所以在容器里跑。

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_proto::ui::ui_service_client::UiServiceClient;
use pinshuo_proto::ui::{frontend_message, helper_message, FrontendHello, FrontendMessage, HelperMessage, OpenSettings, Platform, Toolbar};
use pinshuo_proto::UI_PROTOCOL_VERSION;
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::Streaming;
use tower::service_fn;

use crate::theme;

struct Helper {
    child: Child,
    socket: PathBuf,
    shots: PathBuf,
    config: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Helper {
    /// `files` 是预先放进配置目录(`<XDG_CONFIG_HOME>/pinshuo/`)的设置文件。
    async fn spawn(name: &str, files: &[(&str, &str)]) -> Helper {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("ui.sock");
        let config = dir.path().join("config");
        std::fs::create_dir_all(config.join("pinshuo")).unwrap();
        for (file, text) in files {
            std::fs::write(config.join("pinshuo").join(file), text).unwrap();
        }
        let shots = match std::env::var_os("PINSHUO_UI_TEST_SHOTS") {
            Some(d) => PathBuf::from(d).join(name),
            None => dir.path().join("shots"),
        };
        let _ = std::fs::remove_dir_all(&shots);
        std::fs::create_dir_all(&shots).unwrap();
        let child = Command::new(app_binary())
            .arg("--listen")
            .arg(&socket)
            .env("PINSHUO_UI_SNAPSHOT_DIR", &shots)
            .env("PINSHUO_UI_SNAPSHOT_MS", "350")
            .env("XDG_CONFIG_HOME", &config)
            .env("PINSHUO_TOOLBAR_POS", "")
            .env_remove("PINSHUO_VOICE_SIZE")
            .stdin(Stdio::null())
            .spawn()
            .expect("无法启动 pinshuo-ui");
        let helper = Helper { child, socket, shots, config, _dir: dir };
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

    async fn open(&self) -> (mpsc::Sender<FrontendMessage>, Streaming<HelperMessage>) {
        let (tx, rx) = mpsc::channel(16);
        tx.send(FrontendMessage {
            message: Some(frontend_message::Message::Hello(FrontendHello {
                protocol_version: UI_PROTOCOL_VERSION,
                frontend_id: "toolbar-test".into(),
                platform: Platform::LinuxX11 as i32,
            })),
        })
        .await
        .unwrap();
        let mut client = UiServiceClient::new(self.channel().await);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.expect("Session 打不开").into_inner();
        match inbound.message().await.unwrap().unwrap().message.unwrap() {
            helper_message::Message::Hello(h) => {
                let f = h.features.expect("Hello 缺 features");
                assert!(f.toolbar && f.settings_panel, "辅助进程必须报告工具栏和设置面板能力");
            }
            other => panic!("期望 HelperHello,收到 {other:?}"),
        }
        (tx, inbound)
    }
}

fn app_binary() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    let path = target.join("debug").join("pinshuo-ui");
    assert!(path.exists(), "找不到 {};请先 cargo build", path.display());
    path
}

fn toolbar_message(active: bool, badge: &str, busy: &str) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Toolbar(Toolbar { active, badge: badge.into(), busy_label: busy.into() })),
    }
}

/// 等界面状态满足条件(状态文件在界面落定后重写)。
async fn wait_state(dir: &Path, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let path = dir.join("toolbar-state.json");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            if ok(&v) {
                return v;
            }
        }
        assert!(Instant::now() < deadline, "12 秒内状态没有变成「{what}」:{}", std::fs::read_to_string(&path).unwrap_or_default());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// 主题 JSON 里 `#rrggbb` 形式的颜色。
fn parse_hex(hex: &str) -> [u8; 3] {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap();
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

/// 候选卡片在这份设置下的底色:工具栏跟它用同一套计算(`theme::compute`),没有系统配色文件时系统配色是 Breeze 深色。
fn card_surface(theme: Option<&str>, scheme: i32) -> [u8; 3] {
    let overrides = theme::Overrides { card_theme: theme.and_then(theme::card_theme), card_scheme: scheme, ..theme::Overrides::default() };
    parse_hex(&theme::compute(&theme::System::default(), &overrides).surface)
}

/// toolbar.png 里指定颜色的像素数、以及不透明像素数。
fn ink_pixels(path: &Path, ink_color: [u8; 3]) -> (usize, usize) {
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    let bytes = &buf[..info.buffer_size()];
    let channels = info.color_type.samples();
    let (mut ink, mut opaque) = (0, 0);
    for px in bytes.chunks(channels) {
        let alpha = if channels == 4 { px[3] } else { 255 };
        if alpha > 200 {
            opaque += 1;
            if px[0].abs_diff(ink_color[0]) < 6 && px[1].abs_diff(ink_color[1]) < 6 && px[2].abs_diff(ink_color[2]) < 6 {
                ink += 1;
            }
        }
    }
    (ink, opaque)
}

async fn wait_for_png(dir: &Path) -> PathBuf {
    let path = dir.join("toolbar.png");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if std::fs::read(&path).is_ok_and(|b| b.len() > 8 && &b[..8] == b"\x89PNG\r\n\x1a\n") {
            return path;
        }
        assert!(Instant::now() < deadline, "没有渲染出 {}", path.display());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn toolbar_is_shown_rendered_and_hidden_with_the_input_method() {
    let helper = Helper::spawn("toolbar_is_shown_rendered_and_hidden_with_the_input_method", &[]).await;
    let (tx, _inbound) = helper.open().await;

    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let state = wait_state(&helper.shots, "显示", |v| v["shown"] == true && v["visible"] == true && v["appear"].as_f64() == Some(1.0)).await;
    assert_eq!(state["height"], 52, "胶囊高 52 像素");
    assert!(state["width"].as_i64().unwrap() > 150, "胶囊宽度含抓手、标志、名称、齿轮和关闭钮:{state}");
    assert_eq!(state["enabled"], true, "没有设置文件时默认显示");
    let png = wait_for_png(&helper.shots).await;
    let (ink, opaque) = ink_pixels(&png, card_surface(None, 0));
    assert!(ink > 2000, "胶囊应当画成卡片的底色并占满大部分画面,底色像素 {ink}");
    assert!(opaque > ink, "标志和文字不是底色");

    // 输入法不再活动:去抖之后收起
    tx.send(toolbar_message(false, "", "")).await.unwrap();
    let state = wait_state(&helper.shots, "收起", |v| v["shown"] == false && v["visible"] == false).await;
    assert_eq!(state["hides"], 1);
}

/// 工具栏的主题跟候选卡片(主输入框)一致:设置里选的卡片主题和明暗,工具栏也用。
#[tokio::test]
async fn the_toolbar_follows_the_card_theme_and_scheme() {
    for (theme, scheme_word, scheme) in [("amber", "light", 1), ("amber", "dark", 2), ("indigo", "light", 1), ("rouge", "dark", 2)] {
        let name = format!("the_toolbar_follows_the_card_theme_{theme}_{scheme_word}");
        let helper = Helper::spawn(&name, &[("candidate-theme", &format!("{theme}\n")), ("candidate-scheme", &format!("{scheme_word}\n"))]).await;
        let (tx, _inbound) = helper.open().await;
        tx.send(toolbar_message(true, "", "")).await.unwrap();
        wait_state(&helper.shots, "显示", |v| v["shown"] == true && v["visible"] == true && v["appear"].as_f64() == Some(1.0)).await;
        let png = wait_for_png(&helper.shots).await;
        let want = card_surface(Some(theme), scheme);
        let (ink, _) = ink_pixels(&png, want);
        assert!(ink > 2000, "{theme}/{scheme_word}:胶囊应当是卡片的底色 {want:?},底色像素 {ink}");
        let default_surface = card_surface(None, 0);
        assert_ne!(want, default_surface, "{theme}/{scheme_word} 的底色必须和默认的不同,否则这个测试什么也证明不了");
        assert!(ink_pixels(&png, default_surface).0 < 2000, "{theme}/{scheme_word}:不该还是默认的底色");
    }
}

#[tokio::test]
async fn a_focus_switch_does_not_make_the_toolbar_flash() {
    // fcitx5 每次切换焦点都是先停用再启用:这一小段空档里工具栏不能收起,否则会闪,点设置窗口时也会消失。
    let helper = Helper::spawn("a_focus_switch_does_not_make_the_toolbar_flash", &[]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "显示", |v| v["shown"] == true && v["visible"] == true).await;
    for _ in 0..3 {
        tx.send(toolbar_message(false, "", "")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        tx.send(toolbar_message(true, "", "")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    // 比去抖时间(0.8 秒)久得多:要是收起过,状态里的 hides 会是 1,shown 会变回 true 之前的 false
    tokio::time::sleep(Duration::from_millis(1500)).await;
    tx.send(toolbar_message(true, "EN", "")).await.unwrap(); // 触发一次状态重写
    let state = wait_state(&helper.shots, "标记到达", |v| v["badge"] == "EN").await;
    assert_eq!((state["shown"].clone(), state["visible"].clone(), state["hides"].clone()), (Value::Bool(true), Value::Bool(true), Value::from(0)), "{state}");
}

#[tokio::test]
async fn turning_the_setting_off_hides_at_once_not_after_the_grace() {
    // 在 QML 里直接验证太绕:这里确认用户设置关掉时从没显示过(hides 为 0 且 shown 为 false)。
    let helper = Helper::spawn("turning_the_setting_off_hides_at_once_not_after_the_grace", &[("toolbar", "off\n")]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let state = wait_state(&helper.shots, "活动", |v| v["active"] == true).await;
    assert_eq!((state["shown"].clone(), state["hides"].clone()), (Value::Bool(false), Value::from(0)));
}

#[tokio::test]
async fn the_user_setting_off_keeps_the_toolbar_hidden_even_when_the_input_method_is_active() {
    let helper = Helper::spawn("the_user_setting_off_keeps_the_toolbar_hidden", &[("toolbar", "off\n")]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let state = wait_state(&helper.shots, "活动但被设置关掉", |v| v["active"] == true).await;
    assert_eq!((&state["enabled"], &state["shown"], &state["visible"]), (&Value::Bool(false), &Value::Bool(false), &Value::Bool(false)));
    assert!(!helper.shots.join("toolbar.png").exists(), "关掉时不渲染");
}

#[tokio::test]
async fn badge_and_busy_label_never_change_the_size_of_the_pill() {
    let helper = Helper::spawn("badge_and_busy_label_never_change_the_size_of_the_pill", &[]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let plain = wait_state(&helper.shots, "显示", |v| v["shown"] == true && v["visible"] == true).await;

    tx.send(toolbar_message(true, "EN", "")).await.unwrap();
    let with_badge = wait_state(&helper.shots, "有标记", |v| v["badge"] == "EN").await;
    assert_eq!((with_badge["width"].clone(), with_badge["height"].clone()), (plain["width"].clone(), plain["height"].clone()));

    // 标记最多 4 个字符
    tx.send(toolbar_message(true, "ABCDEFG", "正在识别很长很长很长的文字")).await.unwrap();
    let busy = wait_state(&helper.shots, "忙碌", |v| v["busy"] == "正在识别很长很长很长的文字").await;
    assert_eq!(busy["badge"], "ABCD");
    assert_eq!((busy["width"].clone(), busy["height"].clone()), (plain["width"].clone(), plain["height"].clone()), "忙碌文字不改变胶囊大小");

    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let back = wait_state(&helper.shots, "恢复", |v| v["busy"] == "" && v["badge"] == "").await;
    assert_eq!(back["width"], plain["width"]);
}

#[tokio::test]
async fn the_toolbar_goes_away_with_the_frontend() {
    let helper = Helper::spawn("the_toolbar_goes_away_with_the_frontend", &[]).await;
    let (tx, inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "显示", |v| v["shown"] == true && v["visible"] == true).await;
    // 前端关流(输入法退出或崩溃):工具栏不能留在屏幕上
    drop(tx);
    drop(inbound);
    wait_state(&helper.shots, "收起", |v| v["shown"] == false && v["visible"] == false).await;
}

#[tokio::test]
async fn a_frontend_can_reconnect_and_get_the_toolbar_back() {
    let helper = Helper::spawn("a_frontend_can_reconnect_and_get_the_toolbar_back", &[]).await;
    let (tx, inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "显示", |v| v["shown"] == true && v["visible"] == true).await;
    drop(tx);
    drop(inbound);
    wait_state(&helper.shots, "收起", |v| v["shown"] == false).await;
    let (tx2, _inbound2) = helper.open().await;
    tx2.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "再次显示", |v| v["shown"] == true && v["visible"] == true).await;
}

#[tokio::test]
async fn open_settings_is_accepted_without_a_scene_result() {
    // OpenSettings 不是 Scene:不回话,也不会让流出错。这里只验证流还活着、之后的 Toolbar 照常处理。
    let helper = Helper::spawn("open_settings_is_accepted_without_a_scene_result", &[]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(FrontendMessage { message: Some(frontend_message::Message::OpenSettings(OpenSettings { page: "voice".into() })) }).await.unwrap();
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "显示", |v| v["shown"] == true && v["visible"] == true).await;
    let _ = &helper.config;
}
