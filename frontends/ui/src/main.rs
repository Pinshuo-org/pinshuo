//! 拼说界面辅助进程。
//!
//! 用法:`pinshuo-ui [--listen <套接字路径>] [--list-screens]`
//! - `--list-screens`:列出 Qt 看到的屏幕(序号、输出名、大小),然后退出。序号和输出名可以写进屏幕偏好(见 `settings.rs`)。
//! - 默认监听 `$XDG_RUNTIME_DIR/pinshuo-ui.sock`。
//! - 环境变量 `PINSHUO_UI_SNAPSHOT_DIR`:设置后,每个 Scene 应用完把界面渲染成 PNG 存进去;`PINSHUO_UI_SNAPSHOT_MS` 是截图前等多久(默认 650)。
//!
//! Qt 的平台由 Qt 自己的环境变量决定(`QT_QPA_PLATFORM`,测试用 `offscreen`)。

mod bridge;
mod diff;
mod engines;
mod locator;
mod overlay;
mod server;
mod settings;
mod sound;
#[cfg(test)]
mod session_tests;
mod theme;
mod verify;
mod view;

use std::path::PathBuf;

use cxx_qt_lib::{QGuiApplication, QQmlApplicationEngine, QUrl};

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
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("没有 --listen,也没有 XDG_RUNTIME_DIR")?;
    Ok((PathBuf::from(runtime).join("pinshuo-ui.sock"), false))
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
    // 覆盖层模式要在创建 QGuiApplication 之前探测(看环境和合成器)。
    let overlay = overlay::prepare();
    eprintln!("pinshuo-ui: 覆盖层模式 {overlay:?}");
    let _ = bridge::CONFIG.set(bridge::Config { listen, list_screens, snapshot_dir, snapshot_delay_ms, overlay });

    let mut app = QGuiApplication::new();
    let mut engine = QQmlApplicationEngine::new();
    if let Some(engine) = engine.as_mut() {
        engine.load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/main.qml"));
    }
    if let Some(app) = app.as_mut() {
        app.exec();
    }
}
