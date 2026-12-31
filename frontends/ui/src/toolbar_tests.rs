//! End-to-end tests for the floating toolbar: start the real helper process (Qt offscreen with software rendering), send `Toolbar` over the interface protocol,
//! and check the UI state (`toolbar-state.json`) and the rendered `toolbar.png`. The pure logic of position, dragging and cross-screen moves is in the unit tests in `toolbar.rs`;
//! the real placement under layer-shell is in `overlay_tests.rs` (headless sway).
//!
//! Set PINSHUO_UI_TEST_SHOTS=<dir> to keep the PNGs for a visual check. Needs the Qt runtime libraries, so run it in a container.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_proto::ui::ui_service_client::UiServiceClient;
use pinshuo_proto::client::LifecycleHooksStatus;
use pinshuo_proto::ui::{InputMode, frontend_message, helper_message, FrontendHello, FrontendMessage, GatewayLink, HelperMessage, OpenSettings, Platform, ServiceOverview, Toolbar};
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
    /// `files` are settings files placed in advance in the config directory (`<XDG_CONFIG_HOME>/pinshuo/`).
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
            .expect("failed to start pinshuo-ui");
        let helper = Helper { child, socket, shots, config, _dir: dir };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !helper.socket.exists() {
            assert!(Instant::now() < deadline, "helper process did not start listening within 20 seconds");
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
            .expect("could not connect to helper process")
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
        let mut inbound = client.session(ReceiverStream::new(rx)).await.expect("could not open Session").into_inner();
        match inbound.message().await.unwrap().unwrap().message.unwrap() {
            helper_message::Message::Hello(h) => {
                let f = h.features.expect("Hello is missing features");
                assert!(f.toolbar && f.settings_panel, "helper process must report toolbar and settings panel capabilities");
            }
            other => panic!("expected HelperHello, got {other:?}"),
        }
        (tx, inbound)
    }
}

fn app_binary() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    let path = target.join("debug").join("pinshuo-ui");
    assert!(path.exists(), "cannot find {}; run cargo build first", path.display());
    path
}

fn toolbar_message(active: bool, badge: &str, busy: &str) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Toolbar(Toolbar { active, badge: badge.into(), busy_label: busy.into(), ..Default::default() })),
    }
}

/// Waits until the UI state meets the condition (the state file is rewritten after the UI settles).
async fn wait_state(dir: &Path, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
    let path = dir.join("toolbar-state.json");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Some(v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            if ok(&v) {
                return v;
            }
        }
        assert!(Instant::now() < deadline, "state did not become '{what}' within 12 seconds: {}", std::fs::read_to_string(&path).unwrap_or_default());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `#rrggbb` colors in the theme JSON.
fn parse_hex(hex: &str) -> [u8; 3] {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap();
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

/// The card's surface color under this setting: the toolbar uses the same calculation (`theme::compute`); with no system color file, the system colors are Breeze dark.
fn card_surface(theme: Option<&str>, scheme: i32) -> [u8; 3] {
    let overrides = theme::Overrides { card_theme: theme.and_then(theme::builtin_theme), card_scheme: scheme, ..theme::Overrides::default() };
    parse_hex(&theme::compute(&theme::System::default(), &overrides).surface)
}

/// Number of pixels of the given color in toolbar.png, and the number of opaque pixels.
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
        assert!(Instant::now() < deadline, "nothing rendered to {}", path.display());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn overview_message(link: GatewayLink, translate_configured: bool) -> FrontendMessage {
    let hooks = LifecycleHooksStatus { voice_translate_configured: translate_configured, ..Default::default() };
    FrontendMessage {
        message: Some(frontend_message::Message::Overview(ServiceOverview { gateway: link as i32, lifecycle_hooks: Some(hooks), ..Default::default() })),
    }
}

/// The translation button (decision 0066, plan step 5): not there until the Gateway says translation is configured, there and sized once it does, labelled with the direction the setting holds,
/// and it stays through a Gateway restart (link down) instead of flickering. The click itself writes the setting and is covered by the unit tests in `toolbar.rs`.
#[tokio::test]
async fn the_translation_button_appears_only_when_the_gateway_has_translation_and_shows_the_direction() {
    let helper = Helper::spawn("the_translation_button_appears_only_when_the_gateway_has_translation", &[]).await;
    let (tx, _inbound) = helper.open().await;

    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let before = wait_state(&helper.shots, "shown", |v| v["shown"] == true && v["visible"] == true && v["appear"].as_f64() == Some(1.0)).await;
    assert_eq!(before["translateAvailable"], false, "no overview yet: no button");

    tx.send(overview_message(GatewayLink::Connected, false)).await.unwrap();
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let off = wait_state(&helper.shots, "still without the button", |v| v["translateAvailable"] == false && v["shown"] == true).await;
    assert_eq!(off["width"], before["width"], "translation is not configured: the capsule keeps its width");

    tx.send(overview_message(GatewayLink::Connected, true)).await.unwrap();
    let on = wait_state(&helper.shots, "button shown", |v| v["translateAvailable"] == true && v["width"].as_i64() > before["width"].as_i64()).await;
    assert!(on["width"].as_i64().unwrap() >= before["width"].as_i64().unwrap() + 44, "the button adds its fixed width: {before} then {on}");
    assert_eq!(on["translate"], "", "off by default: no direction label");

    // The direction is a setting; the frontend resends the toolbar state now and then, which is when the helper rereads it.
    std::fs::write(helper.config.join("pinshuo").join("voice-translate"), "zh-en\n").unwrap();
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let chosen = wait_state(&helper.shots, "direction shown", |v| v["translate"] == "中→英").await;
    assert_eq!(chosen["width"], on["width"], "the capsule does not resize when the direction changes");

    tx.send(overview_message(GatewayLink::Unreachable, false)).await.unwrap();
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let down = wait_state(&helper.shots, "stays through a link outage", |v| v["translate"] == "中→英").await;
    assert_eq!(down["translateAvailable"], true, "a Gateway restart does not make the button flicker");
}

#[tokio::test]
async fn toolbar_is_shown_rendered_and_hidden_with_the_input_method() {
    let helper = Helper::spawn("toolbar_is_shown_rendered_and_hidden_with_the_input_method", &[]).await;
    let (tx, _inbound) = helper.open().await;

    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let state = wait_state(&helper.shots, "shown", |v| v["shown"] == true && v["visible"] == true && v["appear"].as_f64() == Some(1.0)).await;
    assert_eq!(state["height"], 52, "capsule is 52 px high");
    assert!(state["width"].as_i64().unwrap() > 150, "capsule width includes the grip, logo, name, gear and close button: {state}");
    assert_eq!(state["enabled"], true, "shown by default when there is no settings file");
    let png = wait_for_png(&helper.shots).await;
    let (ink, opaque) = ink_pixels(&png, card_surface(None, 0));
    assert!(ink > 2000, "the capsule should be painted in the card's surface color and fill most of the frame; surface pixels {ink}");
    assert!(opaque > ink, "the logo and text are not the surface color");

    // input method no longer active: hidden after the debounce
    tx.send(toolbar_message(false, "", "")).await.unwrap();
    let state = wait_state(&helper.shots, "hidden", |v| v["shown"] == false && v["visible"] == false).await;
    assert_eq!(state["hides"], 1);
}

/// The toolbar's theme matches the candidate card (main input box): the card theme and light/dark chosen in settings are used by the toolbar too.
#[tokio::test]
async fn the_toolbar_follows_the_card_theme_and_scheme() {
    for (theme, scheme_word, scheme) in [("amber", "light", 1), ("amber", "dark", 2), ("indigo", "light", 1), ("rouge", "dark", 2)] {
        let name = format!("the_toolbar_follows_the_card_theme_{theme}_{scheme_word}");
        let helper = Helper::spawn(&name, &[("candidate-theme", &format!("{theme}\n")), ("candidate-scheme", &format!("{scheme_word}\n"))]).await;
        let (tx, _inbound) = helper.open().await;
        tx.send(toolbar_message(true, "", "")).await.unwrap();
        wait_state(&helper.shots, "shown", |v| v["shown"] == true && v["visible"] == true && v["appear"].as_f64() == Some(1.0)).await;
        let png = wait_for_png(&helper.shots).await;
        let want = card_surface(Some(theme), scheme);
        let (ink, _) = ink_pixels(&png, want);
        assert!(ink > 2000, "{theme}/{scheme_word}: capsule should be the card's surface color {want:?}, surface pixels {ink}");
        let default_surface = card_surface(None, 0);
        assert_ne!(want, default_surface, "the surface of {theme}/{scheme_word} must differ from the default, otherwise this test proves nothing");
        assert!(ink_pixels(&png, default_surface).0 < 2000, "{theme}/{scheme_word}: should not still be the default surface color");
    }
}

#[tokio::test]
async fn a_focus_switch_does_not_make_the_toolbar_flash() {
    // fcitx5 switches focus by deactivating and then activating each time: the toolbar must not collapse during this short gap, or it would flicker and vanish when the settings window is clicked.
    let helper = Helper::spawn("a_focus_switch_does_not_make_the_toolbar_flash", &[]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "shown", |v| v["shown"] == true && v["visible"] == true).await;
    for _ in 0..3 {
        tx.send(toolbar_message(false, "", "")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        tx.send(toolbar_message(true, "", "")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    // Much longer than the debounce (0.8 s): had it collapsed, hides in the state would be 1, and shown would change back from the false it had before to true
    tokio::time::sleep(Duration::from_millis(1500)).await;
    tx.send(toolbar_message(true, "EN", "")).await.unwrap(); // trigger one state rewrite
    let state = wait_state(&helper.shots, "badge arrives", |v| v["badge"] == "EN").await;
    assert_eq!((state["shown"].clone(), state["visible"].clone(), state["hides"].clone()), (Value::Bool(true), Value::Bool(true), Value::from(0)), "{state}");
}

#[tokio::test]
async fn turning_the_setting_off_hides_at_once_not_after_the_grace() {
    // Verifying in QML directly is too roundabout: here we confirm that when the user setting is off it was never shown (hides is 0 and shown is false).
    let helper = Helper::spawn("turning_the_setting_off_hides_at_once_not_after_the_grace", &[("toolbar", "off\n")]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let state = wait_state(&helper.shots, "active", |v| v["active"] == true).await;
    assert_eq!((state["shown"].clone(), state["hides"].clone()), (Value::Bool(false), Value::from(0)));
}

#[tokio::test]
async fn the_user_setting_off_keeps_the_toolbar_hidden_even_when_the_input_method_is_active() {
    let helper = Helper::spawn("the_user_setting_off_keeps_the_toolbar_hidden", &[("toolbar", "off\n")]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let state = wait_state(&helper.shots, "active but turned off in settings", |v| v["active"] == true).await;
    assert_eq!((&state["enabled"], &state["shown"], &state["visible"]), (&Value::Bool(false), &Value::Bool(false), &Value::Bool(false)));
    assert!(!helper.shots.join("toolbar.png").exists(), "do not render when turned off");
}

#[tokio::test]
async fn badge_and_busy_label_never_change_the_size_of_the_pill() {
    let helper = Helper::spawn("badge_and_busy_label_never_change_the_size_of_the_pill", &[]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let plain = wait_state(&helper.shots, "shown", |v| v["shown"] == true && v["visible"] == true).await;

    tx.send(toolbar_message(true, "EN", "")).await.unwrap();
    let with_badge = wait_state(&helper.shots, "with badge", |v| v["badge"] == "EN").await;
    assert_eq!((with_badge["width"].clone(), with_badge["height"].clone()), (plain["width"].clone(), plain["height"].clone()));

    // badge at most 4 characters
    tx.send(toolbar_message(true, "ABCDEFG", "正在识别很长很长很长的文字")).await.unwrap();
    let busy = wait_state(&helper.shots, "busy", |v| v["busy"] == "正在识别很长很长很长的文字").await;
    assert_eq!(busy["badge"], "ABCD");
    assert_eq!((busy["width"].clone(), busy["height"].clone()), (plain["width"].clone(), plain["height"].clone()), "busy text does not change the capsule size");

    tx.send(toolbar_message(true, "", "")).await.unwrap();
    let back = wait_state(&helper.shots, "restored", |v| v["busy"] == "" && v["badge"] == "").await;
    assert_eq!(back["width"], plain["width"]);
}

#[tokio::test]
async fn the_toolbar_goes_away_with_the_frontend() {
    let helper = Helper::spawn("the_toolbar_goes_away_with_the_frontend", &[]).await;
    let (tx, inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "shown", |v| v["shown"] == true && v["visible"] == true).await;
    // Frontend closes the stream (input method exits or crashes): the toolbar must not stay on screen
    drop(tx);
    drop(inbound);
    wait_state(&helper.shots, "hidden", |v| v["shown"] == false && v["visible"] == false).await;
}

#[tokio::test]
async fn a_frontend_can_reconnect_and_get_the_toolbar_back() {
    let helper = Helper::spawn("a_frontend_can_reconnect_and_get_the_toolbar_back", &[]).await;
    let (tx, inbound) = helper.open().await;
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "shown", |v| v["shown"] == true && v["visible"] == true).await;
    drop(tx);
    drop(inbound);
    wait_state(&helper.shots, "hidden", |v| v["shown"] == false).await;
    let (tx2, _inbound2) = helper.open().await;
    tx2.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "shown again", |v| v["shown"] == true && v["visible"] == true).await;
}

#[tokio::test]
async fn open_settings_is_accepted_without_a_scene_result() {
    // OpenSettings is not a Scene: it gets no reply and does not make the stream fail. Here we only check that the stream is still alive and later Toolbar messages are still handled.
    let helper = Helper::spawn("open_settings_is_accepted_without_a_scene_result", &[]).await;
    let (tx, _inbound) = helper.open().await;
    tx.send(FrontendMessage { message: Some(frontend_message::Message::OpenSettings(OpenSettings { page: "voice".into() })) }).await.unwrap();
    tx.send(toolbar_message(true, "", "")).await.unwrap();
    wait_state(&helper.shots, "shown", |v| v["shown"] == true && v["visible"] == true).await;
    let _ = &helper.config;
}

#[tokio::test]
async fn the_mode_button_shows_chinese_or_english_and_is_hidden_without_a_mode() {
    let helper = Helper::spawn("the_mode_button_shows_chinese_or_english_and_is_hidden_without_a_mode", &[]).await;
    let (tx, _inbound) = helper.open().await;
    let message = |mode: InputMode| FrontendMessage {
        message: Some(frontend_message::Message::Toolbar(Toolbar { active: true, input_mode: mode as i32, ..Default::default() })),
    };

    tx.send(message(InputMode::Unspecified)).await.unwrap();
    let without = wait_state(&helper.shots, "shown", |v| v["visible"] == true && v["appear"].as_f64() == Some(1.0)).await;
    for mode in [InputMode::Chinese, InputMode::English] {
        tx.send(message(mode)).await.unwrap();
        let state = wait_state(&helper.shots, "mode shown", |v| v["inputMode"] == mode as i32).await;
        assert!(state["width"].as_i64() > without["width"].as_i64(), "the button takes its own place: {state}");
    }
}
