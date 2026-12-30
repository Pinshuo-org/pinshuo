//! System tray icon: shows the running state of each part of Pinshuo (frontend, Gateway, pinyin and voice capabilities, each backend). The UI is in `qml/Tray.qml`.
//!
//! Data flow: the frontend gets the state from the Gateway's `WatchStatus` stream and arranges it into a `ServiceOverview`, which it sends to the helper process (protocol in `protocol/ui/ui.proto`).
//! Here it is recorded and the tray content is computed (`overview.rs`), then handed to QML. The helper process does not connect to the Gateway.
//!
//! External interface (callable from any thread):
//! - `frontend_connected(session)`: records a new session.
//! - `apply(session, overview)`: records the session's latest state; prefers the most recent session that has reported its state.
//! - `frontend_gone(session)`: drops the state of a session that has left.
//!
//! The environment variable `PINSHUO_UI_TRAY=off` (or `0`, `false`) turns the tray off: it does not report the `tray` capability and does not draw the icon.
//! With no system tray on the desktop (no StatusNotifierWatcher), Qt draws nothing, and input is not affected.
//!
//! Right-clicking the icon opens or closes Pinshuo's own status panel (`qml/StatusPanel.qml`; its content is in the cross-platform reusable `qml/StatusPanelView.qml`).
//! A left click does nothing, and the tray has no native menu (Plasma calls ContextMenu on a right-click for icons without a menu). Window placement is in `overlay.rs`:
//! On Wayland the tray does not report the icon position. On KDE the KWin script gets the mouse position at the moment of the right-click, and the panel is placed beside it (above it when the icon is in the lower half of the screen).
//! If that cannot be obtained (not KDE, no KWin), under layer-shell it sticks to the bottom-right corner of the output, under X11 to the bottom-right corner of the usable area, and in other environments the window system decides, so it can always be opened.
//!
//! The icons are four PNGs compiled into the program (`art/tray-<level>.png`, generated with Codex; origin in `art/README.md`): Pinshuo's orange bubble, with a status badge in the lower-right corner:
//! a check (normal), exclamation mark (degraded), cross (unavailable) or question mark (unknown), in colors matching the state colors in the panel, so they are not told apart by color alone.
//! They are written to the runtime directory at startup and handed to Qt, so no icon theme or SVG plugin is needed.

use core::pin::Pin;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use cxx_qt::{CxxQtThread, Threading};
use cxx_qt_lib::{QString, QUrl};
use pinshuo_proto::ui::ServiceOverview;

use crate::overview::{self, Level, Model, Presence};

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        /// Singleton: Tray.qml reads its properties.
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

        /// Called once after the QML root object is created: writes the icon file and fetches the latest state.
        #[qinvokable]
        fn start(self: Pin<&mut TrayBridge>);

        /// The "open settings" item in the status panel.
        #[qinvokable]
        #[cxx_name = "openSettings"]
        fn open_settings(self: Pin<&mut TrayBridge>);

        /// Called once after the status panel window is created in QML: configures it for the platform (layer-shell layer and keyboard interaction, etc.).
        #[qinvokable]
        #[cxx_name = "attachPanel"]
        fn attach_panel(self: &TrayBridge);

        /// Called before the status panel is shown: places it by the tray icon's global coordinates (width and height passed as 0 when the icon position is unknown).
        #[qinvokable]
        #[cxx_name = "placePanel"]
        fn place_panel(self: &TrayBridge, x: i32, y: i32, width: i32, height: i32);

        /// For tests: writes the tray's current state (JSON) to `tray-state.json` in the snapshot directory. Does nothing if no snapshot directory is set.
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
// The helper process starts listening first, then loads QML. It records each session's latest state so the tray can show it once it is loaded.
static FRONTENDS: Mutex<BTreeMap<u64, Option<ServiceOverview>>> = Mutex::new(BTreeMap::new());

/// Whether the tray is on (environment variable `PINSHUO_UI_TRAY`).
pub fn enabled() -> bool {
    // The macOS frontend sends no service overview yet, so a menu bar icon would only say "unknown": off there unless asked for.
    let value = std::env::var("PINSHUO_UI_TRAY").ok().or_else(|| cfg!(target_os = "macos").then(|| "off".to_string()));
    enabled_from(value.as_deref())
}

fn enabled_from(value: Option<&str>) -> bool {
    !matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("off" | "0" | "false" | "no"))
}

/// Test switch `PINSHUO_UI_TRAY_PANEL=open` (only effective in snapshot mode).
fn panel_on_start_from(value: Option<&str>) -> bool {
    matches!(value.map(|v| v.trim().to_ascii_lowercase()).as_deref(), Some("open"))
}

/// Upper limit for waiting for KWin to report the mouse position. On timeout it sticks to the bottom-right corner and the panel still opens.
const CURSOR_WAIT: std::time::Duration = std::time::Duration::from_millis(400);
/// Side length of the imagined icon when the mouse position is used as the icon position (the panel keeps a gap from it).
const CURSOR_ANCHOR: i32 = 40;

/// The panel's anchor (the tray icon's global rectangle). The tray's reported position is used if it reported one; if it did not (on Wayland StatusNotifier does not report),
/// the user has just clicked the icon, so the pointer is on it: ask `cursor`, and if there is a position, make a small rectangle centered on it as the anchor. If neither, return an empty rectangle (sticks to the bottom-right corner).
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
    /// Writes the tray content into the properties.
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
                // For tests: in snapshot mode the panel can be open from the start (the offscreen platform has no tray, so the icon cannot be clicked).
                self.as_mut().set_panel_on_start(panel_on_start_from(std::env::var("PINSHUO_UI_TRAY_PANEL").ok().as_deref()));
            }
        }
        let dir = icons_dir();
        if let Err(e) = write_icons(&dir) {
            eprintln!("pinshuo-ui: cannot write the tray icon: {e}");
        } else {
            let url = QUrl::from_local_file(&QString::from(dir.to_string_lossy().as_ref()));
            self.as_mut().set_icon_directory(url.to_qstring());
        }
        // Set the handle first, then take the most recent one: a state arriving between these two steps is either already recorded (filled in here) or visible through the handle (queued by itself); applying twice is harmless.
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
        // On Windows the position the tray reports is unreliable (when the icon is in the overflow menu it reports the arrow's position, measured on a real desktop),
        // but at the moment of a right-click the pointer is on the icon, so always use the pointer position. Other platforms use the tray-reported position.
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
// Icon
// ---------------------------------------------------------------------------

const LEVELS: [Level; 4] = [Level::Unknown, Level::Ok, Level::Warn, Level::Down];

/// Where the icon files go: `pinshuo-ui-tray/` in the runtime directory (only the current user can enter it); if there is no runtime directory, a temp directory is used.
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
        // Write a temp file first and then rename it, so Qt always reads a complete image.
        let target = icon_file(dir, level);
        let temp = target.with_extension("png.tmp");
        std::fs::write(&temp, icon_bytes(level))?;
        std::fs::rename(&temp, &target)?;
    }
    Ok(())
}

/// Tray icons for the four levels: 64-pixel square RGBA PNGs with a transparent background.
fn icon_bytes(level: Level) -> &'static [u8] {
    match level {
        Level::Ok => include_bytes!("../art/tray-ok.png"),
        Level::Warn => include_bytes!("../art/tray-warn.png"),
        Level::Down => include_bytes!("../art/tray-down.png"),
        Level::Unknown => include_bytes!("../art/tray-unknown.png"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Side length of the tray icon in pixels. StatusNotifier hosts scale it to their own size.
    const ICON_SIZE: u32 = 64;

    fn decode(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().expect("expected a valid PNG");
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).expect("expected to decode one frame");
        assert_eq!(info.color_type, png::ColorType::Rgba);
        buf.truncate(info.buffer_size());
        (info.width, info.height, buf)
    }

    fn pixel(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * width + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }

    /// Colors of the status badge (matching levelColors in `qml/StatusPanelView.qml`).
    fn level_rgb(level: Level) -> [u8; 3] {
        match level {
            Level::Ok => [0x3f, 0xb9, 0x50],
            Level::Warn => [0xe3, 0xb3, 0x41],
            Level::Down => [0xf8, 0x51, 0x49],
            Level::Unknown => [0x8b, 0x94, 0x9e],
        }
    }

    /// Number of opaque pixels in the lower-right quarter whose color is close to `rgb`: the badge's background is there.
    fn badge_pixels(buf: &[u8], width: u32, height: u32, rgb: [u8; 3]) -> usize {
        let mut n = 0;
        for y in height / 2..height {
            for x in width / 2..width {
                let p = pixel(buf, width, x, y);
                let dist: i32 = (0..3).map(|i| (p[i] as i32 - rgb[i] as i32).pow(2)).sum();
                if p[3] == 255 && dist < 40 * 40 {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn icons_are_transparent_at_the_corners_and_carry_a_badge_in_the_level_color() {
        let decoded: Vec<_> = LEVELS.iter().map(|level| (*level, decode(icon_bytes(*level)))).collect();
        for (level, (w, h, buf)) in &decoded {
            assert_eq!((*w, *h), (ICON_SIZE, ICON_SIZE), "{level:?}");
            for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
                assert_eq!(pixel(buf, *w, x, y)[3], 0, "{level:?}: corner should be transparent");
            }
            // The icon must not be empty: there must be enough opaque pixels.
            let opaque = buf.chunks(4).filter(|p| p[3] == 255).count();
            assert!(opaque > (w * h) as usize / 3, "{level:?}: the icon body should cover most of the image");
            // The badge's background in the lower-right corner is this level's state color, and far more of it than of other levels' state colors.
            let own = badge_pixels(buf, *w, *h, level_rgb(*level));
            assert!(own >= 80, "{level:?}: the lower-right corner should have this level's state-colored badge; only {own} pixels counted");
            for other in LEVELS.into_iter().filter(|o| o != level) {
                let theirs = badge_pixels(buf, *w, *h, level_rgb(other));
                assert!(own > theirs * 3, "{level:?}: state color should outnumber {other:?} ({own} vs {theirs})");
            }
        }
        // The four images must differ from each other: levels cannot be told apart by color alone.
        for i in 0..decoded.len() {
            for j in i + 1..decoded.len() {
                assert_ne!(decoded[i].1 .2, decoded[j].1 .2, "{:?} and {:?} have the same icon", decoded[i].0, decoded[j].0);
            }
        }
    }

    #[test]
    fn icons_are_written_complete_and_only_for_the_current_user() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("pinshuo-ui-tray");
        write_icons(&target).unwrap();
        for level in LEVELS {
            let bytes = std::fs::read(icon_file(&target, level)).unwrap();
            assert_eq!(decode(&bytes).0, ICON_SIZE);
            assert_eq!(bytes, icon_bytes(level), "the file written is the image compiled into the program");
        }
        assert!(std::fs::read_dir(&target).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")), "no temp files left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn the_panel_goes_next_to_the_icon_when_the_tray_reports_it_and_next_to_the_pointer_when_it_does_not() {
        // The tray reported a position: use it, do not ask the pointer.
        assert_eq!(panel_anchor((100, 1040, 24, 24), || panic!("should not ask the pointer")), (100, 1040, 24, 24));
        // Not reported (width and height 0): build an anchor centered on the pointer position.
        assert_eq!(panel_anchor((0, 0, 0, 0), || Some((1900, 1060))), (1880, 1040, CURSOR_ANCHOR, CURSOR_ANCHOR));
        // Pointer also unavailable: return the empty rectangle as is, which falls back to the old bottom-right behavior.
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
