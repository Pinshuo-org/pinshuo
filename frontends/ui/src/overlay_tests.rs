//! 覆盖层端到端:辅助进程跑在真的 Wayland 合成器里(sway 无头,支持 layer-shell),测试用 grim 截整个桌面,
//! 从像素上量卡片和面板被摆在哪里。覆盖:能力报告、跟随光标(下方、翻到上方、夹进屏幕)、回退位置、第二块屏幕、
//! 不是普通窗口(不在 sway 的窗口树里、不改变焦点)、收起后消失。
//!
//! 全部 `#[ignore]`:只有 `tests/run-in-container.sh overlay` 起了 sway 并设好环境之后才跑。
//! 约定:两块 1280x720 的输出并排,HEADLESS-1 在 (0,0),HEADLESS-2 在 (1280,0),缩放 1,背景纯黑;
//! 所以 grim 截图的像素坐标就是全局逻辑坐标。卡片和面板的底色是浅色(#f6f6f8),背景和阴影是暗的,
//! 取"亮像素"的包围盒就是卡片的矩形。

use std::process::Command;

use pinshuo_proto::client::SpeechPhase;
use pinshuo_proto::ui::{
    frontend_message, helper_message, Appearance, ColorScheme, ExitStyle, FrontendMessage, PanelPosition, Placement, Rect,
    Scene, VoicePanel,
};

use super::*;

/// 截图:整个桌面(两块输出)。
struct Shot {
    width: usize,
    pixels: Vec<u8>, // RGBA
    height: usize,
}

impl Shot {
    fn take() -> Shot {
        let out = Command::new("grim").arg("-").output().expect("无法运行 grim");
        assert!(out.status.success(), "grim 失败: {}", String::from_utf8_lossy(&out.stderr));
        let mut decoder = png::Decoder::new(std::io::Cursor::new(out.stdout));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().expect("grim 的输出不是 PNG");
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        let channels = info.color_type.samples();
        let mut pixels = Vec::with_capacity(info.width as usize * info.height as usize * 4);
        for px in buf[..info.buffer_size()].chunks(channels) {
            pixels.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        Shot { width: info.width as usize, height: info.height as usize, pixels }
    }

    /// 亮像素(三个通道都大于 0xd0)的包围盒 (x0, y0, x1, y1),x1、y1 为最后一个亮像素的坐标(含)。
    fn bright_box(&self) -> Option<(usize, usize, usize, usize)> {
        let mut found: Option<(usize, usize, usize, usize)> = None;
        for y in 0..self.height {
            for x in 0..self.width {
                let p = &self.pixels[(y * self.width + x) * 4..];
                if p[0] > 0xd0 && p[1] > 0xd0 && p[2] > 0xd0 {
                    found = Some(match found {
                        None => (x, y, x, y),
                        Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                    });
                }
            }
        }
        found
    }
}

fn sway_json(what: &str) -> String {
    let out = Command::new("swaymsg").args(["-t", what, "-r"]).output().expect("无法运行 swaymsg");
    assert!(out.status.success(), "swaymsg {what} 失败");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn placement_message(x: f32, y: f32, w: f32, h: f32) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Placement(Placement {
            caret_known: true,
            caret: Some(Rect { x, y, width: w, height: h }),
            output_name: String::new(),
        })),
    }
}

fn appearance_message(position: PanelPosition) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Appearance(Appearance {
            color_scheme: ColorScheme::Light as i32,
            fallback_position: position as i32,
            ..Default::default()
        })),
    }
}

fn voice_scene(seq: u64) -> Scene {
    Scene {
        seq,
        voice: Some(VoicePanel { phase: SpeechPhase::Listening as i32, ..Default::default() }),
        ..Default::default()
    }
}

/// 等动画落定、合成器出帧。
async fn settle() {
    tokio::time::sleep(Duration::from_millis(900)).await;
}

fn near(actual: usize, expected: i64, what: &str) {
    let diff = (actual as i64 - expected).abs();
    assert!(diff <= 2, "{what}: 期望约 {expected},实际 {actual}");
}

/// 起辅助进程、握手、发一个 Placement(可选)和一个 Scene,等 SHOWN。
async fn show(
    helper: &Helper,
    placement: Option<FrontendMessage>,
    appearance: Option<FrontendMessage>,
    scene: Scene,
) -> (mpsc::Sender<FrontendMessage>, Streaming<HelperMessage>) {
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    if let Some(a) = appearance {
        tx.send(a).await.unwrap();
    }
    if let Some(p) = placement {
        tx.send(p).await.unwrap();
    }
    tx.send(scene_message(scene)).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    (tx, inbound)
}

async fn expect_hello_overlay(inbound: &mut Streaming<HelperMessage>) {
    match recv(inbound).await {
        helper_message::Message::Hello(h) => {
            let f = h.features.expect("Hello 缺 features");
            assert!(f.overlay, "在 layer-shell 合成器里辅助进程必须报告 overlay=true");
            assert!(f.caret_follow, "在 layer-shell 合成器里辅助进程必须报告 caret_follow=true");
            assert!(!f.mouse_pick, "窗口是点击穿透的,不能报告 mouse_pick");
        }
        other => panic!("期望 HelperHello,收到 {other:?}"),
    }
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_goes_below_the_caret_and_disappears_when_hidden() {
    let helper = Helper::spawn("overlay-below").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), card_scene(1)).await;
    let (x0, y0, x1, _y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(x0, 400, "卡片左缘对齐光标左缘");
    near(y0, 326, "卡片在光标下方留 6 像素空隙(光标底 320)");
    near(x1 + 1 - x0, 360, "卡片宽度");

    // 收起:立刻离场,屏幕上不再有卡片。
    tx.send(scene_message(Scene { seq: 2, exit: ExitStyle::Immediate as i32, ..Default::default() })).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Hidden as i32);
    settle().await;
    assert!(Shot::take().bright_box().is_none(), "收起后屏幕上还有亮像素");
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_flips_above_the_caret_near_the_bottom() {
    let helper = Helper::spawn("overlay-flip").await;
    let _keep = show(&helper, Some(placement_message(400.0, 690.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(y1 + 1, 684, "下方放不下:卡片底缘在光标顶(690)上方 6 像素");
    assert!(y0 < 690, "卡片没有翻到光标上方");
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_is_clamped_into_the_screen() {
    let helper = Helper::spawn("overlay-clamp").await;
    let _keep = show(&helper, Some(placement_message(1270.0, 300.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    // 光标在第一块屏幕的右缘:卡片被夹到屏幕里,右缘贴着 1280(第二块屏幕从 1280 开始,卡片不能跨过去)。
    assert!(x1 < 1280, "卡片越过了屏幕右缘(右缘 {x1})");
    near(x1 + 1, 1280, "卡片右缘贴着屏幕右缘");
    near(x1 + 1 - x0, 360, "卡片宽度没变");
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_follows_the_caret_onto_the_second_screen() {
    let helper = Helper::spawn("overlay-second").await;
    let _keep = show(&helper, Some(placement_message(1380.0, 200.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(x0, 1380, "第二块屏幕上卡片左缘对齐光标");
    near(y0, 226, "第二块屏幕上卡片在光标下方");
}

/// 没有光标、只指定输出:语音面板放在那块屏幕上。
fn output_only_message(name: &str) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Placement(Placement { caret_known: false, caret: None, output_name: name.into() })),
    }
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_voice_panel_uses_the_fallback_position() {
    let helper = Helper::spawn("overlay-voice").await;
    // 没有光标也没指定输出:居中于某一块屏幕(Wayland 上"主屏幕"由合成器决定,这里不假设是哪块),默认下中(75%)。
    let (tx, mut inbound) = show(&helper, None, None, voice_scene(1)).await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
    let cx = (x0 + x1 + 1) / 2;
    assert!(cx.abs_diff(640) <= 2 || cx.abs_diff(1920) <= 2, "面板没有水平居中于任何一块屏幕(中心 {cx})");
    near((y0 + y1 + 1) / 2, 540, "默认位置:下中(75%)");

    // 指定输出:面板必须在指定的那块屏幕上,无论主屏幕是哪块。
    let mut seq = 2;
    for (name, center) in [("HEADLESS-1", 640), ("HEADLESS-2", 1920)] {
        tx.send(output_only_message(name)).await.unwrap();
        tx.send(scene_message(voice_scene(seq))).await.unwrap();
        seq += 1;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
        near((x0 + x1 + 1) / 2, center, &format!("指定输出 {name}:面板居中于它"));
    }

    // 用户选了上中:面板移到 25% 处。
    tx.send(appearance_message(PanelPosition::UpperMiddle)).await.unwrap();
    tx.send(scene_message(voice_scene(seq))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
    near((y0 + y1 + 1) / 2, 180, "上中(25%)");
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_is_a_layer_surface_and_does_not_touch_focus() {
    let helper = Helper::spawn("overlay-focus").await;
    let before = sway_json("get_seats");
    let _keep = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), None, card_scene(1)).await;
    assert!(Shot::take().bright_box().is_some(), "卡片没有显示");
    // 普通窗口(xdg-toplevel)会出现在 sway 的窗口树里;layer-shell 的表面不会。
    let tree = sway_json("get_tree");
    assert!(!tree.contains("pinshuo"), "辅助进程的窗口出现在窗口树里:它不是覆盖层");
    // 焦点没有变:座位的聚焦状态与显示前一致。
    assert_eq!(sway_json("get_seats"), before, "显示卡片改变了座位的焦点状态");
}

// ---------------------------------------------------------------------------
// X11:Xvfb 里没有窗口管理器。用 xdotool 和 xwininfo 看窗口的位置、是否绕过窗口管理器、焦点有没有变。
// 一块 1280x720 的屏幕。窗口比内容四周各大 12 像素(阴影),所以窗口原点 = 内容原点 - 12。
// ---------------------------------------------------------------------------

fn tool(program: &str, args: &[&str]) -> String {
    let out = Command::new(program).args(args).output().unwrap_or_else(|e| panic!("无法运行 {program}: {e}"));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// 辅助进程的窗口:按进程号找,等它出现。
async fn x11_window_of(helper: &Helper) -> String {
    let pid = helper.child.id().to_string();
    for _ in 0..50 {
        let found = tool("xdotool", &["search", "--onlyvisible", "--pid", &pid]);
        if let Some(id) = found.split_whitespace().next() {
            return id.to_string();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("辅助进程没有出现可见的 X11 窗口");
}

fn x11_geometry(window: &str) -> (i64, i64, i64, i64) {
    let text = tool("xdotool", &["getwindowgeometry", "--shell", window]);
    let get = |key: &str| -> i64 {
        text.lines().find_map(|l| l.strip_prefix(&format!("{key}="))).and_then(|v| v.trim().parse().ok()).unwrap_or_else(|| panic!("没有 {key}: {text}"))
    };
    (get("X"), get("Y"), get("WIDTH"), get("HEIGHT"))
}

#[tokio::test]
#[ignore = "需要 Xvfb:tests/run-in-container.sh overlay"]
async fn x11_window_is_placed_bypasses_the_window_manager_and_keeps_focus() {
    let focus_before = tool("xdotool", &["getwindowfocus"]);
    let helper = Helper::spawn("x11-place").await;
    let _keep = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), card_scene(1)).await;
    let window = x11_window_of(&helper).await;
    let (x, y, w, _h) = x11_geometry(&window);
    assert_eq!((x, y), (388, 314), "窗口原点应是内容原点(400, 326)减去 12 像素的阴影边");
    assert_eq!(w, 360 + 24, "窗口宽度 = 卡片宽度 + 两侧阴影边");
    let info = tool("xwininfo", &["-id", &window, "-all"]);
    assert!(info.contains("Override Redirect State: yes"), "窗口没有绕过窗口管理器:\n{info}");
    assert_eq!(tool("xdotool", &["getwindowfocus"]), focus_before, "显示卡片改变了输入焦点");
}

#[tokio::test]
#[ignore = "需要 Xvfb:tests/run-in-container.sh overlay"]
async fn x11_card_flips_and_is_clamped() {
    let helper = Helper::spawn("x11-flip").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 690.0, 2.0, 20.0)), None, card_scene(1)).await;
    let window = x11_window_of(&helper).await;
    let (_x, y, _w, h) = x11_geometry(&window);
    assert_eq!(y + h - 12, 684, "下方放不下:内容底缘在光标顶(690)上方 6 像素");

    tx.send(placement_message(1270.0, 300.0, 2.0, 20.0)).await.unwrap();
    tx.send(scene_message(card_scene(2))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x, _y, w, _h) = x11_geometry(&window);
    assert_eq!(x + w - 12, 1280, "内容右缘夹在屏幕右缘");
}

// ---------------------------------------------------------------------------
// 合成器没有 layer-shell(weston;GNOME 同理):辅助进程必须如实报告 overlay=false、caret_follow=false,
// 前端据此不收起系统自带的界面。这时它仍是一个能显示的普通窗口,Scene 照样得到 SHOWN。
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "需要无 layer-shell 的合成器(weston):tests/run-in-container.sh overlay"]
async fn no_overlay_without_layer_shell_and_it_says_so() {
    let helper = Helper::spawn("no-overlay").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    match recv(&mut inbound).await {
        helper_message::Message::Hello(h) => {
            let f = h.features.expect("Hello 缺 features");
            assert!(!f.overlay, "合成器没有 layer-shell,不能报告 overlay=true");
            assert!(!f.caret_follow, "合成器没有 layer-shell,不能报告 caret_follow=true");
            assert!(f.animation);
        }
        other => panic!("期望 HelperHello,收到 {other:?}"),
    }
    tx.send(scene_message(card_scene(1))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
}
