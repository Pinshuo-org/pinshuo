//! 覆盖层端到端:辅助进程跑在真的 Wayland 合成器里(sway 无头,支持 layer-shell),测试用 grim 截整个桌面,
//! 从像素上量卡片和面板被摆在哪里。覆盖:能力报告、跟随光标(下方、翻到上方、夹进屏幕)、回退位置、第二块屏幕、
//! 不是普通窗口(不在 sway 的窗口树里、不改变焦点)、收起后消失。
//!
//! 全部 `#[ignore]`:只有 `tests/run-in-container.sh overlay` 起了 sway 并设好环境之后才跑。
//! 约定:两块 1280x720 的输出并排,HEADLESS-1 在 (0,0),HEADLESS-2 在 (1280,0),缩放 1,背景纯黑;
//! 所以 grim 截图的像素坐标就是全局逻辑坐标。卡片和语音胶囊的底色不是黑色(卡片 #2b2d31 或浅色,胶囊 #17191d),
//! 阴影是黑色半透明、叠在黑背景上还是黑的,所以取"非黑像素"的包围盒就是卡片或胶囊的矩形。
//! 字号固定为 20 像素(appearance_message),卡片高度因此是确定的(见 CARD_H)。

use std::process::{Child, Command, Stdio};

use pinshuo_proto::client::SpeechPhase;
use pinshuo_proto::ui::{
    frontend_message, helper_message, Appearance, ColorScheme, ExitStyle, FrontendMessage, PanelPosition, Placement, Rect,
    Scene, VoicePanel,
};

use super::*;

/// 截图:整个桌面(两块输出)。
pub(crate) struct Shot {
    width: usize,
    pixels: Vec<u8>, // RGBA
    height: usize,
}

impl Shot {
    pub(crate) fn take() -> Shot {
        let out = Command::new("grim").arg("-").output().expect("无法运行 grim");
        assert!(out.status.success(), "grim 失败：{}", String::from_utf8_lossy(&out.stderr));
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

    /// 非黑像素(任一通道大于 0x10)的包围盒 (x0, y0, x1, y1),x1、y1 为最后一个这样的像素的坐标(含)。
    pub(crate) fn bright_box(&self) -> Option<(usize, usize, usize, usize)> {
        let mut found: Option<(usize, usize, usize, usize)> = None;
        for y in 0..self.height {
            for x in 0..self.width {
                let p = &self.pixels[(y * self.width + x) * 4..];
                if p[0] > 0x10 || p[1] > 0x10 || p[2] > 0x10 {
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

pub(crate) fn sway_json(what: &str) -> String {
    let out = Command::new("swaymsg").args(["-t", what, "-r"]).output().expect("无法运行 swaymsg");
    assert!(out.status.success(), "swaymsg {what} 失败");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// 固定字号,卡片尺寸才确定。
const FONT_PX: u32 = 20;
/// card_scene 在 20 像素字号下的卡片高度:8 + 累计行 38 + 预编辑 30 + 间隔 6 + 3 行(3×40+2×2) + 页脚 26 + 8。
const CARD_H: i64 = 240;
/// 窗口里留给卡片的最大高度(cardMaxH):16 + 累计行 2×30 + 间隔 8 + 预编辑 30 + 间隔 6 + 5 行(5×40+4×2) + 页脚 26(候选没有换行时;换行时每多一行加 27)。
/// 摆放和上下翻转都按它算,不随当前有几行变;卡片在光标上方时贴着窗口下沿。
const CARD_MAX_H: i64 = 354;
/// 卡片宽度的范围(240 到 560)。
const CARD_W: std::ops::RangeInclusive<usize> = 240..=560;
/// 窗口比卡片四周各大这么多(阴影),X11 里窗口原点 = 卡片原点 - 它。
const SHADOW: i64 = 14;
/// 光标左缘到卡片左缘的距离(卡片在光标左 6 像素)。
const LEFT_OF_CARET: i64 = 6;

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
            font_pixel_size: Some(FONT_PX),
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
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

fn near(actual: usize, expected: i64, what: &str) {
    let diff = (actual as i64 - expected).abs();
    assert!(diff <= 2, "{what}: 期望约 {expected}，实际 {actual}");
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
            assert!(f.mouse_pick, "选择卡可以用鼠标点选，mouse_pick 为真（候选卡仍然是点击穿透的）");
        }
        other => panic!("期望 HelperHello，收到 {other:?}"),
    }
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_goes_below_the_caret_and_disappears_when_hidden() {
    let helper = Helper::spawn("overlay-below").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), card_scene(1)).await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(x0, 400 - LEFT_OF_CARET, "卡片左缘在光标左缘左 6 像素");
    near(y0, 326, "卡片在光标下方留 6 像素空隙（光标底 320）");
    assert!(CARD_W.contains(&(x1 + 1 - x0)), "卡片宽度 {} 不在 240 到 560 之间", x1 + 1 - x0);
    near(y1 + 1 - y0, CARD_H, "卡片高度");

    // 收起:立刻离场,屏幕上不再有卡片。
    tx.send(scene_message(Scene { seq: 2, exit: ExitStyle::Immediate as i32, ..Default::default() })).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Hidden as i32);
    settle().await;
    assert!(Shot::take().bright_box().is_none(), "收起后屏幕上还有亮像素");
}

fn typed_card_scene(seq: u64, preedit: &str, count: usize, page_count: u32, run_text: &str) -> Scene {
    let texts = (1..=count).map(|i| format!("候选{i}")).collect();
    Scene {
        seq,
        card: Some(CandidateCard {
            preedit: preedit.into(),
            cursor: preedit.len() as u32,
            page: Some(CandidatePage {
                snapshot: seq,
                page_index: 0,
                page_count,
                page_size: 5,
                total: (count as u32) * page_count,
                texts,
                highlight_in_page: 0,
                ..Default::default()
            }),
            run_text: run_text.into(),
            picked_in_page: None,
            segments: vec![],
        }),
        ..Default::default()
    }
}

/// 快速连续打字时候选卡片保持最近窗口内的最大高度,停手后再收起;词间只剩累计行时晚 0.7 秒才收起。
#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_keeps_layout_stable_while_typing_rapidly() {
    let helper = Helper::spawn("overlay-hold").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    tx.send(appearance_message(PanelPosition::Unspecified)).await.unwrap();
    tx.send(placement_message(400.0, 300.0, 2.0, 20.0)).await.unwrap();

    // 连发 5 → 3 → 5 → 2 个候选(间隔 50ms):最后一个 Scene 只有 2 个候选且无页脚,
    // 但还在 900ms 保持窗口内,卡片应维持 5 行 + 页脚的高度(324)。
    for (seq, pre, count, pages) in [(1, "n", 5, 2), (2, "ni", 3, 1), (3, "nih", 5, 2), (4, "niha", 2, 1)] {
        tx.send(scene_message(typed_card_scene(seq, pre, count, pages, "今天"))).await.unwrap();
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(450)).await; // 距首键 ~600ms:入场已落定,仍在首个 900ms 窗口内
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(y1 + 1 - y0, 324, "快速连击中卡片应保持 5 行 + 页脚高度");

    // 停手 2.1 秒(两个 900ms 窗口 + 260ms 动画):卡片应收到 2 行高度(172)。
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("停手后卡片仍在屏幕上");
    near(y1 + 1 - y0, 172, "停手后卡片应收起至 2 行高度");

    // 词与词之间只剩累计行:250ms 时(< 700ms)高度不变,再等 900ms 后才缩成只剩累计行(46)。
    tx.send(scene_message(Scene {
        seq: 5,
        card: Some(CandidateCard {
            preedit: String::new(),
            cursor: 0,
            page: None,
            run_text: "今天你好".into(),
            picked_in_page: None,
            segments: vec![],
        }),
        ..Default::default()
    }))
    .await
    .unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("词间停留时卡片仍在");
    near(y1 + 1 - y0, 172, "词间 0.7 秒内卡片几何应保持不变");

    tokio::time::sleep(Duration::from_millis(900)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("词间收起后累计行仍在");
    near(y1 + 1 - y0, 46, "词间 0.7 秒后卡片应缩为只剩累计行");
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_flips_above_the_caret_near_the_bottom() {
    let helper = Helper::spawn("overlay-flip").await;
    let _keep = show(&helper, Some(placement_message(400.0, 690.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(y1 + 1, 684, "下方放不下：卡片底缘在光标顶（690）上方 6 像素");
    assert!(y0 < 690, "卡片没有翻到光标上方");
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_is_clamped_into_the_screen() {
    let helper = Helper::spawn("overlay-clamp").await;
    let _keep = show(&helper, Some(placement_message(1270.0, 300.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    // 光标在第一块屏幕的右缘:卡片被夹到屏幕里,右缘离屏幕右缘留 8 像素(第二块屏幕从 1280 开始,卡片不能跨过去)。
    assert!(x1 < 1280, "卡片越过了屏幕右缘（右缘 {x1}）");
    near(x1 + 1, 1280 - 8, "卡片右缘离屏幕右缘 8 像素");
    assert!(CARD_W.contains(&(x1 + 1 - x0)), "卡片宽度 {} 不在 240 到 560 之间", x1 + 1 - x0);
}

#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_follows_the_caret_onto_the_second_screen() {
    let helper = Helper::spawn("overlay-second").await;
    let _keep = show(&helper, Some(placement_message(1380.0, 200.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(x0, 1380 - LEFT_OF_CARET, "第二块屏幕上卡片左缘在光标左缘左 6 像素");
    near(y0, 226, "第二块屏幕上卡片在光标下方");
}

/// 同一个窗口从一块屏幕换到另一块再换回来(窗口要换 layer-shell 的输出):每次都要落在光标那里。
#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_card_moves_between_screens_without_being_hidden() {
    let helper = Helper::spawn("overlay-switch").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(x0, 394, "第一块屏幕");
    near(y0, 326, "第一块屏幕");
    let mut seq = 2;
    for (cx, cy, want_x, want_y, what) in [(1380.0, 200.0, 1374, 226, "换到第二块"), (500.0, 100.0, 494, 126, "换回第一块")] {
        tx.send(placement_message(cx, cy, 2.0, 20.0)).await.unwrap();
        tx.send(scene_message(card_scene(seq))).await.unwrap();
        seq += 1;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (x0, y0, _x1, _y1) = Shot::take().bright_box().unwrap_or_else(|| panic!("{what}：屏幕上没有卡片"));
        near(x0, want_x, &format!("{what}：卡片左缘"));
        near(y0, want_y, &format!("{what}：卡片上沿"));
    }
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
    // 没有光标也没指定输出:居中于某一块屏幕(Wayland 上"主屏幕"由合成器决定,这里不假设是哪块),默认上中:
    // 胶囊(高 52)的上沿在屏幕高度 12% 处(720 的 12% 是 86,不小于 36),向下生长。
    let (tx, mut inbound) = show(&helper, None, None, voice_scene(1)).await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
    let cx = (x0 + x1 + 1) / 2;
    assert!(cx.abs_diff(640) <= 2 || cx.abs_diff(1920) <= 2, "面板没有水平居中于任何一块屏幕（中心 {cx}）");
    near(y0, 86, "默认位置：上中，胶囊上沿在屏幕高度的 12% 处");
    near(y1 + 1 - y0, 52, "语音胶囊的高度");

    // 指定输出:面板必须在指定的那块屏幕上,无论主屏幕是哪块。
    let mut seq = 2;
    for (name, center) in [("HEADLESS-1", 640), ("HEADLESS-2", 1920)] {
        tx.send(output_only_message(name)).await.unwrap();
        tx.send(scene_message(voice_scene(seq))).await.unwrap();
        seq += 1;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
        near((x0 + x1 + 1) / 2, center, &format!("指定输出 {name}：面板居中于它"));
    }

    // 用户选了中:胶囊居中;选了下中:胶囊下沿离屏幕下沿 36 像素,向上生长。
    for (position, what) in [(PanelPosition::Middle, "中"), (PanelPosition::LowerMiddle, "下中")] {
        tx.send(appearance_message(position)).await.unwrap();
        tx.send(scene_message(voice_scene(seq))).await.unwrap();
        seq += 1;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
        match position {
            PanelPosition::Middle => near((y0 + y1 + 1) / 2, 360, &format!("{what}")),
            _ => near(y1 + 1, 720 - 36, &format!("{what}：下沿离屏幕下沿 36 像素")),
        }
    }
}

/// 屏幕偏好:语音面板放在偏好的那块屏上(来自环境变量或配置文件),压过前端报告的输出;偏好的屏幕没连着时回到原来的选法。
#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_voice_panel_follows_the_screen_preference() {
    // 环境变量:偏好第二块,前端说第一块。
    let helper = Helper::spawn_with_env("overlay-screen-env", &[("PINSHUO_VOICE_SCREENS", "HEADLESS-2")]).await;
    let (tx, inbound) = show(&helper, Some(output_only_message("HEADLESS-1")), None, voice_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
    near((x0 + x1 + 1) / 2, 1920, "偏好 HEADLESS-2 压过前端报告的 HEADLESS-1");
    drop((tx, inbound));
    drop(helper);

    // 配置文件(同样的名字),环境变量没设;第一项没连着,取第二项。
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("pinshuo")).unwrap();
    std::fs::write(dir.path().join("pinshuo/voice-screen"), "HEADLESS-9, HEADLESS-2\n").unwrap();
    let helper = Helper::spawn_with_env("overlay-screen-file", &[("XDG_CONFIG_HOME", dir.path().to_str().unwrap())]).await;
    let (tx, inbound) = show(&helper, Some(output_only_message("HEADLESS-1")), None, voice_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
    near((x0 + x1 + 1) / 2, 1920, "配置文件里第一个连着的屏幕");
    drop((tx, inbound));
    drop(helper);

    // 偏好的屏幕都没连着:回到前端报告的输出。
    let helper = Helper::spawn_with_env("overlay-screen-missing", &[("PINSHUO_VOICE_SCREENS", "HEADLESS-9")]).await;
    let (_tx, _inbound) = show(&helper, Some(output_only_message("HEADLESS-1")), None, voice_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("屏幕上没有语音面板");
    near((x0 + x1 + 1) / 2, 640, "偏好的屏幕没连着，用前端报告的 HEADLESS-1");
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
    assert!(!tree.contains("pinshuo"), "辅助进程的窗口出现在窗口树里：它不是覆盖层");
    // 焦点没有变:座位的聚焦状态与显示前一致。
    assert_eq!(sway_json("get_seats"), before, "显示卡片改变了座位的焦点状态");
}

fn toolbar_message(active: bool) -> FrontendMessage {
    FrontendMessage { message: Some(frontend_message::Message::Toolbar(pinshuo_proto::ui::Toolbar { active, ..Default::default() })) }
}

/// 悬浮工具栏:没存过位置时在某块屏幕的右下(距右 48、距底 140),胶囊高 52;它是 layer-shell 表面,不进窗口树;撤回后消失。
#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_toolbar_sits_bottom_right_and_is_a_layer_surface() {
    let cfg = tempfile::tempdir().unwrap();
    let helper = Helper::spawn_with_env("overlay-toolbar", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", "")]).await;
    let before = sway_json("get_seats");
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    tx.send(toolbar_message(true)).await.unwrap();
    // 工具栏不是场景,没有 SceneResult;等它出现(淡入、合成器出帧)。
    settle().await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有工具栏");
    let right = x1 + 1;
    let bottom = y1 + 1;
    // 两块 1280 宽的屏幕:不假设哪块,只要右缘在其中一块的右缘左 48 像素。
    let screen_right = if right <= 1280 { 1280 } else { 2560 };
    near(right, screen_right - 48, "胶囊右缘离屏幕右缘 48 像素");
    near(bottom, 720 - 140, "胶囊下沿离屏幕下沿 140 像素");
    near(y1 + 1 - y0, 52, "胶囊高度");
    assert!(x1 + 1 - x0 > 150, "胶囊宽度 {} 太窄，不像带名字的胶囊", x1 + 1 - x0);

    assert!(!sway_json("get_tree").contains("pinshuo"), "工具栏出现在窗口树里：它不是覆盖层");
    assert_eq!(sway_json("get_seats"), before, "显示工具栏改变了座位的焦点状态");

    // 撤回:胶囊稍后消失(有一小段宽限防闪烁)。
    tx.send(toolbar_message(false)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    settle().await;
    assert!(Shot::take().bright_box().is_none(), "撤回后屏幕上还有工具栏");
}

/// 位置文件:`<屏幕> <左> <上>`,工具栏落在那块屏幕的那个位置。
#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_toolbar_goes_where_the_position_file_says() {
    let cfg = tempfile::tempdir().unwrap();
    let pos = cfg.path().join("pos");
    std::fs::write(&pos, "HEADLESS-2 100 200\n").unwrap();
    let helper = Helper::spawn_with_env("overlay-toolbar-pos", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", pos.to_str().unwrap())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    tx.send(toolbar_message(true)).await.unwrap();
    settle().await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("屏幕上没有工具栏");
    near(x0, 1280 + 100, "第二块屏幕上，左缘 100");
    near(y0, 200, "上沿 200");
}

/// 常驻的虚拟指针(tests/vptr,经 wlr-virtual-pointer):无头 sway 没有输入设备,要它让座位有指针能力。
/// 命令:`abs <x> <y>`(全局布局坐标,布局 2560x720)、`down`、`up`。
pub(crate) struct VirtualPointer {
    child: Child,
}

impl VirtualPointer {
    pub(crate) fn start() -> VirtualPointer {
        use std::io::BufRead;
        let program = std::env::var("PINSHUO_TEST_VPTR").expect("没有 PINSHUO_TEST_VPTR：请用 run-in-container.sh overlay 跑");
        let mut child = Command::new(program).args(["2560", "720"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("无法启动虚拟指针");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready", "虚拟指针没有就绪");
        VirtualPointer { child }
    }

    fn send(&mut self, cmd: &str) {
        use std::io::Write;
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{cmd}").unwrap();
        stdin.flush().unwrap();
    }

    fn move_to(&mut self, x: usize, y: usize) {
        self.send(&format!("abs {x} {y}"));
    }

    pub(crate) async fn click(&mut self, x: usize, y: usize) {
        self.move_to(x, y);
        tokio::time::sleep(Duration::from_millis(150)).await; // 让客户端先收到 enter
        self.send("down");
        tokio::time::sleep(Duration::from_millis(60)).await;
        self.send("up");
    }
}

impl Drop for VirtualPointer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) const SETTINGS_TITLE: &str = "拼说设置";

pub(crate) async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..40 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("等了 10 秒仍然没有：{what}");
}

/// 前端发 OpenSettings:设置窗口真的出现在合成器的窗口树里,标题是“拼说设置”;再发一次(窗口已开)不会多开一个。
#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_open_settings_shows_the_settings_window() {
    let cfg = tempfile::tempdir().unwrap();
    let helper = Helper::spawn_with_env("overlay-settings", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    assert!(!sway_json("get_tree").contains(SETTINGS_TITLE), "还没请求就有设置窗口");
    let open = |page: &str| FrontendMessage { message: Some(frontend_message::Message::OpenSettings(pinshuo_proto::ui::OpenSettings { page: page.into() })) };
    tx.send(open("toolbar")).await.unwrap();
    wait_until("设置窗口出现在窗口树里", || sway_json("get_tree").contains(SETTINGS_TITLE)).await;
    tx.send(open("voice")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(sway_json("get_tree").matches(SETTINGS_TITLE).count(), 1, "再次请求时设置窗口被多开了");
}

/// 真的指针:点齿轮打开设置窗口;点关闭钮收起工具栏并把开关写成 off。拖动不在这里测:sway 在按住期间用按下时的表面位置
/// 算指针的表面坐标(表面移动了坐标也不跟着变),跟 KWin、X11 不同,所以拖动用 X11 里的 xdotool 测(`x11_toolbar_*`)。
#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_toolbar_buttons_work_with_a_real_pointer() {
    let cfg = tempfile::tempdir().unwrap();
    let helper = Helper::spawn_with_env("overlay-toolbar-click", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", "")]).await;
    let mut pointer = VirtualPointer::start();
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    tx.send(toolbar_message(true)).await.unwrap();
    settle().await;
    let (_x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有工具栏");

    // 点齿轮(胶囊右缘内 59 像素):打开设置窗口。
    let (right, cy) = (x1 + 1, (y0 + y1 + 1) / 2);
    pointer.click(right - 59, cy).await;
    wait_until("点齿轮后设置窗口出现", || sway_json("get_tree").contains(SETTINGS_TITLE)).await;

    // 点关闭钮(右缘内 23 像素):开关写成 off,工具栏收起。
    pointer.click(right - 23, cy).await;
    wait_until("点关闭钮后开关写成 off", || std::fs::read_to_string(cfg.path().join("pinshuo/toolbar")).map(|t| t.trim() == "off").unwrap_or(false)).await;
}

// ---------------------------------------------------------------------------
// Wayland + KWin:辅助进程装一个 KWin 脚本,脚本把系统候选窗的位置报给它,卡片摆在那里。
// 这里用一个私有的会话总线和一个假的 KWin(只有 org.kde.kwin.Scripting 的三个方法),由测试扮演脚本:
// 调辅助进程的 org.pinshuo.Ui /caret Locate。真的 KWin 里的脚本行为要在真实会话里验证(real-desktop.sh)。
// ---------------------------------------------------------------------------

/// 私有会话总线。Drop 时关掉。
struct PrivateBus {
    child: Child,
    address: String,
}

impl PrivateBus {
    fn start() -> PrivateBus {
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("无法运行 dbus-daemon（容器镜像里要装 dbus-daemon）");
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut line).unwrap();
        let address = line.trim().to_string();
        assert!(!address.is_empty(), "dbus-daemon 没有给出地址");
        PrivateBus { child, address }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 假的 KWin 脚本接口:记下被调用的方法。
struct FakeScripting {
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.kde.kwin.Scripting")]
impl FakeScripting {
    #[zbus(name = "loadScript")]
    async fn load_script(&self, path: &str, name: &str) -> i32 {
        // 辅助进程写出来的脚本必须真的在那里,并且是给本进程用的。
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let ok = text.contains("org.pinshuo.Ui") && text.contains("/caret");
        self.calls.lock().unwrap().push(format!("load:{name}:{ok}"));
        1
    }
    #[zbus(name = "start")]
    async fn start(&self) {
        self.calls.lock().unwrap().push("start".into());
    }
    #[zbus(name = "unloadScript")]
    async fn unload_script(&self, name: &str) -> bool {
        self.calls.lock().unwrap().push(format!("unload:{name}"));
        true
    }
}

/// 扮演 KWin 脚本:报告系统候选窗的位置,返回辅助进程是否要把系统候选窗藏起来(它是否要显示卡片)。
async fn report_popup(conn: &zbus::Connection, x: f64, y: f64, w: f64, h: f64) -> bool {
    let json = format!(
        r#"{{"x":{x},"y":{y},"w":{w},"h":{h},"out":{{"name":"HEADLESS-1","x":0,"y":0,"w":1280,"h":720}}}}"#
    );
    let reply = conn
        .call_method(Some("org.pinshuo.Ui"), "/caret", Some("org.pinshuo.Ui"), "Locate", &(json,))
        .await
        .expect("Locate 调用失败");
    reply.body().deserialize::<bool>().expect("Locate 应返回 bool")
}

#[tokio::test]
#[ignore = "需要无头 sway 和 dbus-daemon:tests/run-in-container.sh overlay"]
async fn overlay_locator_puts_the_card_at_the_system_popup() {
    let bus = PrivateBus::start();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let _kwin = zbus::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .name("org.kde.KWin")
        .unwrap()
        .serve_at("/Scripting", FakeScripting { calls: calls.clone() })
        .unwrap()
        .build()
        .await
        .expect("假 KWin 连不上私有总线");
    let script = zbus::connection::Builder::address(bus.address.as_str()).unwrap().build().await.unwrap();

    let helper = Helper::spawn_with_env("overlay-locator", &[("DBUS_SESSION_BUS_ADDRESS", bus.address.as_str())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    match recv(&mut inbound).await {
        helper_message::Message::Hello(h) => {
            let f = h.features.expect("Hello 缺 features");
            assert!(f.overlay && f.locates_system_popup, "装上了脚本，辅助进程必须报告 locates_system_popup");
        }
        other => panic!("期望 HelperHello，收到 {other:?}"),
    }
    // start 是不等回复的调用,可能比 Hello 晚到一点。
    for _ in 0..40 {
        if calls.lock().unwrap().iter().any(|c| c == "start") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let seen = calls.lock().unwrap().clone();
    assert!(seen.iter().any(|c| c == "load:pinshuo-caret:true"), "KWin 没有收到有效的脚本：{seen:?}");
    assert!(seen.iter().any(|c| c == "start"), "KWin 没有被要求运行脚本：{seen:?}");

    // 前端没有光标,而脚本还没有报告过位置:辅助进程等一小会儿,等不到就失败,前端继续画系统候选窗。
    tx.send(placement_unknown()).await.unwrap();
    tx.send(scene_message(card_scene(1))).await.unwrap();
    let r = next_result(&mut inbound).await;
    assert_eq!(r.state, DisplayState::Failed as i32, "不知道位置时不能显示卡片");
    assert_eq!(r.failure, pinshuo_proto::ui::DisplayFailure::CaretUnknown as i32);
    assert!(Shot::take().bright_box().is_none(), "失败的 Scene 不能在屏幕上留下东西");

    // 脚本报告了系统候选窗的位置;还没有卡片要显示,所以辅助进程回 false(让系统候选窗照常显示)。
    assert!(!report_popup(&script, 500.0, 300.0, 300.0, 150.0).await);
    // 现在卡片能显示了:摆在候选窗的位置,内容左缘在它左边 6 像素,窗口上沿内缩 6 像素。
    tx.send(scene_message(card_scene(2))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    near(x0, 500 - LEFT_OF_CARET, "卡片左缘在系统候选窗左缘左 6 像素");
    near(y0, 306, "卡片盖在系统候选窗的位置上（上沿 +6）");
    // 有卡片时脚本得到 true:它把系统候选窗藏起来(透明度 0),不会和卡片叠在一起。
    assert!(report_popup(&script, 520.0, 320.0, 300.0, 150.0).await, "有卡片时必须让脚本藏起系统候选窗");

    // 候选窗在屏幕下方放不下而翻到了光标上方:卡片跟着去上面。
    assert!(report_popup(&script, 500.0, 520.0, 300.0, 150.0).await);
    settle().await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    assert!(y1 < 720 && y0 < 520, "卡片没有跟着候选窗（上沿 {y0}，下沿 {y1}）");

    // 收起:卡片消失,脚本再报告时得到 false,系统候选窗恢复。
    tx.send(scene_message(Scene { seq: 3, exit: ExitStyle::Immediate as i32, ..Default::default() })).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Hidden as i32);
    settle().await;
    assert!(Shot::take().bright_box().is_none(), "收起后屏幕上还有东西");
    assert!(!report_popup(&script, 500.0, 300.0, 300.0, 150.0).await, "没有卡片时脚本必须得到 false");
}

/// 面板输入(卡片带分段条):卡片大小一个键都不变。候选页满的、等结果时为空的(核心前端也没有留页)、
/// 结果回来确实没有候选的,三种画面下卡片的宽和高都一样(候选区常留五行,宽度固定)。
#[tokio::test]
#[ignore = "需要无头 sway:tests/run-in-container.sh overlay"]
async fn overlay_segment_card_has_a_fixed_size_whatever_the_candidates() {
    let helper = Helper::spawn("overlay-segment-fixed").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), segment_scene(1)).await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    let (full_w, full_h) = (x1 - x0, y1 - y0);

    // 又打了一个字母:光标所在的格子(hao,未解析)在等结果,候选页是空的。
    let mut waiting = waiting_segment_scene(2);
    if let Some(card) = waiting.card.as_mut() {
        card.page = Some(CandidatePage { snapshot: 2, page_size: 5, ..Default::default() });
    }
    tx.send(scene_message(waiting)).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    assert!((x1 - x0).abs_diff(full_w) <= 2, "等结果时卡片宽度要不变:之前 {full_w},现在 {}", x1 - x0);
    assert!((y1 - y0).abs_diff(full_h) <= 2, "等结果时卡片高度要不变:之前 {full_h},现在 {}", y1 - y0);

    // 结果回来了,但这一格确实没有候选(格子是已解析的):候选区空着,卡片仍是原来的大小。
    let mut empty = segment_scene(3);
    if let Some(card) = empty.card.as_mut() {
        card.page = Some(CandidatePage { snapshot: 3, page_size: 5, ..Default::default() });
        if let Some(last) = card.segments.last_mut() {
            last.resolved = true;
        }
    }
    tx.send(scene_message(empty)).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("屏幕上没有卡片");
    assert!((x1 - x0).abs_diff(full_w) <= 2, "没有候选时卡片宽度也不变:之前 {full_w},现在 {}", x1 - x0);
    assert!((y1 - y0).abs_diff(full_h) <= 2, "没有候选时卡片高度也不变:之前 {full_h},现在 {}", y1 - y0);
}

/// 面板输入(卡片带分段条):开头跟光标(系统候选窗的位置),一段组合里定住之后,候选窗在光标上下翻、横向乱动,卡片一动不动。
#[tokio::test]
#[ignore = "需要无头 sway 和 dbus-daemon:tests/run-in-container.sh overlay"]
async fn overlay_segment_card_follows_at_first_then_stays_put_while_the_system_popup_jumps_around() {
    let bus = PrivateBus::start();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let _kwin = zbus::connection::Builder::address(bus.address.as_str())
        .unwrap()
        .name("org.kde.KWin")
        .unwrap()
        .serve_at("/Scripting", FakeScripting { calls: calls.clone() })
        .unwrap()
        .build()
        .await
        .expect("假 KWin 连不上私有总线");
    let script = zbus::connection::Builder::address(bus.address.as_str()).unwrap().build().await.unwrap();

    let helper = Helper::spawn_with_env("overlay-locator-segments", &[("DBUS_SESSION_BUS_ADDRESS", bus.address.as_str())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    let _ = recv(&mut inbound).await;
    for _ in 0..40 {
        if calls.lock().unwrap().iter().any(|c| c == "start") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tx.send(placement_unknown()).await.unwrap();
    assert!(!report_popup(&script, 500.0, 40.0, 300.0, 48.0).await);
    tx.send(scene_message(segment_scene(1))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x0, y0, _, _) = Shot::take().bright_box().expect("屏幕上没有卡片");
    // 开头跟光标:卡片左缘在候选窗左缘左 6 像素(500 - 6),上沿在候选窗上沿附近(40 + 6)。
    near(x0, 494, "开头卡片跟着系统候选窗的横坐标");
    assert!(y0 < 120, "开头卡片跟着候选窗的纵坐标(上沿 40):上沿 {y0}");
    // 定住的等待(220 毫秒)过后,候选窗怎么动都不再跟。
    tokio::time::sleep(Duration::from_millis(500)).await;

    // 候选窗在光标上方和下方来回翻、横向往右挪、变高变矮:卡片一动不动。
    for (x, y, h) in [(509.0, 300.0, 48.0), (509.0, 40.0, 258.0), (518.0, 300.0, 90.0), (518.0, 40.0, 258.0), (700.0, 520.0, 132.0), (640.0, 100.0, 258.0)] {
        assert!(report_popup(&script, x, y, 300.0, h).await);
        tx.send(scene_message(segment_scene(2))).await.unwrap();
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (x1, y1, _, _) = Shot::take().bright_box().expect("屏幕上没有卡片");
        near(x1, x0 as i64, "候选窗怎么动,面板输入的卡片横向都不动");
        near(y1, y0 as i64, "候选窗怎么动,面板输入的卡片纵向都不动");
    }
}

/// 没有光标、没有指定输出:Wayland 前端在 locator 模式下发的 Placement。
fn placement_unknown() -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Placement(Placement { caret_known: false, caret: None, output_name: String::new() })),
    }
}

// ---------------------------------------------------------------------------
// X11:Xvfb 里没有窗口管理器。用 xdotool 和 xwininfo 看窗口的位置、是否绕过窗口管理器、焦点有没有变。
// 一块 1280x720 的屏幕。窗口比卡片四周各大 14 像素(阴影),窗口大小固定为卡片最大的样子(动画只在窗口里发生),
// 所以窗口原点 = 卡片原点 - 14,窗口宽度 = 560 + 28。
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
    assert_eq!((x, y), (400 - LEFT_OF_CARET - SHADOW, 326 - SHADOW), "窗口原点应是卡片原点（394, 326）减去 14 像素的阴影边");
    assert_eq!(w, 560 + 2 * SHADOW, "窗口宽度 = 卡片最大宽度 + 两侧阴影边，不随动画变");
    let info = tool("xwininfo", &["-id", &window, "-all"]);
    assert!(info.contains("Override Redirect State: yes"), "窗口没有绕过窗口管理器：\n{info}");
    assert_eq!(tool("xdotool", &["getwindowfocus"]), focus_before, "显示卡片改变了输入焦点");
}

#[tokio::test]
#[ignore = "需要 Xvfb:tests/run-in-container.sh overlay"]
async fn x11_card_flips_and_is_clamped() {
    let helper = Helper::spawn("x11-flip").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 690.0, 2.0, 20.0)), None, card_scene(1)).await;
    let window = x11_window_of(&helper).await;
    let (_x, y, _w, _h) = x11_geometry(&window);
    assert_eq!(y + SHADOW + CARD_MAX_H, 684, "下方放不下：窗口里卡片贴着下沿，底缘在光标顶（690）上方 6 像素");

    tx.send(placement_message(1270.0, 300.0, 2.0, 20.0)).await.unwrap();
    tx.send(scene_message(card_scene(2))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x, _y, w, _h) = x11_geometry(&window);
    // 卡片宽度随内容,窗口宽度固定:卡片右缘 = 屏幕右缘 - 8,而卡片左缘 = 窗口左缘 + 14。
    assert!(x + SHADOW >= 1280 - 8 - 560 && x + SHADOW <= 1280 - 8 - 240, "卡片没有夹进屏幕：窗口 x={x} w={w}");
}

/// X11:工具栏是绕过窗口管理器的置顶窗口,按全局坐标摆;用 xdotool 真的按下、移动、松开:胶囊跟着走,松手后位置文件记下新位置;
/// 点齿轮出设置窗口,点关闭钮把开关写成 off。
#[tokio::test]
#[ignore = "需要 Xvfb:tests/run-in-container.sh overlay"]
async fn x11_toolbar_drags_and_its_buttons_work_with_a_real_pointer() {
    let cfg = tempfile::tempdir().unwrap();
    let pos = cfg.path().join("pos");
    let helper = Helper::spawn_with_env("x11-toolbar", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", pos.to_str().unwrap())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    match recv(&mut inbound).await {
        helper_message::Message::Hello(h) => assert!(h.features.expect("Hello 缺 features").toolbar),
        other => panic!("期望 HelperHello，收到 {other:?}"),
    }
    tx.send(toolbar_message(true)).await.unwrap();
    let window = x11_window_of(&helper).await;
    settle().await;
    let (x, y, w, h) = x11_geometry(&window);
    assert_eq!((x, y, h), (1280 - w - 48, 720 - 52 - 140, 52), "X11 默认位置：距右 48、距底 140,胶囊高 52");
    let info = tool("xwininfo", &["-id", &window, "-all"]);
    assert!(info.contains("Override Redirect State: yes"), "工具栏没有绕过窗口管理器：\n{info}");

    // 拖动:按在左边的抓手上,向左上移 200x100。
    let (gx, gy) = (x + 18, y + 26);
    tool("xdotool", &["mousemove", &gx.to_string(), &gy.to_string(), "mousedown", "1"]);
    for step in 1..=10 {
        tool("xdotool", &["mousemove", &(gx - 20 * step).to_string(), &(gy - 10 * step).to_string()]);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    tool("xdotool", &["mouseup", "1"]);
    settle().await;
    let (nx, ny, _w, _h) = x11_geometry(&window);
    assert_eq!((nx, ny), (x - 200, y - 100), "拖动后窗口应移动了 (-200, -100)");
    let saved = std::fs::read_to_string(&pos).expect("松手后没有写位置文件");
    assert_eq!(saved.split_whitespace().skip(1).collect::<Vec<_>>(), [&(nx).to_string(), &(ny).to_string()], "位置文件 {saved:?}");

    // 点全角/半角和中文/英文标点两个钮:各写自己的设置文件,再点一次切回来(前端在下一个符号键前读它们)。
    let cy = ny + 26;
    let read_setting = |name: &str| std::fs::read_to_string(cfg.path().join("pinshuo").join(name)).map(|t| t.trim().to_owned()).unwrap_or_default();
    tool("xdotool", &["mousemove", &(nx + w - 131).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("点全/半钮后 symbol-width 写成 full", || read_setting("symbol-width") == "full").await;
    assert_eq!(read_setting("punctuation"), "", "全/半钮不动标点设置");
    tool("xdotool", &["mousemove", &(nx + w - 95).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("点标点钮后 punctuation 写成 chinese", || read_setting("punctuation") == "chinese").await;
    assert_eq!(read_setting("symbol-width"), "full", "标点钮不动宽度设置");
    tool("xdotool", &["mousemove", &(nx + w - 131).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("再点全/半钮后写回 half", || read_setting("symbol-width") == "half").await;

    // 点齿轮和关闭钮。
    tool("xdotool", &["mousemove", &(nx + w - 59).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("点齿轮后设置窗口出现", || !tool("xdotool", &["search", "--onlyvisible", "--name", SETTINGS_TITLE]).trim().is_empty()).await;
    tool("xdotool", &["mousemove", &(nx + w - 23).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("点关闭钮后开关写成 off", || std::fs::read_to_string(cfg.path().join("pinshuo/toolbar")).map(|t| t.trim() == "off").unwrap_or(false)).await;
}

// ---------------------------------------------------------------------------
// 合成器没有 layer-shell(weston;GNOME 同理):辅助进程必须如实报告 overlay=false、caret_follow=false,
// 前端据此不收起系统自带的界面。这时它仍是一个能显示的普通窗口,Scene 照样得到 SHOWN。
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "需要无 layer-shell 的合成器（weston）：tests/run-in-container.sh overlay"]
async fn no_overlay_without_layer_shell_and_it_says_so() {
    let helper = Helper::spawn("no-overlay").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    match recv(&mut inbound).await {
        helper_message::Message::Hello(h) => {
            let f = h.features.expect("Hello 缺 features");
            assert!(!f.overlay, "合成器没有 layer-shell，不能报告 overlay=true");
            assert!(!f.caret_follow, "合成器没有 layer-shell，不能报告 caret_follow=true");
            assert!(f.animation);
        }
        other => panic!("期望 HelperHello，收到 {other:?}"),
    }
    tx.send(scene_message(card_scene(1))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
}

// ---------------------------------------------------------------------------
// 流式分段输入:候选卡带分段条时窗口接收鼠标(X11,真的指针),不带时仍然点击穿透;两种情况都不改变键盘焦点。
// ---------------------------------------------------------------------------

fn segment_scene(seq: u64) -> Scene {
    let mut scene = typed_card_scene(seq, "ni hao", 3, 1, "");
    if let Some(card) = scene.card.as_mut() {
        card.segments = vec![
            pinshuo_proto::ui::CardSegment { text: "你".into(), resolved: true, focused: false },
            pinshuo_proto::ui::CardSegment { text: "好".into(), resolved: true, focused: true },
        ];
    }
    scene
}

/// `segment_scene` 之后光标那一格又被改了:它在等结果,前端继续画上一页候选(调暗、不能点)。
fn waiting_segment_scene(seq: u64) -> Scene {
    let mut scene = segment_scene(seq);
    if let Some(card) = scene.card.as_mut() {
        if let Some(last) = card.segments.last_mut() {
            last.text = "hao".into();
            last.resolved = false;
        }
    }
    scene
}

/// 等一条助手消息,最多 `ms` 毫秒;没有就返回 None。
async fn message_within(inbound: &mut Streaming<HelperMessage>, ms: u64) -> Option<helper_message::Message> {
    match tokio::time::timeout(Duration::from_millis(ms), inbound.message()).await {
        Ok(Ok(Some(m))) => m.message,
        _ => None,
    }
}

#[tokio::test]
#[ignore = "需要 Xvfb:tests/run-in-container.sh overlay"]
async fn x11_segment_strip_and_rows_can_be_clicked_without_taking_focus() {
    let focus_before = tool("xdotool", &["getwindowfocus"]);
    let helper = Helper::spawn("x11-segment-click").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), segment_scene(1)).await;
    settle().await;
    // 分段条在卡片内 (20, 8),高 30(字号 20),第一块从分段条左缘开始,块高 24、上下各留 3。
    // 卡片跟光标(开头):光标 (400, 300) 高 20,卡片左缘在光标左 6、上沿在光标下 6,即 (394, 326)。X11 里没有 grim,用这两个值。
    let (cx, cy) = (394_i64, 326_i64);
    tool("xdotool", &["mousemove", &(cx + 20 + 12).to_string(), &(cy + 8 + 15).to_string(), "click", "1"]);
    match message_within(&mut inbound, 3000).await {
        Some(helper_message::Message::SegmentPicked(p)) => assert_eq!((p.scene_seq, p.index), (1, 0), "点第一块 = 第 0 段"),
        other => panic!("点分段条应得到 SegmentPicked，实际 {other:?}"),
    }

    // 点第二个候选行:行在分段条下面 gap 6,每行 40 高、间隔 2;页内下标 1,快照是这一页的。
    let row1_y = cy + 8 + 30 + 6 + (40 + 2) + 20;
    tool("xdotool", &["mousemove", &(cx + 100).to_string(), &row1_y.to_string(), "click", "1"]);
    match message_within(&mut inbound, 3000).await {
        Some(helper_message::Message::CandidatePicked(p)) => assert_eq!((p.scene_seq, p.index_in_page, p.snapshot), (1, 1, 1)),
        other => panic!("点候选行应得到 CandidatePicked，实际 {other:?}"),
    }
    assert_eq!(tool("xdotool", &["getwindowfocus"]), focus_before, "点选改变了输入焦点");

    // 光标那一格又被改了、在等结果:卡片画着上一页候选,调暗,点它不应该选中任何东西。
    tx.send(scene_message(waiting_segment_scene(2))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    tool("xdotool", &["mousemove", &(cx + 100).to_string(), &row1_y.to_string(), "click", "1"]);
    let stale_click = message_within(&mut inbound, 800).await;
    assert!(stale_click.is_none(), "等结果时点旧候选行不应有任何点选,收到 {stale_click:?}");
}

#[tokio::test]
#[ignore = "需要 Xvfb:tests/run-in-container.sh overlay"]
async fn x11_a_plain_card_stays_click_through() {
    let helper = Helper::spawn("x11-plain-click-through").await;
    let (_tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), typed_card_scene(1, "ni", 3, 1, "")).await;
    settle().await;
    let (cx, cy) = (394_i64, 326_i64);
    tool("xdotool", &["mousemove", &(cx + 100).to_string(), &(cy + 8 + 30 + 6 + 20).to_string(), "click", "1"]);
    assert!(message_within(&mut inbound, 800).await.is_none(), "同步组合的卡片点击穿透，不应收到任何点选");
}

