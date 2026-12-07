// 画给用户看的拼音状态,拼音控制器和候选卡片视图共用。框架无关。
#pragma once

#include <cstdint>
#include <string>

#include "pinyin-client.h"

namespace pinshuo {

struct PinyinView {
    bool composing = false;
    std::string preedit;
    uint32_t cursor = 0; // 字节偏移,在 preedit 范围内
    CandidatePageView page; // 当前页,由 Gateway 给出;翻页和高亮都由 Gateway 决定
    // 系统自带的预编辑和候选窗此刻要不要画。界面辅助进程确认显示了候选卡片(并且能取代系统界面)时为假:
    // 适配层这时不画预编辑和候选窗(composing 为真也一样),卡片替它们画。辅助进程不可用或没确认时为真。
    bool systemUi = true;
};

// 光标矩形,全局逻辑像素,原点在虚拟桌面左上角(契约 protocol/ui/ui.proto 的坐标约定)。
struct CaretRect {
    float x = 0;
    float y = 0;
    float width = 0;
    float height = 0;
};

} // namespace pinshuo
