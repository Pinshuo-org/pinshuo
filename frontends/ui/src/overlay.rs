//! 覆盖层窗口的平台薄壳(C++ 一侧见 cpp/overlay.cpp,决策 0005 第 4 点)。

extern "C" {
    fn pinshuo_overlay_prepare() -> i32;
    fn pinshuo_overlay_attach();
    fn pinshuo_overlay_move(x: i32, y: i32);
}

/// 覆盖层模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 普通窗口:没有覆盖层能力。
    None = 0,
    /// Wayland + wlr-layer-shell。
    LayerShell = 1,
    /// X11:绕过窗口管理器的置顶窗口。
    X11 = 2,
}

impl Mode {
    fn from_raw(raw: i32) -> Mode {
        match raw {
            1 => Mode::LayerShell,
            2 => Mode::X11,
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
