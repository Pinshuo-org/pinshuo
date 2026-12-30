//! Platform shim for overlay windows (the C++ side is in cpp/overlay.cpp, decision 0005 point 4).

use std::ffi::CString;
use std::os::raw::c_char;

extern "C" {
    fn pinshuo_overlay_prepare() -> i32;
    fn pinshuo_overlay_attach();
    fn pinshuo_overlay_move(x: i32, y: i32);
    fn pinshuo_cursor_pos(x: *mut i32, y: *mut i32);
    fn pinshuo_native_to_logical(x: f32, y: f32, w: f32, h: f32, out: *mut f32);
    fn pinshuo_panel_attach(name: *const c_char);
    fn pinshuo_panel_place(name: *const c_char, screen: *const c_char, left: i32, top: i32);
    fn pinshuo_panel_show(name: *const c_char, visible: bool);
    fn pinshuo_panel_request_update(name: *const c_char);
    fn pinshuo_popup_attach(name: *const c_char);
    fn pinshuo_popup_place(name: *const c_char, ax: i32, ay: i32, aw: i32, ah: i32);
    fn pinshuo_clipboard_png(out: *mut *mut u8) -> usize;
    fn pinshuo_clipboard_files() -> *mut c_char;
    fn pinshuo_free(pointer: *mut std::ffi::c_void);
}

/// Window of the floating toolbar (its `objectName` in QML).
pub const TOOLBAR: &str = "pinshuoToolbar";
/// Window of the tray status panel (its `objectName` in QML).
pub const STATUS_PANEL: &str = "pinshuoStatusPanel";
/// Ghost window where the toolbar sits when it is dragged over another screen.
pub const GHOST: &str = "pinshuoToolbarGhost";

/// Overlay mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Plain window: no overlay capability.
    None = 0,
    /// Wayland + wlr-layer-shell。
    LayerShell = 1,
    /// X11: a top window that bypasses the window manager.
    X11 = 2,
    /// Windows: tool window, topmost, does not take focus; placed by global coordinates.
    Windows = 3,
    /// macOS: tool panel, topmost, does not take focus; placed by global coordinates.
    Mac = 4,
}

impl Mode {
    fn from_raw(raw: i32) -> Mode {
        match raw {
            1 => Mode::LayerShell,
            2 => Mode::X11,
            3 => Mode::Windows,
            4 => Mode::Mac,
            _ => Mode::None,
        }
    }

    /// Can show a window that does not take focus and stays on top, and can place it by global coordinates; in these three modes both hold together or neither does.
    pub fn can_overlay(self) -> bool {
        self != Mode::None
    }
}

/// Called before creating QGuiApplication.
pub fn prepare() -> Mode {
    // SAFETY: only reads environment variables and connects once to enumerate Wayland globals; does not touch Qt objects.
    Mode::from_raw(unsafe { pinshuo_overlay_prepare() })
}

/// Global logical coordinates of the mouse pointer. Can only be called on the Qt main thread (QCursor).
pub fn cursor_pos() -> (i32, i32) {
    let (mut x, mut y) = (0, 0);
    // SAFETY: both pointers point to locals of this function; QCursor::pos is called on the Qt main thread.
    unsafe { pinshuo_cursor_pos(&mut x, &mut y) };
    (x, y)
}

/// Called once, on the Qt main thread, after the QML engine has finished loading.
pub fn attach() {
    // SAFETY: on the Qt main thread; QGuiApplication already exists.
    unsafe { pinshuo_overlay_attach() }
}

/// Places the window (global logical coordinates). Can only be called on the Qt main thread.
pub fn move_to(x: i32, y: i32) {
    // SAFETY: the caller guarantees the Qt main thread; the C++ side returns immediately if the window does not exist yet.
    unsafe { pinshuo_overlay_move(x, y) }
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Configures a panel window found by name (toolbar, ghost): in layer-shell mode it is the Top layer, anchored top-left, with no exclusive zone and no keyboard focus;
/// the position is a margin; under X11 it bypasses the window manager and is placed by global coordinates. The window already exists in QML but is not shown yet. Called on the Qt main thread.
pub fn panel_attach(name: &str) {
    let name = cstr(name);
    // SAFETY: on the Qt main thread; name is valid for the duration of the call.
    unsafe { pinshuo_panel_attach(name.as_ptr()) }
}

/// Places the panel at (left, top) on the screen named `screen` (relative to that screen's top-left corner). If the screen name does not match, the primary screen is used. Can only be called on the Qt main thread.
pub fn panel_place(name: &str, screen: &str, left: i32, top: i32) {
    let (name, screen) = (cstr(name), cstr(screen));
    // SAFETY: on the Qt main thread; both strings are valid for the duration of the call.
    unsafe { pinshuo_panel_place(name.as_ptr(), screen.as_ptr(), left, top) }
}

/// Shows the panel window directly (for the ghost; the real toolbar is shown by QML bindings).
pub fn panel_show(name: &str) {
    let name = cstr(name);
    // SAFETY: on the Qt main thread.
    unsafe { pinshuo_panel_show(name.as_ptr(), true) }
}

pub fn panel_hide(name: &str) {
    let name = cstr(name);
    // SAFETY: on the Qt main thread.
    unsafe { pinshuo_panel_show(name.as_ptr(), false) }
}

/// Requests a frame so the new margins reach the compositor in the next commit.
pub fn panel_request_update(name: &str) {
    let name = cstr(name);
    // SAFETY: on the Qt main thread.
    unsafe { pinshuo_panel_request_update(name.as_ptr()) }
}

/// Configures the tray status panel window: in layer-shell it is the Top layer with OnDemand keyboard interaction; other modes do nothing. The window already exists in QML but is not shown yet. Called on the Qt main thread.
pub fn popup_attach(name: &str) {
    let name = cstr(name);
    // SAFETY: on the Qt main thread; name is valid for the duration of the call.
    unsafe { pinshuo_popup_attach(name.as_ptr()) }
}

/// Places the tray status panel before it is shown. `anchor` is the tray icon's global logical rectangle (x, y, width, height). If the tray reported no position (width or height not greater than 0), the panel sticks to the bottom-right corner (`tray.rs` builds an anchor from the mouse position first, so this is the fallback for when KWin cannot answer either).
/// Can only be called on the Qt main thread.
pub fn popup_place(name: &str, anchor: (i32, i32, i32, i32)) {
    let name = cstr(name);
    // SAFETY: on the Qt main thread; name is valid for the duration of the call.
    unsafe { pinshuo_popup_place(name.as_ptr(), anchor.0, anchor.1, anchor.2, anchor.3) }
}

/// Converts a screen rectangle (x, y, width, height) in physical pixels from the frontend to Qt logical coordinates. Only Windows converts (the frontend there gives physical pixels);
/// other platforms return it unchanged. Can only be called on the Qt main thread.
pub fn native_to_logical(rect: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let mut out = [rect.0, rect.1, rect.2, rect.3];
    // SAFETY: on the Qt main thread; out has 4 elements.
    unsafe { pinshuo_native_to_logical(rect.0, rect.1, rect.2, rect.3, out.as_mut_ptr()) };
    (out[0], out[1], out[2], out[3])
}

/// A picture on the system clipboard as PNG bytes, or `None` when it holds none. Call only on the Qt main thread, with the application running (the gallery page's Ctrl+V).
pub fn clipboard_png() -> Option<Vec<u8>> {
    let mut out: *mut u8 = std::ptr::null_mut();
    // SAFETY: the C++ side writes a malloc'd buffer of the returned length into `out` (or leaves it null); it is copied and freed here.
    unsafe {
        let len = pinshuo_clipboard_png(&mut out);
        if out.is_null() || len == 0 {
            if !out.is_null() {
                pinshuo_free(out.cast());
            }
            return None;
        }
        let bytes = std::slice::from_raw_parts(out, len).to_vec();
        pinshuo_free(out.cast());
        Some(bytes)
    }
}

/// Local files on the system clipboard (a file copied in a file manager), one path per line, or `None`. Same rules as [`clipboard_png`].
pub fn clipboard_files() -> Option<String> {
    // SAFETY: the C++ side returns null or a malloc'd NUL-terminated string; it is copied and freed here.
    unsafe {
        let text = pinshuo_clipboard_files();
        if text.is_null() {
            return None;
        }
        let copy = std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned();
        pinshuo_free(text.cast());
        Some(copy)
    }
}
