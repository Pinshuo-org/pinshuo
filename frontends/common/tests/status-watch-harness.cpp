// Gateway 状态监视(StatusWatcher)和托盘状态转发(UiClient::setServiceOverview)的测试,不含任何输入法框架。
//
// Gateway 是 tests/fake-gateway 的真 gRPC 服务端(WatchStatus 流可推、可关、可假装是老的 Gateway),
// 界面辅助进程是 tests/fake-helper 的真 gRPC 服务端,所以走的是和插件一样的流。
//
// 用法:status-watch-harness <场景>   场景名见 kScenarios;每个场景一个进程。
#include <chrono>
#include <cstdlib>
#include <fstream>
#include <functional>
#include <iostream>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include <sys/stat.h>
#include <unistd.h>

#include "fake-gateway.h"
#include "fake-helper.h"
#include "status-watcher.h"
#include "ui-client.h"
#include "watchdog.h"

namespace {

namespace pb = pinshuo::client::v1;
namespace ui = pinshuo::ui::v1;
using pinshuo::test::FakeGateway;
using pinshuo::test::FakeHelper;
using namespace std::chrono_literals;

int failures = 0;
void check(bool ok, const char *what) {
    std::cout << (ok ? "PASS " : "FAIL ") << what << "\n";
    if (!ok) ++failures;
}

bool waitFor(const std::function<bool()> &condition, std::chrono::milliseconds limit = 5000ms) {
    const auto deadline = std::chrono::steady_clock::now() + limit;
    while (std::chrono::steady_clock::now() < deadline) {
        if (condition()) return true;
        std::this_thread::sleep_for(10ms);
    }
    return condition();
}

struct Dir {
    std::string path;
    Dir() {
        char tmpl[] = "/tmp/pinshuo-status-XXXXXX";
        if (!mkdtemp(tmpl)) {
            std::cout << "FAIL could not create a temp dir\n";
            std::exit(1);
        }
        path = tmpl;
    }
    ~Dir() { rmdir(path.c_str()); }
};

pb::StatusOverview healthy() {
    pb::StatusOverview status;
    status.set_protocol_version(1);
    auto *pinyin = status.add_capabilities();
    pinyin->set_capability(pb::CAPABILITY_PINYIN);
    pinyin->set_state(pb::SERVICE_STATE_AVAILABLE);
    pinyin->set_usable(true);
    auto *speech = status.add_capabilities();
    speech->set_capability(pb::CAPABILITY_SPEECH);
    speech->set_state(pb::SERVICE_STATE_AVAILABLE);
    speech->set_usable(true);
    for (const char *id : {"doubao", "funasr"}) {
        auto *backend = status.add_backends();
        backend->set_backend_id(id);
        backend->set_engine_id(id);
        backend->set_connected(true);
        backend->set_state(pb::SERVICE_STATE_AVAILABLE);
        backend->add_capabilities(pb::CAPABILITY_SPEECH);
    }
    return status;
}

// 收集监视的通知。
struct Collector {
    std::mutex mu;
    std::vector<ui::ServiceOverview> seen;
    pinshuo::StatusWatcher::Sink sink() {
        return [this](const ui::ServiceOverview &overview) {
            std::lock_guard<std::mutex> lock(mu);
            seen.push_back(overview);
        };
    }
    size_t size() {
        std::lock_guard<std::mutex> lock(mu);
        return seen.size();
    }
    ui::ServiceOverview at(size_t i) {
        std::lock_guard<std::mutex> lock(mu);
        return seen.at(i);
    }
    int count(ui::GatewayLink link) {
        std::lock_guard<std::mutex> lock(mu);
        int n = 0;
        for (const auto &o : seen) n += o.gateway() == link ? 1 : 0;
        return n;
    }
};

constexpr auto kFastRetry = 40ms;

// 状态流里的内容原样变成 CONNECTED 的 ServiceOverview。
void forwardsStatus() {
    Dir dir;
    auto gateway = FakeGateway::StartUnix(dir.path + "/gw.sock");
    check(gateway != nullptr, "fake gateway starts");
    gateway->pushStatus(healthy());
    Collector got;
    pinshuo::StatusWatcher watcher({gateway->target()}, got.sink(), kFastRetry);
    check(waitFor([&] { return got.size() >= 1; }), "the first status arrives without any session");
    const auto first = got.at(0);
    check(first.gateway() == ui::GATEWAY_LINK_CONNECTED, "stream data is reported as CONNECTED");
    check(first.capabilities_size() == 2 && first.backends_size() == 2, "capabilities and backends are carried over");
    check(first.backends(0).backend_id() == "doubao" && first.backends(1).backend_id() == "funasr", "backend ids keep their order");

    // 变化:funasr 掉了。
    auto changed = healthy();
    changed.mutable_backends(1)->set_connected(false);
    changed.mutable_backends(1)->set_state(pb::SERVICE_STATE_UNAVAILABLE);
    gateway->pushStatus(changed);
    check(waitFor([&] { return got.size() >= 2; }), "a change is pushed on");
    check(!got.at(got.size() - 1).backends(1).connected(), "the changed backend shows as not connected");
    check(gateway->count("SessionEvents") == 0 && gateway->count("OpenSession") == 0, "no session is opened for watching");
}

// 没有 Gateway:报"连不上",而且重试多次也只报一次。
void gatewayDown() {
    Dir dir;
    Collector got;
    {
        pinshuo::StatusWatcher watcher({"unix:" + dir.path + "/nobody.sock"}, got.sink(), kFastRetry);
        check(waitFor([&] { return got.size() >= 1; }), "an unreachable Gateway is reported");
        std::this_thread::sleep_for(400ms); // 约 10 次重试
    }
    check(got.size() == 1, "repeated failures with the same reason are reported once");
    const auto o = got.at(0);
    check(o.gateway() == ui::GATEWAY_LINK_UNREACHABLE, "gateway = UNREACHABLE");
    check(o.capabilities_size() == 0 && o.backends_size() == 0, "no stale capabilities or backends are carried");
    check(!o.detail().empty(), "there is a short reason");
}

// Gateway 来了又走又回来:CONNECTED、UNREACHABLE、CONNECTED。
void gatewayRestarts() {
    Dir dir;
    auto gateway = FakeGateway::StartUnix(dir.path + "/gw.sock");
    gateway->pushStatus(healthy());
    Collector got;
    pinshuo::StatusWatcher watcher({gateway->target()}, got.sink(), kFastRetry);
    check(waitFor([&] { return got.count(ui::GATEWAY_LINK_CONNECTED) >= 1; }), "connected at first");
    gateway->closeStatus(); // 服务端关流:Gateway 在关闭
    check(waitFor([&] { return got.count(ui::GATEWAY_LINK_UNREACHABLE) >= 1; }), "the stream ending is reported as unreachable");
    auto after = healthy();
    after.mutable_backends(0)->set_connected(false);
    gateway->pushStatus(after);
    check(waitFor([&] { return got.count(ui::GATEWAY_LINK_CONNECTED) >= 2; }), "the watcher reconnects by itself");
    const auto last = got.at(got.size() - 1);
    check(last.gateway() == ui::GATEWAY_LINK_CONNECTED && !last.backends(0).connected(), "and shows the new state, not the old one");
}

// 老的 Gateway 没有 WatchStatus:退回轮询 GetCapabilities,能力照样显示。
void oldGateway() {
    Dir dir;
    auto gateway = FakeGateway::StartUnix(dir.path + "/gw.sock");
    gateway->watchUnimplemented = true;
    Collector got;
    pinshuo::StatusWatcher watcher({gateway->target()}, got.sink(), kFastRetry, 50ms);
    check(waitFor([&] { return got.size() >= 2; }), "capabilities are polled repeatedly");
    const auto o = got.at(0);
    check(o.gateway() == ui::GATEWAY_LINK_CONNECTED && o.capabilities_size() == 2, "the polled capabilities are shown");
    check(gateway->capabilityRequests() >= 2, "GetCapabilities was used");
}

// 析构时流还堵着也要很快返回。
void stopsPromptly() {
    Dir dir;
    auto gateway = FakeGateway::StartUnix(dir.path + "/gw.sock");
    gateway->pushStatus(healthy());
    Collector got;
    auto watcher = std::make_unique<pinshuo::StatusWatcher>(pinshuo::GatewayAddress{gateway->target()}, got.sink(), kFastRetry);
    check(waitFor([&] { return got.size() >= 1; }), "the stream is open");
    const auto start = std::chrono::steady_clock::now();
    watcher.reset();
    check(std::chrono::steady_clock::now() - start < 2s, "destroying the watcher cancels the blocked read");
    check(waitFor([&] { return gateway->watchStreams() == 0; }), "the server side stream ends");
}

struct UiRig {
    Dir dir;
    std::string socket;
    std::unique_ptr<FakeHelper> helper;
    std::unique_ptr<pinshuo::UiClient> client;
    explicit UiRig(bool tray) {
        socket = dir.path + "/ui.sock";
        helper = FakeHelper::Start(socket);
        if (!helper) {
            std::cout << "FAIL fake helper did not start\n";
            std::exit(1);
        }
        helper->tray = tray;
        pinshuo::UiConfig config;
        config.socketPath = socket;
        config.frontendId = "test";
        config.platform = ui::PLATFORM_LINUX_X11;
        client = std::make_unique<pinshuo::UiClient>(config);
    }
    ~UiRig() {
        client.reset();
        helper.reset();
        unlink(socket.c_str());
    }
};

// 监视的通知经 UiClient 到达辅助进程;辅助进程还没连上时先记着,连上就补发。
void reachesTheHelper() {
    UiRig rig(true);
    ui::ServiceOverview before;
    before.set_gateway(ui::GATEWAY_LINK_UNREACHABLE);
    before.set_detail("连不上 Gateway");
    rig.client->setServiceOverview(before); // 首条状态会主动连接辅助进程
    check(waitFor([&] { return rig.client->usable(); }), "the helper connects");
    check(waitFor([&] { return rig.helper->overviews().size() == 1; }), "the remembered overview is sent on connect");
    check(rig.helper->overviews()[0].gateway == ui::GATEWAY_LINK_UNREACHABLE, "it is the unreachable one");
    check(rig.client->supportsTray(), "the helper reported the tray feature");

    ui::ServiceOverview now;
    now.set_gateway(ui::GATEWAY_LINK_CONNECTED);
    *now.add_backends() = healthy().backends(0);
    rig.client->setServiceOverview(now);
    check(waitFor([&] { return rig.helper->overviews().size() == 2; }), "a new overview is sent at once while connected");
    const auto last = rig.helper->overviews()[1];
    check(last.gateway == ui::GATEWAY_LINK_CONNECTED && last.backendIds == std::vector<std::string>{"doubao"}, "with its backends");

    rig.helper.reset();
    if (!waitFor([&] { return !rig.client->usable(); })) {
        check(false, "the stopped helper disconnects");
        return;
    }
    rig.helper = FakeHelper::Start(rig.socket);
    if (!rig.helper) {
        check(false, "the helper restarts");
        return;
    }
    check(waitFor([&] { return !rig.helper->overviews().empty(); }, 10s), "the last overview is resent without a Gateway change or input event");
    const auto restored = rig.helper->overviews();
    check(!restored.empty() && restored.back().backendIds == last.backendIds, "the restarted helper receives the current backends");
}

// 辅助进程不报告 tray(老的或关掉了托盘):什么也不发。
void helperWithoutTray() {
    UiRig rig(false);
    ui::ServiceOverview overview;
    overview.set_gateway(ui::GATEWAY_LINK_CONNECTED);
    rig.client->setServiceOverview(overview);
    rig.client->warmUp();
    check(waitFor([&] { return rig.client->usable(); }), "the helper connects");
    rig.client->setServiceOverview(overview);
    std::this_thread::sleep_for(300ms);
    check(!rig.client->supportsTray(), "no tray feature reported");
    check(rig.helper->overviews().empty(), "no overview is sent to a helper without the tray feature");
}

// 整条链:Gateway -> StatusWatcher -> UiClient -> 辅助进程,Gateway 掉了辅助进程也得知。
void endToEnd() {
    Dir gatewayDir;
    auto gateway = FakeGateway::StartUnix(gatewayDir.path + "/gw.sock");
    gateway->pushStatus(healthy());
    UiRig rig(true);
    rig.client->warmUp();
    check(waitFor([&] { return rig.client->usable(); }), "the helper connects");
    pinshuo::StatusWatcher watcher({gateway->target()}, [&](const ui::ServiceOverview &o) { rig.client->setServiceOverview(o); }, kFastRetry);
    check(waitFor([&] { return !rig.helper->overviews().empty(); }), "the helper gets the Gateway's state");
    check(rig.helper->overviews().back().gateway == ui::GATEWAY_LINK_CONNECTED && rig.helper->overviews().back().backendIds.size() == 2,
          "CONNECTED with both backends");
    gateway->closeStatus();
    check(waitFor([&] { return rig.helper->overviews().back().gateway == ui::GATEWAY_LINK_UNREACHABLE; }),
          "when the Gateway goes away the tray is told it is unreachable");
}

struct Scenario {
    const char *name;
    void (*run)();
};

const Scenario kScenarios[] = {
    {"forwards-status", forwardsStatus}, {"gateway-down", gatewayDown},         {"gateway-restarts", gatewayRestarts},
    {"old-gateway", oldGateway},         {"stops-promptly", stopsPromptly},     {"reaches-the-helper", reachesTheHelper},
    {"helper-without-tray", helperWithoutTray}, {"end-to-end", endToEnd},
};

} // namespace

int main(int argc, char **argv) {
    const std::string name = argc > 1 ? argv[1] : "";
    for (const auto &s : kScenarios) {
        if (name != s.name) continue;
        pinshuo::test::armWatchdog(60);
        s.run();
        pinshuo::test::disarmWatchdog();
        std::cout << (failures == 0 ? "scenario " + name + ": passed" : "scenario " + name + ": " + std::to_string(failures) + " failure(s)") << "\n";
        return failures == 0 ? 0 : 1;
    }
    std::cerr << "unknown scenario: " << name << "\n";
    return 2;
}
