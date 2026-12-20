//! End-to-end overlay tests: the helper runs in a real Wayland compositor (headless sway, with layer-shell support), and the tests use grim to capture the whole desktop,
//! they measure from pixels where the card and panel are placed. Covers: capability report, following the caret (below, flipped above, clamped to the screen), fallback position, a second screen,
//! not a normal window (not in sway's window tree, does not change focus), gone after hiding.
//!
//! All `#[ignore]`: they only run after `tests/run-in-container.sh overlay` has started sway and set up the environment.
//! Convention: two 1280x720 outputs side by side, HEADLESS-1 at (0,0), HEADLESS-2 at (1280,0), scale 1, pure black background;
//! so grim pixel coordinates are global logical coordinates. The card and voice capsule backgrounds are not black (card #2b2d31 or light, capsule #17191d),
//! the shadow is semi-transparent black, which is still black over the black background, so the bounding box of the "non-black pixels" is the card or capsule rectangle.
//! The font size is fixed at 20 px (appearance_message), so the card height is fixed (see CARD_H).

use std::process::{Child, Command, Stdio};

use pinshuo_proto::client::SpeechPhase;
use pinshuo_proto::ui::{
    frontend_message, helper_message, Appearance, ColorScheme, ExitStyle, FrontendMessage, PanelPosition, Placement, Rect,
    Scene, VoicePanel,
};

use super::*;

/// Screenshot: the whole desktop (both outputs).
pub(crate) struct Shot {
    width: usize,
    pixels: Vec<u8>, // RGBA
    height: usize,
}

impl Shot {
    pub(crate) fn take() -> Shot {
        let out = Command::new("grim").arg("-").output().expect("cannot run grim");
        assert!(out.status.success(), "grim failed: {}", String::from_utf8_lossy(&out.stderr));
        let mut decoder = png::Decoder::new(std::io::Cursor::new(out.stdout));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().expect("grim output is not PNG");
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

    /// bounding box (x0, y0, x1, y1) of non-black pixels (any channel above 0x10); x1 and y1 are the coordinates (inclusive) of the last such pixel.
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
    let out = Command::new("swaymsg").args(["-t", what, "-r"]).output().expect("cannot run swaymsg");
    assert!(out.status.success(), "swaymsg {what} failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The font size is fixed so the card size is known.
const FONT_PX: u32 = 20;
/// card_scene card height at 20 px font: 8 + running line 38 + pre-edit 30 + gap 6 + 3 rows (3×40+2×2) + footer 26 + 8.
const CARD_H: i64 = 240;
/// maximum card height reserved in the window (cardMaxH): 16 + running lines 2×30 + gap 8 + pre-edit 30 + gap 6 + 5 rows (5×40+4×2) + footer 26 (when candidates do not wrap; each extra wrapped line adds 27).
/// Placement and up/down flipping both use it and do not depend on the current row count; when the card is above the caret it sits against the window's bottom edge.
const CARD_MAX_H: i64 = 354;
/// Card width range (240 to 560).
const CARD_W: std::ops::RangeInclusive<usize> = 240..=560;
/// The window is this much larger than the card on each side (shadow); on X11 the window origin = card origin minus this.
const SHADOW: i64 = 14;
/// Distance from the caret's left edge to the card's left edge (the card is 6 px left of the caret).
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

/// Wait for the animation to settle and the compositor to draw a frame.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

fn near(actual: usize, expected: i64, what: &str) {
    let diff = (actual as i64 - expected).abs();
    assert!(diff <= 2, "{what}: expected about {expected}, got {actual}");
}

/// Start the helper, handshake, send a Placement (optional) and a Scene, wait for SHOWN.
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
            let f = h.features.expect("Hello is missing features");
            assert!(f.overlay, "the helper must report overlay=true in a layer-shell compositor");
            assert!(f.caret_follow, "the helper must report caret_follow=true in a layer-shell compositor");
            assert!(f.mouse_pick, "the choice card can be picked with the mouse, so mouse_pick is true (the candidate card still passes clicks through)");
        }
        other => panic!("expected HelperHello, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_card_goes_below_the_caret_and_disappears_when_hidden() {
    let helper = Helper::spawn("overlay-below").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), card_scene(1)).await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("no card on screen");
    near(x0, 400 - LEFT_OF_CARET, "card left edge is 6 px left of the caret's left edge");
    near(y0, 326, "card sits 6 px below the caret (caret bottom 320)");
    assert!(CARD_W.contains(&(x1 + 1 - x0)), "card width {} is not between 240 and 560", x1 + 1 - x0);
    near(y1 + 1 - y0, CARD_H, "card height");

    // Hide: leave immediately, no card left on screen.
    tx.send(scene_message(Scene { seq: 2, exit: ExitStyle::Immediate as i32, ..Default::default() })).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Hidden as i32);
    settle().await;
    assert!(Shot::take().bright_box().is_none(), "bright pixels still on screen after hiding");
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
            thumbnails: vec![],
        }),
        ..Default::default()
    }
}

/// while typing fast, the candidate card keeps the largest height within the recent window and hides after typing stops; when only the running line is left between words it hides 0.7 s later.
#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_card_keeps_layout_stable_while_typing_rapidly() {
    let helper = Helper::spawn("overlay-hold").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    tx.send(appearance_message(PanelPosition::Unspecified)).await.unwrap();
    tx.send(placement_message(400.0, 300.0, 2.0, 20.0)).await.unwrap();

    // burst of 5 → 3 → 5 → 2 candidates (50 ms apart): the last Scene has only 2 candidates and no footer,
    // but it is still within the 900 ms hold window, so the card should keep the height of 5 rows + footer (324).
    for (seq, pre, count, pages) in [(1, "n", 5, 2), (2, "ni", 3, 1), (3, "nih", 5, 2), (4, "niha", 2, 1)] {
        tx.send(scene_message(typed_card_scene(seq, pre, count, pages, "今天"))).await.unwrap();
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(450)).await; // ~600 ms after the first key: entrance has settled, still inside the first 900 ms window
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("no card on screen");
    near(y1 + 1 - y0, 324, "during rapid typing the card should keep 5 rows + footer height");

    // stop for 2.1 s (two 900 ms windows + 260 ms animation): the card should shrink to 2 rows (172).
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("card still on screen after stopping");
    near(y1 + 1 - y0, 172, "card should shrink to 2 rows after stopping");

    // between words only the running line is left: at 250 ms (< 700 ms) the height is unchanged; after another 900 ms it shrinks to the running line only (46).
    tx.send(scene_message(Scene {
        seq: 5,
        card: Some(CandidateCard {
            preedit: String::new(),
            cursor: 0,
            page: None,
            run_text: "今天你好".into(),
            picked_in_page: None,
            segments: vec![],
            thumbnails: vec![],
        }),
        ..Default::default()
    }))
    .await
    .unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    tokio::time::sleep(Duration::from_millis(250)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("card still shown while pausing between words");
    near(y1 + 1 - y0, 172, "card geometry should not change within 0.7 s between words");

    tokio::time::sleep(Duration::from_millis(900)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("running line still shown after hiding between words");
    near(y1 + 1 - y0, 46, "card should shrink to the running line only 0.7 s after a pause");
}

#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_card_flips_above_the_caret_near_the_bottom() {
    let helper = Helper::spawn("overlay-flip").await;
    let _keep = show(&helper, Some(placement_message(400.0, 690.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("no card on screen");
    near(y1 + 1, 684, "no room below: card bottom edge is 6 px above the caret top (690)");
    assert!(y0 < 690, "card did not flip above the caret");
}

#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_card_is_clamped_into_the_screen() {
    let helper = Helper::spawn("overlay-clamp").await;
    let _keep = show(&helper, Some(placement_message(1270.0, 300.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("no card on screen");
    // caret at the right edge of the first screen: the card is clamped inside the screen, leaving 8 px to the screen's right edge (the second screen starts at 1280, so the card must not cross it).
    assert!(x1 < 1280, "card went past the screen's right edge (right edge {x1})");
    near(x1 + 1, 1280 - 8, "card right edge is 8 px from the screen's right edge");
    assert!(CARD_W.contains(&(x1 + 1 - x0)), "card width {} is not between 240 and 560", x1 + 1 - x0);
}

#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_card_follows_the_caret_onto_the_second_screen() {
    let helper = Helper::spawn("overlay-second").await;
    let _keep = show(&helper, Some(placement_message(1380.0, 200.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("no card on screen");
    near(x0, 1380 - LEFT_OF_CARET, "on the second screen, card left edge is 6 px left of the caret's left edge");
    near(y0, 226, "on the second screen, card is below the caret");
}

/// the same window moves from one screen to the other and back (the window has to switch layer-shell outputs): each time it must land at the caret.
#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_card_moves_between_screens_without_being_hidden() {
    let helper = Helper::spawn("overlay-switch").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), None, card_scene(1)).await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("no card on screen");
    near(x0, 394, "first screen");
    near(y0, 326, "first screen");
    let mut seq = 2;
    for (cx, cy, want_x, want_y, what) in [(1380.0, 200.0, 1374, 226, "switch to second"), (500.0, 100.0, 494, 126, "switch back to first")] {
        tx.send(placement_message(cx, cy, 2.0, 20.0)).await.unwrap();
        tx.send(scene_message(card_scene(seq))).await.unwrap();
        seq += 1;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (x0, y0, _x1, _y1) = Shot::take().bright_box().unwrap_or_else(|| panic!("{what}: no card on screen"));
        near(x0, want_x, &format!("{what}: card left edge"));
        near(y0, want_y, &format!("{what}: card top edge"));
    }
}

/// no caret, only an output specified: the voice panel goes on that screen.
fn output_only_message(name: &str) -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Placement(Placement { caret_known: false, caret: None, output_name: name.into() })),
    }
}

#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_voice_panel_uses_the_fallback_position() {
    let helper = Helper::spawn("overlay-voice").await;
    // no caret and no output specified: centered on one of the screens (on Wayland the "primary screen" is decided by the compositor, so this does not assume which one), default is upper-middle:
    // the capsule (height 52) top edge is at 12% of the screen height (12% of 720 is 86, not less than 36), growing downward.
    let (tx, mut inbound) = show(&helper, None, None, voice_scene(1)).await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("no voice panel on screen");
    let cx = (x0 + x1 + 1) / 2;
    assert!(cx.abs_diff(640) <= 2 || cx.abs_diff(1920) <= 2, "panel is not horizontally centered on either screen (center {cx})");
    near(y0, 86, "default position: upper-middle, capsule top edge at 12% of the screen height");
    near(y1 + 1 - y0, 52, "voice capsule height");

    // specified output: the panel must be on that screen, whichever one is primary.
    let mut seq = 2;
    for (name, center) in [("HEADLESS-1", 640), ("HEADLESS-2", 1920)] {
        tx.send(output_only_message(name)).await.unwrap();
        tx.send(scene_message(voice_scene(seq))).await.unwrap();
        seq += 1;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("no voice panel on screen");
        near((x0 + x1 + 1) / 2, center, &format!("specified output {name}: panel is centered on it"));
    }

    // user chose middle: capsule centered; chose lower-middle: capsule bottom edge 36 px above the screen bottom, growing upward.
    for (position, what) in [(PanelPosition::Middle, "middle"), (PanelPosition::LowerMiddle, "lower-middle")] {
        tx.send(appearance_message(position)).await.unwrap();
        tx.send(scene_message(voice_scene(seq))).await.unwrap();
        seq += 1;
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("no voice panel on screen");
        match position {
            PanelPosition::Middle => near((y0 + y1 + 1) / 2, 360, &format!("{what}")),
            _ => near(y1 + 1, 720 - 36, &format!("{what}: bottom edge is 36 px from the screen bottom")),
        }
    }
}

/// screen preference: the voice panel goes on the preferred screen (from an env var or the config file), overriding the output reported by the frontend; when the preferred screen is not connected, fall back to the original choice.
#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_voice_panel_follows_the_screen_preference() {
    // env var: prefers the second output, the frontend says the first.
    let helper = Helper::spawn_with_env("overlay-screen-env", &[("PINSHUO_VOICE_SCREENS", "HEADLESS-2")]).await;
    let (tx, inbound) = show(&helper, Some(output_only_message("HEADLESS-1")), None, voice_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("no voice panel on screen");
    near((x0 + x1 + 1) / 2, 1920, "preferred HEADLESS-2 overrides the HEADLESS-1 reported by the frontend");
    drop((tx, inbound));
    drop(helper);

    // config file (same names), env var not set; the first entry is not connected, so take the second.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("pinshuo")).unwrap();
    std::fs::write(dir.path().join("pinshuo/voice-screen"), "HEADLESS-9, HEADLESS-2\n").unwrap();
    let helper = Helper::spawn_with_env("overlay-screen-file", &[("XDG_CONFIG_HOME", dir.path().to_str().unwrap())]).await;
    let (tx, inbound) = show(&helper, Some(output_only_message("HEADLESS-1")), None, voice_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("no voice panel on screen");
    near((x0 + x1 + 1) / 2, 1920, "first connected screen in the config file");
    drop((tx, inbound));
    drop(helper);

    // none of the preferred screens are connected: fall back to the output reported by the frontend.
    let helper = Helper::spawn_with_env("overlay-screen-missing", &[("PINSHUO_VOICE_SCREENS", "HEADLESS-9")]).await;
    let (_tx, _inbound) = show(&helper, Some(output_only_message("HEADLESS-1")), None, voice_scene(1)).await;
    let (x0, _y0, x1, _y1) = Shot::take().bright_box().expect("no voice panel on screen");
    near((x0 + x1 + 1) / 2, 640, "preferred screen not connected, using HEADLESS-1 as reported by the frontend");
}

#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_is_a_layer_surface_and_does_not_touch_focus() {
    let helper = Helper::spawn("overlay-focus").await;
    let before = sway_json("get_seats");
    let _keep = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), None, card_scene(1)).await;
    assert!(Shot::take().bright_box().is_some(), "card was not shown");
    // a normal window (xdg-toplevel) shows up in sway's window tree; a layer-shell surface does not.
    let tree = sway_json("get_tree");
    assert!(!tree.contains("pinshuo"), "the helper's window appears in the window tree: it is not an overlay");
    // focus unchanged: the seat's focus state matches the state before showing.
    assert_eq!(sway_json("get_seats"), before, "showing the card changed the seat's focus state");
}

fn toolbar_message(active: bool) -> FrontendMessage {
    FrontendMessage { message: Some(frontend_message::Message::Toolbar(pinshuo_proto::ui::Toolbar { active, ..Default::default() })) }
}

/// floating toolbar: with no saved position it sits at the bottom-right of a screen (48 px from the right, 140 px from the bottom), capsule height 52; it is a layer-shell surface and not in the window tree; it disappears when withdrawn.
#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_toolbar_sits_bottom_right_and_is_a_layer_surface() {
    let cfg = tempfile::tempdir().unwrap();
    let helper = Helper::spawn_with_env("overlay-toolbar", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", "")]).await;
    let before = sway_json("get_seats");
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    tx.send(toolbar_message(true)).await.unwrap();
    // the toolbar is not a scene and has no SceneResult; wait for it to appear (fade-in, compositor frame).
    settle().await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("no toolbar on screen");
    let right = x1 + 1;
    let bottom = y1 + 1;
    // two 1280-wide screens: does not assume which one; only that the right edge is 48 px left of one screen's right edge.
    let screen_right = if right <= 1280 { 1280 } else { 2560 };
    near(right, screen_right - 48, "capsule right edge is 48 px from the screen's right edge");
    near(bottom, 720 - 140, "capsule bottom edge is 140 px from the screen bottom");
    near(y1 + 1 - y0, 52, "capsule height");
    assert!(x1 + 1 - x0 > 150, "capsule width {} is too narrow for a capsule with a name", x1 + 1 - x0);

    assert!(!sway_json("get_tree").contains("pinshuo"), "toolbar appears in the window tree: it is not an overlay");
    assert_eq!(sway_json("get_seats"), before, "showing the toolbar changed the seat's focus state");

    // withdraw: the capsule disappears shortly after (a short grace period prevents flicker).
    tx.send(toolbar_message(false)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    settle().await;
    assert!(Shot::take().bright_box().is_none(), "toolbar still on screen after withdrawal");
}

/// position file: `<screen> <left> <top>`; the toolbar lands at that position on that screen.
#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_toolbar_goes_where_the_position_file_says() {
    let cfg = tempfile::tempdir().unwrap();
    let pos = cfg.path().join("pos");
    std::fs::write(&pos, "HEADLESS-2 100 200\n").unwrap();
    let helper = Helper::spawn_with_env("overlay-toolbar-pos", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", pos.to_str().unwrap())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    tx.send(toolbar_message(true)).await.unwrap();
    settle().await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("no toolbar on screen");
    near(x0, 1280 + 100, "on the second screen, left edge 100");
    near(y0, 200, "top edge 200");
}

/// resident virtual pointer (tests/vptr, via wlr-virtual-pointer): headless sway has no input devices, so it gives the seat pointer capability.
/// commands: `abs <x> <y>` (global layout coordinates, layout 2560x720), `down`, `up`.
pub(crate) struct VirtualPointer {
    child: Child,
}

impl VirtualPointer {
    pub(crate) fn start() -> VirtualPointer {
        use std::io::BufRead;
        let program = std::env::var("PINSHUO_TEST_VPTR").expect("PINSHUO_TEST_VPTR is not set: run it via run-in-container.sh overlay");
        let mut child = Command::new(program).args(["2560", "720"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("cannot start the virtual pointer");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ready", "virtual pointer is not ready");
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
        tokio::time::sleep(Duration::from_millis(150)).await; // let the client receive enter first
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
    panic!("still not after waiting 10 seconds: {what}");
}

/// the frontend sends OpenSettings: the settings window really appears in the compositor's window tree with the title “拼说设置”; sending it again (window already open) does not open a second one.
#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_open_settings_shows_the_settings_window() {
    let cfg = tempfile::tempdir().unwrap();
    let helper = Helper::spawn_with_env("overlay-settings", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    assert!(!sway_json("get_tree").contains(SETTINGS_TITLE), "settings window exists before any request");
    let open = |page: &str| FrontendMessage { message: Some(frontend_message::Message::OpenSettings(pinshuo_proto::ui::OpenSettings { page: page.into() })) };
    tx.send(open("toolbar")).await.unwrap();
    wait_until("settings window appears in the window tree", || sway_json("get_tree").contains(SETTINGS_TITLE)).await;
    tx.send(open("voice")).await.unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(sway_json("get_tree").matches(SETTINGS_TITLE).count(), 1, "settings window was opened twice on a repeated request");
}

/// real pointer: click the gear to open the settings window; click the close button to hide the toolbar and write the switch as off. Dragging is not tested here: sway uses the surface position at press time while the button is held
/// to compute the pointer's surface coordinates (they do not follow when the surface moves), unlike KWin and X11, so dragging is tested with xdotool on X11 (`x11_toolbar_*`).
#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_toolbar_buttons_work_with_a_real_pointer() {
    let cfg = tempfile::tempdir().unwrap();
    let helper = Helper::spawn_with_env("overlay-toolbar-click", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", "")]).await;
    let mut pointer = VirtualPointer::start();
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    expect_hello_overlay(&mut inbound).await;
    tx.send(toolbar_message(true)).await.unwrap();
    settle().await;
    let (_x0, y0, x1, y1) = Shot::take().bright_box().expect("no toolbar on screen");

    // click the gear (59 px inside the capsule's right edge): open the settings window.
    let (right, cy) = (x1 + 1, (y0 + y1 + 1) / 2);
    pointer.click(right - 59, cy).await;
    wait_until("settings window appears after clicking the gear", || sway_json("get_tree").contains(SETTINGS_TITLE)).await;

    // click the close button (23 px inside the right edge): switch written as off, toolbar hides.
    pointer.click(right - 23, cy).await;
    wait_until("switch written as off after clicking the close button", || std::fs::read_to_string(cfg.path().join("pinshuo/toolbar")).map(|t| t.trim() == "off").unwrap_or(false)).await;
}

// ---------------------------------------------------------------------------
// Wayland + KWin: the helper installs a KWin script, which reports the system candidate window position to it; the card is placed there.
// here a private session bus and a fake KWin (only the three org.kde.kwin.Scripting methods) are used, with the test playing the script:
// call the helper's org.pinshuo.Ui /caret Locate. The real KWin script behavior must be verified in a real session (real-desktop.sh).
// ---------------------------------------------------------------------------

/// Private session bus. Shut down on Drop.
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
            .expect("cannot run dbus-daemon (the container image must install dbus-daemon)");
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut line).unwrap();
        let address = line.trim().to_string();
        assert!(!address.is_empty(), "dbus-daemon did not give an address");
        PrivateBus { child, address }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// fake KWin script interface: records the methods called.
struct FakeScripting {
    calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

#[zbus::interface(name = "org.kde.kwin.Scripting")]
impl FakeScripting {
    #[zbus(name = "loadScript")]
    async fn load_script(&self, path: &str, name: &str) -> i32 {
        // the script the helper wrote must really be there, and be for this process.
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let ok = text.contains("org.pinshuo.Ui") && text.contains("/caret");
        self.calls.lock().unwrap().push(format!("load: {name}:{ok}"));
        1
    }
    #[zbus(name = "start")]
    async fn start(&self) {
        self.calls.lock().unwrap().push("start".into());
    }
    #[zbus(name = "unloadScript")]
    async fn unload_script(&self, name: &str) -> bool {
        self.calls.lock().unwrap().push(format!("unload: {name}"));
        true
    }
}

/// plays the KWin script: reports the system candidate window position, and returns whether the helper wants the system candidate window hidden (whether it should show the card).
async fn report_popup(conn: &zbus::Connection, x: f64, y: f64, w: f64, h: f64) -> bool {
    let json = format!(
        r#"{{"x":{x},"y":{y},"w":{w},"h":{h},"out":{{"name":"HEADLESS-1","x":0,"y":0,"w":1280,"h":720}}}}"#
    );
    let reply = conn
        .call_method(Some("org.pinshuo.Ui"), "/caret", Some("org.pinshuo.Ui"), "Locate", &(json,))
        .await
        .expect("Locate call failed");
    reply.body().deserialize::<bool>().expect("Locate should return bool")
}

#[tokio::test]
#[ignore = "needs headless sway and dbus-daemon: tests/run-in-container.sh overlay"]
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
        .expect("fake KWin cannot connect to the private bus");
    let script = zbus::connection::Builder::address(bus.address.as_str()).unwrap().build().await.unwrap();

    let helper = Helper::spawn_with_env("overlay-locator", &[("DBUS_SESSION_BUS_ADDRESS", bus.address.as_str())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    match recv(&mut inbound).await {
        helper_message::Message::Hello(h) => {
            let f = h.features.expect("Hello is missing features");
            assert!(f.overlay && f.locates_system_popup, "the script was installed, so the helper must report locates_system_popup");
        }
        other => panic!("expected HelperHello, got {other:?}"),
    }
    // start is a call that does not wait for a reply, so it may arrive a bit after Hello.
    for _ in 0..40 {
        if calls.lock().unwrap().iter().any(|c| c == "start") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let seen = calls.lock().unwrap().clone();
    assert!(seen.iter().any(|c| c == "load:pinshuo-caret:true"), "KWin did not receive a valid script: {seen:?}");
    assert!(seen.iter().any(|c| c == "start"), "KWin was not asked to run the script: {seen:?}");

    // the frontend has no caret and the script has not reported a position yet: the helper waits a little, fails if none arrives, and the frontend keeps drawing the system candidate window.
    tx.send(placement_unknown()).await.unwrap();
    tx.send(scene_message(card_scene(1))).await.unwrap();
    let r = next_result(&mut inbound).await;
    assert_eq!(r.state, DisplayState::Failed as i32, "the card must not be shown when the position is unknown");
    assert_eq!(r.failure, pinshuo_proto::ui::DisplayFailure::CaretUnknown as i32);
    assert!(Shot::take().bright_box().is_none(), "a failed Scene must not leave anything on screen");

    // the script reported the system candidate window position; there is no card to show yet, so the helper returns false (the system candidate window shows as usual).
    assert!(!report_popup(&script, 500.0, 300.0, 300.0, 150.0).await);
    // now the card can show: placed at the candidate window position, content left edge 6 px left of it, window top edge inset 6 px.
    tx.send(scene_message(card_scene(2))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x0, y0, _x1, _y1) = Shot::take().bright_box().expect("no card on screen");
    near(x0, 500 - LEFT_OF_CARET, "card left edge is 6 px left of the system candidate window's left edge");
    near(y0, 306, "card covers the system candidate window position (top edge +6)");
    // with a card shown, the script gets true: it hides the system candidate window (opacity 0) so they do not overlap.
    assert!(report_popup(&script, 520.0, 320.0, 300.0, 150.0).await, "the script must hide the system candidate window when a card is shown");

    // the candidate window flipped above the caret because there was no room below: the card follows it up.
    assert!(report_popup(&script, 500.0, 520.0, 300.0, 150.0).await);
    settle().await;
    let (_x0, y0, _x1, y1) = Shot::take().bright_box().expect("no card on screen");
    assert!(y1 < 720 && y0 < 520, "card did not follow the candidate window (top edge {y0}, bottom edge {y1})");

    // hide: the card disappears, the script gets false when it reports again, and the system candidate window returns.
    tx.send(scene_message(Scene { seq: 3, exit: ExitStyle::Immediate as i32, ..Default::default() })).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Hidden as i32);
    settle().await;
    assert!(Shot::take().bright_box().is_none(), "something still on screen after hiding");
    assert!(!report_popup(&script, 500.0, 300.0, 300.0, 150.0).await, "the script must get false when there is no card");
}

/// panel input (card with a segment bar): the card size does not change for any key. A full candidate page, an empty one while waiting for a result (the core frontend also leaves no page), and
/// a result that really has no candidates: the card's width and height are the same in all three screens (the candidate area often keeps five rows, with a fixed width).
#[tokio::test]
#[ignore = "needs headless sway: tests/run-in-container.sh overlay"]
async fn overlay_segment_card_has_a_fixed_size_whatever_the_candidates() {
    let helper = Helper::spawn("overlay-segment-fixed").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), segment_scene(1)).await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("no card on screen");
    let (full_w, full_h) = (x1 - x0, y1 - y0);

    // another letter typed: the cell under the caret (hao, unresolved) is waiting for a result, and the candidate page is empty.
    let mut waiting = waiting_segment_scene(2);
    if let Some(card) = waiting.card.as_mut() {
        card.page = Some(CandidatePage { snapshot: 2, page_size: 5, ..Default::default() });
    }
    tx.send(scene_message(waiting)).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("no card on screen");
    assert!((x1 - x0).abs_diff(full_w) <= 2, "card width must not change while waiting for a result: before {full_w}, now {}", x1 - x0);
    assert!((y1 - y0).abs_diff(full_h) <= 2, "card height must not change while waiting for a result: before {full_h}, now {}", y1 - y0);

    // the result came back, but this cell really has no candidates (the cell is resolved): the candidate area is empty and the card keeps its original size.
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
    let (x0, y0, x1, y1) = Shot::take().bright_box().expect("no card on screen");
    assert!((x1 - x0).abs_diff(full_w) <= 2, "card width must not change without candidates either: before {full_w}, now {}", x1 - x0);
    assert!((y1 - y0).abs_diff(full_h) <= 2, "card height must not change without candidates either: before {full_h}, now {}", y1 - y0);
}

/// panel input (card with a segment bar): at the start it follows the caret (the system candidate window position); once a composition segment is locked, the candidate window flips above and below the caret and moves sideways, but the card does not move at all.
#[tokio::test]
#[ignore = "needs headless sway and dbus-daemon: tests/run-in-container.sh overlay"]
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
        .expect("fake KWin cannot connect to the private bus");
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
    let (x0, y0, _, _) = Shot::take().bright_box().expect("no card on screen");
    // at the start it follows the caret: card left edge 6 px left of the candidate window's left edge (500 - 6), top edge near the candidate window's top edge (40 + 6).
    near(x0, 494, "at the start the card follows the system candidate window's x");
    assert!(y0 < 120, "at the start the card follows the candidate window's y (top edge 40): top edge {y0}");
    // after the locked wait (220 ms), the card no longer follows however the candidate window moves.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // the candidate window flips above and below the caret, moves right, and changes height: the card does not move.
    for (x, y, h) in [(509.0, 300.0, 48.0), (509.0, 40.0, 258.0), (518.0, 300.0, 90.0), (518.0, 40.0, 258.0), (700.0, 520.0, 132.0), (640.0, 100.0, 258.0)] {
        assert!(report_popup(&script, x, y, 300.0, h).await);
        tx.send(scene_message(segment_scene(2))).await.unwrap();
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        settle().await;
        let (x1, y1, _, _) = Shot::take().bright_box().expect("no card on screen");
        near(x1, x0 as i64, "however the candidate window moves, the panel-input card does not move horizontally");
        near(y1, y0 as i64, "however the candidate window moves, the panel-input card does not move vertically");
    }
}

/// no caret and no output specified: the Placement the Wayland frontend sends in locator mode.
fn placement_unknown() -> FrontendMessage {
    FrontendMessage {
        message: Some(frontend_message::Message::Placement(Placement { caret_known: false, caret: None, output_name: String::new() })),
    }
}

// ---------------------------------------------------------------------------
// X11: there is no window manager in Xvfb. Use xdotool and xwininfo to check the window position, whether it bypasses the window manager, and whether focus changed.
// one 1280x720 screen. The window is 14 px larger than the card on each side (shadow), and its size is fixed at the card's maximum (the animation happens only inside the window),
// so window origin = card origin - 14, window width = 560 + 28.
// ---------------------------------------------------------------------------

fn tool(program: &str, args: &[&str]) -> String {
    let out = Command::new(program).args(args).output().unwrap_or_else(|e| panic!("cannot run {program}: {e}"));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// the helper's window: find it by process id, and wait for it to appear.
async fn x11_window_of(helper: &Helper) -> String {
    let pid = helper.child.id().to_string();
    for _ in 0..50 {
        let found = tool("xdotool", &["search", "--onlyvisible", "--pid", &pid]);
        if let Some(id) = found.split_whitespace().next() {
            return id.to_string();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the helper did not show a visible X11 window");
}

fn x11_geometry(window: &str) -> (i64, i64, i64, i64) {
    let text = tool("xdotool", &["getwindowgeometry", "--shell", window]);
    let get = |key: &str| -> i64 {
        text.lines().find_map(|l| l.strip_prefix(&format!("{key}="))).and_then(|v| v.trim().parse().ok()).unwrap_or_else(|| panic!("no {key}: {text}"))
    };
    (get("X"), get("Y"), get("WIDTH"), get("HEIGHT"))
}

#[tokio::test]
#[ignore = "needs Xvfb: tests/run-in-container.sh overlay"]
async fn x11_window_is_placed_bypasses_the_window_manager_and_keeps_focus() {
    let focus_before = tool("xdotool", &["getwindowfocus"]);
    let helper = Helper::spawn("x11-place").await;
    let _keep = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), card_scene(1)).await;
    let window = x11_window_of(&helper).await;
    let (x, y, w, _h) = x11_geometry(&window);
    assert_eq!((x, y), (400 - LEFT_OF_CARET - SHADOW, 326 - SHADOW), "window origin should be the card origin (394, 326) minus the 14 px shadow margin");
    assert_eq!(w, 560 + 2 * SHADOW, "window width = maximum card width + shadow margins on both sides, does not change with the animation");
    let info = tool("xwininfo", &["-id", &window, "-all"]);
    assert!(info.contains("Override Redirect State: yes"), "window does not bypass the window manager:\n{info}");
    assert_eq!(tool("xdotool", &["getwindowfocus"]), focus_before, "showing the card changed input focus");
}

#[tokio::test]
#[ignore = "needs Xvfb: tests/run-in-container.sh overlay"]
async fn x11_card_flips_and_is_clamped() {
    let helper = Helper::spawn("x11-flip").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 690.0, 2.0, 20.0)), None, card_scene(1)).await;
    let window = x11_window_of(&helper).await;
    let (_x, y, _w, _h) = x11_geometry(&window);
    assert_eq!(y + SHADOW + CARD_MAX_H, 684, "no room below: the card sits against the bottom edge of the window, its bottom edge 6 px above the caret top (690)");

    tx.send(placement_message(1270.0, 300.0, 2.0, 20.0)).await.unwrap();
    tx.send(scene_message(card_scene(2))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    let (x, _y, w, _h) = x11_geometry(&window);
    // card width follows the content, window width is fixed: card right edge = screen right edge - 8, and card left edge = window left edge + 14.
    assert!(x + SHADOW >= 1280 - 8 - 560 && x + SHADOW <= 1280 - 8 - 240, "card was not clamped inside the screen: window x={x} w={w}");
}

/// X11: the toolbar is an always-on-top window that bypasses the window manager and is placed by global coordinates; xdotool really presses, moves and releases: the capsule follows, and after release the position file records the new position;
/// clicking the gear opens the settings window, clicking the close button writes the switch as off.
#[tokio::test]
#[ignore = "needs Xvfb: tests/run-in-container.sh overlay"]
async fn x11_toolbar_drags_and_its_buttons_work_with_a_real_pointer() {
    let cfg = tempfile::tempdir().unwrap();
    let pos = cfg.path().join("pos");
    let helper = Helper::spawn_with_env("x11-toolbar", &[("XDG_CONFIG_HOME", cfg.path().to_str().unwrap()), ("PINSHUO_TOOLBAR_POS", pos.to_str().unwrap())]).await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    match recv(&mut inbound).await {
        helper_message::Message::Hello(h) => assert!(h.features.expect("Hello is missing features").toolbar),
        other => panic!("expected HelperHello, got {other:?}"),
    }
    tx.send(toolbar_message(true)).await.unwrap();
    let window = x11_window_of(&helper).await;
    settle().await;
    let (x, y, w, h) = x11_geometry(&window);
    assert_eq!((x, y, h), (1280 - w - 48, 720 - 52 - 140, 52), "X11 default position: 48 px from the right, 140 px from the bottom, capsule height 52");
    let info = tool("xwininfo", &["-id", &window, "-all"]);
    assert!(info.contains("Override Redirect State: yes"), "toolbar does not bypass the window manager:\n{info}");

    // drag: press the grip on the left, move 200x100 up-left.
    let (gx, gy) = (x + 18, y + 26);
    tool("xdotool", &["mousemove", &gx.to_string(), &gy.to_string(), "mousedown", "1"]);
    for step in 1..=10 {
        tool("xdotool", &["mousemove", &(gx - 20 * step).to_string(), &(gy - 10 * step).to_string()]);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    tool("xdotool", &["mouseup", "1"]);
    settle().await;
    let (nx, ny, _w, _h) = x11_geometry(&window);
    assert_eq!((nx, ny), (x - 200, y - 100), "window should have moved by (-200, -100) after dragging");
    let saved = std::fs::read_to_string(&pos).expect("no position file written after release");
    assert_eq!(saved.split_whitespace().skip(1).collect::<Vec<_>>(), [&(nx).to_string(), &(ny).to_string()], "position file {saved:?}");

    // click the full/half-width and Chinese/English punctuation buttons: each writes its own setting file; click again to switch back (the frontend reads them before the next symbol key).
    let cy = ny + 26;
    let read_setting = |name: &str| std::fs::read_to_string(cfg.path().join("pinshuo").join(name)).map(|t| t.trim().to_owned()).unwrap_or_default();
    tool("xdotool", &["mousemove", &(nx + w - 131).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("symbol-width written as full after clicking the full/half button", || read_setting("symbol-width") == "full").await;
    assert_eq!(read_setting("punctuation"), "", "the full/half button does not change the punctuation setting");
    tool("xdotool", &["mousemove", &(nx + w - 95).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("punctuation written as chinese after clicking the punctuation button", || read_setting("punctuation") == "chinese").await;
    assert_eq!(read_setting("symbol-width"), "full", "the punctuation button does not change the width setting");
    tool("xdotool", &["mousemove", &(nx + w - 131).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("symbol-width written back as half after clicking the full/half button again", || read_setting("symbol-width") == "half").await;

    // click the gear and the close button.
    tool("xdotool", &["mousemove", &(nx + w - 59).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("settings window appears after clicking the gear", || !tool("xdotool", &["search", "--onlyvisible", "--name", SETTINGS_TITLE]).trim().is_empty()).await;
    tool("xdotool", &["mousemove", &(nx + w - 23).to_string(), &cy.to_string(), "click", "1"]);
    wait_until("switch written as off after clicking the close button", || std::fs::read_to_string(cfg.path().join("pinshuo/toolbar")).map(|t| t.trim() == "off").unwrap_or(false)).await;
}

// ---------------------------------------------------------------------------
// the compositor has no layer-shell (weston; GNOME is the same): the helper must honestly report overlay=false and caret_follow=false,
// so the frontend does not hide the system's own UI. It is then still a normal window that can be shown, and a Scene still gets SHOWN.
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "needs a compositor without layer-shell (weston): tests/run-in-container.sh overlay"]
async fn no_overlay_without_layer_shell_and_it_says_so() {
    let helper = Helper::spawn("no-overlay").await;
    let (tx, mut inbound) = helper.open(UI_PROTOCOL_VERSION).await;
    match recv(&mut inbound).await {
        helper_message::Message::Hello(h) => {
            let f = h.features.expect("Hello is missing features");
            assert!(!f.overlay, "the compositor has no layer-shell, so it must not report overlay=true");
            assert!(!f.caret_follow, "the compositor has no layer-shell, so it must not report caret_follow=true");
            assert!(f.animation);
        }
        other => panic!("expected HelperHello, got {other:?}"),
    }
    tx.send(scene_message(card_scene(1))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
}

// ---------------------------------------------------------------------------
// streaming segment input: the window receives the mouse when the candidate card has a segment bar (X11, real pointer), and still passes clicks through without one; neither case changes keyboard focus.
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

/// after `segment_scene` the cell under the caret changed again: it is waiting for a result, and the frontend keeps drawing the previous page of candidates (dimmed, not clickable).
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

/// wait for one helper message, up to `ms` milliseconds; returns None if there is none.
async fn message_within(inbound: &mut Streaming<HelperMessage>, ms: u64) -> Option<helper_message::Message> {
    match tokio::time::timeout(Duration::from_millis(ms), inbound.message()).await {
        Ok(Ok(Some(m))) => m.message,
        _ => None,
    }
}

#[tokio::test]
#[ignore = "needs Xvfb: tests/run-in-container.sh overlay"]
async fn x11_segment_strip_and_rows_can_be_clicked_without_taking_focus() {
    let focus_before = tool("xdotool", &["getwindowfocus"]);
    let helper = Helper::spawn("x11-segment-click").await;
    let (tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), segment_scene(1)).await;
    settle().await;
    // the segment bar is at (20, 8) inside the card, height 30 (font 20), the first block starts at the bar's left edge, block height 24, 3 px margin above and below.
    // the card follows the caret (start): caret (400, 300) height 20, card left edge 6 px left of the caret and top edge 6 px below it, i.e. (394, 326). There is no grim on X11, so these values are used.
    let (cx, cy) = (394_i64, 326_i64);
    tool("xdotool", &["mousemove", &(cx + 20 + 12).to_string(), &(cy + 8 + 15).to_string(), "click", "1"]);
    match message_within(&mut inbound, 3000).await {
        Some(helper_message::Message::SegmentPicked(p)) => assert_eq!((p.scene_seq, p.index), (1, 0), "clicking the first block = segment 0"),
        other => panic!("clicking the segment bar should give SegmentPicked, got {other:?}"),
    }

    // click the second candidate row: rows are 6 px (gap) below the segment bar, 40 px tall with 2 px spacing; in-page index 1, and the snapshot is of this page.
    let row1_y = cy + 8 + 30 + 6 + (40 + 2) + 20;
    tool("xdotool", &["mousemove", &(cx + 100).to_string(), &row1_y.to_string(), "click", "1"]);
    match message_within(&mut inbound, 3000).await {
        Some(helper_message::Message::CandidatePicked(p)) => assert_eq!((p.scene_seq, p.index_in_page, p.snapshot), (1, 1, 1)),
        other => panic!("clicking a candidate row should give CandidatePicked, got {other:?}"),
    }
    assert_eq!(tool("xdotool", &["getwindowfocus"]), focus_before, "picking changed input focus");

    // the cell under the caret changed again and is waiting for a result: the card shows the previous page dimmed, and clicking it should select nothing.
    tx.send(scene_message(waiting_segment_scene(2))).await.unwrap();
    assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
    settle().await;
    tool("xdotool", &["mousemove", &(cx + 100).to_string(), &row1_y.to_string(), "click", "1"]);
    let stale_click = message_within(&mut inbound, 800).await;
    assert!(stale_click.is_none(), "clicking a stale candidate row while waiting for a result must not pick anything, got {stale_click:?}");
}

#[tokio::test]
#[ignore = "needs Xvfb: tests/run-in-container.sh overlay"]
async fn x11_a_plain_card_stays_click_through() {
    let helper = Helper::spawn("x11-plain-click-through").await;
    let (_tx, mut inbound) = show(&helper, Some(placement_message(400.0, 300.0, 2.0, 20.0)), Some(appearance_message(PanelPosition::Unspecified)), typed_card_scene(1, "ni", 3, 1, "")).await;
    settle().await;
    let (cx, cy) = (394_i64, 326_i64);
    tool("xdotool", &["mousemove", &(cx + 100).to_string(), &(cy + 8 + 30 + 6 + 20).to_string(), "click", "1"]);
    assert!(message_within(&mut inbound, 800).await.is_none(), "clicks pass through a card in synchronous composition, so no pick should be received");
}

