use cxx_qt_build::{CxxQtBuilder, QmlModule};

fn main() {
    // QML 随可执行文件编进 Qt 资源,构建时由 qmlcachegen 预编译。
    // cpp/overlay.cpp 是覆盖层窗口的平台薄壳(layer-shell、X11),用 extern "C" 接口,Rust 一侧见 src/overlay.rs。
    CxxQtBuilder::new_qml_module(QmlModule::new("pinshuo.ui").qml_files(["qml/main.qml", "qml/Icon.qml", "qml/Toolbar.qml", "qml/ToolbarPill.qml", "qml/ToolbarGhost.qml", "qml/SettingsPanel.qml", "qml/Tray.qml", "qml/StatusPanel.qml", "qml/StatusPanelView.qml"]))
        .files(["src/bridge.rs", "src/toolbar.rs", "src/settings_panel.rs", "src/tray.rs"])
        // 状态面板标题区的四种神态(art/README.md):进 Qt 资源,QML 里是 qrc:/qt/qml/pinshuo/ui/art/mood-<级别>.png。
        .qrc_resources([
            "art/mood-ok.png",
            "art/mood-warn.png",
            "art/mood-down.png",
            "art/mood-unknown.png",
            "art/glyph-frontend.png",
            "art/glyph-gateway.png",
            "art/glyph-pinyin.png",
            "art/glyph-speech.png",
            "art/glyph-backends.png",
            "art/glyph-settings.png",
        ])
        .file("src/main.rs")
        .include_dir("cpp")
        .qt_module("Widgets")
        .cpp_file("cpp/overlay.cpp")
        .build();
    // GNU ld 的 --as-needed 要求 Widgets 在调用 QApplication 的 C++ 归档之后。
    println!("cargo:rustc-link-lib=Qt6Widgets");
    // layer-shell-qt(LGPL-3.0-or-later,动态链接,见 docs/compliance/qt-lgpl.md)和 wayland-client(MIT):只有 Linux 有。
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-lib=LayerShellQtInterface");
        println!("cargo:rustc-link-lib=wayland-client");
    }
    println!("cargo:rerun-if-changed=cpp/overlay.cpp");
    println!("cargo:rerun-if-changed=cpp/overlay.h");
    println!("cargo:rerun-if-changed=cpp/application.h");
}
