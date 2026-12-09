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
#include <QCursor>

// layer-shell 和 Wayland 客户端库只在 Linux 上有。Windows 和其他平台只有模式 0(普通窗口)和 3(Windows 覆盖层)。
#ifdef Q_OS_LINUX
#define PINSHUO_LAYER_SHELL 1
#include <LayerShellQt/Window>
#include <wayland-client.h>
#else
#define PINSHUO_LAYER_SHELL 0
#endif

namespace {

std::int32_t g_mode = 0;
QWindow *g_window = nullptr;

#if PINSHUO_LAYER_SHELL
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
#endif

bool startsWith(const std::string &s, const char *prefix) { return s.rfind(prefix, 0) == 0; }

} // namespace

extern "C" std::int32_t pinshuo_overlay_prepare() {
#ifdef Q_OS_WIN
    // Windows:Qt 的 Tool + 置顶 + WindowDoesNotAcceptFocus 标志就给出 WS_EX_TOOLWINDOW、WS_EX_TOPMOST、WS_EX_NOACTIVATE
    // (在真实桌面上验证过),窗口按全局坐标摆放,和 X11 一样。
    g_mode = 3;
    return g_mode;
#else
    const char *qpa = std::getenv("QT_QPA_PLATFORM");
    const std::string platform = qpa ? qpa : "";
    const bool hasWayland = std::getenv("WAYLAND_DISPLAY") != nullptr;
    const bool hasX11 = std::getenv("DISPLAY") != nullptr;
    g_mode = 0;
    if (platform.empty() ? hasWayland : startsWith(platform, "wayland")) {
        // Wayland:只有合成器给 layer-shell 才有覆盖层。GNOME 没有,这时走普通窗口并如实报告。
#if PINSHUO_LAYER_SHELL
        if (compositorHasLayerShell()) g_mode = 1;
#endif
    } else if (platform.empty() ? hasX11 : startsWith(platform, "xcb")) {
        g_mode = 2;
    }
    return g_mode;
#endif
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
#if PINSHUO_LAYER_SHELL
    auto *layer = LayerShellQt::Window::get(g_window);
    layer->setLayer(LayerShellQt::Window::LayerOverlay);
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone); // 永远拿不到键盘焦点
    layer->setExclusiveZone(-1);                                                      // 不让别的窗口给它让位
    layer->setScope(QStringLiteral("pinshuo-ui"));
#endif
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
#if PINSHUO_LAYER_SHELL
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
#endif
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
#if PINSHUO_LAYER_SHELL
    auto *layer = LayerShellQt::Window::get(window);
    layer->setLayer(LayerShellQt::Window::LayerTop);
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone);
    // -1:不占排他区,也不让别的表面(KDE 的面板)的排他区把它推开。0 是“避开别人的排他区”,边距就从面板边缘起算,
    // 位置和夹取用的整块输出对不上(真实 KDE 桌面上测出来:顶部面板把工具栏整体推下 70 像素)。
    layer->setExclusiveZone(-1);
    layer->setScope(QStringLiteral("pinshuo-toolbar"));
    layerNoActivate(layer, 0);
#endif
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
    if (g_mode == 2 || g_mode == 3) {
        window->setPosition(geometry.x() + left, geometry.y() + top);
        return;
    }
#if PINSHUO_LAYER_SHELL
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
#endif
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
#if PINSHUO_LAYER_SHELL
    auto *layer = LayerShellQt::Window::get(window);
    layer->setLayer(LayerShellQt::Window::LayerTop);
    // OnDemand:用户点面板时才拿键盘焦点(Esc、点别处收起都靠它),不会在显示时抢走正在打字的应用的焦点。
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityOnDemand);
    layer->setScope(QStringLiteral("pinshuo-status"));
#endif
}

extern "C" void pinshuo_popup_place(const char *name, std::int32_t ax, std::int32_t ay, std::int32_t aw, std::int32_t ah) {
    QWindow *window = findWindow(name);
    if (!window || g_mode == 0) return; // 普通窗口:位置交给窗口系统(Wayland 上本来也不能指定)
    if (g_mode == 2 || g_mode == 3) {
        // 摆放时窗口的尺寸可能还没定(内容在显示后才排好版,真实 Windows 桌面上测出来:高了 11 像素,底边伸出屏幕 6 像素)。
        // 记下锚点,尺寸一变就用同一个锚点重新摆(只 setPosition,不会引起尺寸变化,不会循环)。
        static const char *kWatched = "pinshuoPopupWatched";
        window->setProperty("pinshuoPopupAnchor", QRect(ax, ay, aw, ah));
        if (!window->property(kWatched).toBool()) {
            window->setProperty(kWatched, true);
            const QByteArray n(name);
            auto again = [window, n]() {
                if (window->isVisible()) {
                    const QRect a = window->property("pinshuoPopupAnchor").toRect();
                    pinshuo_popup_place(n.constData(), a.x(), a.y(), a.width(), a.height());
                }
            };
            QObject::connect(window, &QWindow::widthChanged, window, again);
            QObject::connect(window, &QWindow::heightChanged, window, again);
        }
    }
    const int w = window->width(), h = window->height();
    const bool anchored = aw > 0 && ah > 0;
#if PINSHUO_LAYER_SHELL
    LayerShellQt::Window *layer = g_mode == 1 ? LayerShellQt::Window::get(window) : nullptr;
#endif

    if (!anchored) {
        if (g_mode == 1) {
#if PINSHUO_LAYER_SHELL
            // 贴输出右下角:排他区 0 表示避开 KDE 面板等的排他区,边距从可用区边缘算起,面板不会盖在任务栏上。
            layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorBottom | LayerShellQt::Window::AnchorRight));
            layer->setExclusiveZone(0);
            layer->setMargins(QMargins(0, 0, kCornerMargin, kCornerMargin));
            layerActiveScreen(layer, 0);
#endif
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
    if (g_mode == 2 || g_mode == 3) {
        window->setPosition(x, y);
        return;
    }
#if PINSHUO_LAYER_SHELL
    if (window->screen() != target) window->setScreen(target); // 面板这时没显示:输出在表面创建时确定
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setExclusiveZone(-1);
    layerSelectScreen(layer, target, 0);
    layer->setMargins(QMargins(x - screen.x(), y - screen.y(), 0, 0));
#endif
}

// 鼠标指针的全局逻辑坐标。Windows 上托盘图标的位置不可靠(图标在溢出菜单里时 Qt 报的是"显示隐藏图标"那个箭头),
// 而右键的那一刻指针就在图标上,所以托盘面板以它为锚点。
extern "C" void pinshuo_cursor_pos(std::int32_t *x, std::int32_t *y) {
    const QPoint p = QCursor::pos();
    *x = p.x();
    *y = p.y();
}

// 屏幕物理像素 → Qt 的逻辑坐标。Windows 的前端(TSF)给的光标矩形是屏幕物理像素;Qt 的窗口位置和 QML 的屏幕范围是
// 逻辑坐标:每块屏幕的左上角是原生坐标,大小是逻辑(物理 / devicePixelRatio)。落在哪块屏幕就用哪块的缩放。
// 其他平台不需要换算,原样返回。只能在 Qt 主线程上调用。
extern "C" void pinshuo_native_to_logical(float x, float y, float w, float h, float *out) {
    out[0] = x; out[1] = y; out[2] = w; out[3] = h;
#ifdef Q_OS_WIN
    QScreen *target = nullptr;
    for (QScreen *s : QGuiApplication::screens()) {
        const QRect g = s->geometry();
        const qreal r = s->devicePixelRatio();
        const QRectF native(g.topLeft(), QSizeF(g.width() * r, g.height() * r));
        if (native.contains(QPointF(x, y))) target = s;
    }
    if (!target) target = QGuiApplication::primaryScreen();
    if (!target) return;
    const qreal r = target->devicePixelRatio();
    if (r <= 0) return;
    const QPoint origin = target->geometry().topLeft();
    out[0] = float(origin.x() + (x - origin.x()) / r);
    out[1] = float(origin.y() + (y - origin.y()) / r);
    out[2] = float(w / r);
    out[3] = float(h / r);
#endif
}
