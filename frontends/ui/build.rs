use cxx_qt_build::{CxxQtBuilder, QmlModule};

fn main() {
    // QML is compiled into the Qt resources with the executable, and precompiled at build time by qmlcachegen.
    // cpp/overlay.cpp is the thin platform shell of the overlay window (layer-shell, X11), with an extern "C" interface; the Rust side is in src/overlay.rs.
    let builder = CxxQtBuilder::new_qml_module(QmlModule::new("pinshuo.ui").qml_files(["qml/main.qml", "qml/ForkView.qml", "qml/Icon.qml", "qml/Toolbar.qml", "qml/ToolbarPill.qml", "qml/ToolbarGhost.qml", "qml/SettingsPanel.qml", "qml/GalleryEditor.qml", "qml/Tray.qml", "qml/StatusPanel.qml", "qml/StatusPanelView.qml"]))
        .files(["src/bridge.rs", "src/toolbar.rs", "src/settings_panel.rs", "src/tray.rs"])
        // The four moods of the status panel title area (art/README.md): they go into the Qt resources; in QML they are qrc:/qt/qml/pinshuo/ui/art/mood-<level>.png.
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
        .cpp_file("cpp/overlay.cpp");
    // MSVC reads sources in the system code page unless told otherwise, and the C++ that qmlcachegen
    // writes holds the QML's Chinese literals: without this the panel shows mojibake on Windows.
    // SAFETY: the callback only adds a compiler flag.
    let builder = unsafe {
        builder.cc_builder(|cc| {
            if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
                cc.flag("/utf-8");
            }
        })
    };
    builder.build();
    // GNU ld's --as-needed requires Widgets to come after the C++ archive that calls QApplication.
    // On macOS Qt is a set of frameworks, which cxx-qt-build already links; there is no libQt6Widgets.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        println!("cargo:rustc-link-lib=Qt6Widgets");
    }
    // layer-shell-qt (LGPL-3.0-or-later, dynamically linked, see docs/compliance/qt-lgpl.md) and wayland-client (MIT): Linux only.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-lib=LayerShellQtInterface");
        println!("cargo:rustc-link-lib=wayland-client");
    }
    println!("cargo:rerun-if-changed=cpp/overlay.cpp");
    println!("cargo:rerun-if-changed=cpp/overlay.h");
    println!("cargo:rerun-if-changed=cpp/application.h");
    println!("cargo:rerun-if-changed=cpp/mac_hover.h");
}
