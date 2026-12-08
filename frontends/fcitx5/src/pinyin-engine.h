// 拼音输入法:fcitx5 的 InputMethodEngineV2,按键经 PinyinClient 交给 Gateway,把预编辑、候选窗和上屏文字画到输入上下文里。
// 语音不在这里:它是独立的全局插件 pinshuo-voice(voice-addon.*,决策 0004)。两个插件按输入上下文共用一个
// GatewaySession(SessionTable),经它互相知道"拼音有组合"和"语音进行中"。拼音插件单独安装时没有语音,反之亦然。
//
// 为什么是 InputMethodEngineV2(而不是普通 AddonInstance):fcitx5 对 Category=InputMethod 的插件会
// static_cast 到 InputMethodEngine 再调用 listInputMethods()。普通 AddonInstance 上这是错误类型的虚调用,段错误
// (fcitx5 5.1.23 的 inputmethodmanager.cpp, loadDynamicEntries)。F0 因此把插件声明成 Module;F1 改成真输入法。
#pragma once

#include <functional>
#include <memory>
#include <string>
#include <utility>
#include <vector>

#include <fcitx-utils/event.h>
#include <fcitx-utils/eventdispatcher.h>
#include <fcitx/action.h>
#include <fcitx/event.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/instance.h>
#include <fcitx/inputmethodengine.h>

#include "gateway-address.h"
#include "gateway-session.h"
#include "pinyin-client.h"
#include "pinyin-controller.h"

namespace fcitx {
class Instance;
} // namespace fcitx

namespace pinshuo {

class FcitxPinyinHost;
class PinyinEngine;

// 每个输入上下文一份:Gateway 会话(与语音插件共用)、fcitx5 适配和拼音状态机(框架无关,在 common/ 的 PinyinController)。
// 输入上下文销毁时控制器的析构放手会话:组合还在就先 PinyinReset;拼音是最后一个使用者时会话随之关闭。
class ContextState : public fcitx::InputContextProperty {
public:
    ContextState(PinyinEngine *engine, fcitx::InputContext *ic, std::shared_ptr<PinyinClient> client);
    ~ContextState() override;

    // 声明顺序有意义:成员按相反顺序销毁,控制器先于它用到的适配器和会话销毁。
    std::shared_ptr<GatewaySession> sessionHolder;
    std::unique_ptr<FcitxPinyinHost> host;
    std::unique_ptr<PinyinController> controller;
};

class PinyinEngine final : public fcitx::InputMethodEngineV2 {
public:
    PinyinEngine(fcitx::Instance *instance, const GatewayAddress &address);
    ~PinyinEngine() override;

    void keyEvent(const fcitx::InputMethodEntry &entry, fcitx::KeyEvent &event) override;
    void activate(const fcitx::InputMethodEntry &entry, fcitx::InputContextEvent &event) override;
    void reset(const fcitx::InputMethodEntry &entry, fcitx::InputContextEvent &event) override;
    void deactivate(const fcitx::InputMethodEntry &entry, fcitx::InputContextEvent &event) override;

    // 鼠标点中候选窗的第 row 行(页内下标)时上屏,与按数字键相同。由候选项的 select 调用。
    void pickRow(fcitx::InputContext *ic, int row);

    fcitx::Instance *instance() const { return instance_; }
    // 候选卡片视图的定时器和回到主线程用它(与语音插件各用各的)。
    fcitx::EventDispatcher &dispatcher() { return dispatcher_; }

private:
    // Instance::watchEvent 返回的注册句柄类型(不手写它的模板参数,以免随 fcitx5 版本变动)。
    using Watcher = decltype(std::declval<fcitx::Instance &>().watchEvent(
        fcitx::EventType{}, fcitx::EventWatcherPhase{}, std::function<void(fcitx::Event &)>{}));

    fcitx::Instance *instance_;
    std::shared_ptr<PinyinClient> client_;
    fcitx::EventDispatcher dispatcher_;
    fcitx::FactoryFor<ContextState> factory_;
    // 状态区的"设置…":点击让界面辅助进程打开设置面板。fcitx5 在失焦时自己清空状态区,每次 activate 再加回来。
    fcitx::SimpleAction settingsAction_;
    // 事件监听:销毁即注销。声明在最后,最先销毁。
    std::vector<Watcher> watchers_;
};

} // namespace pinshuo
