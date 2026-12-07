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
}
