//! 端到端:拉起真正的辅助进程(Qt offscreen + 软件渲染),经 Unix socket(Windows 上是命名管道)说界面协议。
//! 覆盖:Hello 握手、Scene 得到 SceneResult、渲染出 PNG、旧序号、版本不一致、首条消息不是 Hello、流关闭后收起。
//!
//! 需要 Qt 运行库,所以在容器里跑(tests/run-in-container.sh)。
//! 放在二进制 crate 里而不是 tests/ 目录:cxx-qt 生成的 C++ 需要本 crate 的 Rust 桥代码,独立的集成测试目标链接不上。
//! 被测的可执行文件是 target/debug/pinshuo-ui,所以先 cargo build 再 cargo test。设置 PINSHUO_UI_TEST_SHOTS=<目录>
//! 可把渲染出的 PNG 留下来肉眼检查。

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use hyper_util::rt::TokioIo;
use pinshuo_proto::client::{
    CandidatePage, CandidateSources, EngineRecord, LaneState, PinyinLane, PinyinLaneState, PreferredReason, SpeechChoiceItem, SpeechPhase,
};
use pinshuo_proto::ui::ui_service_client::UiServiceClient;
use pinshuo_proto::ui::{
    frontend_message, helper_message, CandidateCard, CardSegment, DisplayState, ExitStyle, FrontendHello, FrontendMessage, HelperMessage,
    Platform, Scene, SceneResult, VoiceChoice, VoiceLane, VoiceOutcome, VoicePanel,
};
use pinshuo_proto::UI_PROTOCOL_VERSION;
use serde_json::{json, Value};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::Streaming;
use tower::service_fn;

/// 一个运行中的辅助进程,测试结束时杀掉。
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

/// UI 测试只在容器里跑:在本机跑会干扰正在使用的桌面和输入法。
/// 容器里有 `/run/.containerenv`(podman)或 `/.dockerenv`;确实要在本机跑(`real-desktop.sh` 在用户同意后会设)时,
/// 把 `PINSHUO_UI_TEST_ALLOW_HOST=1` 设上。Windows 的桌面测试本来就在真实桌面上跑,不受限。
#[cfg(unix)]
pub(crate) fn require_container() {
    let in_container = std::path::Path::new("/run/.containerenv").exists() || std::path::Path::new("/.dockerenv").exists();
    let allowed = std::env::var("PINSHUO_UI_TEST_ALLOW_HOST").map(|v| v == "1").unwrap_or(false);
    assert!(
        in_container || allowed,
        "UI 测试只在容器里跑(会干扰正在使用的桌面):用 frontends/ui/tests/run-in-container.sh test|shots|overlay;确需在本机跑请设 PINSHUO_UI_TEST_ALLOW_HOST=1"
    );
}

impl Helper {
    async fn spawn(name: &str) -> Helper {
        Helper::spawn_with_env(name, &[]).await
    }

    /// 带额外环境变量地启动(例如指向私有会话总线的 DBUS_SESSION_BUS_ADDRESS)。
    async fn spawn_with_env(name: &str, envs: &[(&str, &str)]) -> Helper {
        #[cfg(unix)]
        require_container();
        let dir = tempfile::tempdir().unwrap();
        // Windows 上辅助进程监听命名管道,管道名整台机器共享:带上进程号和测试名,并行的测试互不相撞。
        #[cfg(unix)]
        let socket = dir.path().join("ui.sock");
        #[cfg(windows)]
        let socket = PathBuf::from(format!(r"\\.\pipe\pinshuo-ui-test-{}-{}", std::process::id(), name));
        // 每个测试一个子目录,并先清空:留着上次的 PNG 会让"已渲染"的检查不等本次渲染就通过。
        let shots = match std::env::var_os("PINSHUO_UI_TEST_SHOTS") {
            Some(d) => PathBuf::from(d).join(name),
            None => dir.path().join("shots"),
        };
        let _ = std::fs::remove_dir_all(&shots);
        std::fs::create_dir_all(&shots).unwrap();
        let cfg_home = dir.path().join("config");
        std::fs::create_dir_all(&cfg_home).unwrap();
        let child = Command::new(app_binary())
            .arg("--listen")
            .arg(&socket)
            .env("PINSHUO_UI_SNAPSHOT_DIR", &shots)
            .env("PINSHUO_VOICE_SOUND", "off") // 测试里不出声
            // 配置目录指向空的临时目录:否则辅助进程会读开发机自己的 kdeglobals 和 pinshuo 设置。
            // 例如 KDE 的 AnimationDurationFactor=0.5 会把语音"完成"的停留缩短一半,截图就赶不上。需要特定配置的测试在 envs 里覆盖。
            .env("XDG_CONFIG_HOME", &cfg_home)
            .env("APPDATA", &cfg_home)
            .envs(envs.iter().copied())
            .stdin(Stdio::null())
            .spawn()
            .expect("无法启动 pinshuo-ui");
        let helper = Helper { child, socket, shots, _dir: dir };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !helper.listening().await {
            assert!(Instant::now() < deadline, "辅助进程 20 秒内没有开始监听");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        helper
    }

    /// 辅助进程开始监听了吗。Unix 上看 socket 文件;Windows 上命名管道没有文件可看,试着连一下(连上就放开,服务端会接着等下一位)。
    async fn listening(&self) -> bool {
        #[cfg(unix)]
        {
            self.socket.exists()
        }
        #[cfg(windows)]
        {
            tokio::net::windows::named_pipe::ClientOptions::new().open(&self.socket).is_ok()
        }
    }

    async fn channel(&self) -> Channel {
        let path = self.socket.clone();
        Endpoint::try_from("http://[::]:50051")
            .unwrap()
            .connect_with_connector(service_fn(move |_: Uri| {
                let path = path.clone();
                async move { Ok::<_, std::io::Error>(TokioIo::new(connect_local(&path).await?)) }
            }))
            .await
            .expect("连不上辅助进程")
    }

    /// 打开会话流并发出 Hello,返回(发送端, 接收流)。
    async fn open(&self, version: u32) -> (mpsc::Sender<FrontendMessage>, Streaming<HelperMessage>) {
        let (tx, rx) = mpsc::channel(16);
        tx.send(hello(version)).await.unwrap();
        let mut client = UiServiceClient::new(self.channel().await);
        let inbound = client.session(ReceiverStream::new(rx)).await.expect("Session 打不开").into_inner();
        (tx, inbound)
    }
}

#[cfg(unix)]
async fn connect_local(path: &Path) -> std::io::Result<UnixStream> {
    UnixStream::connect(path).await
}

#[cfg(windows)]
async fn connect_local(path: &Path) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    loop {
        match ClientOptions::new().open(path) {
            Err(e) if e.raw_os_error() == Some(231) => tokio::time::sleep(Duration::from_millis(10)).await, // ERROR_PIPE_BUSY
            other => return other,
        }
    }
}

/// 被测的辅助进程可执行文件:target/debug/pinshuo-ui。
/// 单元测试的可执行文件被 cxx-qt-build 放在 target/debug/build/ 深处,不能靠它的位置推算;
/// 目标目录取 CARGO_TARGET_DIR(容器脚本设置了),否则取本 crate 的 target/。
fn app_binary() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    let path = target.join("debug").join(if cfg!(windows) { "pinshuo-ui.exe" } else { "pinshuo-ui" });
    assert!(path.exists(), "找不到 {}；请先 cargo build", path.display());
    path
}

fn hello(version: u32) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Hello(FrontendHello {
            protocol_version: version,
            frontend_id: "session-test".into(),
            platform: Platform::LinuxX11 as i32,
        })),
    }
}

fn scene_message(scene: Scene) -> FrontendMessage {
    FrontendMessage { message: Some(frontend_message::Message::Scene(scene)) }
}

fn card_scene(seq: u64) -> Scene {
    Scene {
        seq,
        card: Some(CandidateCard {
            preedit: "ni'hao".into(),
            cursor: 6,
            page: Some(CandidatePage {
                snapshot: 7,
                page_index: 0,
                page_count: 2,
                page_size: 5,
                total: 8,
                texts: vec!["你好".into(), "你号".into(), "拟好".into()],
                highlight_in_page: 1,
                ..Default::default()
            }),
            run_text: "今天".into(),
            picked_in_page: None,
            segments: vec![],
        }),
        ..Default::default()
    }
}

async fn recv(inbound: &mut Streaming<HelperMessage>) -> helper_message::Message {
    tokio::time::timeout(Duration::from_secs(5), inbound.message())
        .await
        .expect("5 秒内没有收到辅助进程的消息")
        .expect("流出错")
        .expect("流意外结束")
        .message
        .expect("空消息")
}

async fn next_result(inbound: &mut Streaming<HelperMessage>) -> SceneResult {
    match recv(inbound).await {
        helper_message::Message::SceneResult(r) => r,
        other => panic!("期望 SceneResult，收到 {other:?}"),
    }
}

async fn expect_hello(inbound: &mut Streaming<HelperMessage>) {
    match recv(inbound).await {
        helper_message::Message::Hello(h) => {
            assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION);
            let f = h.features.expect("Hello 缺 features");
            // Linux 无头测试里没有覆盖层和光标跟随;选择卡可以点选(mouse_pick),候选卡还不能。它必须如实报告,前端才不会收起系统候选窗。
            // Windows 的覆盖层靠 Qt 的窗口标志(置顶、不接受焦点、点击穿透),不依赖合成器,offscreen 下也如实报告为真。
            assert!(f.animation);
            assert_eq!((f.overlay, f.caret_follow), (cfg!(windows), cfg!(windows)));
            assert!(f.mouse_pick);
        }
        other => panic!("期望 HelperHello，收到 {other:?}"),
    }
}

async fn wait_for_png(dir: &Path, seq: u64) -> PathBuf {
    let path = dir.join(format!("scene-{seq}.png"));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(bytes) = std::fs::read(&path) {
            if bytes.len() > 8 {
                assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "{} 不是 PNG", path.display());
                return path;
            }
        }
        assert!(Instant::now() < deadline, "没有渲染出 {}", path.display());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn card_scene_is_shown_rendered_and_hidden() {
    let helper = Helper::spawn("card_scene_is_shown_rendered_and_hidden").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    tx.send(scene_message(card_scene(1))).await.unwrap();
    let r = next_result(&mut inbound).await;
    assert_eq!((r.seq, r.state), (1, DisplayState::Shown as i32));
    let png = wait_for_png(&helper.shots, 1).await;
    // 带候选的卡片不会是几十字节的空图。
    assert!(std::fs::metadata(png).unwrap().len() > 1000);

    // 立刻收起:没有任何面板。
    tx.send(scene_message(Scene { seq: 2, exit: ExitStyle::Immediate as i32, ..Default::default() })).await.unwrap();
    let r = next_result(&mut inbound).await;
    assert_eq!((r.seq, r.state), (2, DisplayState::Hidden as i32));
}

#[tokio::test]
async fn voice_panel_is_shown() {
    let helper = Helper::spawn("voice_panel_is_shown").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let listening = Scene {
        seq: 1,
        voice: Some(VoicePanel { phase: SpeechPhase::Listening as i32, level: 0.6, draft: "今天天气".into(), ..Default::default() }),
        ..Default::default()
    };
    tx.send(scene_message(listening)).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    wait_for_png(&helper.shots, 1).await;

    let ended = Scene {
        seq: 2,
        voice: Some(VoicePanel {
            phase: SpeechPhase::Ended as i32,
            outcome: VoiceOutcome::Final as i32,
            final_text: "今天天气很好".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    tx.send(scene_message(ended)).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    wait_for_png(&helper.shots, 2).await;
}

/// 校验动画:草稿"我想用写完输入"被校正成"我想用豆包输入"。在动画的几个时刻各截一张图(肉眼看 `shots` 的输出),
/// 并检查这几张图确实不同(扫光、划掉、换字、结果各是一个画面)。
#[tokio::test]
async fn voice_verification_runs_through_its_stages() {
    // 变更时长 1100 毫秒:0 到 308 扫光,到 682 划掉,之后换成新字;1700 毫秒时已落到"已校正 1 处"。
    for (size, draft, fin) in [("small", "我想用写完输入", "我想用豆包输入"), ("medium", "我想用写完输入，今天天气不错", "我想用豆包输入，今天天气不错")] {
        let mut frames: Vec<Vec<u8>> = Vec::new();
        for (stage, delay) in [("sweep", "150"), ("struck", "520"), ("swapped", "950"), ("verdict", "1700")] {
            let name = format!("voice_verification_{size}_{stage}");
            let helper = Helper::spawn_with_env(&name, &[("PINSHUO_UI_SNAPSHOT_MS", delay), ("PINSHUO_VOICE_SIZE", size)]).await;
            let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
            expect_hello(&mut inbound).await;
            let listening = Scene {
                seq: 1,
                voice: Some(VoicePanel { phase: SpeechPhase::Recognizing as i32, draft: draft.into(), ..Default::default() }),
                ..Default::default()
            };
            tx.send(scene_message(listening)).await.unwrap();
            assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
            tokio::time::sleep(Duration::from_millis(400)).await; // 入场落定
            let ended = Scene {
                seq: 2,
                voice: Some(VoicePanel {
                    phase: SpeechPhase::Ended as i32,
                    outcome: VoiceOutcome::Final as i32,
                    draft: draft.into(),
                    final_text: fin.into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            tx.send(scene_message(ended)).await.unwrap();
            assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
            let png = wait_for_png(&helper.shots, 2).await;
            frames.push(std::fs::read(png).unwrap());
        }
        for pair in frames.windows(2) {
            assert_ne!(pair[0], pair[1], "{size}：相邻两个阶段的画面不该一样");
        }
    }
}

/// `--list-screens`:每块屏幕一行(序号、输出名、大小,第一块是主屏),然后退出;不监听、不弹窗。
#[test]
fn list_screens_prints_one_line_per_screen_and_exits() {
    let mut child = Command::new(app_binary())
        .arg("--list-screens")
        .env("QT_QPA_PLATFORM", "offscreen")
        .env_remove("XDG_RUNTIME_DIR") // 列屏幕不需要运行时目录
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("无法启动 pinshuo-ui");
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("--list-screens 20 秒内没有退出");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "--list-screens 应当成功退出：{status}");
    let mut text = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut text).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "至少列出一块屏幕");
    assert!(lines[0].trim_start().starts_with("1  ") && lines[0].ends_with("(primary)"), "第一行是主屏：{:?}", lines[0]);
    assert!(lines.iter().all(|l| l.contains('x')), "每行带大小：{lines:?}");
}

#[tokio::test]
async fn stale_seq_is_answered_but_not_applied() {
    let helper = Helper::spawn("stale_seq_is_answered_but_not_applied").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    tx.send(scene_message(card_scene(5))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    // 序号 3 比已处理的 5 旧:不应用,但仍然回话,并且给出的是当前状态(仍然显示)。
    tx.send(scene_message(Scene { seq: 3, ..Default::default() })).await.unwrap();
    let r = next_result(&mut inbound).await;
    assert_eq!((r.seq, r.state), (3, DisplayState::Shown as i32));
}

#[tokio::test]
async fn version_mismatch_ends_the_stream_after_the_helper_hello() {
    let helper = Helper::spawn("version_mismatch_ends_the_stream_after_the_helper_hello").await;
    let (_tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION + 1).await;
    match recv(&mut inbound).await {
        helper_message::Message::Hello(h) => assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION),
        other => panic!("期望 HelperHello，收到 {other:?}"),
    }
    let end = tokio::time::timeout(Duration::from_secs(5), inbound.message()).await.expect("流没有结束");
    assert!(matches!(end, Ok(None)), "版本不一致后应当正常结束流，实际 {end:?}");
}

#[tokio::test]
async fn first_message_must_be_hello() {
    let helper = Helper::spawn("first_message_must_be_hello").await;
    let (tx, rx) = mpsc::channel(4);
    tx.send(scene_message(card_scene(1))).await.unwrap();
    let mut client = UiServiceClient::new(helper.channel().await);
    let outcome = match client.session(ReceiverStream::new(rx)).await {
        Err(status) => Some(status),
        Ok(response) => {
            let mut inbound = response.into_inner();
            tokio::time::timeout(Duration::from_secs(5), inbound.message()).await.expect("没有应答").err()
        }
    };
    let status = outcome.expect("首条不是 Hello 应当报错");
    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
}

// 覆盖层端到端(需要无头 sway,全部 ignore;见 tests/run-in-container.sh overlay)。
#[path = "overlay_tests.rs"]
#[cfg(unix)]
pub(crate) mod overlay_tests;

// Windows 真实桌面上的验证(全部 ignore,见 tests/desktop-windows.ps1)。
#[cfg(windows)]
#[path = "desktop_tests.rs"]
mod desktop_tests;

// 真实桌面(KDE Wayland)上的覆盖层验证,全部 ignore,手动在真实会话里跑(见 README)。
#[path = "real_tests.rs"]
#[cfg(unix)]
mod real_tests;

/// 界面拿到的状态(截图目录里的 scene-<seq>.json,由 bridge 在应用 Scene 时写下)。
async fn wait_for_state(dir: &Path, seq: u64) -> Value {
    let path = dir.join(format!("scene-{seq}.json"));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            return v;
        }
        assert!(Instant::now() < deadline, "没有写出 {}", path.display());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn lane(engine: &str, state: LaneState, text: &str) -> VoiceLane {
    VoiceLane { engine_id: engine.into(), state: state as i32, text: text.into(), level: 0.0 }
}

fn choice_item(engines: &[&str], text: &str) -> SpeechChoiceItem {
    SpeechChoiceItem { engine_ids: engines.iter().map(|e| e.to_string()).collect(), text: text.into() }
}

fn voice_scene(seq: u64, phase: SpeechPhase, lanes: Vec<VoiceLane>, choice: Option<VoiceChoice>) -> Scene {
    Scene { seq, voice: Some(VoicePanel { phase: phase as i32, lanes, choice, ..Default::default() }), ..Default::default() }
}

/// 发一个 Scene,等它被应用(SHOWN)、PNG 渲染出来,返回界面状态。
async fn show(helper: &Helper, tx: &mpsc::Sender<FrontendMessage>, inbound: &mut Streaming<HelperMessage>, scene: Scene) -> Value {
    let seq = scene.seq;
    tx.send(scene_message(scene)).await.unwrap();
    let r = next_result(inbound).await;
    assert_eq!((r.seq, r.state), (seq, DisplayState::Shown as i32));
    wait_for_png(&helper.shots, seq).await;
    wait_for_state(&helper.shots, seq).await
}

/// 两条通道同时在听,各有草稿;两边差一个字在句中间(句末的字还在说,不标)。
#[tokio::test]
async fn two_lanes_show_each_engines_draft() {
    let helper = Helper::spawn("two_lanes_show_each_engines_draft").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let scene = voice_scene(
        1,
        SpeechPhase::Listening,
        vec![lane("doubao", LaneState::Listening, "我想用包输入"), lane("sensevoice", LaneState::Listening, "我想用报输入")],
        None,
    );
    let state = show(&helper, &tx, &mut inbound, scene).await;
    assert_eq!(state["voice"], true);
    assert_eq!(state["lanes"].as_array().map(Vec::len), Some(2));
    assert_eq!(state["lanes"][0]["name"], "豆包");
    assert_eq!(state["lanes"][0]["state"], "listen");
    assert_eq!(state["lanes"][0]["marks"], json!([["我想用", "s"], ["包", "d"], ["输入", "s"]]));
    assert!(state["choice"].is_null(), "没有选择卡");
}

/// 说了很长一段话(超过 300 字)时,各路通道的草稿一路增长,最后各路给出选择卡:每条通道最多留几行,更早的行滚出去;
/// 各行之间、行和面板底部、行里的文字之间都不能互相压住。三个字号各跑一遍。
/// 肉眼检查的图是 very_long_speech_*_<档位>/scene-N.png(PINSHUO_UI_TEST_SHOTS):1 短句,2 很长的一段,3 一路就绪,4 选择卡(少量不同),5 选择卡(很多不同)。
async fn very_long_speech(size: &str) {
    let name = format!("very_long_speech_{size}");
    let helper = Helper::spawn_with_env(&name, &[("PINSHUO_VOICE_SIZE", size)]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let base = "但是自进化技能库和特定的技能库，通常可能来说，我们希望设计的是绑定的状态，也就是说，是配套的。也就是说，技能库本身你是通过外部安装或者是查找安装形成固定状态，而自进化技能库是允许根据历史消息进行汇总变更的。但是由于这个，通常来说，我们指定一个Agent或多个Agent绑定这个固定技能库的时候，它也要绑定对应的自进化技能库。这样的话才能够使得它的行为和我们特定的技能库是强相关的。";
    let long = format!("{base}{base}");
    assert!(long.chars().count() > 300);
    let other = long.replace("自进化", "自净化").replace("汇总", "汇同");
    let near = long.replacen("汇总", "汇同", 1);
    let engines = ["doubao", "sensevoice", "azure", "sogou"];
    let text = |i: usize| if i % 2 == 0 { long.clone() } else { other.clone() };

    let short = voice_scene(1, SpeechPhase::Listening, engines.iter().map(|e| lane(e, LaneState::Listening, "但是自进化技能库")).collect(), None);
    show(&helper, &tx, &mut inbound, short).await;
    let growing = voice_scene(2, SpeechPhase::Listening, engines.iter().enumerate().map(|(i, e)| lane(e, LaneState::Listening, &text(i))).collect(), None);
    let state = show(&helper, &tx, &mut inbound, growing).await;
    assert_eq!(state["lanes"].as_array().map(Vec::len), Some(4));
    let done = voice_scene(
        3,
        SpeechPhase::Recognizing,
        engines.iter().enumerate().map(|(i, e)| lane(e, if i == 0 { LaneState::Ready } else { LaneState::Recognizing }, &text(i))).collect(),
        None,
    );
    show(&helper, &tx, &mut inbound, done).await;

    let few = VoiceChoice {
        items: vec![choice_item(&["doubao"], &long), choice_item(&["sensevoice"], &near)],
        highlight: 0,
        auto_index: 0,
        differences: 1,
        ..Default::default()
    };
    show(&helper, &tx, &mut inbound, voice_scene(4, SpeechPhase::Recognizing, vec![], Some(few))).await;
    let many = VoiceChoice {
        items: engines.iter().enumerate().map(|(i, e)| choice_item(&[e], &text(i))).collect(),
        highlight: 1,
        auto_index: 0,
        differences: 9,
        ..Default::default()
    };
    show(&helper, &tx, &mut inbound, voice_scene(5, SpeechPhase::Recognizing, vec![], Some(many))).await;
    let three = VoiceChoice {
        items: vec![
            choice_item(&["doubao"], &long),
            choice_item(&["sensevoice"], &long.replacen("汇总", "汇同", 1)),
            choice_item(&["azure"], &long.replacen("强相关", "墙相关", 1).replacen("绑定", "邦定", 2)),
        ],
        highlight: 0,
        auto_index: 0,
        differences: 3,
        ..Default::default()
    };
    show(&helper, &tx, &mut inbound, voice_scene(6, SpeechPhase::Recognizing, vec![], Some(three))).await;
}

#[tokio::test]
async fn very_long_speech_keeps_the_lanes_apart_small() {
    very_long_speech("small").await;
}

#[tokio::test]
async fn very_long_speech_keeps_the_lanes_apart_medium() {
    very_long_speech("medium").await;
}

#[tokio::test]
async fn very_long_speech_keeps_the_lanes_apart_large() {
    very_long_speech("large").await;
}

/// 一条通道已就绪,一条失败(不可用),其余照常。
#[tokio::test]
async fn one_lane_ready_and_one_failed() {
    let helper = Helper::spawn("one_lane_ready_and_one_failed").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let scene = voice_scene(
        1,
        SpeechPhase::Recognizing,
        vec![lane("doubao", LaneState::Ready, "今天天气很好"), lane("xunfei", LaneState::Failed, "")],
        None,
    );
    let state = show(&helper, &tx, &mut inbound, scene).await;
    assert_eq!(state["lanes"][0]["state"], "ready");
    assert_eq!(state["lanes"][1]["state"], "failed");
    assert_eq!(state["lanes"][1]["marks"], json!([]));
}

/// 三条通道结果不一致:选择卡,第二项高亮,没有倒计时。
#[tokio::test]
async fn three_lane_choice_with_second_highlighted() {
    let helper = Helper::spawn("three_lane_choice_with_second_highlighted").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = VoiceChoice {
        items: vec![
            choice_item(&["doubao"], "天上午九点半要参加产品评审会议"),
            choice_item(&["xunfei"], "天上午神点半要参加产品评审会议"),
            choice_item(&["sensevoice"], "天上午九点半要参加产品评审会议，请"),
        ],
        highlight: 1,
        auto_index: 0,
        differences: 1,
        ..Default::default()
    };
    let lanes = vec![lane("doubao", LaneState::Ready, "x"), lane("xunfei", LaneState::Ready, "y"), lane("sensevoice", LaneState::Ready, "z")];
    let state = show(&helper, &tx, &mut inbound, voice_scene(1, SpeechPhase::Recognizing, lanes, Some(choice))).await;
    let c = &state["choice"];
    assert_eq!(c["rows"].as_array().map(Vec::len), Some(3));
    assert_eq!(c["highlight"], 1);
    assert_eq!(c["aligned"], true);
    assert_eq!(c["differences"], 1);
    assert_eq!((c["cd"].as_u64(), c["cdTotal"].as_u64()), (Some(0), Some(0)));
    assert!(state["lanes"].is_null(), "选择卡取代通道视图");
    assert_eq!(c["rows"][1]["name"], "讯飞");
    // 每行的格子列数相同,改动格子在同一列。
    let cols = c["rows"][0]["full"].as_array().unwrap().len();
    assert!(c["rows"].as_array().unwrap().iter().all(|r| r["full"].as_array().unwrap().len() == cols));
    assert_eq!(c["rows"][1]["full"][1], json!(["d", "神"]));
}

/// 倒计时过半:剩余毫秒数在 Scene 里,界面按自己的时钟走(截图时已经过去 60 毫秒)。
#[tokio::test]
async fn choice_countdown_at_about_half() {
    let helper = Helper::spawn_with_env("choice_countdown_at_about_half", &[("PINSHUO_UI_SNAPSHOT_MS", "60")]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = VoiceChoice {
        items: vec![choice_item(&["doubao"], "今天天汽很好"), choice_item(&["xunfei"], "今天天气很好")],
        highlight: 0,
        countdown_ms: 3000,
        countdown_total_ms: 6000,
        auto_index: 0,
        differences: 1,
    };
    let scene = voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice));
    let state = show(&helper, &tx, &mut inbound, scene).await;
    assert_eq!((state["choice"]["cd"].as_u64(), state["choice"]["cdTotal"].as_u64()), (Some(3000), Some(6000)));
    assert_eq!(state["choice"]["auto"], "豆包");
}

/// 两个引擎说出同一句:合并成一项,名字连起来;另一项单独一行。
#[tokio::test]
async fn merged_choice_lists_both_engines_on_one_item() {
    let helper = Helper::spawn("merged_choice_lists_both_engines_on_one_item").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = VoiceChoice {
        items: vec![choice_item(&["doubao", "sensevoice"], "我想用豆包输入法"), choice_item(&["xunfei"], "我想用豆包输入发")],
        highlight: 0,
        auto_index: 0,
        differences: 1,
        countdown_ms: 4000,
        countdown_total_ms: 6000,
    };
    let state = show(&helper, &tx, &mut inbound, voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice))).await;
    assert_eq!(state["choice"]["rows"][0]["name"], "豆包 + SenseVoice");
    assert_eq!(state["choice"]["rows"][0]["ids"], json!(["doubao", "sensevoice"]));
    assert_eq!(state["choice"]["rows"][1]["name"], "讯飞");
    assert_eq!(state["choice"]["auto"], "豆包 + SenseVoice");
}

/// 选完之后,最终文字单独一条 ENDED/FINAL:选择卡收起,界面回到普通的语音胶囊。
#[tokio::test]
async fn choice_gives_way_to_the_final_text() {
    let helper = Helper::spawn("choice_gives_way_to_the_final_text").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = VoiceChoice {
        items: vec![choice_item(&["doubao"], "我想用豆包"), choice_item(&["xunfei"], "我想用讯飞")],
        highlight: 0,
        auto_index: 0,
        differences: 1,
        ..Default::default()
    };
    show(&helper, &tx, &mut inbound, voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice))).await;

    let ended = Scene {
        seq: 2,
        voice: Some(VoicePanel {
            phase: SpeechPhase::Ended as i32,
            outcome: VoiceOutcome::Final as i32,
            final_text: "我想用豆包".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let state = show(&helper, &tx, &mut inbound, ended).await;
    assert!(state["choice"].is_null() && state["lanes"].is_null());
    assert_eq!(state["outcome"], VoiceOutcome::Final as i32);
}

/// 单引擎(没有通道,没有选择卡)的语音面板不带任何多引擎状态。
#[tokio::test]
async fn single_engine_panel_has_no_multi_engine_state() {
    let helper = Helper::spawn("single_engine_panel_has_no_multi_engine_state").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;
    let state = show(&helper, &tx, &mut inbound, voice_scene(1, SpeechPhase::Listening, vec![lane("doubao", LaneState::Listening, "你")], None)).await;
    assert!(state["lanes"].is_null() && state["choice"].is_null());
}


fn record(engine: &str, picks: u32, won: u32) -> EngineRecord {
    EngineRecord { engine_id: engine.into(), picks, won }
}

/// 台阶 `dual-small-3-sentence` 的同一幕:两条通道在听、一条草稿里有两处不同,带选中率条
/// (豆包 884 次里选中 584 次 = 66%,讯飞还没有记录)。
#[tokio::test]
async fn lanes_with_the_record_strip_like_taijie() {
    let helper = Helper::spawn("lanes_with_the_record_strip_like_taijie").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let mut scene = voice_scene(
        1,
        SpeechPhase::Listening,
        vec![
            lane("doubao", LaneState::Listening, "今天天汽很好，我们去公园散步，顺便买一杯咖啡，然后回来把上周没写完的周包补上，再看看明天的会"),
            lane("xunfei", LaneState::Listening, "今天天气很好，我们去公园散步，顺便买一杯咖啡，然后回来把上周没写完的周报补上"),
        ],
        None,
    );
    scene.voice.as_mut().unwrap().record = vec![record("doubao", 884, 584), record("xunfei", 0, 0)];
    let state = show(&helper, &tx, &mut inbound, scene).await;
    let rec = state["record"].as_array().expect("有选中率条");
    assert_eq!(rec.len(), 2);
    assert_eq!((rec[0]["id"].clone(), rec[0]["pct"].clone(), rec[0]["won"].clone()), (json!("doubao"), json!(66), json!(584)));
    assert!(rec[1].get("pct").is_none(), "没有记录不写 0%:{}", rec[1]);
}

/// 台阶 `dual-small-6b-choose` 的同一幕:两路都读出了长句,各有两处不同,选择卡带选中率条。
#[tokio::test]
async fn choice_with_the_record_strip_like_taijie() {
    let helper = Helper::spawn("choice_with_the_record_strip_like_taijie").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let a = "今天天气很好，我们去公园散步，顺便买一杯咖啡，然后回来把上周没写完的周包补上，再看看明天的会议安排有没有冲突。晚上想去超市买点菜，做一锅番茄牛南，顺便给朋友打个电话约周末爬山。";
    let b = "今天天气很好，我们去公园散步，顺便买一杯咖啡，然后回来把上周没写完的周报补上，再看看明天的会议安排有没有冲突。晚上想去超市买点菜，做一锅番茄牛腩，顺便给朋友打个电话约周末爬山。";
    let choice = VoiceChoice {
        items: vec![choice_item(&["doubao"], a), choice_item(&["xunfei"], b)],
        highlight: 0,
        auto_index: 0,
        differences: 2,
        ..Default::default()
    };
    let mut scene = voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice));
    scene.voice.as_mut().unwrap().record = vec![record("doubao", 884, 584), record("xunfei", 0, 0)];
    let state = show(&helper, &tx, &mut inbound, scene).await;
    assert_eq!(state["record"].as_array().map(Vec::len), Some(2));
    assert_eq!(state["choice"]["aligned"], true);
}

/// 四个引擎、其中两个说了同一句(合并的一项,渐变边框),都带选中率条;台阶 `dual-merged-choose` 的情形。
#[tokio::test]
async fn merged_choice_with_four_engines_and_the_record_strip() {
    let helper = Helper::spawn("merged_choice_with_four_engines_and_the_record_strip").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = VoiceChoice {
        items: vec![
            choice_item(&["doubao", "sensevoice"], "明天上午九点半要参加产品评审会议"),
            choice_item(&["xunfei"], "明天上午神点半要参加产品评审会议"),
            choice_item(&["azure"], "明天上午九点半要参加产品平审会议"),
        ],
        highlight: 0,
        auto_index: 0,
        differences: 2,
        countdown_ms: 4200,
        countdown_total_ms: 6000,
    };
    let mut scene = voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice));
    scene.voice.as_mut().unwrap().record =
        vec![record("doubao", 120, 72), record("xunfei", 40, 9), record("sensevoice", 120, 31), record("azure", 0, 0)];
    let state = show(&helper, &tx, &mut inbound, scene).await;
    assert_eq!(state["record"].as_array().map(Vec::len), Some(4));
    assert_eq!(state["choice"]["rows"][0]["names"], json!(["豆包", "SenseVoice"]));
    assert_eq!(state["choice"]["rows"][0]["colors"], json!([crate::engines::describe("doubao").1, crate::engines::describe("sensevoice").1]));
}

/// 四个引擎读同一句长话、各有近十处不同(现场截图的情形):整行折叠档位从宽到紧都给了界面,最紧的一档只剩改动。
/// 肉眼检查的图是 scene-1.png(PINSHUO_UI_TEST_SHOTS):各路应该是一行、改动竖着对齐,下面有一条高亮那一路的整句。
#[tokio::test]
async fn long_choice_with_many_differences_gives_tighter_folds() {
    let helper = Helper::spawn("long_choice_with_many_differences_gives_tighter_folds").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = VoiceChoice {
        items: vec![
            choice_item(&["doubao"], "但是自进化技能库和特定的技能库，通常可能来说，我们希望设计的是绑定的状态，也就是说，是配套的。也就是说，技能库本身你是通过外部安装或者是查找安装形成固定状态，而自进化技能库是允许根据历史消息进行汇总变更的。但是由于这个，通常来说，我们指定一个Agent或多个Agent绑定这个固定技能库的时候，它也要绑定对应的自进化技能库。这样的话才能够使得它的行为和我们特定的技能库是强相关的。"),
            choice_item(&["sogou"], "但是自进化技能库和特定的技能库通常可能来说我们希望设计的是绑定的状态，也就是说是配套的，也就是说技能库本身也是通过外部安装或者是查找安装形成固定状态，而自进化技能库是允许根据历史消息进行汇同变更的，但是由于这个通常来说我们指定一个agent或多个agent绑定这个固定技能库的时候，它也要绑定对应的自进化技能库，这样的话才能够使得他的行为和我们特定的技能故事嗯强相关的。"),
            choice_item(&["azure"], "但是自净化技能库和特定的技能库通常可能来说，我们希望设计的是绑定的状态，也就是说是配套的。也就是说技能库本身你是通过外部安装或者是查找安装形成固定状态，而自净化技能库是允许。根据历史消息进行汇同变更的，但是由于这个通常来说，我们指定一个agent或多个agent绑定这个固定技能库的时候，它也要绑定对应的资金化技能库，这样的话才能够使得它的行为和。我们特定的技能故事。嗯，长相关的。"),
            choice_item(&["sensevoice"], "但是自净化技能库和特定的技能库通常可能来说，我们希望设计的是绑定的状态。也就是说是配套的。也就是说技能库本身你是通过外部安装或者是查找安装形成固定状态而自净化技能库是允许。根据历史消息进行会统变更的。但是由于这个通常来说，我们指定一个A件或多个A件绑定这个固定技能库的时候，他也要绑定对应的自净化技能库。这样的话才能够使得他的行为和我们特定的技能库是嗯全相关的。"),
        ],
        highlight: 0,
        auto_index: 0,
        differences: 9,
        ..Default::default()
    };
    let state = show(&helper, &tx, &mut inbound, voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice))).await;
    let c = &state["choice"];
    assert_eq!(c["aligned"], true);
    for row in c["rows"].as_array().unwrap() {
        let levels = row["folds"].as_array().unwrap();
        assert!(levels.len() >= 2, "至少两档折叠");
        let width = |l: &Value| l.as_array().unwrap().iter().map(|cell| cell[1].as_str().unwrap().chars().count()).sum::<usize>();
        assert!(width(levels.last().unwrap()) < width(&levels[0]), "最紧的一档比第 0 档短");
    }
}

/// 中等长度的一句、四处不同:放得下一行,各路只剩改动对齐成列(多数一致的淡一档,个别的最亮),下面有一条高亮那一路的整句。
/// 肉眼检查的图是 scene-1.png(PINSHUO_UI_TEST_SHOTS)。
#[tokio::test]
async fn medium_choice_shows_the_diff_strip_and_the_full_sentence() {
    let helper = Helper::spawn("medium_choice_shows_the_diff_strip_and_the_full_sentence").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = VoiceChoice {
        items: vec![
            choice_item(&["doubao"], "我们希望自进化技能库和绑定的状态是配套的，也就是说技能库本身是通过外部安装形成固定状态"),
            choice_item(&["sogou"], "我们希望自进化技能库和绑定的状态是配套的，也就是说技能库本身也是通过外部安装形成固定状态"),
            choice_item(&["azure"], "我们希望自净化技能库和绑定的状态是配套的，也就是说技能库本身你是通过外部安装形成固定状态"),
            choice_item(&["sensevoice"], "我们希望自净化技能库和绑定的状态是配套的，也就是说技能库本身你是通过外部按装形成固定状态"),
        ],
        highlight: 0,
        auto_index: 0,
        differences: 3,
        ..Default::default()
    };
    let state = show(&helper, &tx, &mut inbound, voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice))).await;
    assert_eq!(state["choice"]["aligned"], true);
    assert_eq!(state["choice"]["rows"].as_array().map(Vec::len), Some(4));
}

/// 同一个词在整句里出现三次、两个引擎各自读得前后一致:选择卡只标第一处,"N 处不同"也只算一处;折叠档里重复的列只剩"…"。
#[tokio::test]
async fn a_repeated_difference_is_shown_once_in_the_choice() {
    let helper = Helper::spawn("a_repeated_difference_is_shown_once_in_the_choice").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = VoiceChoice {
        items: vec![
            choice_item(&["doubao"], "哈基说今天哈基要上线然后哈基发布新版本"),
            choice_item(&["sogou"], "哈吉说今天哈吉要上线然后哈吉发布新版本"),
        ],
        highlight: 0,
        auto_index: 0,
        differences: 3,
        ..Default::default()
    };
    let state = show(&helper, &tx, &mut inbound, voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice))).await;
    let c = &state["choice"];
    assert_eq!(c["aligned"], true);
    assert_eq!(c["differences"], 1, "三次同样的改动只算一处");
    for row in c["rows"].as_array().unwrap() {
        let marked = |cells: &Value| cells.as_array().unwrap().iter().filter(|cell| cell[0] == "d").count();
        assert_eq!(marked(&row["full"]), 1);
        assert_eq!(marked(&row["fold"]), 1);
    }
}

/// 十个引擎里六个说了同一句(多数一致):选择卡折叠成一行加票数条;按方向键后展开成各项(决策 0027)。
#[tokio::test]
async fn a_majority_choice_folds_to_one_line_and_opens_when_the_highlight_moves() {
    let helper = Helper::spawn("a_majority_choice_folds_to_one_line_and_opens_when_the_highlight_moves").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let choice = |highlight: u32, countdown_ms: u32| VoiceChoice {
        items: vec![
            choice_item(&["doubao", "xunfei", "sensevoice", "azure", "qwen", "funasr"], "明天上午九点半要参加产品评审会议"),
            choice_item(&["sogou", "wanxiang", "baidu"], "明天上午神点半要参加产品评审会议"),
            choice_item(&["qqpinyin"], "明天上午九点半要参加产品平审会议"),
        ],
        highlight,
        auto_index: 0,
        differences: 2,
        countdown_ms,
        countdown_total_ms: if countdown_ms > 0 { 1500 } else { 0 },
    };
    let mut scene = voice_scene(1, SpeechPhase::Recognizing, vec![], Some(choice(0, 1200)));
    scene.voice.as_mut().unwrap().record = vec![record("doubao", 120, 72), record("xunfei", 40, 9), record("sensevoice", 120, 31)];
    let state = show(&helper, &tx, &mut inbound, scene).await;
    let c = &state["choice"];
    assert_eq!((c["votes"].as_u64(), c["total"].as_u64(), c["majority"].as_bool()), (Some(6), Some(10), Some(true)));
    assert_eq!(c["autoIndex"], 0);
    assert_eq!(c["rows"].as_array().map(Vec::len), Some(3), "三项都在数据里，折叠只是界面不画");

    // 用户按了 ↓:高亮不在默认项上,倒计时停住,选择卡展开。
    let state = show(&helper, &tx, &mut inbound, voice_scene(2, SpeechPhase::Recognizing, vec![], Some(choice(1, 0)))).await;
    assert_eq!(state["choice"]["highlight"], 1);
    assert_eq!(state["choice"]["majority"], true);
}

/// 大档位:通道、选择卡的字号、名字列、选中率条都随档位变大(台阶 `dual-large-*`)。
#[tokio::test]
async fn lanes_and_choice_follow_the_large_size() {
    let helper = Helper::spawn_with_env("lanes_and_choice_follow_the_large_size", &[("PINSHUO_VOICE_SIZE", "large")]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let mut scene = voice_scene(
        1,
        SpeechPhase::Recognizing,
        vec![
            lane("doubao", LaneState::Ready, "明天上午九点半要参加产品评审会议"),
            lane("xunfei", LaneState::Recognizing, "明天上午神点半"),
            lane("azure", LaneState::Failed, ""),
        ],
        None,
    );
    scene.voice.as_mut().unwrap().record = vec![record("doubao", 120, 72), record("xunfei", 40, 9), record("azure", 0, 0)];
    show(&helper, &tx, &mut inbound, scene).await;

    let choice = VoiceChoice {
        items: vec![choice_item(&["doubao"], "明天上午九点半要参加产品评审会议"), choice_item(&["xunfei"], "明天上午神点半要参加产品评审会议")],
        highlight: 1,
        auto_index: 0,
        differences: 1,
        ..Default::default()
    };
    let mut scene = voice_scene(2, SpeechPhase::Recognizing, vec![], Some(choice));
    scene.voice.as_mut().unwrap().record = vec![record("doubao", 120, 72), record("xunfei", 40, 9)];
    show(&helper, &tx, &mut inbound, scene).await;
}

// ---------------------------------------------------------------------------
// 多拼音后端(决策 0009、0014):候选来源、引擎条、优选缘由
// ---------------------------------------------------------------------------

fn sources(ids: &[&[&str]]) -> Vec<CandidateSources> {
    ids.iter().map(|one| CandidateSources { engine_ids: one.iter().map(|s| s.to_string()).collect() }).collect()
}

fn pinyin_lane(id: &str, on: bool) -> PinyinLane {
    PinyinLane { engine_id: id.into(), state: if on { PinyinLaneState::Active } else { PinyinLaneState::Dropped } as i32 }
}

/// 一张带来源信息的候选卡片。`rows` 是 (候选文字, 给出它的引擎)。
fn multi_card(seq: u64, highlight: u32, rows: &[(&str, &[&str])], lanes: Vec<PinyinLane>, preferred: PreferredReason) -> Scene {
    Scene {
        seq,
        card: Some(CandidateCard {
            preedit: "ni'hao".into(),
            cursor: 6,
            page: Some(CandidatePage {
                snapshot: seq,
                page_index: 0,
                page_count: 1,
                page_size: 5,
                total: rows.len() as u32,
                texts: rows.iter().map(|(t, _)| t.to_string()).collect(),
                highlight_in_page: highlight,
                sources: sources(&rows.iter().map(|(_, ids)| *ids).collect::<Vec<_>>()),
                lanes,
                preferred: preferred as i32,
            }),
            run_text: String::new(),
            picked_in_page: None,
            segments: vec![],
        }),
        ..Default::default()
    }
}

/// 三路都在:你好三家一致(优选 · 多数一致),拟好只有豆包,你号只有搜狗;高亮第二项时给出它的引擎亮起。
#[tokio::test]
async fn three_pinyin_lanes_show_who_gave_each_candidate() {
    let helper = Helper::spawn("three_pinyin_lanes_show_who_gave_each_candidate").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let lanes = || vec![pinyin_lane("doubao", true), pinyin_lane("sogou", true), pinyin_lane("wanxiang", true)];
    let rows: &[(&str, &[&str])] = &[
        ("你好", &["doubao", "sogou", "wanxiang"]),
        ("拟好", &["doubao"]),
        ("你号", &["sogou", "wanxiang"]),
        ("尼豪", &["wanxiang"]),
    ];
    let state = show(&helper, &tx, &mut inbound, multi_card(1, 0, rows, lanes(), PreferredReason::Consensus)).await;
    assert_eq!(state["preferred"], 2);
    assert_eq!(state["pinyin_lanes"].as_array().map(Vec::len), Some(3));
    assert_eq!(state["pinyin_lanes"][0]["name"], "豆包");
    assert_eq!(state["pinyin_lanes"][1]["name"], "搜狗");
    assert_eq!(state["pinyin_lanes"][2]["name"], "万象");
    assert_eq!(state["pinyin_lanes"][2]["on"], true);
    assert_eq!(state["sources"][0]["ids"], json!(["doubao", "sogou", "wanxiang"]));
    assert_eq!(state["sources"][1]["ids"], json!(["doubao"]));

    // 光标下移到第二项:同一份来源,只有高亮变了;优选标签仍在第一项。
    show(&helper, &tx, &mut inbound, multi_card(2, 1, rows, lanes(), PreferredReason::Consensus)).await;
}

/// 一路中途退出:引擎条里标"退出",候选不再有它;只剩一路时没有优选标签。
#[tokio::test]
async fn a_pinyin_lane_that_dropped_out_is_marked() {
    let helper = Helper::spawn("a_pinyin_lane_that_dropped_out_is_marked").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let both = vec![pinyin_lane("doubao", true), pinyin_lane("sogou", true)];
    let rows: &[(&str, &[&str])] = &[("你好", &["doubao", "sogou"]), ("拟好", &["doubao"]), ("你号", &["sogou"])];
    show(&helper, &tx, &mut inbound, multi_card(1, 0, rows, both, PreferredReason::Anchor)).await;

    let one = vec![pinyin_lane("doubao", true), pinyin_lane("sogou", false)];
    let rows: &[(&str, &[&str])] = &[("你好", &["doubao"]), ("拟好", &["doubao"])];
    let state = show(&helper, &tx, &mut inbound, multi_card(2, 0, rows, one, PreferredReason::Unspecified)).await;
    assert_eq!(state["pinyin_lanes"][1]["on"], false);
    assert_eq!(state["preferred"], 0);
}

/// 单后端的页没有来源信息:界面状态里也没有,卡片画原来的样子。来源数与候选数对不上时宁可不画。
#[tokio::test]
async fn single_backend_and_mismatched_sources_draw_nothing_extra() {
    let helper = Helper::spawn("single_backend_and_mismatched_sources_draw_nothing_extra").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let state = show(&helper, &tx, &mut inbound, card_scene(1)).await;
    assert!(state["pinyin_lanes"].is_null() || state["pinyin_lanes"].as_array().is_some_and(Vec::is_empty));
    assert!(state["sources"].is_null() || state["sources"].as_array().is_some_and(Vec::is_empty));
    assert_eq!(state["preferred"], 0);

    // 两路,但来源只有一项(候选有两项):没有圆点,引擎条照常。
    let mut scene = multi_card(2, 0, &[("你好", &["doubao"]), ("拟好", &["doubao"])], vec![pinyin_lane("doubao", true), pinyin_lane("sogou", true)], PreferredReason::Anchor);
    scene.card.as_mut().unwrap().page.as_mut().unwrap().sources.pop();
    let state = show(&helper, &tx, &mut inbound, scene).await;
    assert!(state["sources"].is_null() || state["sources"].as_array().is_some_and(Vec::is_empty));
    assert_eq!(state["pinyin_lanes"].as_array().map(Vec::len), Some(2));
}

/// 浅色卡片、四路引擎、两页:圆点的颜色压暗后仍看得清;长候选不挤掉圆点;优选标签只在第一页。
#[tokio::test]
async fn four_pinyin_lanes_on_a_light_card_over_two_pages() {
    let cfg = tempfile::tempdir().unwrap();
    let dir = cfg.path().join("pinshuo");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("candidate-scheme"), "light\n").unwrap();
    std::fs::write(dir.join("candidate-theme"), "indigo\n").unwrap();
    let helper = Helper::spawn_with_env("four_pinyin_lanes_on_a_light_card_over_two_pages", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("APPDATA", cfg.path().to_str().unwrap())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let lanes = vec![pinyin_lane("doubao", true), pinyin_lane("sogou", true), pinyin_lane("wanxiang", true), pinyin_lane("xunfei", false)];
    let rows: &[(&str, &[&str])] = &[
        ("明天上午九点半要参加产品评审会议", &["doubao", "sogou", "wanxiang"]),
        ("明天上午九点半", &["doubao", "wanxiang"]),
        ("明天上午", &["sogou"]),
        ("明天", &["doubao", "sogou", "wanxiang"]),
        ("名", &["wanxiang"]),
    ];
    let mut first = multi_card(1, 0, rows, lanes.clone(), PreferredReason::Anchor);
    {
        let page = first.card.as_mut().unwrap().page.as_mut().unwrap();
        page.page_count = 2;
        page.total = 9;
    }
    let state = show(&helper, &tx, &mut inbound, first).await;
    assert_eq!(state["pinyin_lanes"].as_array().map(Vec::len), Some(4));
    assert_eq!(state["pinyin_lanes"][3]["name"], "讯飞");
    assert_eq!(state["pinyin_lanes"][3]["on"], false);

    // 第二页:优选标签消失(它只说第一项),引擎条和圆点还在。
    let mut second = multi_card(2, 0, &[("名天", &["sogou"]), ("鸣天", &["doubao", "sogou"])], lanes, PreferredReason::Anchor);
    {
        let page = second.card.as_mut().unwrap().page.as_mut().unwrap();
        page.page_index = 1;
        page.page_count = 2;
        page.total = 9;
    }
    let state = show(&helper, &tx, &mut inbound, second).await;
    assert_eq!(state["preferred"], 0);
    assert_eq!(state["sources"].as_array().map(Vec::len), Some(2));
}

/// 首选候选很长时,行尾的控件依次让位(优选标签 → 圆点矩阵 → 空格标签),再长就在行内换行,把全部内容显示出来。
/// 肉眼检查的图是 scene-1.png(中等长度:只收优选标签、空格)、scene-2.png(一行放不下:控件全收,换成两行)、
/// scene-3.png(特别长,三行,第二项也换行,行高和高亮方块跟着变)、scene-4.png(单后端,特别长)、
/// scene-5.png(长到超出行数上限:最后用省略号)(PINSHUO_UI_TEST_SHOTS)。
#[tokio::test]
async fn a_long_first_candidate_gives_way_and_then_wraps() {
    let helper = Helper::spawn("a_long_first_candidate_gives_way_and_then_wraps").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let lanes = || vec![pinyin_lane("doubao", true), pinyin_lane("sogou", true), pinyin_lane("wanxiang", true)];
    let all: &[&str] = &["doubao", "sogou", "wanxiang"];
    let medium = "明天上午九点半要参加产品评审会议然后去机场接人";
    let long = "明天上午九点半要参加产品评审会议然后去机场接人再回公司整理会议纪要发给大家";
    let longest = "明天上午九点半要参加产品评审会议然后去机场接人再回公司整理会议纪要发给大家最后晚上还要和客户确认下周的排期";
    let silly = longest.repeat(6);

    let state = show(&helper, &tx, &mut inbound, multi_card(1, 0, &[(medium, all), ("明天上午", &["sogou"])], lanes(), PreferredReason::Consensus)).await;
    assert_eq!(state["preferred"], 2);
    show(&helper, &tx, &mut inbound, multi_card(2, 0, &[(long, all), ("明天上午", &["sogou"])], lanes(), PreferredReason::Consensus)).await;
    show(&helper, &tx, &mut inbound, multi_card(3, 0, &[(longest, all), (long, &["doubao"]), ("明天上午", &["sogou"])], lanes(), PreferredReason::Consensus)).await;

    // 单后端:没有圆点和优选。
    let mut scene = card_scene(4);
    {
        let page = scene.card.as_mut().unwrap().page.as_mut().unwrap();
        page.texts = vec![longest.to_string(), "明天".to_string()];
        page.total = 2;
        page.highlight_in_page = 0;
    }
    show(&helper, &tx, &mut inbound, scene).await;

    // 荒唐的长度:超过单个候选的行数上限,最后一行用省略号;窗口里放得下。
    show(&helper, &tx, &mut inbound, multi_card(5, 0, &[(silly.as_str(), all), (longest, &["doubao"]), ("明天上午", &["sogou"])], lanes(), PreferredReason::Consensus)).await;
}

/// 八路引擎(上限)、两页、一个没登记的长标识:引擎条一行放不下,芯片收成圆点,只有给出高亮候选的带名字;
/// 页码不被挤出卡片,圆点矩阵不顶掉候选文字。肉眼检查的图是 scene-1.png、scene-2.png(PINSHUO_UI_TEST_SHOTS)。
#[tokio::test]
async fn eight_pinyin_lanes_stay_inside_the_card() {
    let helper = Helper::spawn("eight_pinyin_lanes_stay_inside_the_card").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let ids = ["doubao", "sogou", "wanxiang", "xunfei", "qqpinyin", "baidu", "wetype", "qingjian-libime"];
    let lanes = || ids.iter().enumerate().map(|(i, id)| pinyin_lane(id, i != 3)).collect::<Vec<_>>();
    let rows: &[(&str, &[&str])] = &[
        ("明天上午九点半要参加产品评审会议", &ids[..]),
        ("明天上午九点半", &["doubao", "wanxiang", "qqpinyin"]),
        ("明天上午", &["sogou", "baidu"]),
        ("明天", &["doubao", "sogou", "wanxiang", "qqpinyin", "baidu", "wetype"]),
        ("名", &["qingjian-libime"]),
    ];
    let mut first = multi_card(1, 0, rows, lanes(), PreferredReason::Consensus);
    {
        let page = first.card.as_mut().unwrap().page.as_mut().unwrap();
        page.page_count = 2;
        page.total = 9;
    }
    let state = show(&helper, &tx, &mut inbound, first).await;
    assert_eq!(state["pinyin_lanes"].as_array().map(Vec::len), Some(8));

    // 高亮换到只有一路给出的一行:带名字的芯片跟着换。
    let mut second = multi_card(2, 4, rows, lanes(), PreferredReason::Consensus);
    {
        let page = second.card.as_mut().unwrap().page.as_mut().unwrap();
        page.page_count = 2;
        page.total = 9;
    }
    show(&helper, &tx, &mut inbound, second).await;
}

// ---------------------------------------------------------------------------
// 流式分段输入的分段条(决策 0021)
// ---------------------------------------------------------------------------

fn seg(text: &str, resolved: bool, focused: bool) -> CardSegment {
    CardSegment { text: text.into(), resolved, focused }
}

/// 一张带分段条的候选卡片:光标所在的段的候选页。
fn segment_card(seq: u64, segments: Vec<CardSegment>, texts: &[&str]) -> Scene {
    Scene {
        seq,
        card: Some(CandidateCard {
            preedit: "ni hao".into(),
            cursor: 6,
            page: Some(CandidatePage {
                snapshot: 40 + seq,
                page_index: 0,
                page_count: 1,
                page_size: 5,
                total: texts.len() as u32,
                texts: texts.iter().map(|t| t.to_string()).collect(),
                highlight_in_page: 0,
                ..Default::default()
            }),
            run_text: String::new(),
            picked_in_page: None,
            segments,
        }),
        ..Default::default()
    }
}

/// 短暂等待不应让旧候选闪暗;持续等待才调暗。只比较分段条下方的候选区。
#[tokio::test]
async fn segment_candidates_stay_bright_during_short_waits() {
    let helper = Helper::spawn_with_env("segment_candidates_stay_bright_during_short_waits", &[("PINSHUO_UI_SNAPSHOT_MS", "60")]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;
    let page = |seq, ready| segment_card(seq, vec![seg("hao", ready, true)], &["好", "号", "浩", "豪", "毫"]);
    let rows = |seq| {
        let file = std::fs::File::open(helper.shots.join(format!("scene-{seq}.png"))).unwrap();
        let mut reader = png::Decoder::new(std::io::BufReader::new(file)).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf[info.buffer_size() / 2..info.buffer_size()].to_vec()
    };
    show(&helper, &tx, &mut inbound, page(1, true)).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    show(&helper, &tx, &mut inbound, page(2, true)).await;
    show(&helper, &tx, &mut inbound, page(3, false)).await;
    assert!(rows(2) == rows(3), "短暂等待时候选不应变暗");
    tokio::time::sleep(Duration::from_millis(400)).await;
    show(&helper, &tx, &mut inbound, page(4, false)).await;
    assert!(rows(2) != rows(4), "持续等待时应调暗旧候选");
}

/// 有结果的段显示选中的文字,没有结果的显示拼音;光标所在的段高亮;界面拿到的段与前端发的一致、顺序不变。
#[tokio::test]
async fn the_segment_strip_reaches_the_card_in_order() {
    let helper = Helper::spawn("the_segment_strip_reaches_the_card_in_order").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;

    let segments = vec![seg("你", true, false), seg("hao", false, true), seg("ma", false, false)];
    let state = show(&helper, &tx, &mut inbound, segment_card(1, segments, &["好", "号", "浩"])).await;
    assert_eq!(
        state["segments"],
        json!([
            {"text": "你", "resolved": true, "focused": false},
            {"text": "hao", "resolved": false, "focused": true},
            {"text": "ma", "resolved": false, "focused": false},
        ])
    );

    // 光标移到第一段、第二段有了结果:同一条分段条,高亮换了位置。
    let segments = vec![seg("你", true, true), seg("好", true, false), seg("ma", false, false)];
    let state = show(&helper, &tx, &mut inbound, segment_card(2, segments, &["你", "尼", "泥"])).await;
    assert_eq!(state["segments"][0]["focused"], true);
    assert_eq!(state["segments"][1]["text"], "好");

    // 同步组合的卡片没有分段条。
    let state = show(&helper, &tx, &mut inbound, card_scene(3)).await;
    assert_eq!(state["segments"], Value::Null);
}

/// 段多到放不下:不崩溃,仍然渲染出来(横向滚动由界面处理)。
#[tokio::test]
async fn a_very_long_segment_strip_still_renders() {
    let helper = Helper::spawn("a_very_long_segment_strip_still_renders").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello(&mut inbound).await;
    let mut segments: Vec<CardSegment> = (0..40).map(|i| seg(&format!("字{i}"), true, false)).collect();
    segments[39].focused = true;
    let state = show(&helper, &tx, &mut inbound, segment_card(1, segments, &["好"])).await;
    assert_eq!(state["segments"].as_array().map(Vec::len), Some(40));
}

