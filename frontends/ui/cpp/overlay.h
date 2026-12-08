// 覆盖层窗口的平台薄壳(决策 0005 第 4 点):不抢焦点、置顶、按全局坐标摆放。
//
// 模式:
//   0  普通窗口。拿不到覆盖层能力(没有 layer-shell 的 Wayland 合成器、offscreen 等),辅助进程如实报告 overlay=false。
//   1  Wayland + wlr-layer-shell(KDE、sway、wlroots 系):overlay 层,键盘交互 none,锚在左上,用边距摆放。
//   2  X11:绕过窗口管理器的置顶窗口,直接设位置。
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

// 面板窗口(悬浮工具栏和它的幽灵):按 QML 里的 objectName 找窗口。
// layer-shell 模式:Top 层、锚左上、排他区 0、无键盘焦点;位置是相对所在屏幕左上角的边距。X11 模式:按全局坐标摆。其他模式什么也不做。
void pinshuo_panel_attach(const char *name);
// 摆到名为 screen 的屏幕上的 (left, top);对不上名字用主屏。换输出时窗口会先收起再换,之后若原来是显示的会重新显示。
void pinshuo_panel_place(const char *name, const char *screen, std::int32_t left, std::int32_t top);
void pinshuo_panel_show(const char *name, bool visible);
// 请求一帧,让新的边距在下一次表面提交里到达合成器。
void pinshuo_panel_request_update(const char *name);
}
