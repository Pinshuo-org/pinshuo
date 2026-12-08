#include "status-watcher.h"

#include <cstdlib>
#include <utility>

#include <grpcpp/client_context.h>

#include "ui-client.h"

namespace pinshuo {

namespace {

bool envOff(const char *name) {
    const char *raw = std::getenv(name);
    if (!raw) return false;
    const std::string value(raw);
    return value == "off" || value == "0" || value == "false" || value == "no";
}

} // namespace

ui::v1::ServiceOverview toServiceOverview(const client::v1::StatusOverview &status) {
    ui::v1::ServiceOverview overview;
    overview.set_gateway(ui::v1::GATEWAY_LINK_CONNECTED);
    *overview.mutable_capabilities() = status.capabilities();
    *overview.mutable_backends() = status.backends();
    return overview;
}

ui::v1::ServiceOverview unreachableOverview(const std::string &detail) {
    ui::v1::ServiceOverview overview;
    overview.set_gateway(ui::v1::GATEWAY_LINK_UNREACHABLE);
    overview.set_detail(detail);
    return overview;
}

StatusWatcher::StatusWatcher(const GatewayAddress &address, Sink sink, std::chrono::milliseconds retryDelay,
                             std::chrono::milliseconds pollInterval)
    : connection_(address), sink_(std::move(sink)), retryDelay_(retryDelay), pollInterval_(pollInterval) {
    worker_ = std::thread([this] { run(); });
}

StatusWatcher::~StatusWatcher() {
    {
        std::lock_guard<std::mutex> lock(mu_);
        stop_ = true;
        if (context_) context_->TryCancel();
    }
    cv_.notify_all();
    if (worker_.joinable()) worker_.join();
}

bool StatusWatcher::sleepFor(std::chrono::milliseconds delay) {
    std::unique_lock<std::mutex> lock(mu_);
    cv_.wait_for(lock, delay, [this] { return stop_; });
    return !stop_;
}

void StatusWatcher::notify(const ui::v1::ServiceOverview &overview) {
    // 合并重复:连不上时每次重试都会走到这里,内容不变就不再通知。CONNECTED 总是通知(流里每条都是变化)。
    std::string key = overview.gateway() == ui::v1::GATEWAY_LINK_UNREACHABLE ? "unreachable:" + overview.detail() : std::string();
    if (!key.empty()) {
        if (key == lastKey_) return;
        lastKey_ = key;
    } else {
        lastKey_.clear();
    }
    if (sink_) sink_(overview);
}

bool StatusWatcher::watchOnce(bool *unimplemented, std::string *detail) {
    grpc::ClientContext context;
    {
        std::lock_guard<std::mutex> lock(mu_);
        if (stop_) return false;
        context_ = &context;
    }
    const client::v1::WatchStatusRequest request;
    auto reader = connection_.stub().WatchStatus(&context, request);
    bool got = false;
    client::v1::StatusOverview status;
    while (reader->Read(&status)) {
        got = true;
        notify(toServiceOverview(status));
    }
    const grpc::Status result = reader->Finish();
    {
        std::lock_guard<std::mutex> lock(mu_);
        context_ = nullptr;
    }
    *unimplemented = result.error_code() == grpc::StatusCode::UNIMPLEMENTED;
    if (result.error_code() == grpc::StatusCode::UNAVAILABLE) {
        *detail = "连不上 Gateway";
    } else if (result.error_code() == grpc::StatusCode::CANCELLED) {
        *detail = "状态流已取消";
    } else {
        *detail = "状态流中断(gRPC " + std::to_string(static_cast<int>(result.error_code())) + ")";
    }
    return got;
}

void StatusWatcher::pollOnce() {
    // 老的 Gateway:只有 GetCapabilities。后端列表可能为空,托盘照样能显示能力。
    client::v1::GetCapabilitiesResponse response;
    std::string error;
    if (!connection_.getCapabilities(std::chrono::seconds(2), &response, &error)) {
        notify(unreachableOverview("连不上 Gateway"));
        return;
    }
    client::v1::StatusOverview status;
    status.set_protocol_version(response.protocol_version());
    *status.mutable_capabilities() = response.capabilities();
    *status.mutable_backends() = response.backends();
    notify(toServiceOverview(status));
}

void StatusWatcher::run() {
    bool polling = false;
    while (true) {
        {
            std::lock_guard<std::mutex> lock(mu_);
            if (stop_) return;
        }
        if (polling) {
            pollOnce();
            if (!sleepFor(pollInterval_)) return;
            continue;
        }
        bool unimplemented = false;
        std::string detail;
        watchOnce(&unimplemented, &detail);
        {
            std::lock_guard<std::mutex> lock(mu_);
            if (stop_) return;
        }
        if (unimplemented) {
            polling = true;
            continue;
        }
        // 流结束或没连上:Gateway 在这一刻不在线(服务端正常关流也一样,它在关闭)。
        notify(unreachableOverview(detail));
        if (!sleepFor(retryDelay_)) return;
    }
}

StatusWatcher *StatusWatcher::startShared(const std::string &frontendId) {
    if (envOff("PINSHUO_UI") || envOff("PINSHUO_UI_TRAY")) return nullptr;
    // 先建 UiClient、后建监视:静态对象反向销毁,监视(它的线程会用 UiClient)先于 UiClient 结束。
    UiClient *ui = UiClient::shared(frontendId);
    static std::mutex startMu;
    static std::unique_ptr<StatusWatcher> holder;
    static bool tried = false;
    std::lock_guard<std::mutex> lock(startMu);
    if (tried) return holder.get();
    tried = true;
    if (!ui) return nullptr;
    GatewayAddress address;
    std::string error;
    if (!parseGatewayAddress(std::getenv(kGatewayAddrEnv), &address, &error)) return nullptr;
    holder = std::make_unique<StatusWatcher>(address, [ui](const ui::v1::ServiceOverview &overview) {
        ui->setServiceOverview(overview);
    });
    return holder.get();
}

} // namespace pinshuo
