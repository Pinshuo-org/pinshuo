#include "overlay.h"

#include <algorithm>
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

namespace {
QWindow *findWindow(const char *name) {
    const QString wanted = QString::fromUtf8(name);
    for (QWindow *w : QGuiApplication::allWindows()) {
        if (w->objectName() == wanted) return w;
    }
    return nullptr;
}
} // namespace

extern "C" void pinshuo_overlay_attach() {
    // 候选卡片和语音面板的窗口在 QML 里叫 pinshuoOverlay;没有名字(旧的 QML)就取第一个。
    g_window = findWindow("pinshuoOverlay");
    if (!g_window) {
        const auto windows = QGuiApplication::allWindows();
        if (windows.isEmpty()) return;
        g_window = windows.first();
    }
    if (g_mode != 1) return;
    auto *layer = LayerShellQt::Window::get(g_window);
    layer->setLayer(LayerShellQt::Window::LayerOverlay);
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone); // 永远拿不到键盘焦点
    layer->setExclusiveZone(-1);                                                      // 不让别的窗口给它让位
    layer->setScope(QStringLiteral("pinshuo-ui"));
}

// 明确指定输出:不指定时合成器按"当前活动的输出"放,边距就对不上屏幕了。
// layer-shell-qt 6.4 起有 setWantsToBeOnActiveScreen 和 setScreen;更早的版本(例如 Debian 13 的 6.3.4)没有,输出跟着 QWindow 的
// 屏幕走(ScreenFromQWindow),上面已经用 QWindow::setScreen 设过了。按库实际有的接口在编译期选:
//   0 号重载:新接口;1 号:旧接口里有 setScreenConfiguration 就显式选 ScreenFromQWindow;2 号:什么都不用做。
template <class W>
auto layerSelectScreen(W *w, QScreen *screen, int) -> decltype(w->setWantsToBeOnActiveScreen(false), w->setScreen(screen), void()) {
    w->setWantsToBeOnActiveScreen(false);
    w->setScreen(screen);
}
template <class W>
auto layerSelectScreen(W *w, QScreen *, long) -> decltype(w->setScreenConfiguration(W::ScreenFromQWindow), void()) {
    w->setScreenConfiguration(W::ScreenFromQWindow);
}
template <class W>
void layerSelectScreen(W *, QScreen *, ...) {}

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
    layerSelectScreen(layer, target, 0);
    const QRect geometry = target->geometry();
    layer->setMargins(QMargins(x - geometry.x(), y - geometry.y(), 0, 0));
}

// ---- 面板窗口(悬浮工具栏和幽灵) ----

// 老版本的 layer-shell-qt 没有 setActivateOnShow:有就关掉(显示时不要求激活),没有就算了(没有键盘交互本来也拿不到焦点)。
template <class W>
auto layerNoActivate(W *w, int) -> decltype(w->setActivateOnShow(false), void()) {
    w->setActivateOnShow(false);
}
template <class W>
void layerNoActivate(W *, long) {}

extern "C" void pinshuo_panel_attach(const char *name) {
    QWindow *window = findWindow(name);
    if (!window || g_mode != 1) return;
    auto *layer = LayerShellQt::Window::get(window);
    layer->setLayer(LayerShellQt::Window::LayerTop);
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone);
    // -1:不占排他区,也不让别的表面(KDE 的面板)的排他区把它推开。0 是“避开别人的排他区”,边距就从面板边缘起算,
    // 位置和夹取用的整块输出对不上(真实 KDE 桌面上测出来:顶部面板把工具栏整体推下 70 像素)。
    layer->setExclusiveZone(-1);
    layer->setScope(QStringLiteral("pinshuo-toolbar"));
    layerNoActivate(layer, 0);
}

extern "C" void pinshuo_panel_place(const char *name, const char *screenName, std::int32_t left, std::int32_t top) {
    QWindow *window = findWindow(name);
    if (!window || g_mode == 0) return;
    QScreen *target = nullptr;
    const QString wanted = QString::fromUtf8(screenName);
    for (QScreen *s : QGuiApplication::screens()) {
        if (s->name() == wanted) target = s;
    }
    if (!target) target = QGuiApplication::primaryScreen();
    if (!target) return;
    const QRect geometry = target->geometry();
    if (g_mode == 2) {
        window->setPosition(geometry.x() + left, geometry.y() + top);
        return;
    }
    if (window->screen() != target) {
        // 输出在表面创建时确定:显示着的先收起,换了屏幕再显示;边距在显示前设好。
        const bool wasVisible = window->isVisible();
        if (wasVisible) window->hide();
        window->setScreen(target);
        auto *layer = LayerShellQt::Window::get(window);
        layerSelectScreen(layer, target, 0);
        layer->setMargins(QMargins(left, top, 0, 0));
        if (wasVisible) window->show();
        return;
    }
    auto *layer = LayerShellQt::Window::get(window);
    layerSelectScreen(layer, target, 0);
    layer->setMargins(QMargins(left, top, 0, 0));
}

extern "C" void pinshuo_panel_show(const char *name, bool visible) {
    QWindow *window = findWindow(name);
    if (!window) return;
    window->setVisible(visible);
}

extern "C" void pinshuo_panel_request_update(const char *name) {
    QWindow *window = findWindow(name);
    if (window && window->isVisible()) window->requestUpdate();
}

// ---- 弹出面板(托盘状态面板) ----

namespace {
// 没有锚点时让面板出现在用户正在用的输出上:layer-shell-qt 6.4 起有 setWantsToBeOnActiveScreen,更早的版本没有就算了。
template <class W>
auto layerActiveScreen(W *w, int) -> decltype(w->setWantsToBeOnActiveScreen(true), void()) {
    w->setWantsToBeOnActiveScreen(true);
}
template <class W>
void layerActiveScreen(W *, long) {}

constexpr int kPopupGap = 8;      // 面板与图标、屏幕边的间距
constexpr int kCornerMargin = 12; // 没有锚点时与输出右下角的间距
} // namespace

extern "C" void pinshuo_popup_attach(const char *name) {
    QWindow *window = findWindow(name);
    if (!window || g_mode != 1) return;
    auto *layer = LayerShellQt::Window::get(window);
    layer->setLayer(LayerShellQt::Window::LayerTop);
    // OnDemand:用户点面板时才拿键盘焦点(Esc、点别处收起都靠它),不会在显示时抢走正在打字的应用的焦点。
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityOnDemand);
    layer->setScope(QStringLiteral("pinshuo-status"));
}

extern "C" void pinshuo_popup_place(const char *name, std::int32_t ax, std::int32_t ay, std::int32_t aw, std::int32_t ah) {
    QWindow *window = findWindow(name);
    if (!window || g_mode == 0) return; // 普通窗口:位置交给窗口系统(Wayland 上本来也不能指定)
    const int w = window->width(), h = window->height();
    const bool anchored = aw > 0 && ah > 0;
    LayerShellQt::Window *layer = g_mode == 1 ? LayerShellQt::Window::get(window) : nullptr;

    if (!anchored) {
        if (g_mode == 1) {
            // 贴输出右下角:排他区 0 表示避开 KDE 面板等的排他区,边距从可用区边缘算起,面板不会盖在任务栏上。
            layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorBottom | LayerShellQt::Window::AnchorRight));
            layer->setExclusiveZone(0);
            layer->setMargins(QMargins(0, 0, kCornerMargin, kCornerMargin));
            layerActiveScreen(layer, 0);
        } else if (QScreen *primary = QGuiApplication::primaryScreen()) {
            const QRect area = primary->availableGeometry();
            window->setPosition(area.right() - w - kCornerMargin + 1, area.bottom() - h - kCornerMargin + 1);
        }
        return;
    }

    const QPoint center(ax + aw / 2, ay + ah / 2);
    QScreen *target = QGuiApplication::screenAt(center);
    if (!target) target = QGuiApplication::primaryScreen();
    if (!target) return;
    const QRect screen = target->geometry();
    int x = center.x() - w / 2;
    int y = center.y() > screen.center().y() ? ay - h - kPopupGap : ay + ah + kPopupGap; // 图标在下半屏:面板在上方
    x = std::max(screen.left() + kPopupGap, std::min(x, screen.right() - w - kPopupGap + 1));
    y = std::max(screen.top() + kPopupGap, std::min(y, screen.bottom() - h - kPopupGap + 1));
    if (g_mode == 2) {
        window->setPosition(x, y);
        return;
    }
    if (window->screen() != target) window->setScreen(target); // 面板这时没显示:输出在表面创建时确定
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setExclusiveZone(-1);
    layerSelectScreen(layer, target, 0);
    layer->setMargins(QMargins(x - screen.x(), y - screen.y(), 0, 0));
}
