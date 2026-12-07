// fcitx5 插件入口。F0 只做三件事:读取 PINSHUO_GATEWAY_ADDR、连到 Gateway、发起一次能力查询。
// 拼音(F1)和语音(F2)在 GatewayConnection 之上加输入引擎。
#include <chrono>
#include <cstdlib>
#include <string>

#include <fcitx-utils/log.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/addonmanager.h>

#include "gateway-address.h"
#include "gateway-connection.h"

namespace pinshuo {
namespace {

// 本机 Gateway 应当很快回答。超时只让能力状态未知,输入照常进行。
constexpr std::chrono::milliseconds kCapabilityTimeout{2000};

std::string describeCapabilities(const client::v1::GetCapabilitiesResponse &response) {
    std::string text;
    for (const auto &status : response.capabilities()) {
        if (!text.empty()) text += ' ';
        text += client::v1::Capability_Name(status.capability()) + "=" + client::v1::ServiceState_Name(status.state());
    }
    return text;
}

class PinshuoAddon : public fcitx::AddonInstance {
public:
    explicit PinshuoAddon(const GatewayAddress &address) : connection_(address) {
        FCITX_INFO() << "pinshuo: loaded";
        client::v1::GetCapabilitiesResponse response;
        std::string error;
        if (!connection_.getCapabilities(kCapabilityTimeout, &response, &error)) {
            // 能力未知不是加载失败:前端仍然加载,等 F1/F2 再处理重连和降级。
            FCITX_WARN() << "pinshuo: gateway capabilities unknown: " << error;
            return;
        }
        FCITX_INFO() << "pinshuo: gateway capabilities " << describeCapabilities(response);
    }

private:
    GatewayConnection connection_;
};

class PinshuoFactory : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *) override {
        GatewayAddress address;
        std::string error;
        if (!parseGatewayAddress(std::getenv(kGatewayAddrEnv), &address, &error)) {
            // 拒绝加载:没有 Gateway 地址的前端要明确报错,不用默认地址凑合运行。
            FCITX_ERROR() << "pinshuo: not loaded: " << error;
            return nullptr;
        }
        return new PinshuoAddon(address);
    }
};

} // namespace
} // namespace pinshuo

FCITX_ADDON_FACTORY(pinshuo::PinshuoFactory)
