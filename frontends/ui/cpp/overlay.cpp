#include "overlay.h"

#include <cstdlib>
#include <cstring>
#include <string>

#include <QGuiApplication>
#include <QMargins>
#include <QPoint>
#include <QScreen>
#include <QWindow>
#include <LayerShellQt/Window>
#include <wayland-client.h>

namespace {

std::int32_t g_mode = 0;
QWindow *g_window = nullptr;

// 合成器是否提供 wlr-layer-shell。先连一次 Wayland 看全局对象清单,不创建任何窗口。
bool compositorHasLayerShell() {
    wl_display *display = wl_display_connect(nullptr);
    if (!display) return false;
    bool found = false;
    static const wl_registry_listener listener = {
        [](void *data, wl_registry *, std::uint32_t, const char *interface, std::uint32_t) {
            if (std::strcmp(interface, "zwlr_layer_shell_v1") == 0) *static_cast<bool *>(data) = true;
        },
        [](void *, wl_registry *, std::uint32_t) {},
    };
    wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &listener, &found);
    wl_display_roundtrip(display);
    wl_registry_destroy(registry);
    wl_display_disconnect(display);
    return found;
}

bool startsWith(const std::string &s, const char *prefix) { return s.rfind(prefix, 0) == 0; }

} // namespace

extern "C" std::int32_t pinshuo_overlay_prepare() {
    const char *qpa = std::getenv("QT_QPA_PLATFORM");
    const std::string platform = qpa ? qpa : "";
    const bool hasWayland = std::getenv("WAYLAND_DISPLAY") != nullptr;
    const bool hasX11 = std::getenv("DISPLAY") != nullptr;
    g_mode = 0;
    if (platform.empty() ? hasWayland : startsWith(platform, "wayland")) {
        // Wayland:只有合成器给 layer-shell 才有覆盖层。GNOME 没有,这时走普通窗口并如实报告。
        if (compositorHasLayerShell()) g_mode = 1;
    } else if (platform.empty() ? hasX11 : startsWith(platform, "xcb")) {
        g_mode = 2;
    }
    return g_mode;
}

extern "C" void pinshuo_overlay_attach() {
    const auto windows = QGuiApplication::allWindows();
    if (windows.isEmpty()) return;
    g_window = windows.first();
    if (g_mode != 1) return;
    auto *layer = LayerShellQt::Window::get(g_window);
    layer->setLayer(LayerShellQt::Window::LayerOverlay);
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone); // 永远拿不到键盘焦点
    layer->setExclusiveZone(-1);                                                      // 不让别的窗口给它让位
    layer->setScope(QStringLiteral("pinshuo-ui"));
}

extern "C" void pinshuo_overlay_move(std::int32_t x, std::int32_t y) {
    if (!g_window) return;
    if (g_mode != 1) {
        g_window->setPosition(x, y);
        return;
    }
    // layer-shell 没有全局坐标:锚在所在屏幕的左上,用边距摆放。目标点在哪个屏幕上就放到哪个屏幕。
    QScreen *target = QGuiApplication::screenAt(QPoint(x, y));
    if (!target) target = QGuiApplication::primaryScreen();
    if (!target) return;
    if (g_window->screen() != target) {
        // 换屏幕要在窗口没映射时做:先收起再换,由调用方(QML 的 visible 绑定)之后重新显示。
        const bool wasVisible = g_window->isVisible();
        if (wasVisible) g_window->hide();
        g_window->setScreen(target);
        if (wasVisible) g_window->show();
    }
    auto *layer = LayerShellQt::Window::get(g_window);
    // 明确指定输出:不指定时合成器按"当前活动的输出"放,边距就对不上屏幕了。
    layer->setWantsToBeOnActiveScreen(false);
    layer->setScreen(target);
    const QRect geometry = target->geometry();
    layer->setMargins(QMargins(x - geometry.x(), y - geometry.y(), 0, 0));
}
