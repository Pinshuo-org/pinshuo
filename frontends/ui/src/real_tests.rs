//! 真实桌面验证:辅助进程跑在用户正在用的 KDE Plasma(KWin,Wayland)会话里,不用容器合成器。
//! 位置不靠截图像素量(真实桌面的内容在变),而是让 KWin 自己报告窗口几何:加载一个只读的 KWin 脚本,
//! 脚本经 D-Bus 把窗口列表(只含类名含 pinshuo 的窗口,和当前活动窗口的 id)发回,测试用 dbus-monitor 收。
//! 屏幕布局取自 kscreen-doctor。
//!
//! 全部 `#[ignore]`:要在真实的 KDE Wayland 会话里、用 `--ignored` 跑,会在用户的屏幕上短暂弹出卡片。
//! 约定:卡片的窗口比内容四周各大 12 像素;卡片内容宽 360。
//! 可选环境变量 PINSHUO_REAL_SENT_LOG=1:每发出一个 Scene 往 stderr 写一行 `PSQ-SENT seq=<n> t=[HH:MM:SS.微秒]`(UTC 墙钟,微秒),
//! 配合 WAYLAND_DEBUG=client 的时间戳量"发出 Scene 到表面提交"的时间。

use std::process::{Child, Command, Stdio};

use pinshuo_proto::client::SpeechPhase;
use pinshuo_proto::ui::{
    frontend_message, helper_message, Appearance, ColorScheme, ExitStyle, FrontendMessage, PanelPosition, Placement, Rect,
    Scene, VoicePanel,
};

use super::*;

#[derive(Debug, Clone)]
struct Output {
    name: String,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    scale: f64,
}

/// kscreen-doctor 里启用的输出,几何是逻辑像素。
fn outputs() -> Vec<Output> {
    let out = Command::new("kscreen-doctor").arg("-o").output().expect("无法运行 kscreen-doctor");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // 去掉颜色转义。
    let mut clean = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for d in chars.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            clean.push(c);
        }
    }
    let mut result = Vec::new();
    let mut current: Option<(String, bool, Option<(i64, i64, i64, i64)>, f64)> = None;
    let mut push = |cur: Option<(String, bool, Option<(i64, i64, i64, i64)>, f64)>, result: &mut Vec<Output>| {
        if let Some((name, true, Some((x, y, w, h)), scale)) = cur {
            result.push(Output { name, x, y, w, h, scale });
        }
    };
    for line in clean.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Output:") {
            push(current.take(), &mut result);
            let name = rest.split_whitespace().nth(1).unwrap_or("").to_string();
            current = Some((name, false, None, 1.0));
        } else if let Some(cur) = current.as_mut() {
            if t == "enabled" {
                cur.1 = true;
            } else if let Some(g) = t.strip_prefix("Geometry:") {
                let g = g.trim();
                let (pos, size) = g.split_once(' ').unwrap();
                let (x, y) = pos.split_once(',').unwrap();
                let (w, h) = size.split_once('x').unwrap();
                cur.2 = Some((x.parse().unwrap(), y.parse().unwrap(), w.parse().unwrap(), h.parse().unwrap()));
            } else if let Some(s) = t.strip_prefix("Scale:") {
                cur.3 = s.trim().parse().unwrap_or(1.0);
            }
        }
    }
    push(current.take(), &mut result);
    assert!(!result.is_empty(), "kscreen-doctor 没有给出启用的输出：\n{clean}");
    result
}

#[derive(Debug)]
struct KWinWindow {
    class: String,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

#[derive(Debug)]
struct KWinView {
    active: String,
    windows: Vec<KWinWindow>,
    total: usize,
}

const SCRIPT: &str = r#"
function rep(s) { callDBus("org.pinshuo.Probe", "/", "org.pinshuo.Probe", "report", String(s)); }
const a = workspace.activeWindow;
rep("PSQ active=" + (a ? a.internalId : "none"));
let n = 0;
for (const w of workspace.windowList()) {
  n++;
  const c = String(w.resourceClass) + " " + String(w.resourceName) + " " + String(w.windowRole);
  if (c.indexOf("pinshuo") >= 0)
    rep("PSQ win class=" + String(w.resourceClass).replace(/ /g, "_") + " geom=" + Math.round(w.frameGeometry.x) + "," + Math.round(w.frameGeometry.y) + "," + Math.round(w.frameGeometry.width) + "," + Math.round(w.frameGeometry.height));
}
rep("PSQ count=" + n);
"#;

/// 让 KWin 报告窗口:活动窗口的 id、类名含 pinshuo 的窗口的几何。只读,不改变任何窗口。
fn kwin_query(dir: &std::path::Path) -> KWinView {
    let script = dir.join("probe.js");
    std::fs::write(&script, SCRIPT).unwrap();
    let mon_path = dir.join("monitor.txt");
    let mon_file = std::fs::File::create(&mon_path).unwrap();
    let mut monitor: Child = Command::new("dbus-monitor")
        .args(["--session", "interface='org.pinshuo.Probe'"])
        .stdout(mon_file)
        .stderr(Stdio::null())
        .spawn()
        .expect("无法运行 dbus-monitor");
    std::thread::sleep(Duration::from_millis(500));
    let bus = |args: &[&str]| {
        let out = Command::new("busctl").arg("--user").arg("call").args(args).output().expect("无法运行 busctl");
        assert!(out.status.success(), "busctl {args:?} 失败：{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let name = format!("pinshuo-probe-{}", std::process::id());
    let id = bus(&["org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "loadScript", "ss", script.to_str().unwrap(), &name]);
    let id: i64 = id.trim().trim_start_matches("i ").parse().expect("loadScript 没返回脚本号");
    bus(&["org.kde.KWin", &format!("/Scripting/Script{id}"), "org.kde.kwin.Script", "run"]);
    std::thread::sleep(Duration::from_millis(900));
    bus(&["org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "unloadScript", "s", &name]);
    std::thread::sleep(Duration::from_millis(300));
    let _ = monitor.kill();
    let _ = monitor.wait();

    let text = std::fs::read_to_string(&mon_path).unwrap_or_default();
    let mut view = KWinView { active: String::new(), windows: Vec::new(), total: 0 };
    for line in text.lines() {
        let Some(start) = line.find("\"PSQ ") else { continue };
        let body = line[start + 1..].trim_end_matches('"');
        if let Some(a) = body.strip_prefix("PSQ active=") {
            view.active = a.to_string();
        } else if let Some(c) = body.strip_prefix("PSQ count=") {
            view.total = c.parse().unwrap();
        } else if let Some(w) = body.strip_prefix("PSQ win ") {
            let class = w.split("class=").nth(1).unwrap().split(' ').next().unwrap().to_string();
            let g: Vec<i64> = w.split("geom=").nth(1).unwrap().split(',').map(|v| v.parse().unwrap()).collect();
            view.windows.push(KWinWindow { class, x: g[0], y: g[1], w: g[2], h: g[3] });
        }
    }
    assert!(view.total > 0, "KWin 脚本没有回报（dbus-monitor 没收到）：\n{text}");
    view
}

/// 现在的 UTC 时刻,格式 HH:MM:SS.微秒,与 WAYLAND_DEBUG 日志的时间戳同一种写法。
fn wall_clock() -> String {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    let day = ts.tv_sec as i64 % 86400;
    format!("{:02}:{:02}:{:02}.{:06}", day / 3600, day % 3600 / 60, day % 60, ts.tv_nsec / 1000)
}

async fn send_scene(tx: &mpsc::Sender<FrontendMessage>, scene: Scene) {
    if std::env::var_os("PINSHUO_REAL_SENT_LOG").is_some() {
        eprintln!("PSQ-SENT seq={} t=[{}]", scene.seq, wall_clock());
    }
    tx.send(scene_message(scene)).await.unwrap();
}

fn placement(x: i64, y: i64, w: i64, h: i64, output: &str) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Placement(Placement {
            caret_known: true,
            caret: Some(Rect { x: x as f32, y: y as f32, width: w as f32, height: h as f32 }),
            output_name: output.into(),
        })),
    }
}

fn output_only(name: &str) -> FrontendMessage {
    FrontendMessage { message: Some(frontend_message::Message::Placement(Placement { caret_known: false, caret: None, output_name: name.into() })) }
}

fn appearance(position: PanelPosition) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Appearance(Appearance {
            color_scheme: ColorScheme::Light as i32,
            font_pixel_size: Some(20), // 固定字号,卡片高度才确定(240)
            fallback_position: position as i32,
            ..Default::default()
        })),
    }
}

/// KWin 里这个脚本是否已加载(经 busctl 问 org.kde.kwin.Scripting.isScriptLoaded)。
fn kwin_script_loaded(name: &str) -> bool {
    let out = std::process::Command::new("busctl")
        .args(["--user", "call", "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "isScriptLoaded", "s", name])
        .output()
        .expect("无法运行 busctl");
    String::from_utf8_lossy(&out.stdout).trim() == "b true"
}

/// 测试结束时卸载脚本:辅助进程被直接杀掉(Helper 的 Drop)时来不及自己卸载,不能把脚本留在用户的 KWin 里。
struct UnloadScript;
impl Drop for UnloadScript {
    fn drop(&mut self) {
        let _ = std::process::Command::new("busctl")
            .args(["--user", "call", "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "unloadScript", "s", "pinshuo-caret"])
            .output();
    }
}

fn voice(seq: u64) -> Scene {
    Scene { seq, voice: Some(VoicePanel { phase: SpeechPhase::Listening as i32, ..Default::default() }), ..Default::default() }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(1200)).await;
}

async fn expect_hello_real(inbound: &mut Streaming<HelperMessage>) {
    match recv(inbound).await {
        helper_message::Message::Hello(h) => {
            let f = h.features.expect("Hello 缺 features");
            assert!(f.overlay, "在 KWin 里辅助进程必须报告 overlay=true");
            assert!(f.caret_follow, "在 KWin 里辅助进程必须报告 caret_follow=true");
            assert!(f.locates_system_popup, "在 KWin 里脚本装得上，辅助进程必须报告 locates_system_popup=true");
            assert!(f.mouse_pick);
        }
        other => panic!("期望 HelperHello，收到 {other:?}"),
    }
}

fn only_window(view: &KWinView) -> &KWinWindow {
    assert_eq!(view.windows.len(), 1, "KWin 里应当恰有一个辅助进程的窗口，实际 {:?}", view.windows);
    &view.windows[0]
}

/// 在每块启用的输出上:卡片在光标下方、靠近底缘时翻到上方、靠近右缘时被夹进屏幕、收起后消失、焦点不变。
#[tokio::test]
#[ignore = "需要真实的 KDE Wayland 会话（会在屏幕上短暂弹出卡片）"]
async fn real_kwin_card_follows_the_caret_on_every_output() {
    let tmp = tempfile::tempdir().unwrap();
    let outs = outputs();
    eprintln!("outputs: {outs:?}");
    let before = kwin_query(tmp.path());
    assert!(before.windows.is_empty(), "测试开始前就有 pinshuo 窗口：{:?}", before.windows);

    let _unload = UnloadScript;
    let helper = Helper::spawn("real-kwin").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_real(&mut inbound).await;
    assert!(kwin_script_loaded("pinshuo-caret"), "辅助进程应该已经把定位脚本装进了 KWin");
    tx.send(appearance(PanelPosition::Unspecified)).await.unwrap();

    let mut seq = 0;
    let mut sample = |seq: &mut u64| {
        *seq += 1;
        *seq
    };
    for o in &outs {
        // 1) 下方。窗口原点 = 卡片原点 - 14(阴影边);卡片左缘在光标左缘左 6 像素,上缘 = 光标底 + 6。窗口大小固定为卡片最大的样子。
        let (cx, cy) = (o.x + 400, o.y + 300);
        tx.send(placement(cx, cy, 2, 20, &o.name)).await.unwrap();
        send_scene(&tx, card_scene(sample(&mut seq))).await;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{}: below -> {:?} class={} (scale {})", o.name, (w.x, w.y, w.w, w.h), w.class, o.scale);
        assert_eq!((w.x, w.y), (cx - 6 - 14, cy + 20 + 6 - 14), "{}: 卡片没有在光标下方、左缘在光标左 6 像素", o.name);
        assert_eq!(w.w, 560 + 28, "{}: 窗口宽度（固定）", o.name);
        assert_eq!(view.active, before.active, "{}: 显示卡片改变了活动窗口", o.name);

        // 2) 靠近底缘:翻到光标上方,卡片底 = 光标顶 - 6。窗口按卡片最大高度(354)摆,卡片贴着窗口下沿,所以窗口顶 = 光标顶 - 6 - 354 - 14。
        let cy = o.y + o.h - 30;
        tx.send(placement(cx, cy, 2, 20, &o.name)).await.unwrap();
        send_scene(&tx, card_scene(sample(&mut seq))).await;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{}: flip -> {:?}", o.name, (w.x, w.y, w.w, w.h));
        assert_eq!(w.y, cy - 6 - 354 - 14, "{}: 下方放不下，卡片应翻到光标上方", o.name);

        // 3) 靠近右缘:卡片右缘夹在输出右缘内 8 像素。卡片宽度随内容(240 到 560),窗口宽度固定,所以只能查范围。
        let (cx, cy) = (o.x + o.w - 10, o.y + 300);
        tx.send(placement(cx, cy, 2, 20, &o.name)).await.unwrap();
        send_scene(&tx, card_scene(sample(&mut seq))).await;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{}: clamp -> {:?}", o.name, (w.x, w.y, w.w, w.h));
        let card_left = w.x + 14;
        assert!(
            card_left >= o.x + o.w - 8 - 560 && card_left <= o.x + o.w - 8 - 240,
            "{}: 卡片应被夹进输出右缘内 8 像素（卡片左缘 {card_left}，输出右缘 {}）",
            o.name,
            o.x + o.w
        );
    }

    // 收起:窗口消失,焦点还是原来的窗口。
    send_scene(&tx, Scene { seq: sample(&mut seq), exit: ExitStyle::Immediate as i32, ..Default::default() }).await;
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Hidden as i32);
    settle().await;
    let view = kwin_query(tmp.path());
    assert!(view.windows.is_empty(), "收起后 KWin 里还有辅助进程的窗口：{:?}", view.windows);
    assert_eq!(view.active, before.active, "收起后活动窗口变了");
}

/// 语音面板没有光标:指定输出时水平居中于该输出,垂直按回退位置:上中(默认,胶囊上沿在 12% 屏高处,不小于 36)、中、下中(下沿离屏幕下沿 36)。
/// 窗口比胶囊四周各大 24 像素,小档位胶囊高 52,窗口高 100、宽 608。
#[tokio::test]
#[ignore = "需要真实的 KDE Wayland 会话（会在屏幕上短暂弹出面板）"]
async fn real_kwin_voice_panel_uses_the_fallback_position_on_each_output() {
    let tmp = tempfile::tempdir().unwrap();
    let outs = outputs();
    let _unload = UnloadScript;
    let helper = Helper::spawn("real-kwin-voice").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_real(&mut inbound).await;
    let mut seq = 0;
    for position in [PanelPosition::Unspecified, PanelPosition::UpperMiddle, PanelPosition::Middle, PanelPosition::LowerMiddle] {
        tx.send(appearance(position)).await.unwrap();
        for o in &outs {
            tx.send(output_only(&o.name)).await.unwrap();
            seq += 1;
            send_scene(&tx, voice(seq)).await;
            assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
            settle().await;
            let view = kwin_query(tmp.path());
            let w = only_window(&view);
            let cx = w.x + w.w / 2;
            eprintln!("{} {:?}: window {:?}", o.name, position, (w.x, w.y, w.w, w.h));
            assert!((cx - (o.x + o.w / 2)).abs() <= 1, "{}: 面板没有水平居中（中心 {cx}，输出中心 {}）", o.name, o.x + o.w / 2);
            let capsule_top = (w.y + 24) as f64;
            let capsule_bottom = capsule_top + 52.0;
            let (got, expect, what) = match position {
                PanelPosition::Middle => ((capsule_top + capsule_bottom) / 2.0, o.y as f64 + o.h as f64 / 2.0, "中：胶囊中心"),
                PanelPosition::LowerMiddle => (capsule_bottom, o.y as f64 + o.h as f64 - 36.0, "下中：胶囊下沿"),
                _ => (capsule_top, o.y as f64 + (o.h as f64 * 0.12).max(36.0), "上中：胶囊上沿"),
            };
            assert!((got - expect).abs() <= 2.0, "{}: {what} {got}，期望约 {expect}", o.name);
        }
    }
}

/// 多引擎面板在真实 KWin 里:通道视图、选择卡、四引擎合并卡各弹出一次,每次都只有一个 pinshuo 窗口,窗口里有内容(宽高都大于 0),
/// 并用 spectacle 截下整块屏幕(只读,不点击不输入),放在 `PINSHUO_REAL_SHOTS`(默认当前目录下的 multi-shots)里供肉眼核对。
#[tokio::test]
#[ignore = "需要真实的 KDE Wayland 会话（会在屏幕上短暂弹出多引擎面板）"]
async fn real_kwin_multi_engine_panel_shows_and_can_be_captured() {
    let tmp = tempfile::tempdir().unwrap();
    let shots = std::path::PathBuf::from(std::env::var("PINSHUO_REAL_SHOTS").unwrap_or_else(|_| "multi-shots".into()));
    std::fs::create_dir_all(&shots).unwrap();
    let _unload = UnloadScript;
    let helper = Helper::spawn("real-kwin-multi").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_real(&mut inbound).await;

    let a = "今天天气很好，我们去公园散步，顺便买一杯咖啡，然后回来把上周没写完的周包补上，再看看明天的会议安排有没有冲突。";
    let b = "今天天气很好，我们去公园散步，顺便买一杯咖啡，然后回来把上周没写完的周报补上，再看看明天的会议安排有没有冲突。";
    let mut lanes = voice_scene(
        1,
        SpeechPhase::Listening,
        vec![lane("doubao", LaneState::Listening, a), lane("xunfei", LaneState::Listening, b)],
        None,
    );
    lanes.voice.as_mut().unwrap().record = vec![record("doubao", 884, 584), record("xunfei", 0, 0)];
    let mut choice = voice_scene(
        2,
        SpeechPhase::Recognizing,
        vec![],
        Some(VoiceChoice { items: vec![choice_item(&["doubao"], a), choice_item(&["xunfei"], b)], highlight: 0, auto_index: 0, differences: 2, ..Default::default() }),
    );
    choice.voice.as_mut().unwrap().record = vec![record("doubao", 884, 584), record("xunfei", 0, 0)];
    let mut merged = voice_scene(
        3,
        SpeechPhase::Recognizing,
        vec![],
        Some(VoiceChoice {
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
        }),
    );
    merged.voice.as_mut().unwrap().record =
        vec![record("doubao", 120, 72), record("xunfei", 40, 9), record("sensevoice", 120, 31), record("azure", 0, 0)];

    for (name, scene) in [("lanes", lanes), ("choice", choice), ("merged", merged)] {
        let seq = scene.seq;
        tx.send(scene_message(scene)).await.unwrap();
        let r = next_result(&mut inbound).await;
        assert_eq!((r.seq, r.state), (seq, DisplayState::Shown as i32), "{name}");
        settle().await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{name}: window {:?}", (w.x, w.y, w.w, w.h));
        assert!(w.w > 300 && w.h > 80, "{name}: 窗口太小 {:?}", (w.w, w.h));
        let png = shots.join(format!("real-{name}.png"));
        let st = Command::new("spectacle").args(["-b", "-n", "-f", "-o"]).arg(&png).status().expect("无法运行 spectacle");
        assert!(st.success() && png.exists(), "{name}: spectacle 没有截到屏幕");
    }
}

/// 重复的差异只展示一次(决策 0040)在真实 KWin 里:两个引擎都把"哈基"读得前后一致(一个全读"哈基",一个全读"哈吉"),整句出现三次,
/// 选择卡只标第一处,标题是"1 处不同";再来一张四引擎的长句。每次都只有一个 pinshuo 窗口,并用 spectacle 截下整块屏幕
/// (只读,不点击不输入),放在 `PINSHUO_REAL_SHOTS`(默认当前目录下的 repeat-shots)里供肉眼核对。
#[tokio::test]
#[ignore = "需要真实的 KDE Wayland 会话（会在屏幕上短暂弹出选择卡）"]
async fn real_kwin_repeated_difference_choice_is_shown_once_and_can_be_captured() {
    let tmp = tempfile::tempdir().unwrap();
    let shots = std::path::PathBuf::from(std::env::var("PINSHUO_REAL_SHOTS").unwrap_or_else(|_| "repeat-shots".into()));
    std::fs::create_dir_all(&shots).unwrap();
    let _unload = UnloadScript;
    let helper = Helper::spawn("real-kwin-repeat").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_real(&mut inbound).await;

    let two = voice_scene(
        1,
        SpeechPhase::Recognizing,
        vec![],
        Some(VoiceChoice {
            items: vec![
                choice_item(&["doubao"], "哈基说今天哈基要上线，然后哈基发布新版本。"),
                choice_item(&["sogou"], "哈吉说今天哈吉要上线，然后哈吉发布新版本。"),
            ],
            highlight: 0,
            auto_index: 0,
            differences: 3,
            ..Default::default()
        }),
    );
    let four = voice_scene(
        2,
        SpeechPhase::Recognizing,
        vec![],
        Some(VoiceChoice {
            items: vec![
                choice_item(&["doubao"], "但是自进化技能库和特定的技能库通常可能来说我们希望设计的是绑定的状态，而自进化技能库是允许根据历史消息进行汇总变更的。"),
                choice_item(&["sogou"], "但是自进化技能库和特定的技能库通常可能来说我们希望设计的是绑定的状态，而自进化技能库是允许根据历史消息进行汇同变更的。"),
                choice_item(&["azure"], "但是自净化技能库和特定的技能库通常可能来说我们希望设计的是绑定的状态，而自净化技能库是允许根据历史消息进行汇同变更的。"),
                choice_item(&["sensevoice"], "但是自净化技能库和特定的技能库通常可能来说我们希望设计的是邦定的状态，而自净化技能库是允许根据历史消息进行会统变更的。"),
            ],
            highlight: 0,
            auto_index: 0,
            differences: 6,
            ..Default::default()
        }),
    );
    for (name, scene) in [("two-engines", two), ("four-engines", four)] {
        let seq = scene.seq;
        tx.send(scene_message(scene)).await.unwrap();
        let r = next_result(&mut inbound).await;
        assert_eq!((r.seq, r.state), (seq, DisplayState::Shown as i32), "{name}");
        settle().await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{name}: window {:?}", (w.x, w.y, w.w, w.h));
        assert!(w.w > 300 && w.h > 80, "{name}: 窗口太小 {:?}", (w.w, w.h));
        let png = shots.join(format!("real-{name}.png"));
        let st = Command::new("spectacle").args(["-b", "-n", "-f", "-o"]).arg(&png).status().expect("无法运行 spectacle");
        assert!(st.success() && png.exists(), "{name}: spectacle 没有截到屏幕");
    }
}

/// 多拼音后端的候选卡片在真实 KWin 里(决策 0014):三路都在、高亮第二项、一路退出,各弹出一次,每次都只有一个 pinshuo 窗口,
/// 并用 spectacle 截下整块屏幕(只读,不点击不输入),放在 `PINSHUO_REAL_SHOTS`(默认当前目录下的 pinyin-shots)里供肉眼核对。
/// 光标放在第一块输出的 (400, 300) 处:卡片摆在它下方。
#[tokio::test]
#[ignore = "需要真实的 KDE Wayland 会话（会在屏幕上短暂弹出拼音候选卡片）"]
async fn real_kwin_multi_pinyin_card_shows_and_can_be_captured() {
    use pinshuo_proto::client::PreferredReason;
    let tmp = tempfile::tempdir().unwrap();
    let shots = std::path::PathBuf::from(std::env::var("PINSHUO_REAL_SHOTS").unwrap_or_else(|_| "pinyin-shots".into()));
    std::fs::create_dir_all(&shots).unwrap();
    let _unload = UnloadScript;
    let helper = Helper::spawn("real-kwin-pinyin").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_real(&mut inbound).await;
    tx.send(appearance(PanelPosition::Unspecified)).await.unwrap();
    let outs = outputs();
    let o = &outs[0];
    tx.send(placement(o.x + 400, o.y + 300, 2, 20, &o.name)).await.unwrap();

    let three = || vec![pinyin_lane("doubao", true), pinyin_lane("sogou", true), pinyin_lane("wanxiang", true)];
    let rows: &[(&str, &[&str])] = &[
        ("你好", &["doubao", "sogou", "wanxiang"]),
        ("拟好", &["doubao"]),
        ("你号", &["sogou", "wanxiang"]),
        ("尼豪", &["wanxiang"]),
    ];
    let dropped = vec![pinyin_lane("doubao", true), pinyin_lane("sogou", false), pinyin_lane("wanxiang", true)];
    let after: &[(&str, &[&str])] = &[("你好", &["doubao", "wanxiang"]), ("拟好", &["doubao"]), ("你号", &["wanxiang"])];
    let scenes = [
        ("all-lanes", multi_card(1, 0, rows, three(), PreferredReason::Consensus)),
        ("second-highlighted", multi_card(2, 1, rows, three(), PreferredReason::Consensus)),
        ("lane-dropped", multi_card(3, 0, after, dropped, PreferredReason::Anchor)),
    ];
    for (name, scene) in scenes {
        let seq = scene.seq;
        tx.send(scene_message(scene)).await.unwrap();
        let r = next_result(&mut inbound).await;
        assert_eq!((r.seq, r.state), (seq, DisplayState::Shown as i32), "{name}");
        settle().await;
        // 退出那一幕的抖动有 460 毫秒:再等一会儿,截到的是落定后的样子。
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{name}: window {:?}", (w.x, w.y, w.w, w.h));
        assert!(w.w > 200 && w.h > 80, "{name}: 窗口太小 {:?}", (w.w, w.h));
        let png = shots.join(format!("real-{name}.png"));
        let st = Command::new("spectacle").args(["-b", "-n", "-f", "-o"]).arg(&png).status().expect("无法运行 spectacle");
        assert!(st.success() && png.exists(), "{name}: spectacle 没有截到屏幕");
    }
}

/// 悬浮工具栏和设置窗口:工具栏出现在某块输出的右下(距右 48、距底 140),只有它一个 pinshuo 窗口,活动窗口不变;
/// OpenSettings 之后多出一个设置窗口(780x620);撤回工具栏后只剩设置窗口。用的是临时的配置目录和位置文件,不碰用户的设置。
/// 拖动没有测:不往用户的桌面注入指针事件。
#[tokio::test]
#[ignore = "需要真实的 KDE Wayland 会话（会在屏幕上短暂弹出工具栏和设置窗口）"]
async fn real_kwin_toolbar_appears_bottom_right_and_settings_window_opens() {
    let tmp = tempfile::tempdir().unwrap();
    let outs = outputs();
    eprintln!("outputs: {outs:?}");
    let _unload = UnloadScript;
    let cfg = tempfile::tempdir().unwrap();
    let pos = cfg.path().join("toolbar-pos");
    let helper = Helper::spawn_with_env("real-kwin-toolbar", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", pos.to_str().unwrap())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_real(&mut inbound).await;
    // 辅助进程起来之后才查(KWin 脚本探针在没有辅助进程的时候有时收不到回报):此时还没有可见的窗口。
    let before = kwin_query(tmp.path());
    assert!(before.windows.is_empty(), "显示工具栏之前就有 pinshuo 窗口：{:?}", before.windows);
    tx.send(FrontendMessage { message: Some(frontend_message::Message::Toolbar(pinshuo_proto::ui::Toolbar { active: true, ..Default::default() })) }).await.unwrap();
    settle().await;
    let view = kwin_query(tmp.path());
    let t = only_window(&view);
    eprintln!("toolbar window {:?}", (t.x, t.y, t.w, t.h));
    let on = outs.iter().find(|o| (t.x + t.w - (o.x + o.w) + 48).abs() <= 2 && (t.y + t.h - (o.y + o.h) + 140).abs() <= 2);
    assert!(on.is_some(), "工具栏窗口 {:?} 不在任何输出的右下（距右 48、距底 140）；输出 {outs:?}", (t.x, t.y, t.w, t.h));
    assert_eq!(t.h, 52, "胶囊高度");
    assert_eq!(view.active, before.active, "显示工具栏改变了活动窗口");

    tx.send(FrontendMessage { message: Some(frontend_message::Message::OpenSettings(pinshuo_proto::ui::OpenSettings { page: "toolbar".into() })) }).await.unwrap();
    settle().await;
    let view = kwin_query(tmp.path());
    assert_eq!(view.windows.len(), 2, "OpenSettings 之后应有工具栏和设置两个窗口：{:?}", view.windows);
    let settings = view.windows.iter().find(|w| w.w >= 600 && w.h >= 400).expect("没有设置窗口");
    eprintln!("settings window {:?}", (settings.x, settings.y, settings.w, settings.h));
    assert!(view.windows.iter().any(|w| w.h == 52), "工具栏窗口不见了");

    tx.send(FrontendMessage { message: Some(frontend_message::Message::Toolbar(pinshuo_proto::ui::Toolbar { active: false, ..Default::default() })) }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await; // 0.8 秒宽限加淡出
    let view = kwin_query(tmp.path());
    assert_eq!(view.windows.len(), 1, "撤回工具栏后应只剩设置窗口：{:?}", view.windows);
    assert!(view.windows[0].w >= 600, "剩下的应是设置窗口：{:?}", view.windows);
}
