//! Real desktop verification: the helper runs in the user's KDE Plasma (KWin, Wayland) session that is in use, without a container compositor.
//! Positions are not measured from screenshot pixels (real desktop content changes); instead KWin reports the window geometry itself: a read-only KWin script is loaded,
//! the script sends the window list over D-Bus (only windows whose class name contains pinshuo, plus the active window id), and the test receives it with dbus-monitor.
//! The screen layout comes from kscreen-doctor.
//!
//! All `#[ignore]`: run them with `--ignored` in a real KDE Wayland session; they briefly pop up cards on the user's screen.
//! Convention: the card window is 12 px larger than the content on each side; card content width 360.
//! Optional env var PINSHUO_REAL_SENT_LOG=1: each Scene sent writes a line `PSQ-SENT seq=<n> t=[HH:MM:SS.microseconds]` to stderr (UTC wall clock, microseconds),
//! used with WAYLAND_DEBUG=client timestamps to measure the time from sending a Scene to the surface commit.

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

/// Enabled outputs from kscreen-doctor; geometry is in logical pixels.
fn outputs() -> Vec<Output> {
    let out = Command::new("kscreen-doctor").arg("-o").output().expect("cannot run kscreen-doctor");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    // Strip color escapes.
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
    assert!(!result.is_empty(), "kscreen-doctor did not report any enabled output:\n{clean}");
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

/// Have KWin report windows: the active window id and the geometry of windows whose class name contains pinshuo. Read-only, changes no window.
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
        .expect("cannot run dbus-monitor");
    std::thread::sleep(Duration::from_millis(500));
    let bus = |args: &[&str]| {
        let out = Command::new("busctl").arg("--user").arg("call").args(args).output().expect("cannot run busctl");
        assert!(out.status.success(), "busctl {args:?} failed：{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let name = format!("pinshuo-probe-{}", std::process::id());
    let id = bus(&["org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "loadScript", "ss", script.to_str().unwrap(), &name]);
    let id: i64 = id.trim().trim_start_matches("i ").parse().expect("loadScript returned no script number");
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
    assert!(view.total > 0, "KWin script did not report (dbus-monitor received nothing):\n{text}");
    view
}

/// The current UTC time, formatted HH:MM:SS.microseconds, the same format as the WAYLAND_DEBUG log timestamps.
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
            font_pixel_size: Some(20), // fixed font size so the card height is known (240)
            fallback_position: position as i32,
            ..Default::default()
        })),
    }
}

/// Whether this script is loaded in KWin (asks org.kde.kwin.Scripting.isScriptLoaded via busctl).
fn kwin_script_loaded(name: &str) -> bool {
    let out = std::process::Command::new("busctl")
        .args(["--user", "call", "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting", "isScriptLoaded", "s", name])
        .output()
        .expect("cannot run busctl");
    String::from_utf8_lossy(&out.stdout).trim() == "b true"
}

/// Unload the script when the test ends: if the helper is killed directly (Helper's Drop), it has no time to unload itself, and the script must not be left in the user's KWin.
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
            let f = h.features.expect("Hello is missing features");
            assert!(f.overlay, "the helper must report overlay=true in KWin");
            assert!(f.caret_follow, "the helper must report caret_follow=true in KWin");
            assert!(f.locates_system_popup, "the script installs in KWin, so the helper must report locates_system_popup=true");
            assert!(f.mouse_pick);
        }
        other => panic!("expected HelperHello, got {other:?}"),
    }
}

fn only_window(view: &KWinView) -> &KWinWindow {
    assert_eq!(view.windows.len(), 1, "KWin should have exactly one helper window, got {:?}", view.windows);
    &view.windows[0]
}

/// On every enabled output: the card is below the caret, flips above it near the bottom edge, is clamped inside the screen near the right edge, disappears after hiding, and focus does not change.
#[tokio::test]
#[ignore = "needs a real KDE Wayland session (briefly pops up a card on screen)"]
async fn real_kwin_card_follows_the_caret_on_every_output() {
    let tmp = tempfile::tempdir().unwrap();
    let outs = outputs();
    eprintln!("outputs: {outs:?}");
    let before = kwin_query(tmp.path());
    assert!(before.windows.is_empty(), "pinshuo windows exist before the test starts: {:?}", before.windows);

    let _unload = UnloadScript;
    let helper = Helper::spawn("real-kwin").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_real(&mut inbound).await;
    assert!(kwin_script_loaded("pinshuo-caret"), "the helper should have installed the caret script into KWin");
    tx.send(appearance(PanelPosition::Unspecified)).await.unwrap();

    let mut seq = 0;
    let mut sample = |seq: &mut u64| {
        *seq += 1;
        *seq
    };
    for o in &outs {
        // 1) Below. Window origin = card origin - 14 (shadow margin); card left edge 6 px left of the caret's left edge, top edge = caret bottom + 6. Window size is fixed at the card's maximum.
        let (cx, cy) = (o.x + 400, o.y + 300);
        tx.send(placement(cx, cy, 2, 20, &o.name)).await.unwrap();
        send_scene(&tx, card_scene(sample(&mut seq))).await;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{}: below -> {:?} class={} (scale {})", o.name, (w.x, w.y, w.w, w.h), w.class, o.scale);
        assert_eq!((w.x, w.y), (cx - 6 - 14, cy + 20 + 6 - 14), "{}: card is not below the caret, or its left edge is not 6 px left of the caret", o.name);
        assert_eq!(w.w, 560 + 28, "{}: window width (fixed)", o.name);
        assert_eq!(view.active, before.active, "{}: showing the card changed the active window", o.name);

        // 2) Near the bottom edge: flips above the caret, card bottom = caret top - 6. The window is placed by the card's maximum height (354) and the card sits against the window's bottom edge, so window top = caret top - 6 - 354 - 14.
        let cy = o.y + o.h - 30;
        tx.send(placement(cx, cy, 2, 20, &o.name)).await.unwrap();
        send_scene(&tx, card_scene(sample(&mut seq))).await;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{}: flip -> {:?}", o.name, (w.x, w.y, w.w, w.h));
        assert_eq!(w.y, cy - 6 - 354 - 14, "{}: no room below, the card should flip above the caret", o.name);

        // 3) Near the right edge: card right edge is clamped 8 px inside the output's right edge. Card width follows the content (240 to 560) and window width is fixed, so only the range can be checked.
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
            "{}: card should be clamped 8 px inside the output's right edge (card left edge {card_left}, output right edge {})",
            o.name,
            o.x + o.w
        );
    }

    // Hide: the window disappears, and focus stays on the original window.
    send_scene(&tx, Scene { seq: sample(&mut seq), exit: ExitStyle::Immediate as i32, ..Default::default() }).await;
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Hidden as i32);
    settle().await;
    let view = kwin_query(tmp.path());
    assert!(view.windows.is_empty(), "helper windows still in KWin after hiding: {:?}", view.windows);
    assert_eq!(view.active, before.active, "active window changed after hiding");
}

/// Voice panel with no caret: when an output is given, it is centered horizontally on that output; vertically it uses the fallback position: upper-middle (default, capsule top edge at 12% of the screen height, not less than 36), middle, lower-middle (bottom edge 36 px from the screen bottom).
/// The window is 24 px larger than the capsule on each side; capsule height 52 at the small size; window height 100, width 608.
#[tokio::test]
#[ignore = "needs a real KDE Wayland session (briefly pops up a panel on screen)"]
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
            assert!((cx - (o.x + o.w / 2)).abs() <= 1, "{}: panel is not horizontally centered (center {cx}, output center {})", o.name, o.x + o.w / 2);
            let capsule_top = (w.y + 24) as f64;
            let capsule_bottom = capsule_top + 52.0;
            let (got, expect, what) = match position {
                PanelPosition::Middle => ((capsule_top + capsule_bottom) / 2.0, o.y as f64 + o.h as f64 / 2.0, "middle: capsule center"),
                PanelPosition::LowerMiddle => (capsule_bottom, o.y as f64 + o.h as f64 - 36.0, "lower-middle: capsule bottom edge"),
                _ => (capsule_top, o.y as f64 + (o.h as f64 * 0.12).max(36.0), "upper-middle: capsule top edge"),
            };
            assert!((got - expect).abs() <= 2.0, "{}: {what} {got}，expected about {expect}", o.name);
        }
    }
}

/// Multi-engine panel in real KWin: the lane view, a choice card, and a four-engine merged card each pop up once; each time there is exactly one pinshuo window, with content (width and height both above 0),
/// and spectacle captures the whole screen (read-only, no clicks or input), saved to `PINSHUO_REAL_SHOTS` (default multi-shots in the current directory) for visual checking.
#[tokio::test]
#[ignore = "needs a real KDE Wayland session (briefly pops up a multi-engine panel on screen)"]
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
..Default::default()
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
        assert!(w.w > 300 && w.h > 80, "{name}: window too small {:?}", (w.w, w.h));
        let png = shots.join(format!("real-{name}.png"));
        let st = Command::new("spectacle").args(["-b", "-n", "-f", "-o"]).arg(&png).status().expect("cannot run spectacle");
        assert!(st.success() && png.exists(), "{name}: spectacle did not capture the screen");
    }
}

/// Repeated differences are shown only once (decision 0040), in real KWin: two engines each read "哈基" consistently (one reads all of them as "哈基", the other all as "哈吉"), the whole sentence appears three times,
/// the choice card marks only the first occurrence, with the title "1 处不同"; then a long four-engine sentence. Each time there is exactly one pinshuo window, and spectacle captures the whole screen
/// (read-only, no clicks or input), saved to `PINSHUO_REAL_SHOTS` (default repeat-shots in the current directory) for visual checking.
#[tokio::test]
#[ignore = "needs a real KDE Wayland session (briefly pops up a choice card on screen)"]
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
        assert!(w.w > 300 && w.h > 80, "{name}: window too small {:?}", (w.w, w.h));
        let png = shots.join(format!("real-{name}.png"));
        let st = Command::new("spectacle").args(["-b", "-n", "-f", "-o"]).arg(&png).status().expect("cannot run spectacle");
        assert!(st.success() && png.exists(), "{name}: spectacle did not capture the screen");
    }
}

/// Candidate cards from multi-pinyin backends in real KWin (decision 0014): all three lanes present, second item highlighted, one lane drops out; each pops up once, each time with exactly one pinshuo window,
/// and spectacle captures the whole screen (read-only, no clicks or input), saved to `PINSHUO_REAL_SHOTS` (default pinyin-shots in the current directory) for visual checking.
/// The caret is at (400, 300) on the first output: the card is placed below it.
#[tokio::test]
#[ignore = "needs a real KDE Wayland session (briefly pops up pinyin candidate cards on screen)"]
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
        // The shake in the drop-out scene lasts 460 ms: wait a little longer so the capture shows the settled state.
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let view = kwin_query(tmp.path());
        let w = only_window(&view);
        eprintln!("{name}: window {:?}", (w.x, w.y, w.w, w.h));
        assert!(w.w > 200 && w.h > 80, "{name}: window too small {:?}", (w.w, w.h));
        let png = shots.join(format!("real-{name}.png"));
        let st = Command::new("spectacle").args(["-b", "-n", "-f", "-o"]).arg(&png).status().expect("cannot run spectacle");
        assert!(st.success() && png.exists(), "{name}: spectacle did not capture the screen");
    }
}

/// Floating toolbar and settings window: the toolbar appears at the bottom-right of an output (48 px from the right, 140 px from the bottom), it is the only pinshuo window, and the active window does not change;
/// after OpenSettings a settings window (780x620) is added; after withdrawing the toolbar only the settings window remains. Uses a temporary config dir and position file, and does not touch the user's settings.
/// Dragging is not tested: no pointer events are injected into the user's desktop.
#[tokio::test]
#[ignore = "needs a real KDE Wayland session (briefly pops up the toolbar and settings window on screen)"]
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
    // Check only after the helper is up (the KWin script probe sometimes gets no reply without a helper): there are no visible windows yet.
    let before = kwin_query(tmp.path());
    assert!(before.windows.is_empty(), "pinshuo windows exist before the toolbar is shown: {:?}", before.windows);
    tx.send(FrontendMessage { message: Some(frontend_message::Message::Toolbar(pinshuo_proto::ui::Toolbar { active: true, ..Default::default() })) }).await.unwrap();
    settle().await;
    let view = kwin_query(tmp.path());
    let t = only_window(&view);
    eprintln!("toolbar window {:?}", (t.x, t.y, t.w, t.h));
    let on = outs.iter().find(|o| (t.x + t.w - (o.x + o.w) + 48).abs() <= 2 && (t.y + t.h - (o.y + o.h) + 140).abs() <= 2);
    assert!(on.is_some(), "toolbar window {:?} is not at the bottom-right of any output (48 px from the right, 140 px from the bottom); outputs {outs:?}", (t.x, t.y, t.w, t.h));
    assert_eq!(t.h, 52, "capsule height");
    assert_eq!(view.active, before.active, "showing the toolbar changed the active window");

    tx.send(FrontendMessage { message: Some(frontend_message::Message::OpenSettings(pinshuo_proto::ui::OpenSettings { page: "toolbar".into() })) }).await.unwrap();
    settle().await;
    let view = kwin_query(tmp.path());
    assert_eq!(view.windows.len(), 2, "after OpenSettings there should be two windows, the toolbar and settings: {:?}", view.windows);
    let settings = view.windows.iter().find(|w| w.w >= 600 && w.h >= 400).expect("no settings window");
    eprintln!("settings window {:?}", (settings.x, settings.y, settings.w, settings.h));
    assert!(view.windows.iter().any(|w| w.h == 52), "toolbar window is gone");

    tx.send(FrontendMessage { message: Some(frontend_message::Message::Toolbar(pinshuo_proto::ui::Toolbar { active: false, ..Default::default() })) }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await; // 0.8 s grace period plus fade-out
    let view = kwin_query(tmp.path());
    assert_eq!(view.windows.len(), 1, "only the settings window should remain after withdrawing the toolbar: {:?}", view.windows);
    assert!(view.windows[0].w >= 600, "the remaining window should be the settings window: {:?}", view.windows);
}
