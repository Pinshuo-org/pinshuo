// pinshuo-proxy.exe:Windows 前端的代理进程(决策 0015)。
//
// TSF 的 DLL 会被加载进每个应用,不能带 gRPC;它只通过命名管道把按键交给这个进程,
// 这里链接 pinshuo_core,用同一套 PinyinController 和 GatewaySession 连 Gateway。每个用户一个代理(单实例)。
//
// Gateway 地址:环境变量 PINSHUO_GATEWAY_ADDR,没有就读配置文件 %APPDATA%\pinshuo\gateway-addr 的第一行。
// 都没有时明确报错退出,不用默认地址凑合(决策 0002 的阻塞条件)。
#include <windows.h>

#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <string>

#include "config-files.h"
#include "gateway-address.h"
#include "gateway-connection.h"
#include "pinyin-client.h"
#include "proxy-server.h"

namespace {

constexpr std::chrono::milliseconds kCallTimeout{700};
constexpr std::chrono::milliseconds kSpeechCallTimeout{1500};
constexpr std::chrono::milliseconds kCapabilityTimeout{2000};

pinshuo::tsf::MainLoop *g_loop = nullptr;

BOOL WINAPI onConsoleEvent(DWORD) {
    if (g_loop) g_loop->quit();
    return TRUE;
}

} // namespace

int main(int argc, char **argv) {
    std::wstring pipeName; // 空 = 当前用户的默认管道
    // 测试用:环境变量 PINSHUO_TSF_PIPE 与 DLL 一侧同义(见 pipe-io.h),指定它就是一个独立的测试代理,不占单实例。
    {
        wchar_t fromEnv[256];
        const DWORD n = GetEnvironmentVariableW(L"PINSHUO_TSF_PIPE", fromEnv, 256);
        if (n > 0 && n < 256) pipeName.assign(fromEnv, n);
    }
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        if (a == "--pipe" && i + 1 < argc) {
            const std::string v = argv[++i];
            pipeName.assign(v.begin(), v.end());
        }
    }

    // 单实例:同一登录会话里只有一个代理。测试用 --pipe 时跳过(它用自己的管道名)。
    HANDLE instance = nullptr;
    if (pipeName.empty()) {
        instance = CreateMutexW(nullptr, TRUE, (L"Local\\pinshuo-tsf-proxy-" + pinshuo::tsf::currentUserSid()).c_str());
        if (GetLastError() == ERROR_ALREADY_EXISTS) return 0;
    }

    std::string raw;
    if (const char *env = std::getenv(pinshuo::kGatewayAddrEnv); env && *env) {
        raw = env;
    } else if (std::string text; pinshuo::readConfigFile("gateway-addr", &text)) {
        raw = text.substr(0, text.find_first_of("\r\n"));
    }
    pinshuo::GatewayAddress address;
    std::string error;
    if (!pinshuo::parseGatewayAddress(raw.empty() ? nullptr : raw.c_str(), &address, &error)) {
        std::fprintf(stderr, "pinshuo-proxy: not started: %s\n", error.c_str());
        return 1;
    }
    auto client = std::make_shared<pinshuo::PinyinClient>(pinshuo::GatewayConnection(address), kCallTimeout, kSpeechCallTimeout);
    pinshuo::client::v1::GetCapabilitiesResponse response;
    if (!client->connection().getCapabilities(kCapabilityTimeout, &response, &error)) {
        // 能力未知不是启动失败:输入照常进行,按键时再经 Gateway 判断。
        std::fprintf(stderr, "pinshuo-proxy: gateway capabilities unknown: %s\n", error.c_str());
    }

    pinshuo::tsf::MainLoop loop;
    g_loop = &loop;
    SetConsoleCtrlHandler(onConsoleEvent, TRUE);
    pinshuo::tsf::ProxyServer server(loop, client, pipeName);
    if (!server.start(&error)) {
        std::fprintf(stderr, "pinshuo-proxy: %s\n", error.c_str());
        return 1;
    }
    std::fprintf(stderr, "pinshuo-proxy: listening\n");
    loop.run();
    server.stop();
    if (instance) CloseHandle(instance);
    return 0;
}
