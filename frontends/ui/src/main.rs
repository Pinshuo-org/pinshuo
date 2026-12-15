//! 拼说界面辅助进程。
//!
//! 用法:`pinshuo-ui [--listen <套接字路径>] [--list-screens]`
//! - `--list-screens`:列出 Qt 看到的屏幕(序号、输出名、大小),然后退出。序号和输出名可以写进屏幕偏好(见 `settings.rs`)。
//! - 默认监听 `$XDG_RUNTIME_DIR/pinshuo-ui.sock`(Windows:命名管道 `\\.\pipe\pinshuo-ui-<用户名>`)。
//! - 环境变量 `PINSHUO_UI_SNAPSHOT_DIR`:设置后,每个 Scene 应用完把界面渲染成 PNG 存进去;`PINSHUO_UI_SNAPSHOT_MS` 是截图前等多久(默认 650)。
//!
//! Qt 的平台由 Qt 自己的环境变量决定(`QT_QPA_PLATFORM`,测试用 `offscreen`)。

mod bridge;
mod diff;
mod engines;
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
            "--listen" => listen = Some(PathBuf::from(args.next().ok_or("--listen 需要一个路径")?)),
            "--list-screens" => list_screens = true,
            "--version" => {
                println!("pinshuo-ui {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            // Qt 自己的参数(例如 -platform)交给 Qt。
            _ => {}
        }
    }
    if let Some(path) = listen {
        return Ok((path, list_screens));
    }
    if list_screens {
        return Ok((PathBuf::new(), true)); // 列屏幕不监听,不要求运行时目录
    }
    // 设置面板的快照模式只是渲染图片,不能顺手占用真的辅助进程 socket:要求显式给一个临时 socket。
    let args: Vec<String> = std::env::args().skip(1).collect();
    if settings_panel::snapshot_dir_from(&args, std::env::var("PINSHUO_UI_SETTINGS_SNAPSHOT").ok().as_deref()).is_some() {
        return Err("设置快照模式必须同时给 --listen <临时 socket>，否则会占用真实的辅助进程 socket".into());
    }
    default_listen().map(|path| (path, false))
}

#[cfg(unix)]
fn default_listen() -> Result<PathBuf, String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("没有 --listen，也没有 XDG_RUNTIME_DIR")?;
    Ok(PathBuf::from(runtime).join("pinshuo-ui.sock"))
}

/// Windows 上默认监听命名管道 `\\.\pipe\pinshuo-ui-<用户名>`。命名规则与前端一侧一致
/// (`frontends/core/src/ui_client.rs` 的 `windows_default_pipe_name`):两边都不带版本号,改一边要改另一边。
#[cfg(windows)]
fn default_listen() -> Result<PathBuf, String> {
    let user = std::env::var("USERNAME").ok().filter(|u| !u.is_empty()).ok_or("没有 --listen，也没有 USERNAME")?;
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
    // 覆盖层模式要在创建 Qt 应用之前探测(看环境和合成器)。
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
        // 悬浮工具栏和设置面板是各自独立的窗口(各有一个桥对象),与候选卡片、语音面板的覆盖层窗口互不影响。
        // --list-screens 只列屏幕就退出,不需要它们。
        if !list_screens {
            engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/Toolbar.qml"));
            engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/ToolbarGhost.qml"));
            engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/SettingsPanel.qml"));
            // 托盘图标不是窗口,没有可见的窗口时它也让进程留着。关掉托盘(PINSHUO_UI_TRAY=off)就不加载。
            if tray::enabled() {
                engine.as_mut().load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/Tray.qml"));
            }
        }
    }
    if let Some(app) = app.as_mut() {
        app.exec();
    }
}
