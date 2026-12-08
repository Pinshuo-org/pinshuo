// 候选窗:DLL 里用 GDI 画的一条横排。不抢焦点、置顶、点击选词。
// Windows 的 TSF 没有系统自带的候选窗(UILess 是另一回事),输入法要自己画;决策 0005 的界面辅助进程移植到 Windows 之前,画在这里。
#pragma once

#include <windows.h>

#include <functional>
#include <string>
#include <vector>

namespace pinshuo::tsf {

class CandidateWindow {
public:
    // onPick:鼠标点中候选(页内行号)。
    explicit CandidateWindow(std::function<void(uint32_t)> onPick);
    ~CandidateWindow();

    // 显示候选,左上角放在屏幕坐标 (x, y)(通常是光标下沿)。texts 为空等于隐藏。
    void show(const std::vector<std::wstring> &texts, uint32_t highlight, int x, int y);
    void hide();
    bool visible() const { return hwnd_ && IsWindowVisible(hwnd_); }

private:
    static LRESULT CALLBACK wndProc(HWND, UINT, WPARAM, LPARAM);
    LRESULT handle(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp);
    bool ensureWindow();
    void layoutAndPaint(HDC dc, bool paint);

    HWND hwnd_ = nullptr;
    HFONT font_ = nullptr;
    std::vector<std::wstring> labels_; // "1 你好"
    std::vector<RECT> cells_;
    uint32_t highlight_ = 0;
    SIZE size_{};
    std::function<void(uint32_t)> onPick_;
};

} // namespace pinshuo::tsf
