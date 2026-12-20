// Platform shell of the overlay window (decision 0005, point 4): does not take focus, stays on top, and is placed by global coordinates.
//
// Modes:
//   0  Normal window. No overlay capability (a Wayland compositor without layer-shell, offscreen, etc.); the helper honestly reports overlay=false.
//   1  Wayland + wlr-layer-shell (KDE, sway, wlroots family): overlay layer, keyboard interactivity none, anchored at the top left, placed with margins.
//   2  X11: an always-on-top window that bypasses the window manager; position is set directly.
//   3  Windows: Qt tool window + always on top + does not accept focus (extended styles TOOLWINDOW, TOPMOST, NOACTIVATE); position is set directly.
#pragma once

#include <cstddef>
#include <cstdint>

// C linkage: the Rust side declares these directly with extern "C", bypassing the cxx bridge.
extern "C" {

// Called before QGuiApplication is created: looks at the environment and the compositor, and decides the mode. Returns the mode number.
std::int32_t pinshuo_overlay_prepare();
// Called once after the engine has loaded the QML: finds the UI window and configures the overlay properties for the mode.
void pinshuo_overlay_attach();
// Places the window's top-left corner at global logical coordinates (x, y) (the same coordinate system as QScreen::geometry).
void pinshuo_overlay_move(std::int32_t x, std::int32_t y);

// Global logical coordinates of the mouse pointer (QCursor::pos).
void pinshuo_cursor_pos(std::int32_t *x, std::int32_t *y);

// Panel windows (the floating toolbar and its ghost): finds the window by its objectName in the QML.
// layer-shell mode: Top layer, anchored top left, exclusive zone 0, no keyboard focus; the position is a margin from the top-left corner of the screen it is on. X11 mode: placed by global coordinates. Other modes do nothing.
void pinshuo_panel_attach(const char *name);
// Places it at (left, top) on the screen named screen; if no name matches, uses the primary screen. When the output changes, the window is hidden first, and if it was shown before, it is shown again afterwards.
void pinshuo_panel_place(const char *name, const char *screen, std::int32_t left, std::int32_t top);
void pinshuo_panel_show(const char *name, bool visible);
// Requests a frame, so the new margins reach the compositor in the next surface commit.
void pinshuo_panel_request_update(const char *name);

// Popup panel (the tray status panel): finds the window by objectName. It must be clickable and hide itself when it loses focus, so it differs from the toolbar above:
// in layer-shell mode, keyboard interactivity is OnDemand (it takes focus only when clicked, and does not steal focus from the application where the input method is). Called when the window has been created in the QML but is not yet shown.
void pinshuo_popup_attach(const char *name);
// Places the popup before it is shown. The anchor rectangle (ax, ay, aw, ah) is the global logical coordinates of the tray icon; aw or ah not greater than 0 means the tray reported no position (StatusNotifier does this
// on Wayland). With an anchor: the panel goes above or below the icon, centered horizontally and clamped into the screen. Without one: in layer-shell it sits in the bottom-right corner of the output it is on (avoiding the exclusive zone of KDE panels);
// on X11 it sits in the bottom-right corner of the primary screen's usable area; other modes leave it to the window system. The window size is the window's current width and height.
void pinshuo_popup_place(const char *name, std::int32_t ax, std::int32_t ay, std::int32_t aw, std::int32_t ah);

// Gallery page: a picture on the system clipboard, as PNG bytes (malloc'd, give back with pinshuo_free); returns the length, 0 when the clipboard holds no picture.
std::size_t pinshuo_clipboard_png(std::uint8_t **out);
// Local files on the clipboard (a copied file in a file manager), one path per line, as a malloc'd C string (give back with pinshuo_free); null when there are none.
char *pinshuo_clipboard_files();
void pinshuo_free(void *pointer);
}
