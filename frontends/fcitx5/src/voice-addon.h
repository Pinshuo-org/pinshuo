// 全局语音插件 pinshuo-voice:fcitx5 的普通 AddonInstance(Category=Module),不是输入法(决策 0004)。
//
// 它在输入法之前(PreInputMethod)拦截语音热键,所以不要求"拼说"是当前输入法:在英文、别的拼音输入法里,
// 按住热键同样可以说话,识别结果上屏到当前输入框(与台阶输入法的全局语音键同类)。
// 语音状态机在 VoiceController(不依赖 fcitx5);这里只做 fcitx5 一侧:热键的修饰键判断、预编辑的画法、定时器、线程投递。
//
// 与拼音插件(pinshuo)的关系:两个插件各自独立加载,按输入上下文共用一个 GatewaySession(SessionTable),
// 经它互相知道"拼音有组合"、"语音进行中"。只装语音时没有拼音一侧,只装拼音时没有语音一侧。
#pragma once

#include <memory>
#include <string>
#include <utility>
#include <vector>

#include <fcitx-utils/event.h>
#include <fcitx-utils/eventdispatcher.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/action.h>
#include <fcitx/addoninstance.h>
#include <fcitx/event.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/instance.h>

#include "gateway-address.h"
#include "gateway-session.h"
#include "pinyin-client.h"
#include "voice-controller.h"
#include "voice-key.h"

namespace pinshuo {

class VoiceAddon;
class AddonVoiceHost;

// 每个输入上下文一份:共用的 Gateway 会话、fcitx5 适配和语音控制器。
class VoiceContext : public fcitx::InputContextProperty {
public:
    VoiceContext(VoiceAddon *addon, fcitx::InputContext *ic, std::shared_ptr<PinyinClient> client);
    ~VoiceContext() override;

    // 声明顺序有意义:成员按相反顺序销毁,控制器先于它用到的适配器和会话销毁。
    std::shared_ptr<GatewaySession> sessionHolder;
    std::unique_ptr<AddonVoiceHost> host;
    std::unique_ptr<VoiceController> voice;
};

class VoiceAddon final : public fcitx::AddonInstance {
public:
    VoiceAddon(fcitx::Instance *instance, const GatewayAddress &address);
    ~VoiceAddon() override;

    fcitx::Instance *instance() const { return instance_; }
    fcitx::EventDispatcher &dispatcher() { return dispatcher_; }

private:
    void onKey(fcitx::KeyEvent &event);

    // Instance::watchEvent 返回的注册句柄类型(不手写它的模板参数,以免随 fcitx5 版本变动)。
    using Watcher = decltype(std::declval<fcitx::Instance &>().watchEvent(
        fcitx::EventType{}, fcitx::EventWatcherPhase{}, std::function<void(fcitx::Event &)>{}));

    fcitx::Instance *instance_;
    std::shared_ptr<PinyinClient> client_;
    fcitx::EventDispatcher dispatcher_;
    VoiceKeyWatcher voiceKeyWatcher_; // 在 voiceKeySym_ 之前:初始化它时要用
    fcitx::KeySym voiceKeySym_ = FcitxKey_Alt_R;
    bool voiceKeyHeld_ = false; // 热键正按着(按下被处理、还没松开)
    fcitx::FactoryFor<VoiceContext> factory_;
    // 状态区的"语音设置…":打开设置面板的语音页。语音插件不是输入法,所以放在输入法组之后,输入上下文获得焦点时加上。
    fcitx::SimpleAction settingsAction_;
    // 事件监听:销毁即注销。声明在最后,最先销毁。
    std::vector<Watcher> watchers_;
};

} // namespace pinshuo
