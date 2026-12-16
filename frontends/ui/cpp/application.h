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

// 文字渲染:关掉 Qt Quick 的距离场文字(QML_DISABLE_DISTANCEFIELD=1),改用原生字形栅格化。
// 默认的距离场路径下,只要卡片或语音面板的文字内容变化,辅助进程就会涨到 GB 级内存和约 1 GB 显存
// (真机 KDE Wayland + NVIDIA 与无头容器里都复现;固定文字不涨,与汉字个数无关;关掉后约 60 到 130 MB、显存几十 MiB,
// 场景应答的排队延迟也基本消失)。只在 Linux 上默认关闭(验证只覆盖了 Linux);环境里已经设置了这个变量就不覆盖(取值由 Qt 解释)。
inline void choose_text_rendering() {
#ifndef Q_OS_WIN
    if (!qEnvironmentVariableIsSet("QML_DISABLE_DISTANCEFIELD")) qputenv("QML_DISABLE_DISTANCEFIELD", "1");
#endif
}

// Qt.labs.platform 在平台未提供原生托盘或菜单时需要 QApplication。
inline std::unique_ptr<QGuiApplication> new_application(const QVector<QByteArray> &args) {
    choose_platform_theme();
    choose_text_rendering();
    auto argsData = std::make_unique<rust::cxxqtlib1::ApplicationArgsData>(args);
    auto app = std::make_unique<QApplication>(argsData->size(), argsData->data());
    argsData.release()->setParent(app.get());
    app->setQuitOnLastWindowClosed(false);
    return app;
}
