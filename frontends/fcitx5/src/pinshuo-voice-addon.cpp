// pinshuo-voice 的 fcitx5 插件入口。读取 PINSHUO_GATEWAY_ADDR,缺失或无效时拒绝加载;否则创建全局语音插件(VoiceAddon)。
#include <cstdlib>
#include <string>

#include <fcitx-utils/log.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addonmanager.h>

#include "gateway-address.h"
#include "voice-addon.h"

namespace pinshuo {
namespace {

class PinshuoVoiceFactory : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
        GatewayAddress address;
        std::string error;
        if (!parseGatewayAddress(std::getenv(kGatewayAddrEnv), &address, &error)) {
            FCITX_ERROR() << "pinshuo-voice: not loaded: " << error;
            return nullptr;
        }
        return new VoiceAddon(manager->instance(), address);
    }
};

} // namespace
} // namespace pinshuo

FCITX_ADDON_FACTORY(pinshuo::PinshuoVoiceFactory)
