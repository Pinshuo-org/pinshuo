// 桌面测试:在真实的 Windows 桌面会话里,让真的 TSF 把键送进真的 pinshuo-tsf.dll,经真的代理连假 Gateway。
//
// 本进程开一个带编辑框的窗口,只对本进程激活拼说输入法(TF_IPPMF_FORPROCESS,不改用户的默认输入法),
// 用 SendInput 敲 n i h a o 和 1,读回编辑框文字,断言组合、候选窗、上屏。需要先注册 DLL(regsvr32,管理员),
// 并且一个假 Gateway 在运行(fake-gateway.exe,见 scripts/desktop-test.ps1)。
//
// 用法:desktop-test.exe <Gateway 地址 127.0.0.1:端口> [截图.bmp]
// 在交互式桌面会话里运行(SSH 的会话 0 看不到桌面,SendInput 无效)。
#include <windows.h>

#include <msctf.h>
#include <wrl/client.h>

#include <chrono>
#include <fstream>
#include <iostream>
#include <string>

#include "guids.h"

namespace {

using Microsoft::WRL::ComPtr;

int failures = 0;
HWND g_edit = nullptr;

void check(bool ok, const std::string &what) {
    std::wcout.flush();
    std::cout << (ok ? "PASS " : "FAIL ") << what << std::endl;
    if (!ok) ++failures;
}

void pump(int ms) {
    const ULONGLONG until = GetTickCount64() + ms;
    while (GetTickCount64() < until) {
        MSG msg;
        while (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Sleep(5);
    }
}

std::wstring editText() {
    const int n = GetWindowTextLengthW(g_edit);
    std::wstring s(n + 1, L'\0');
    GetWindowTextW(g_edit, s.data(), n + 1);
    s.resize(n);
    return s;
}

void tapKey(WORD vk) {
    INPUT in[2] = {};
    const WORD scan = static_cast<WORD>(MapVirtualKeyW(vk, MAPVK_VK_TO_VSC));
    in[0].type = INPUT_KEYBOARD;
    in[0].ki.wVk = vk;
    in[0].ki.wScan = scan;
    in[1] = in[0];
    in[1].ki.dwFlags = KEYEVENTF_KEYUP;
    SendInput(2, in, sizeof(INPUT));
    pump(250); // 每个键给 TSF、代理、Gateway 一个往返
}

LRESULT CALLBACK wndProc(HWND h, UINT m, WPARAM w, LPARAM l) {
    if (m == WM_DESTROY) PostQuitMessage(0);
    return DefWindowProcW(h, m, w, l);
}

// 整个主屏截成 BMP(24 位),给人看效果。
void saveScreenshot(const std::wstring &path) {
    const int w = GetSystemMetrics(SM_CXSCREEN), h = GetSystemMetrics(SM_CYSCREEN);
    HDC screen = GetDC(nullptr);
    HDC mem = CreateCompatibleDC(screen);
    HBITMAP bmp = CreateCompatibleBitmap(screen, w, h);
    SelectObject(mem, bmp);
    BitBlt(mem, 0, 0, w, h, screen, 0, 0, SRCCOPY | CAPTUREBLT);
    BITMAPINFOHEADER bi{};
    bi.biSize = sizeof(bi);
    bi.biWidth = w;
    bi.biHeight = -h;
    bi.biPlanes = 1;
    bi.biBitCount = 24;
    const size_t stride = ((static_cast<size_t>(w) * 3 + 3) / 4) * 4;
    std::string pixels(stride * h, '\0');
    GetDIBits(mem, bmp, 0, h, pixels.data(), reinterpret_cast<BITMAPINFO *>(&bi), DIB_RGB_COLORS);
    BITMAPFILEHEADER fh{};
    fh.bfType = 0x4d42;
    fh.bfOffBits = sizeof(fh) + sizeof(bi);
    fh.bfSize = static_cast<DWORD>(fh.bfOffBits + pixels.size());
    std::ofstream out(path, std::ios::binary);
    out.write(reinterpret_cast<const char *>(&fh), sizeof(fh));
    out.write(reinterpret_cast<const char *>(&bi), sizeof(bi));
    out.write(pixels.data(), static_cast<std::streamsize>(pixels.size()));
    DeleteObject(bmp);
    DeleteDC(mem);
    ReleaseDC(nullptr, screen);
}

bool candidateWindowVisible() {
    HWND w = FindWindowW(L"PinshuoCandidateWindow", nullptr);
    return w && IsWindowVisible(w);
}

} // namespace

int wmain(int argc, wchar_t **argv) {
    if (argc < 2) {
        std::cerr << "usage: desktop-test <gateway 127.0.0.1:port> [screenshot.bmp]\n";
        return 2;
    }
    const std::wstring gateway = argv[1];
    const std::wstring shot = argc > 2 ? argv[2] : L"";
    // 代理由 DLL 在第一次按键时拉起,继承本进程的环境:指向假 Gateway,并用独立的管道名,不碰用户自己的代理。
    SetEnvironmentVariableW(L"PINSHUO_GATEWAY_ADDR", gateway.c_str());
    const std::wstring pipe = L"\\\\.\\pipe\\pinshuo-tsf-desktop-test-" + std::to_wstring(GetCurrentProcessId());
    SetEnvironmentVariableW(L"PINSHUO_TSF_PIPE", pipe.c_str());

    if (FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) return 3;

    WNDCLASSW wc{};
    wc.lpfnWndProc = wndProc;
    wc.hInstance = GetModuleHandleW(nullptr);
    wc.lpszClassName = L"PinshuoDesktopTest";
    wc.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    wc.hbrBackground = reinterpret_cast<HBRUSH>(COLOR_WINDOW + 1);
    RegisterClassW(&wc);
    HWND top = CreateWindowW(L"PinshuoDesktopTest", L"Pinshuo TSF desktop test", WS_OVERLAPPEDWINDOW | WS_VISIBLE, 200, 200, 640, 220, nullptr,
                             nullptr, wc.hInstance, nullptr);
    g_edit = CreateWindowW(L"EDIT", L"", WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL, 20, 20, 580, 40, top, nullptr, wc.hInstance, nullptr);
    HFONT font = CreateFontW(-28, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, L"Microsoft YaHei UI");
    SendMessageW(g_edit, WM_SETFONT, reinterpret_cast<WPARAM>(font), TRUE);
    ShowWindow(top, SW_SHOW);
    // 抢到前台:模拟一次 Alt 轻敲解除前台锁,再设焦点。
    keybd_event(VK_MENU, 0, 0, 0);
    keybd_event(VK_MENU, 0, KEYEVENTF_KEYUP, 0);
    SetForegroundWindow(top);
    SetFocus(g_edit);
    pump(500);
    check(GetForegroundWindow() == top, "the test window is in the foreground");

    ComPtr<ITfInputProcessorProfileMgr> profiles;
    HRESULT hr = CoCreateInstance(CLSID_TF_InputProcessorProfiles, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&profiles));
    check(SUCCEEDED(hr), "TSF profile manager is available");
    if (FAILED(hr)) return 1;
    hr = profiles->ActivateProfile(TF_PROFILETYPE_INPUTPROCESSOR, kPinshuoLangId, CLSID_PinshuoTextService, GUID_PinshuoProfile, nullptr,
                                   TF_IPPMF_FORPROCESS | TF_IPPMF_ENABLEPROFILE);
    check(SUCCEEDED(hr), "ActivateProfile for this process succeeds (hr=" + std::to_string(static_cast<long>(hr)) + ")");
    pump(1500); // TIP 加载、应用把焦点交给它

    for (char c : std::string("nihao")) tapKey(static_cast<WORD>(c - 'a' + 'A'));
    pump(300);
    check(editText() == L"nihao", "the composition (pinyin preedit) is in the edit box");
    check(candidateWindowVisible(), "the candidate window is visible while composing");
    if (!shot.empty()) {
        saveScreenshot(shot);
    }

    tapKey('1');
    pump(300);
    check(editText() == L"你好", "digit 1 commits \"你好\" into the edit box");
    check(!candidateWindowVisible(), "the candidate window is hidden after the commit");

    // 没有组合时空格交还应用:编辑框里多一个空格。
    tapKey(VK_SPACE);
    check(editText() == L"你好 ", "with no composition, space reaches the application");

    DestroyWindow(top);
    pump(100);
    CoUninitialize();
    std::cout << (failures == 0 ? "ALL PASS" : "FAILURES: " + std::to_string(failures)) << std::endl;
    return failures == 0 ? 0 : 1;
}
