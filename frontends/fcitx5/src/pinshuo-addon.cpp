// fcitx5 插件入口。读取 PINSHUO_GATEWAY_ADDR,缺失或无效时拒绝加载;否则创建拼音输入法(PinyinEngine)。
// 拼音的输入逻辑在 pinyin-engine.*,与 Gateway 的调用在 pinyin-client.*。
#include <cstdlib>
#include <string>

#include <fcitx-utils/log.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addonmanager.h>

#include "gateway-address.h"
#include "pinyin-engine.h"

namespace pinshuo {
namespace {

class PinshuoFactory : public fcitx::AddonFactory {
public:
    fcitx::AddonInstance *create(fcitx::AddonManager *manager) override {
        GatewayAddress address;
        std::string error;
        if (!parseGatewayAddress(std::getenv(kGatewayAddrEnv), &address, &error)) {
            // 拒绝加载:没有 Gateway 地址的前端要明确报错,不用默认地址凑合运行。
            FCITX_ERROR() << "pinshuo: not loaded: " << error;
            return nullptr;
        }
        return new PinyinEngine(manager->instance(), address);
    }
};

} // namespace
} // namespace pinshuo

FCITX_ADDON_FACTORY(pinshuo::PinshuoFactory)
