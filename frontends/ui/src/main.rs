//! Pinshuo UI helper process.
//!
//! Usage: `pinshuo-ui [--listen <socket path>] [--list-screens]`
//! - `--list-screens`: list the screens Qt sees (index, output name, size), then exit. The index and output name can be written into the screen preference (see `settings.rs`).
//! - Listens on `$XDG_RUNTIME_DIR/pinshuo-ui.sock` by default (Windows: named pipe `\\.\pipe\pinshuo-ui-<username>`).
//! - Environment variable `PINSHUO_UI_SNAPSHOT_DIR`: when set, each Scene renders the UI as a PNG into it after it is applied; `PINSHUO_UI_SNAPSHOT_MS` is how long to wait before taking the snapshot (default 650).
//!
//! The Qt platform is chosen by Qt's own environment variable (`QT_QPA_PLATFORM`; tests use `offscreen`).

mod audio_devices;
mod bridge;
mod deployment_panel;
mod diff;
mod engines;
mod gallery_panel;
mod locator;
mod overview;
mod overlay;
mod profiles;
mod server;
mod settings;
mod settings_panel;
mod sound;
#[cfg(test)]
mod session_tests;
mod theme;
mod theme_store_panel;
mod toolbar;
mod tray;
#[cfg(all(test, unix))]
mod tray_tests;
#[cfg(all(test, unix))]
mod toolbar_tests;
mod verify;
mod view;
mod vocabulary_panel;

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use cxx_qt_lib::{QByteArray, QQmlApplicationEngine, QUrl, QVector};

#[cxx::bridge]
mod ffi {
    unsafe extern "C++" {
        include!("pinshuo-ui/application.h");
        include!("cxx-qt-lib/core/qvector/qvector_QByteArray.h");
        type QVector_QByteArray = cxx_qt_lib::QVector<cxx_qt_lib::QByteArray>;
        type QGuiApplication = cxx_qt_lib::QGuiApplication;

        fn new_application(args: &QVector_QByteArray) -> UniquePtr<QGuiApplication>;
    }
}

fn parse_listen() -> Result<(PathBuf, bool), String> {
    let mut args = std::env::args().skip(1);
    let mut listen = None;
    let mut list_screens = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => listen = Some(PathBuf::from(args.next().ok_or("--listen needs a path")?)),
            "--list-screens" => list_screens = true,
            "--version" => {
                println!("pinshuo-ui {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            // Qt's own arguments (e.g. -platform) are passed through to Qt.
            _ => {}
        }
    }
    if let Some(path) = listen {
        return Ok((path, list_screens));
    }
    if list_screens {
        return Ok((PathBuf::new(), true)); // list-screens does not listen and does not need a runtime dir
    }
    // Settings panel snapshot mode only renders an image and must not take the real helper socket: require an explicit temporary socket.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if settings_panel::snapshot_dir_from(&args, std::env::var("PINSHUO_UI_SETTINGS_SNAPSHOT").ok().as_deref()).is_some() {
        return Err("settings snapshot mode requires --listen <temporary socket> too, otherwise it would take the real helper socket".into());
    }
    default_listen().map(|path| (path, false))
}

#[cfg(unix)]
fn default_listen() -> Result<PathBuf, String> {
    // Matches `unix_ui_config` in frontends/core/src/ui_client.rs: macOS has no XDG_RUNTIME_DIR and uses its per-user TMPDIR.
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .or_else(|| std::env::var_os("TMPDIR").filter(|_| cfg!(target_os = "macos")))
        .ok_or("neither --listen nor XDG_RUNTIME_DIR is set")?;
    Ok(PathBuf::from(runtime).join("pinshuo-ui.sock"))
}

/// On Windows the default is the named pipe `\\.\pipe\pinshuo-ui-<username>`. The naming rule matches the frontend side
/// (`windows_default_pipe_name` in `frontends/core/src/ui_client.rs`): neither side carries a version number; changing one means changing the other.
#[cfg(windows)]
fn default_listen() -> Result<PathBuf, String> {
    let user = std::env::var("USERNAME").ok().filter(|u| !u.is_empty()).ok_or("neither --listen nor USERNAME is set")?;
    let clean: String = user.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' }).collect();
    Ok(PathBuf::from(format!(r"\\.\pipe\pinshuo-ui-{clean}")))
}

fn main() {
    let (listen, list_screens) = match parse_listen() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pinshuo-ui: {e}");
            std::process::exit(2);
        }
    };
    let snapshot_dir = std::env::var_os("PINSHUO_UI_SNAPSHOT_DIR").map(PathBuf::from);
    let snapshot_delay_ms = std::env::var("PINSHUO_UI_SNAPSHOT_MS").ok().and_then(|v| v.trim().parse::<i32>().ok()).filter(|v| (0..=10_000).contains(v)).unwrap_or(650);
    // Overlay mode must be probed before creating the Qt application (looks at the environment and the compositor).
    let overlay = overlay::prepare();
    eprintln!("pinshuo-ui: 覆盖层模式 {overlay:?}");
    let _ = bridge::CONFIG.set(bridge::Config { listen, list_screens, snapshot_dir, snapshot_delay_ms, overlay });

    let mut args = QVector::<QByteArray>::default();
    for arg in std::env::args_os() {
        #[cfg(unix)]
        args.append(QByteArray::from(arg.as_bytes()));
        #[cfg(not(unix))]
        args.append(QByteArray::from(arg.to_string_lossy().as_bytes()));
    }
    let mut app = ffi::new_application(&args);
    let mut engine = QQmlApplicationEngine::new();
    if let Some(mut engine) = engine.as_mut() {
        engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/main.qml"));
        // The floating toolbar and the settings panel are separate windows (each has its own bridge object) and do not affect the overlay windows of the candidate card and voice panel.
        // --list-screens only lists screens and exits, so it does not need them.
        if !list_screens {
            engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/Toolbar.qml"));
            engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/ToolbarGhost.qml"));
            engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/SettingsPanel.qml"));
            // The tray icon is not a window; it also keeps the process alive when no window is visible. Turning the tray off (PINSHUO_UI_TRAY=off) skips loading it.
            if tray::enabled() {
                engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/Tray.qml"));
            }
        }
    }
    if let Some(app) = app.as_mut() {
        app.exec();
    }
}
