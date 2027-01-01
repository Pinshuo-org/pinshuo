#include "overlay.h"

#include <algorithm>
#include <cstdlib>
#include <cstring>
#include <string>

#include <QBuffer>
#include <QByteArray>
#include <QClipboard>
#include <QGuiApplication>
#include <QImage>
#include <QMimeData>
#include <QStringList>
#include <QUrl>
#include <QMargins>
#include <QPoint>
#include <QScreen>
#include <QWindow>
#include <QCursor>

// layer-shell and the Wayland client library exist only on Linux. Windows and other platforms have only mode 0 (normal window) and mode 3 (Windows overlay).
#ifdef Q_OS_LINUX
#define PINSHUO_LAYER_SHELL 1
#include <LayerShellQt/Window>
#include <wayland-client.h>
#else
#define PINSHUO_LAYER_SHELL 0
#endif
#ifdef Q_OS_MACOS
#include <objc/message.h>
#include <objc/runtime.h>
#include "mac_hover.h"
#endif

namespace {

std::int32_t g_mode = 0;
QWindow *g_window = nullptr;

#if PINSHUO_LAYER_SHELL
// Whether the compositor provides wlr-layer-shell. Connects to Wayland once and reads the global object list; creates no window.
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
    // Windows: Qt's Tool + always-on-top + WindowDoesNotAcceptFocus flags give WS_EX_TOOLWINDOW, WS_EX_TOPMOST and WS_EX_NOACTIVATE
    // (verified on a real desktop). The window is placed by global coordinates, as on X11.
    g_mode = 3;
    return g_mode;
#elif defined(Q_OS_MACOS)
    // macOS: Qt's Tool flag gives an NSPanel; KeepClientActive below keeps a click on it from activating the helper. Placed by global coordinates.
    // Offscreen (tests, snapshots) there is nothing to overlay.
    const char *qpa = std::getenv("QT_QPA_PLATFORM");
    g_mode = (qpa && !startsWith(qpa, "cocoa")) ? 0 : 4;
    return g_mode;
#else
    const char *qpa = std::getenv("QT_QPA_PLATFORM");
    const std::string platform = qpa ? qpa : "";
    const bool hasWayland = std::getenv("WAYLAND_DISPLAY") != nullptr;
    const bool hasX11 = std::getenv("DISPLAY") != nullptr;
    g_mode = 0;
    if (platform.empty() ? hasWayland : startsWith(platform, "wayland")) {
        // Wayland: an overlay exists only if the compositor provides layer-shell. GNOME does not, and then it uses a normal window and reports that honestly.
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

namespace {
// The helper is never the active application, and macOS hides a tool panel of an inactive application unless told otherwise.
// Qt reads this property when it creates the native window, so it must be set before the window is first shown.
void keepShownWhenInactive(QWindow *window) {
    if (window && g_mode == 4) window->setProperty("_q_macAlwaysShowToolWindow", true);
}

#ifdef Q_OS_MACOS
// Qt never makes its panels non-activating (WindowDoesNotAcceptFocus only refuses key status), so a click on the card would activate the helper: the
// client's input field loses focus and the voice result is dropped. Setting the style mask after creation does not reach the window server, hence
// AppKit's private setter.
class KeepClientActive : public QObject {
public:
    using QObject::QObject;
    bool eventFilter(QObject *object, QEvent *event) override {
        auto *window = qobject_cast<QWindow *>(object);
        if (event->type() != QEvent::Expose || !window || !window->handle() || !(window->flags() & Qt::WindowDoesNotAcceptFocus)) return false;
        const id view = reinterpret_cast<id>(window->winId());
        const id native = reinterpret_cast<id (*)(id, SEL)>(objc_msgSend)(view, sel_registerName("window"));
        const SEL setter = sel_registerName("_setPreventsActivation:");
        if (native && reinterpret_cast<bool (*)(id, SEL, SEL)>(objc_msgSend)(native, sel_registerName("respondsToSelector:"), setter))
            reinterpret_cast<void (*)(id, SEL, bool)>(objc_msgSend)(native, setter, true);
        return false;
    }
};
#endif
} // namespace

extern "C" void pinshuo_overlay_attach() {
    // The candidate card and voice panel windows are named pinshuoOverlay in the QML; with no name (old QML), take the first window.
    g_window = findWindow("pinshuoOverlay");
    if (!g_window) {
        const auto windows = QGuiApplication::allWindows();
        if (windows.isEmpty()) return;
        g_window = windows.first();
    }
#ifdef Q_OS_MACOS
    // No Dock icon and no menu bar for the helper (NSApplicationActivationPolicyAccessory = 1); its settings window can still be activated.
    if (g_mode == 4) {
        const auto send = reinterpret_cast<id (*)(id, SEL)>(objc_msgSend);
        const id app = send(reinterpret_cast<id>(objc_getClass("NSApplication")), sel_registerName("sharedApplication"));
        reinterpret_cast<bool (*)(id, SEL, long)>(objc_msgSend)(app, sel_registerName("setActivationPolicy:"), 1);
        qApp->installEventFilter(new KeepClientActive(qApp));
        new HoverWhileInactive(qApp);
    }
    keepShownWhenInactive(g_window);
#endif
    if (g_mode != 1) return;
#if PINSHUO_LAYER_SHELL
    auto *layer = LayerShellQt::Window::get(g_window);
    layer->setLayer(LayerShellQt::Window::LayerOverlay);
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone); // never gets keyboard focus
    layer->setExclusiveZone(-1);                                                      // does not let other windows make room for it
    layer->setScope(QStringLiteral("pinshuo-ui"));
#endif
}

// Specify the output explicitly: if not specified, the compositor places the surface on the "currently active output", and the margins no longer match the screen.
// layer-shell-qt 6.4 and later have setWantsToBeOnActiveScreen and setScreen. Older versions (for example Debian 13's 6.3.4) do not; there the output follows the QWindow's
// screen (ScreenFromQWindow), which was already set above with QWindow::setScreen. The overload is chosen at compile time from the interfaces the library actually has:
//   overload 0: the new interface; overload 1: if the old interface has setScreenConfiguration, explicitly choose ScreenFromQWindow; overload 2: nothing to do.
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
    // layer-shell has no global coordinates: anchor at the top left of the screen it is on, and place it with margins. Put it on whichever screen contains the target point.
    QScreen *target = QGuiApplication::screenAt(QPoint(x, y));
    if (!target) target = QGuiApplication::primaryScreen();
    if (!target) return;
    if (g_window->screen() != target) {
        // Switching screens must happen while the window is unmapped: hide it first, switch, and the caller (the QML visible binding) shows it again afterwards.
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

// ---- Panel windows (floating toolbar and ghost) ----

// Older layer-shell-qt has no setActivateOnShow: if it exists, turn it off (no activation required when shown); if not, skip it (without keyboard interactivity the window could not get focus anyway).
template <class W>
auto layerNoActivate(W *w, int) -> decltype(w->setActivateOnShow(false), void()) {
    w->setActivateOnShow(false);
}
template <class W>
void layerNoActivate(W *, long) {}

extern "C" void pinshuo_panel_attach(const char *name) {
    QWindow *window = findWindow(name);
    keepShownWhenInactive(window);
    if (!window || g_mode != 1) return;
#if PINSHUO_LAYER_SHELL
    auto *layer = LayerShellQt::Window::get(window);
    layer->setLayer(LayerShellQt::Window::LayerTop);
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone);
    // -1: takes no exclusive zone, and is not pushed aside by the exclusive zones of other surfaces (KDE's panels). 0 would mean "avoid others' exclusive zones", so margins count from the panel edge,
    // and would not match the whole output used for position and clamping (measured on a real KDE desktop: a top panel pushed the toolbar down 70 pixels as a whole).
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
    if (g_mode >= 2) {
        window->setPosition(geometry.x() + left, geometry.y() + top);
        return;
    }
#if PINSHUO_LAYER_SHELL
    if (window->screen() != target) {
        // The output is fixed when the surface is created: if it is shown, hide it first; after switching screens, show it again; margins are set before showing.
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

// ---- Popup panel (tray status panel) ----

namespace {
// With no anchor, make the panel appear on the output the user is working on: layer-shell-qt 6.4 and later have setWantsToBeOnActiveScreen; older versions without it just skip it.
template <class W>
auto layerActiveScreen(W *w, int) -> decltype(w->setWantsToBeOnActiveScreen(true), void()) {
    w->setWantsToBeOnActiveScreen(true);
}
template <class W>
void layerActiveScreen(W *, long) {}

constexpr int kPopupGap = 8;      // gap between the panel and the icon, and the screen edge
constexpr int kCornerMargin = 12; // gap to the output's bottom-right corner when there is no anchor
} // namespace

extern "C" void pinshuo_popup_attach(const char *name) {
    QWindow *window = findWindow(name);
    if (!window || g_mode != 1) return;
#if PINSHUO_LAYER_SHELL
    auto *layer = LayerShellQt::Window::get(window);
    layer->setLayer(LayerShellQt::Window::LayerTop);
    // OnDemand: the panel takes keyboard focus only when the user clicks it (Esc and clicking elsewhere to hide both depend on it), and it does not steal focus from the application being typed in when shown.
    layer->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityOnDemand);
    layer->setScope(QStringLiteral("pinshuo-status"));
#endif
}

extern "C" void pinshuo_popup_place(const char *name, std::int32_t ax, std::int32_t ay, std::int32_t aw, std::int32_t ah) {
    QWindow *window = findWindow(name);
    if (!window || g_mode == 0) return; // Normal window: position is left to the window system (on Wayland it could not be set anyway)
    if (g_mode >= 2) {
        // The window size may not be settled yet when placing (content is laid out after it is shown; measured on a real Windows desktop: 11 pixels too tall, the bottom edge stuck 6 pixels out of the screen).
        // Record the anchor; when the size changes, place it again with the same anchor (only setPosition, which does not change the size, so there is no loop).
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
            // Stick to the output's bottom-right corner: exclusive zone 0 means avoid the exclusive zones of KDE panels and the like; margins count from the usable-area edge, so the panel does not cover the taskbar.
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
    int y = center.y() > screen.center().y() ? ay - h - kPopupGap : ay + ah + kPopupGap; // icon in the lower half of the screen: panel goes above it
    x = std::max(screen.left() + kPopupGap, std::min(x, screen.right() - w - kPopupGap + 1));
    y = std::max(screen.top() + kPopupGap, std::min(y, screen.bottom() - h - kPopupGap + 1));
    if (g_mode >= 2) {
        window->setPosition(x, y);
        return;
    }
#if PINSHUO_LAYER_SHELL
    if (window->screen() != target) window->setScreen(target); // the panel is not shown now: the output is fixed at surface creation
    layer->setAnchors(LayerShellQt::Window::Anchors(LayerShellQt::Window::AnchorTop | LayerShellQt::Window::AnchorLeft));
    layer->setExclusiveZone(-1);
    layerSelectScreen(layer, target, 0);
    layer->setMargins(QMargins(x - screen.x(), y - screen.y(), 0, 0));
#endif
}

// Global logical coordinates of the mouse pointer. On Windows the tray icon position is unreliable (when the icon is in the overflow menu, Qt reports the "show hidden icons" arrow),
// but at the moment of a right click the pointer is on the icon, so the tray panel uses it as its anchor.
extern "C" void pinshuo_cursor_pos(std::int32_t *x, std::int32_t *y) {
    const QPoint p = QCursor::pos();
    *x = p.x();
    *y = p.y();
}

// Screen physical pixels to Qt logical coordinates. The cursor rectangle given by the Windows frontend (TSF) is in screen physical pixels; Qt window positions and QML screen geometry
// are logical coordinates: each screen's top-left is in native coordinates, and its size is logical (physical / devicePixelRatio). Whichever screen it falls on, that screen's scale is used.
// Other platforms need no conversion and return the input unchanged. Call only on the Qt main thread.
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

// Clipboard for the gallery page (decision 0067): QML has no API for a picture on the clipboard. Called on the Qt main thread, from the settings window (it has focus, which Wayland requires to read).
extern "C" std::size_t pinshuo_clipboard_png(std::uint8_t **out) {
    *out = nullptr;
    QClipboard *clipboard = QGuiApplication::clipboard();
    if (!clipboard) return 0;
    const QImage image = clipboard->image();
    if (image.isNull()) return 0;
    QByteArray bytes;
    QBuffer buffer(&bytes);
    buffer.open(QIODevice::WriteOnly);
    if (!image.save(&buffer, "PNG")) return 0;
    *out = static_cast<std::uint8_t *>(std::malloc(std::size_t(bytes.size())));
    if (!*out) return 0;
    std::memcpy(*out, bytes.constData(), std::size_t(bytes.size()));
    return std::size_t(bytes.size());
}

extern "C" char *pinshuo_clipboard_files() {
    QClipboard *clipboard = QGuiApplication::clipboard();
    const QMimeData *mime = clipboard ? clipboard->mimeData() : nullptr;
    if (!mime || !mime->hasUrls()) return nullptr;
    QStringList paths;
    for (const QUrl &url : mime->urls()) {
        if (url.isLocalFile()) paths << url.toLocalFile();
    }
    if (paths.isEmpty()) return nullptr;
    const QByteArray text = paths.join(QLatin1Char('\n')).toUtf8();
    char *out = static_cast<char *>(std::malloc(std::size_t(text.size()) + 1));
    if (!out) return nullptr;
    std::memcpy(out, text.constData(), std::size_t(text.size()));
    out[text.size()] = '\0';
    return out;
}

extern "C" void pinshuo_free(void *pointer) {
    std::free(pointer);
}
