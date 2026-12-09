//! 覆盖层窗口的平台薄壳(C++ 一侧见 cpp/overlay.cpp,决策 0005 第 4 点)。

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
}

/// 悬浮工具栏的窗口(QML 里的 `objectName`)。
pub const TOOLBAR: &str = "pinshuoToolbar";
/// 托盘状态面板的窗口(QML 里的 `objectName`)。
pub const STATUS_PANEL: &str = "pinshuoStatusPanel";
/// 拖过另一块屏幕时,工具栏在那里的幽灵窗口。
pub const GHOST: &str = "pinshuoToolbarGhost";

/// 覆盖层模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 普通窗口:没有覆盖层能力。
    None = 0,
    /// Wayland + wlr-layer-shell。
    LayerShell = 1,
    /// X11:绕过窗口管理器的置顶窗口。
    X11 = 2,
    /// Windows:工具窗口、置顶、不接受焦点,按全局坐标摆放。
    Windows = 3,
}

impl Mode {
    fn from_raw(raw: i32) -> Mode {
        match raw {
            1 => Mode::LayerShell,
            2 => Mode::X11,
            3 => Mode::Windows,
            _ => Mode::None,
        }
    }

    /// 能显示不抢焦点、置顶的窗口,并能按全局坐标摆放;两者在这三种模式里同时成立或同时不成立。
    pub fn can_overlay(self) -> bool {
        self != Mode::None
    }
}

/// 在创建 QGuiApplication 之前调用。
pub fn prepare() -> Mode {
    // SAFETY: 只读环境变量并连一次 Wayland 全局对象清单,不碰 Qt 对象。
    Mode::from_raw(unsafe { pinshuo_overlay_prepare() })
}

/// 鼠标指针的全局逻辑坐标。只能在 Qt 主线程上调用(QCursor)。
pub fn cursor_pos() -> (i32, i32) {
    let (mut x, mut y) = (0, 0);
    // SAFETY: 两个指针指向本函数的局部变量;QCursor::pos 在 Qt 主线程上调用。
    unsafe { pinshuo_cursor_pos(&mut x, &mut y) };
    (x, y)
}

/// 在 QML 引擎加载完之后、在 Qt 主线程上调用一次。
pub fn attach() {
    // SAFETY: 在 Qt 主线程上,QGuiApplication 已存在。
    unsafe { pinshuo_overlay_attach() }
}

/// 摆放窗口(全局逻辑坐标)。只能在 Qt 主线程上调用。
pub fn move_to(x: i32, y: i32) {
    // SAFETY: 调用方保证在 Qt 主线程上;C++ 一侧对窗口还没有时直接返回。
    unsafe { pinshuo_overlay_move(x, y) }
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// 配置一个按名字找到的面板窗口(工具栏、幽灵):layer-shell 模式下是 Top 层、锚在左上、没有排他区、没有键盘焦点,
/// 位置是边距;X11 下绕过窗口管理器、按全局坐标摆。窗口在 QML 里已经创建、还没显示。在 Qt 主线程上调用。
pub fn panel_attach(name: &str) {
    let name = cstr(name);
    // SAFETY: 在 Qt 主线程上;name 在调用期间有效。
    unsafe { pinshuo_panel_attach(name.as_ptr()) }
}

/// 把面板摆到名为 `screen` 的屏幕上的 (left, top)(相对该屏幕左上角)。屏幕名对不上就用主屏。只能在 Qt 主线程上调用。
pub fn panel_place(name: &str, screen: &str, left: i32, top: i32) {
    let (name, screen) = (cstr(name), cstr(screen));
    // SAFETY: 在 Qt 主线程上;两个字符串在调用期间有效。
    unsafe { pinshuo_panel_place(name.as_ptr(), screen.as_ptr(), left, top) }
}

/// 直接显示面板窗口(幽灵用;真的工具栏由 QML 的绑定显示)。
pub fn panel_show(name: &str) {
    let name = cstr(name);
    // SAFETY: 在 Qt 主线程上。
    unsafe { pinshuo_panel_show(name.as_ptr(), true) }
}

pub fn panel_hide(name: &str) {
    let name = cstr(name);
    // SAFETY: 在 Qt 主线程上。
    unsafe { pinshuo_panel_show(name.as_ptr(), false) }
}

/// 请求一帧,好让新的边距在下一次提交里到达合成器。
pub fn panel_request_update(name: &str) {
    let name = cstr(name);
    // SAFETY: 在 Qt 主线程上。
    unsafe { pinshuo_panel_request_update(name.as_ptr()) }
}

/// 配置托盘状态面板窗口:layer-shell 下是 Top 层、键盘交互 OnDemand;其他模式什么也不做。窗口在 QML 里已创建、还没显示。在 Qt 主线程上调用。
pub fn popup_attach(name: &str) {
    let name = cstr(name);
    // SAFETY: 在 Qt 主线程上;name 在调用期间有效。
    unsafe { pinshuo_popup_attach(name.as_ptr()) }
}

/// 显示前摆放托盘状态面板。`anchor` 是托盘图标的全局逻辑坐标 (x, y, 宽, 高);托盘没有报告位置(宽或高不大于 0)时贴右下角(`tray.rs` 会先用鼠标位置造出锚点,所以这是 KWin 也问不到时的兜底)。
/// 只能在 Qt 主线程上调用。
pub fn popup_place(name: &str, anchor: (i32, i32, i32, i32)) {
    let name = cstr(name);
    // SAFETY: 在 Qt 主线程上;name 在调用期间有效。
    unsafe { pinshuo_popup_place(name.as_ptr(), anchor.0, anchor.1, anchor.2, anchor.3) }
}

/// 前端给的屏幕物理像素矩形 (x, y, 宽, 高) → Qt 的逻辑坐标。只有 Windows 上换算(那里的前端给物理像素),
/// 其他平台原样返回。只能在 Qt 主线程上调用。
pub fn native_to_logical(rect: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let mut out = [rect.0, rect.1, rect.2, rect.3];
    // SAFETY: 在 Qt 主线程上;out 有 4 个元素。
    unsafe { pinshuo_native_to_logical(rect.0, rect.1, rect.2, rect.3, out.as_mut_ptr()) };
    (out[0], out[1], out[2], out[3])
}
