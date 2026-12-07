//! 端到端:拉起真正的辅助进程(Qt offscreen + 软件渲染),经 Unix socket 说界面协议。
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
use pinshuo_proto::client::{CandidatePage, SpeechPhase};
use pinshuo_proto::ui::ui_service_client::UiServiceClient;
use pinshuo_proto::ui::{
    frontend_message, helper_message, CandidateCard, DisplayState, ExitStyle, FrontendHello, FrontendMessage, HelperMessage,
    Platform, Scene, SceneResult, VoiceOutcome, VoicePanel,
};
use pinshuo_proto::UI_PROTOCOL_VERSION;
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

impl Helper {
    async fn spawn(name: &str) -> Helper {
        Helper::spawn_with_env(name, &[]).await
    }

    /// 带额外环境变量地启动(例如指向私有会话总线的 DBUS_SESSION_BUS_ADDRESS)。
    async fn spawn_with_env(name: &str, envs: &[(&str, &str)]) -> Helper {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("ui.sock");
        // 每个测试一个子目录,并先清空:留着上次的 PNG 会让"已渲染"的检查不等本次渲染就通过。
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
            .env("PINSHUO_VOICE_SOUND", "off") // 测试里不出声
            .envs(envs.iter().copied())
            .stdin(Stdio::null())
            .spawn()
            .expect("无法启动 pinshuo-ui");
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

    /// 打开会话流并发出 Hello,返回(发送端, 接收流)。
    async fn open(&self, version: u32) -> (mpsc::Sender<FrontendMessage>, Streaming<HelperMessage>) {
        let (tx, rx) = mpsc::channel(16);
        tx.send(hello(version)).await.unwrap();
        let mut client = UiServiceClient::new(self.channel().await);
        let inbound = client.session(ReceiverStream::new(rx)).await.expect("Session 打不开").into_inner();
        (tx, inbound)
    }
}

/// 被测的辅助进程可执行文件:target/debug/pinshuo-ui。
/// 单元测试的可执行文件被 cxx-qt-build 放在 target/debug/build/ 深处,不能靠它的位置推算;
/// 目标目录取 CARGO_TARGET_DIR(容器脚本设置了),否则取本 crate 的 target/。
fn app_binary() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    let path = target.join("debug").join("pinshuo-ui");
    assert!(path.exists(), "找不到 {};请先 cargo build", path.display());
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
            }),
            run_text: "今天".into(),
            picked_in_page: None,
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
        other => panic!("期望 SceneResult,收到 {other:?}"),
    }
}

async fn expect_hello(inbound: &mut Streaming<HelperMessage>) {
    match recv(inbound).await {
        helper_message::Message::Hello(h) => {
            assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION);
            let f = h.features.expect("Hello 缺 features");
            // 原型不做覆盖层、光标跟随和鼠标点选,只有动画;它必须如实报告,前端才不会收起系统候选窗。
            assert!(f.animation);
            assert!(!f.overlay && !f.caret_follow && !f.mouse_pick);
        }
        other => panic!("期望 HelperHello,收到 {other:?}"),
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
    for (size, draft, fin) in [("small", "我想用写完输入", "我想用豆包输入"), ("medium", "我想用写完输入,今天天气不错", "我想用豆包输入,今天天气不错")] {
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
            assert_ne!(pair[0], pair[1], "{size}:相邻两个阶段的画面不该一样");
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
    assert!(status.success(), "--list-screens 应当成功退出:{status}");
    let mut text = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut text).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "至少列出一块屏幕");
    assert!(lines[0].trim_start().starts_with("1  ") && lines[0].ends_with("(primary)"), "第一行是主屏:{:?}", lines[0]);
    assert!(lines.iter().all(|l| l.contains('x')), "每行带大小:{lines:?}");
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
        other => panic!("期望 HelperHello,收到 {other:?}"),
    }
    let end = tokio::time::timeout(Duration::from_secs(5), inbound.message()).await.expect("流没有结束");
    assert!(matches!(end, Ok(None)), "版本不一致后应当正常结束流,实际 {end:?}");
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
mod overlay_tests;

// 真实桌面(KDE Wayland)上的覆盖层验证,全部 ignore,手动在真实会话里跑(见 README)。
#[path = "real_tests.rs"]
mod real_tests;
