// DLL 一侧的代理客户端:连管道、必要时拉起 pinshuo-proxy.exe、同步请求与应答。
// 这里不用 gRPC,也不用 protobuf:DLL 会进入每个应用的进程(决策 0005、0015)。
#pragma once

#include <windows.h>

#include <memory>
#include <string>
#include <vector>

#include "../ipc.h"
#include "../pipe-io.h"

namespace pinshuo::tsf {

struct Effect {
    bool isRender = false;
    RenderState render;
    std::string commit;
};

struct Reply {
    bool eaten = false;
    std::vector<Effect> effects;
};

class ProxyClient {
public:
    ProxyClient() = default;

    // 请求;失败(连不上、超时、协议错误)返回 false,连接随之关闭,下次请求重连。
    bool key(uint32_t keysym, uint32_t mods, bool release, bool probe, Reply *out);
    bool focus(bool in, Reply *out);
    bool reset(Reply *out);
    bool pickRow(uint32_t row, Reply *out);
    void close();
    // 已经连着。失焦、重置这类"通知"只在连着时才发:没连着说明这个应用还没用过拼说,不要为它拉起代理。
    bool connected() const { return io_ != nullptr; }

private:
    bool ensureConnected();
    bool request(const std::string &frame, Reply *out);
    bool launchProxy();

    std::unique_ptr<PipeIo> io_;
    ULONGLONG lastLaunch_ = 0;
    ULONGLONG retryAfter_ = 0; // 连接失败后一段时间内不再尝试,免得代理起不来时每个按键都卡在这里
};

} // namespace pinshuo::tsf
