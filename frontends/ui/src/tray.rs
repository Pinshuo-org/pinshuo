//! 系统托盘图标:显示拼说各部分的运行状态(前端、Gateway、拼音和语音能力、每个后端)。界面在 `qml/Tray.qml`。
//!
//! 数据流:前端从 Gateway 的 `WatchStatus` 流取得状态,整理成 `ServiceOverview` 发给辅助进程(协议见 `protocol/ui/ui.proto`),
//! 这里记下它、算出托盘内容(`overview.rs`),再交给 QML。辅助进程不连 Gateway。
//!
//! 对外接口(都可从任意线程调用):
//! - `frontend_connected(session)`:记录新会话。
//! - `apply(session, overview)`:记录会话最新的状态,优先显示已报告状态的最近会话。
//! - `frontend_gone(session)`:丢弃离开会话的状态。
//!
//! 环境变量 `PINSHUO_UI_TRAY=off`(或 `0`、`false`)关闭托盘:不报告 `tray` 能力,也不画图标。
//! 桌面没有系统托盘(没有 StatusNotifierWatcher)时 Qt 什么也不画,不影响输入。
//!
//! 右键点图标打开或关闭拼说自己画的状态面板(`qml/StatusPanel.qml`,内容在可跨平台复用的 `qml/StatusPanelView.qml`);
//! 左键没有效果,托盘没有原生菜单(Plasma 对没有菜单的图标在右键时调用 ContextMenu)。窗口的摆放见 `overlay.rs`:
//! 托盘在 Wayland 上不报告图标位置:KDE 下用 KWin 脚本取右键那一刻的鼠标位置,面板摆在它旁边(图标在下半屏就在上方);
//! 取不到(不是 KDE、没有 KWin)时 layer-shell 下贴输出右下角,X11 贴可用区右下角,其他环境交给窗口系统,总能打开。
//!
//! 图标是运行时画的纯色圆(绿、黄、红、灰四种),写在运行目录里交给 Qt:不需要图标主题,也不需要 SVG 插件。

use core::pin::Pin;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use cxx_qt::{CxxQtThread, Threading};
use cxx_qt_lib::{QString, QUrl};
use pinshuo_proto::ui::ServiceOverview;

use crate::overview::{self, Level, Model, Presence};

/// 托盘图标的边长(像素)。StatusNotifier 的宿主会按自己的大小缩放。
const ICON_SIZE: u32 = 64;

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        /// 单例:Tray.qml 读它的属性。
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        #[qproperty(bool, enabled)]
        #[qproperty(QString, level)]
        #[qproperty(QString, tooltip)]
        #[qproperty(QString, rows)]
        #[qproperty(i32, mode)]
        #[qproperty(bool, panel_on_start, cxx_name = "panelOnStart")]
        #[qproperty(i32, settings_requests, cxx_name = "settingsRequests")]
        #[qproperty(QString, icon_directory, cxx_name = "iconDirectory")]
        #[qproperty(QString, snapshot_dir, cxx_name = "snapshotDir")]
        #[qproperty(i32, snapshot_delay, cxx_name = "snapshotDelay")]
        type TrayBridge = super::TrayBridgeRust;

        /// QML 根对象创建完成后调用一次:写图标文件,取最近一次的状态。
        #[qinvokable]
        fn start(self: Pin<&mut TrayBridge>);

        /// 状态面板里的"打开设置…"。
        #[qinvokable]
        #[cxx_name = "openSettings"]
        fn open_settings(self: Pin<&mut TrayBridge>);

        /// 状态面板的窗口在 QML 里创建完后调用一次:按平台配置它(layer-shell 的层和键盘交互等)。
        #[qinvokable]
        #[cxx_name = "attachPanel"]
        fn attach_panel(self: &TrayBridge);

        /// 状态面板显示前调用:按托盘图标的全局坐标摆放(图标位置未知时宽、高传 0)。
        #[qinvokable]
        #[cxx_name = "placePanel"]
        fn place_panel(self: &TrayBridge, x: i32, y: i32, width: i32, height: i32);

        /// 测试用:把托盘此刻的状态(JSON)写进快照目录的 `tray-state.json`。没设快照目录时什么也不做。
        #[qinvokable]
        #[cxx_name = "writeState"]
        fn write_state(self: &TrayBridge, json: &QString);
    }

    impl cxx_qt::Threading for TrayBridge {}
}

pub struct TrayBridgeRust {
    enabled: bool,
    mode: i32,
    panel_on_start: bool,
    settings_requests: i32,
    level: QString,
    tooltip: QString,
    rows: QString,
    icon_directory: QString,
    snapshot_dir: QString,
    snapshot_delay: i32,
}

impl Default for TrayBridgeRust {
    fn default() -> Self {
        Self {
            enabled: enabled(),
            mode: crate::bridge::CONFIG.get().map_or(0, |c| c.overlay as i32),
            panel_on_start: false,
            settings_requests: 0,
            level: QString::from(Level::Unknown.name()),
            tooltip: QString::default(),
            rows: QString::from("[]"),
            icon_directory: QString::default(),
            snapshot_dir: QString::default(),
            snapshot_delay: 650,
        }
    }
}

static HANDLE: OnceLock<Mutex<CxxQtThread<qobject::TrayBridge>>> = OnceLock::new();
// 辅助进程先开始监听,再加载 QML。记录每条会话的最新状态,托盘加载后就能显示。
static FRONTENDS: Mutex<BTreeMap<u64, Option<ServiceOverview>>> = Mutex::new(BTreeMap::new());

/// 托盘是否开着(环境变量 `PINSHUO_UI_TRAY`)。
pub fn enabled() -> bool {
    enabled_from(std::env::var("PINSHUO_UI_TRAY").ok().as_deref())
}

fn enabled_from(value: Option<&str>) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("off" | "0" | "false" | "no"))
}

/// 测试开关 `PINSHUO_UI_TRAY_PANEL=open`(只在快照模式下生效)。
fn panel_on_start_from(value: Option<&str>) -> bool {
    matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("open"))
}

/// 等 KWin 报告鼠标位置的上限。超时就贴右下角,面板照样打开。
const CURSOR_WAIT: std::time::Duration = std::time::Duration::from_millis(400);
/// 用鼠标位置当图标位置时,假想的图标边长(面板离它再留一段间距)。
const CURSOR_ANCHOR: i32 = 40;

/// 面板的锚点(托盘图标的全局矩形)。托盘报告了位置就用它;没报告(Wayland 上 StatusNotifier 不报告)时,
/// 用户刚点过图标,指针就在图标上:问 `cursor`,有位置就以它为中心造一个小矩形当锚点。都没有,返回空矩形(贴右下角)。
fn panel_anchor(reported: (i32, i32, i32, i32), cursor: impl FnOnce() -> Option<(i32, i32)>) -> (i32, i32, i32, i32) {
    if reported.2 > 0 && reported.3 > 0 {
        return reported;
    }
    match cursor() {
        Some((cx, cy)) => (cx - CURSOR_ANCHOR / 2, cy - CURSOR_ANCHOR / 2, CURSOR_ANCHOR, CURSOR_ANCHOR),
        None => reported,
    }
}

pub fn frontend_connected(session: u64) {
    update_frontends(|frontends| { frontends.insert(session, None); });
}

pub fn apply(session: u64, overview: ServiceOverview) {
    update_frontends(|frontends| { frontends.insert(session, Some(overview)); });
}

pub fn frontend_gone(session: u64) {
    update_frontends(|frontends| { frontends.remove(&session); });
}

fn presence(frontends: &BTreeMap<u64, Option<ServiceOverview>>) -> Presence {
    if frontends.is_empty() {
        Presence::NoFrontend
    } else {
        let latest = frontends.values().rev().find_map(Option::as_ref);
        Presence::Frontend(latest.cloned().unwrap_or_default())
    }
}

fn update_frontends(update: impl FnOnce(&mut BTreeMap<u64, Option<ServiceOverview>>)) {
    let mut frontends = FRONTENDS.lock().unwrap();
    update(&mut frontends);
    let Some(handle) = HANDLE.get() else { return };
    let model = overview::build(&presence(&frontends));
    let _ = handle.lock().unwrap().queue(move |mut obj| obj.as_mut().publish(&model));
}

impl qobject::TrayBridge {
    /// 把托盘内容写进属性。
    fn publish(mut self: Pin<&mut Self>, model: &Model) {
        let rows = serde_json::to_string(&model.rows).unwrap_or_else(|_| "[]".to_string());
        self.as_mut().set_level(QString::from(model.level.name()));
        self.as_mut().set_tooltip(QString::from(model.tooltip.as_str()));
        self.as_mut().set_rows(QString::from(rows.as_str()));
    }

    pub fn start(mut self: Pin<&mut Self>) {
        let _ = HANDLE.set(Mutex::new(self.qt_thread()));
        if let Some(config) = crate::bridge::CONFIG.get() {
            if let Some(dir) = &config.snapshot_dir {
                self.as_mut().set_snapshot_dir(QString::from(dir.to_string_lossy().as_ref()));
                self.as_mut().set_snapshot_delay(config.snapshot_delay_ms);
                // 测试用:快照模式下可以让面板一启动就开着(离屏平台没有托盘,点不了图标)。
                self.as_mut().set_panel_on_start(panel_on_start_from(std::env::var("PINSHUO_UI_TRAY_PANEL").ok().as_deref()));
            }
        }
        let dir = icons_dir();
        if let Err(e) = write_icons(&dir) {
            eprintln!("pinshuo-ui: 写不出托盘图标: {e}");
        } else {
            let url = QUrl::from_local_file(&QString::from(dir.to_string_lossy().as_ref()));
            self.as_mut().set_icon_directory(url.to_qstring());
        }
        // 先设句柄、再取最近一条:这之间到达的状态要么已被记下(这里补上),要么看得到句柄(自己排队),重复应用无害。
        let model = overview::build(&presence(&FRONTENDS.lock().unwrap()));
        self.as_mut().publish(&model);
    }

    pub fn open_settings(mut self: Pin<&mut Self>) {
        let n = *self.settings_requests() + 1;
        self.as_mut().set_settings_requests(n);
        crate::settings_panel::request_open(String::new());
    }

    pub fn attach_panel(&self) {
        crate::overlay::popup_attach(crate::overlay::STATUS_PANEL);
    }

    pub fn place_panel(&self, x: i32, y: i32, width: i32, height: i32) {
        // Windows 上托盘报告的位置不可靠(图标在溢出菜单里时是那个箭头的位置,在真实桌面上测出来),
        // 而右键的那一刻指针就在图标上:总是用指针位置。其他平台托盘报告了位置就用它。
        let reported = if cfg!(windows) { (0, 0, 0, 0) } else { (x, y, width, height) };
        let anchor = panel_anchor(reported, || {
            if cfg!(windows) {
                Some(crate::overlay::cursor_pos())
            } else {
                crate::locator::cursor_now(CURSOR_WAIT).map(|c| (c.x.round() as i32, c.y.round() as i32))
            }
        });
        crate::overlay::popup_place(crate::overlay::STATUS_PANEL, anchor);
    }

    pub fn write_state(&self, json: &QString) {
        let dir = self.snapshot_dir().to_string();
        if dir.is_empty() {
            return;
        }
        let _ = std::fs::write(Path::new(&dir).join("tray-state.json"), json.to_string());
    }
}

// ---------------------------------------------------------------------------
// 图标
// ---------------------------------------------------------------------------

const LEVELS: [Level; 4] = [Level::Unknown, Level::Ok, Level::Warn, Level::Down];

fn level_rgb(level: Level) -> [u8; 3] {
    match level {
        Level::Ok => [0x3f, 0xb9, 0x50],
        Level::Warn => [0xe3, 0xb3, 0x41],
        Level::Down => [0xf8, 0x51, 0x49],
        Level::Unknown => [0x8b, 0x94, 0x9e],
    }
}

/// 图标文件放哪:运行目录里的 `pinshuo-ui-tray/`(只有当前用户能进),没有运行目录时用临时目录。
fn icons_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("pinshuo-ui-tray")
}

fn icon_file(dir: &Path, level: Level) -> PathBuf {
    dir.join(format!("{}.png", level.name()))
}

fn write_icons(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    for level in LEVELS {
        // 先写临时文件再改名:Qt 读到的永远是完整的图。
        let target = icon_file(dir, level);
        let temp = target.with_extension("png.tmp");
        std::fs::write(&temp, render_icon(level, ICON_SIZE))?;
        std::fs::rename(&temp, &target)?;
    }
    Ok(())
}

/// 画一个带抗锯齿的圆:状态色的圆盘,中间一个浅色的点(与别的纯色圆点图标区分开)。返回 PNG 字节。
pub fn render_icon(level: Level, size: u32) -> Vec<u8> {
    let [r, g, b] = level_rgb(level);
    let n = size as f32;
    let (cx, cy) = (n / 2.0, n / 2.0);
    let (outer, inner) = (n * 0.46, n * 0.15);
    const SAMPLES: u32 = 4;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (mut disc, mut dot) = (0u32, 0u32);
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                    if d <= outer {
                        disc += 1;
                        if d <= inner {
                            dot += 1;
                        }
                    }
                }
            }
            let total = (SAMPLES * SAMPLES) as f32;
            let alpha = (disc as f32 / total * 255.0).round() as u8;
            // 点的比例按圆盘内的采样算,边缘的颜色才不会发灰。
            let mix = if disc == 0 { 0.0 } else { dot as f32 / disc as f32 * 0.8 };
            let blend = |c: u8| (c as f32 * (1.0 - mix) + 255.0 * mix).round() as u8;
            rgba.extend_from_slice(&[blend(r), blend(g), blend(b), alpha]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, size, size);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG 头写进内存不会失败");
        writer.write_image_data(&rgba).expect("PNG 数据写进内存不会失败");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().expect("应是合法的 PNG");
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).expect("应能解出一帧");
        assert_eq!(info.color_type, png::ColorType::Rgba);
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    fn pixel(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }

    #[test]
    fn icons_are_round_transparent_at_the_corners_and_colored_by_level() {
        let mut edge_colors = Vec::new();
        for level in LEVELS {
            let (w, h, buf) = decode(&render_icon(level, 64));
            assert_eq!((w, h), (64, 64));
            assert_eq!(pixel(&buf, w, 0, 0)[3], 0, "{level:?}:角落应当透明");
            assert_eq!(pixel(&buf, w, 63, 63)[3], 0);
            // 圆盘靠边但在圆内的一点:不透明,颜色就是状态色。
            let on_disc = pixel(&buf, w, 32, 6);
            assert_eq!(on_disc[3], 255, "{level:?}:圆盘应当不透明");
            assert_eq!(&on_disc[..3], &level_rgb(level), "{level:?}");
            // 中心是浅色的点。
            let center = pixel(&buf, w, 32, 32);
            assert!(center[0] > on_disc[0] || center[1] > on_disc[1] || center[2] > on_disc[2], "{level:?}:中心应比圆盘浅");
            edge_colors.push(on_disc);
        }
        edge_colors.sort();
        edge_colors.dedup();
        assert_eq!(edge_colors.len(), 4, "四种级别的颜色必须互不相同");
    }

    #[test]
    fn icons_are_written_complete_and_only_for_the_current_user() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("pinshuo-ui-tray");
        write_icons(&target).unwrap();
        for level in LEVELS {
            let bytes = std::fs::read(icon_file(&target, level)).unwrap();
            assert_eq!(decode(&bytes).0, ICON_SIZE);
        }
        assert!(std::fs::read_dir(&target).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")), "不留临时文件");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn the_panel_goes_next_to_the_icon_when_the_tray_reports_it_and_next_to_the_pointer_when_it_does_not() {
        // 托盘报了位置:照用,不去问指针。
        assert_eq!(panel_anchor((100, 1040, 24, 24), || panic!("不该问指针")), (100, 1040, 24, 24));
        // 没报(宽高为 0):用指针位置造一个以它为中心的锚点。
        assert_eq!(panel_anchor((0, 0, 0, 0), || Some((1900, 1060))), (1880, 1040, CURSOR_ANCHOR, CURSOR_ANCHOR));
        // 指针也问不到:原样返回空矩形,落到贴右下角的老行为。
        assert_eq!(panel_anchor((0, 0, 0, 0), || None), (0, 0, 0, 0));
    }

    #[test]
    fn the_panel_test_switch_only_means_open() {
        assert!(panel_on_start_from(Some(" Open ")));
        assert!(!panel_on_start_from(None));
        assert!(!panel_on_start_from(Some("1")));
    }

    #[test]
    fn the_tray_switch_reads_the_environment_value() {
        assert!(enabled_from(None));
        assert!(enabled_from(Some("on")));
        assert!(enabled_from(Some("")));
        for off in ["off", "OFF", " 0 ", "false", "no"] {
            assert!(!enabled_from(Some(off)), "{off}");
        }
    }
}
