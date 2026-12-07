use cxx_qt_build::{CxxQtBuilder, QmlModule};

fn main() {
    // QML 随可执行文件编进 Qt 资源,构建时由 qmlcachegen 预编译。
    CxxQtBuilder::new_qml_module(QmlModule::new("pinshuo.ui").qml_files(["qml/main.qml"]))
        .files(["src/bridge.rs"])
        .build();
}
