// 覆盖层窗口的平台薄壳(决策 0005 第 4 点):不抢焦点、置顶、按全局坐标摆放。
//
// 模式:
//   0  普通窗口。拿不到覆盖层能力(没有 layer-shell 的 Wayland 合成器、offscreen 等),辅助进程如实报告 overlay=false。
//   1  Wayland + wlr-layer-shell(KDE、sway、wlroots 系):overlay 层,键盘交互 none,锚在左上,用边距摆放。
//   2  X11:绕过窗口管理器的置顶窗口,直接设位置。
//   3  Windows:Qt 的工具窗口 + 置顶 + 不接受焦点(扩展样式 TOOLWINDOW、TOPMOST、NOACTIVATE),直接设位置。
#pragma once

#include <cstdint>

// C 链接:Rust 一侧用 extern "C" 直接声明,不经过 cxx 桥。
extern "C" {

// QGuiApplication 创建之前调用:看环境和合成器,决定模式。返回模式号。
std::int32_t pinshuo_overlay_prepare();
// 引擎加载完 QML 之后调用一次:找到界面窗口,按模式配置覆盖层属性。
void pinshuo_overlay_attach();
// 把窗口左上角摆到全局逻辑坐标 (x, y)(与 QScreen::geometry 同一坐标系)。
void pinshuo_overlay_move(std::int32_t x, std::int32_t y);

// 鼠标指针的全局逻辑坐标(QCursor::pos)。
void pinshuo_cursor_pos(std::int32_t *x, std::int32_t *y);

// 面板窗口(悬浮工具栏和它的幽灵):按 QML 里的 objectName 找窗口。
// layer-shell 模式:Top 层、锚左上、排他区 0、无键盘焦点;位置是相对所在屏幕左上角的边距。X11 模式:按全局坐标摆。其他模式什么也不做。
void pinshuo_panel_attach(const char *name);
// 摆到名为 screen 的屏幕上的 (left, top);对不上名字用主屏。换输出时窗口会先收起再换,之后若原来是显示的会重新显示。
void pinshuo_panel_place(const char *name, const char *screen, std::int32_t left, std::int32_t top);
void pinshuo_panel_show(const char *name, bool visible);
// 请求一帧,让新的边距在下一次表面提交里到达合成器。
void pinshuo_panel_request_update(const char *name);

// 弹出面板(托盘状态面板):按 objectName 找窗口。要能点击、在失去焦点时自己收起,所以不同于上面的工具栏:
// layer-shell 模式下键盘交互是 OnDemand(点它才拿焦点,不抢输入法所在应用的焦点)。窗口在 QML 里已创建、还没显示时调用。
void pinshuo_popup_attach(const char *name);
// 显示前摆放。锚点矩形 (ax, ay, aw, ah) 是托盘图标的全局逻辑坐标;aw 或 ah 不大于 0 表示托盘没有报告位置(StatusNotifier 在
// Wayland 上就是这样)。有锚点:面板摆在图标上方或下方、水平居中并夹进屏幕;没有:layer-shell 里贴所在输出的右下角(避开 KDE 面板的
// 排他区),X11 里贴主屏可用区的右下角,其他模式交给窗口系统。窗口大小取窗口当前的宽高。
void pinshuo_popup_place(const char *name, std::int32_t ax, std::int32_t ay, std::int32_t aw, std::int32_t ah);
}
