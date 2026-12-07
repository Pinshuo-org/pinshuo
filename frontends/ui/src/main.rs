//! 拼说界面辅助进程。
//!
//! 用法:`pinshuo-ui [--listen <套接字路径>]`
//! - 默认监听 `$XDG_RUNTIME_DIR/pinshuo-ui.sock`。
//! - 环境变量 `PINSHUO_UI_SNAPSHOT_DIR`:设置后,每个 Scene 应用完把界面渲染成 PNG 存进去。
//!
//! Qt 的平台由 Qt 自己的环境变量决定(`QT_QPA_PLATFORM`,测试用 `offscreen`)。

mod bridge;
mod overlay;
mod server;
#[cfg(test)]
mod session_tests;
mod view;

use std::path::PathBuf;

use cxx_qt_lib::{QGuiApplication, QQmlApplicationEngine, QUrl};

fn parse_listen() -> Result<PathBuf, String> {
    let mut args = std::env::args().skip(1);
    let mut listen = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--listen" => listen = Some(PathBuf::from(args.next().ok_or("--listen 需要一个路径")?)),
            "--version" => {
                println!("pinshuo-ui {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            // Qt 自己的参数(例如 -platform)交给 Qt。
            _ => {}
        }
    }
    if let Some(path) = listen {
        return Ok(path);
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("没有 --listen,也没有 XDG_RUNTIME_DIR")?;
    Ok(PathBuf::from(runtime).join("pinshuo-ui.sock"))
}

fn main() {
    let listen = match parse_listen() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("pinshuo-ui: {e}");
            std::process::exit(2);
        }
    };
    let snapshot_dir = std::env::var_os("PINSHUO_UI_SNAPSHOT_DIR").map(PathBuf::from);
    // 覆盖层模式要在创建 QGuiApplication 之前探测(看环境和合成器)。
    let overlay = overlay::prepare();
    eprintln!("pinshuo-ui: 覆盖层模式 {overlay:?}");
    let _ = bridge::CONFIG.set(bridge::Config { listen, snapshot_dir, overlay });

    let mut app = QGuiApplication::new();
    let mut engine = QQmlApplicationEngine::new();
    if let Some(engine) = engine.as_mut() {
        engine.load(&QUrl::from("qrc:/qt/qml/pinshuo/ui/qml/main.qml"));
    }
    if let Some(app) = app.as_mut() {
        app.exec();
    }
}
