#include "candidate-window.h"

namespace pinshuo::tsf {
namespace {

constexpr wchar_t kClassName[] = L"PinshuoCandidateWindow";
constexpr int kPadX = 10;
constexpr int kPadY = 6;
constexpr int kGap = 14;

extern "C" IMAGE_DOS_HEADER __ImageBase;

HINSTANCE thisModule() { return reinterpret_cast<HINSTANCE>(&__ImageBase); }

} // namespace

CandidateWindow::CandidateWindow(std::function<void(uint32_t)> onPick) : onPick_(std::move(onPick)) {}

CandidateWindow::~CandidateWindow() {
    if (hwnd_) DestroyWindow(hwnd_);
    if (font_) DeleteObject(font_);
}

bool CandidateWindow::ensureWindow() {
    if (hwnd_) return true;
    static bool registered = false;
    if (!registered) {
        WNDCLASSEXW wc{};
        wc.cbSize = sizeof(wc);
        wc.lpfnWndProc = &CandidateWindow::wndProc;
        wc.hInstance = thisModule();
        wc.hCursor = LoadCursorW(nullptr, IDC_ARROW);
        wc.lpszClassName = kClassName;
        wc.style = CS_DROPSHADOW;
        if (!RegisterClassExW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return false;
        registered = true;
    }
    // 每个显示器各自缩放:窗口按每显示器 DPI 感知创建,坐标直接用 TSF 给的屏幕像素。
    const DPI_AWARENESS_CONTEXT old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    hwnd_ = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, kClassName, L"", WS_POPUP, 0, 0, 10, 10, nullptr, nullptr,
                            thisModule(), this);
    if (old) SetThreadDpiAwarenessContext(old);
    if (!hwnd_) return false;
    return true;
}

void CandidateWindow::show(const std::vector<std::wstring> &texts, uint32_t highlight, int x, int y) {
    if (texts.empty()) {
        hide();
        return;
    }
    if (!ensureWindow()) return;
    labels_.clear();
    for (size_t i = 0; i < texts.size(); ++i) labels_.push_back(std::to_wstring(i + 1) + L" " + texts[i]);
    highlight_ = highlight < texts.size() ? highlight : 0;

    const UINT dpi = GetDpiForWindow(hwnd_);
    const int fontPx = -MulDiv(18, static_cast<int>(dpi), 96);
    if (font_) DeleteObject(font_);
    font_ = CreateFontW(fontPx, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                        DEFAULT_PITCH | FF_DONTCARE, L"Microsoft YaHei UI");
    HDC dc = GetDC(hwnd_);
    layoutAndPaint(dc, false);
    ReleaseDC(hwnd_, dc);

    // 放不下就往回收:不超出光标所在显示器的工作区。
    const POINT pt{x, y};
    MONITORINFO mi{sizeof(mi)};
    if (GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mi)) {
        if (x + size_.cx > mi.rcWork.right) x = mi.rcWork.right - size_.cx;
        if (x < mi.rcWork.left) x = mi.rcWork.left;
    }
    SetWindowPos(hwnd_, HWND_TOPMOST, x, y, size_.cx, size_.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    InvalidateRect(hwnd_, nullptr, TRUE);
}

void CandidateWindow::hide() {
    if (hwnd_) ShowWindow(hwnd_, SW_HIDE);
}

// 排版(paint 为假时只算尺寸和各格矩形)。
void CandidateWindow::layoutAndPaint(HDC dc, bool paint) {
    HGDIOBJ old = SelectObject(dc, font_);
    cells_.clear();
    int x = kPadX;
    int height = 0;
    for (const std::wstring &label : labels_) {
        SIZE s{};
        GetTextExtentPoint32W(dc, label.c_str(), static_cast<int>(label.size()), &s);
        cells_.push_back(RECT{x - 4, kPadY - 2, x + s.cx + 4, kPadY + s.cy + 2});
        x += s.cx + kGap;
        if (s.cy > height) height = s.cy;
    }
    size_.cx = x - kGap + kPadX;
    size_.cy = height + kPadY * 2;
    if (paint) {
        RECT all{0, 0, size_.cx, size_.cy};
        HBRUSH bg = CreateSolidBrush(RGB(250, 250, 250));
        FillRect(dc, &all, bg);
        DeleteObject(bg);
        FrameRect(dc, &all, static_cast<HBRUSH>(GetStockObject(GRAY_BRUSH)));
        SetBkMode(dc, TRANSPARENT);
        for (size_t i = 0; i < labels_.size(); ++i) {
            const bool hot = i == highlight_;
            if (hot) {
                HBRUSH sel = CreateSolidBrush(RGB(0, 120, 215));
                FillRect(dc, &cells_[i], sel);
                DeleteObject(sel);
            }
            SetTextColor(dc, hot ? RGB(255, 255, 255) : RGB(20, 20, 20));
            TextOutW(dc, cells_[i].left + 4, kPadY, labels_[i].c_str(), static_cast<int>(labels_[i].size()));
        }
    }
    SelectObject(dc, old);
}

LRESULT CALLBACK CandidateWindow::wndProc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    CandidateWindow *self = reinterpret_cast<CandidateWindow *>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    if (msg == WM_NCCREATE) {
        self = static_cast<CandidateWindow *>(reinterpret_cast<CREATESTRUCTW *>(lp)->lpCreateParams);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(self));
        self->hwnd_ = hwnd; // CreateWindowEx 还没返回,窗口过程里先要用
    }
    if (self) {
        if (msg == WM_NCDESTROY) {
            self->hwnd_ = nullptr;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        } else {
            return self->handle(hwnd, msg, wp, lp);
        }
    }
    return DefWindowProcW(hwnd, msg, wp, lp);
}

LRESULT CandidateWindow::handle(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    switch (msg) {
    case WM_MOUSEACTIVATE:
        return MA_NOACTIVATE; // 点候选不能抢走应用的焦点
    case WM_ERASEBKGND:
        return 1;
    case WM_PAINT: {
        PAINTSTRUCT ps;
        HDC dc = BeginPaint(hwnd, &ps);
        layoutAndPaint(dc, true);
        EndPaint(hwnd, &ps);
        return 0;
    }
    case WM_LBUTTONDOWN: {
        const POINT pt{static_cast<short>(LOWORD(lp)), static_cast<short>(HIWORD(lp))};
        for (size_t i = 0; i < cells_.size(); ++i) {
            if (PtInRect(&cells_[i], pt)) {
                if (onPick_) onPick_(static_cast<uint32_t>(i));
                break;
            }
        }
        return 0;
    }
    default:
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
}

} // namespace pinshuo::tsf
