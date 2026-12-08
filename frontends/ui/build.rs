use cxx_qt_build::{CxxQtBuilder, QmlModule};

fn main() {
    // QML 随可执行文件编进 Qt 资源,构建时由 qmlcachegen 预编译。
    // cpp/overlay.cpp 是覆盖层窗口的平台薄壳(layer-shell、X11),用 extern "C" 接口,Rust 一侧见 src/overlay.rs。
    CxxQtBuilder::new_qml_module(QmlModule::new("pinshuo.ui").qml_files(["qml/main.qml", "qml/Toolbar.qml", "qml/ToolbarPill.qml", "qml/ToolbarGhost.qml", "qml/SettingsPanel.qml"]))
        .files(["src/bridge.rs", "src/toolbar.rs", "src/settings_panel.rs"])
        .cpp_file("cpp/overlay.cpp")
        .build();
    // layer-shell-qt(LGPL-3.0-or-later,动态链接,见 docs/compliance/qt-lgpl.md)和 wayland-client(MIT)。
    println!("cargo:rustc-link-lib=LayerShellQtInterface");
    println!("cargo:rustc-link-lib=wayland-client");
    println!("cargo:rerun-if-changed=cpp/overlay.cpp");
    println!("cargo:rerun-if-changed=cpp/overlay.h");
}
