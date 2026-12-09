#pragma once

#include <QApplication>
#include <QByteArray>
#include <memory>

#include "cxx-qt-lib/qcoreapplication.h"

// 平台主题:辅助进程自己画界面(配色来自 theme.rs 读 kdeglobals),不需要 KDE 的平台主题(plasma-integration)。
// 而它的托盘实现(KStatusNotifierItem)会替托盘处理点击:图标挂了菜单又没有关联窗口时,左键直接弹出菜单、不向应用报告"激活";
// 状态面板因此打不开(真实 KDE 会话里测出来的)。所以默认用 Qt 通用主题,它自带的 StatusNotifier 实现把 Plasma 的右键
// (ContextMenu)报告成 Context、左键报告成 Trigger。PINSHUO_UI_PLATFORMTHEME 可指定别的主题名;设成 keep 保留会话里的 QT_QPA_PLATFORMTHEME。
// Windows 上不能换:qwindows 在建窗口时要用自己的 QWindowsTheme,换成 generic 会在第一个窗口创建后访问空指针崩溃
// (真实桌面上测出来:0xC0000005,故障模块 qwindows.dll);原生主题自带的托盘实现也已在真实桌面上验证过。
inline void choose_platform_theme() {
#ifdef Q_OS_WIN
    return;
#endif
    const QByteArray wanted = qgetenv("PINSHUO_UI_PLATFORMTHEME").trimmed();
    if (wanted == "keep") return;
    qputenv("QT_QPA_PLATFORMTHEME", wanted.isEmpty() ? QByteArray("generic") : wanted);
}

// Qt.labs.platform 在平台未提供原生托盘或菜单时需要 QApplication。
inline std::unique_ptr<QGuiApplication> new_application(const QVector<QByteArray> &args) {
    choose_platform_theme();
    auto argsData = std::make_unique<rust::cxxqtlib1::ApplicationArgsData>(args);
    auto app = std::make_unique<QApplication>(argsData->size(), argsData->data());
    argsData.release()->setParent(app.get());
    app->setQuitOnLastWindowClosed(false);
    return app;
}
