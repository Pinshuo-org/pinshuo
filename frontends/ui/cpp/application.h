#pragma once

#include <QApplication>
#include <QByteArray>
#include <memory>

#include "cxx-qt-lib/qcoreapplication.h"

// Platform theme: the helper draws its own UI (colors come from theme.rs, which reads kdeglobals), so it does not need KDE's platform theme (plasma-integration).
// That theme's tray implementation (KStatusNotifierItem) handles clicks for the tray itself: when the icon has a menu but no associated window, a left click pops up the menu directly and does not report "activate" to the application.
// The status panel then cannot open (measured on a real KDE session). So the default is the Qt generic theme, whose own StatusNotifier implementation reports Plasma's right click
// (ContextMenu) as Context and left click as Trigger. PINSHUO_UI_PLATFORMTHEME can name another theme; set it to keep to keep the QT_QPA_PLATFORMTHEME of the session.
// On Windows it cannot be changed: qwindows needs its own QWindowsTheme when it creates a window, and switching to generic crashes on a null pointer after the first window is created
// (measured on a real desktop: 0xC0000005, faulting module qwindows.dll). The native theme's own tray implementation has also been verified on a real desktop.
inline void choose_platform_theme() {
#ifdef Q_OS_WIN
    return;
#endif
    const QByteArray wanted = qgetenv("PINSHUO_UI_PLATFORMTHEME").trimmed();
    if (wanted == "keep") return;
    qputenv("QT_QPA_PLATFORMTHEME", wanted.isEmpty() ? QByteArray("generic") : wanted);
}

// Text rendering: turn off Qt Quick's distance-field text (QML_DISABLE_DISTANCEFIELD=1) and use native glyph rasterization.
// On the default distance-field path, whenever the text of the card or voice panel changes, the helper grows to GB-level memory and about 1 GB of GPU memory
// (reproduced on a real KDE Wayland + NVIDIA machine and in a headless container; fixed text does not grow, and it has nothing to do with the number of Chinese characters. With it off, it is about 60 to 130 MB and a few tens of MiB of GPU memory,
// and the queueing delay of scene replies almost disappears). It is turned off by default only on Linux (verification covered only Linux). If the variable is already set in the environment, it is not overridden (the value is interpreted by Qt).
inline void choose_text_rendering() {
#ifndef Q_OS_WIN
    if (!qEnvironmentVariableIsSet("QML_DISABLE_DISTANCEFIELD")) qputenv("QML_DISABLE_DISTANCEFIELD", "1");
#endif
}

// Qt.labs.platform needs a QApplication when the platform provides no native tray or menu.
inline std::unique_ptr<QGuiApplication> new_application(const QVector<QByteArray> &args) {
    choose_platform_theme();
    choose_text_rendering();
    auto argsData = std::make_unique<rust::cxxqtlib1::ApplicationArgsData>(args);
    auto app = std::make_unique<QApplication>(argsData->size(), argsData->data());
    argsData.release()->setParent(app.get());
    app->setQuitOnLastWindowClosed(false);
    return app;
}
