// 常驻的 Gateway 状态监视:在后台线程里读 Gateway 的 WatchStatus 流(不需要会话),把"Gateway 是否在线、各能力和各后端的状态"
// 整理成界面协议的 ServiceOverview,交给订阅者(通常是 UiClient::setServiceOverview,由它转给辅助进程的托盘)。
//
// 规则:
//   - 流在读、收到状态:gateway = CONNECTED,带最近一次完整的能力和后端状态。
//   - 连不上、流中断或读出错:gateway = UNREACHABLE,不带能力和后端(旧数据不能当新的显示);短暂等待后重连。
//     同一个原因反复失败只通知一次,不会每次重试都刷一遍。
//   - 老的 Gateway 没有 WatchStatus(UNIMPLEMENTED):退回按间隔调用 GetCapabilities。那时拿到的状态可能没有后端列表。
//   - 日志和通知里不含识别文字;detail 是固定短语。
//
// 线程:构造时起一个后台线程;sink 在这个线程里被调用,订阅者自己决定要不要换线程。析构取消当前的读并等线程结束。
#pragma once

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <functional>
#include <memory>
#include <mutex>
#include <string>
#include <thread>

#include <grpcpp/client_context.h>

#include "gateway-address.h"
#include "gateway-connection.h"
#include "ui/ui.pb.h"

namespace pinshuo {

// Gateway 状态流的消息转成界面协议的消息(gateway = CONNECTED)。
ui::v1::ServiceOverview toServiceOverview(const client::v1::StatusOverview &status);
// Gateway 连不上时的消息(gateway = UNREACHABLE,没有能力和后端)。
ui::v1::ServiceOverview unreachableOverview(const std::string &detail);

class StatusWatcher {
public:
    using Sink = std::function<void(const ui::v1::ServiceOverview &)>;

    // retryDelay 是失败后重连前的等待;pollInterval 只在退回 GetCapabilities 轮询时用。
    StatusWatcher(const GatewayAddress &address, Sink sink, std::chrono::milliseconds retryDelay = std::chrono::seconds(2),
                  std::chrono::milliseconds pollInterval = std::chrono::seconds(5));
    ~StatusWatcher();

    StatusWatcher(const StatusWatcher &) = delete;
    StatusWatcher &operator=(const StatusWatcher &) = delete;

    // 进程内共用的监视。第一次调用决定地址(来自环境变量 PINSHUO_GATEWAY_ADDR,不合法返回 nullptr),
    // 之后的调用返回同一个。状态交给 UiClient::shared(frontendId),并在第一次通知时拉起辅助进程(托盘才会出现)。
    // 环境变量 PINSHUO_UI_TRAY=off 或 PINSHUO_UI=off 时不启动,返回 nullptr。
    static StatusWatcher *startShared(const std::string &frontendId);

private:
    void run();
    // 读一次流直到它结束。返回 true 表示收到过至少一条状态;*unimplemented 表示 Gateway 没有 WatchStatus。
    bool watchOnce(bool *unimplemented, std::string *detail);
    void pollOnce();
    void notify(const ui::v1::ServiceOverview &overview);
    // 睡 delay,被 stop 唤醒就提前返回。返回 false 表示该退出了。
    bool sleepFor(std::chrono::milliseconds delay);

    GatewayConnection connection_;
    Sink sink_;
    const std::chrono::milliseconds retryDelay_;
    const std::chrono::milliseconds pollInterval_;
    std::mutex mu_;
    std::condition_variable cv_;
    bool stop_ = false;
    grpc::ClientContext *context_ = nullptr;  // 当前流的上下文,析构时取消(持有 mu_ 时读写)
    std::string lastKey_;      // 上次通知的内容的摘要,用来合并重复的 UNREACHABLE
    std::thread worker_;
};

} // namespace pinshuo
