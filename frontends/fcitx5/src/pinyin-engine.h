// 拼音输入法:fcitx5 的 InputMethodEngineV2,按键经 PinyinClient 交给 Gateway,把预编辑、候选窗和上屏文字画到输入上下文里。
//
// 为什么是 InputMethodEngineV2(而不是普通 AddonInstance):fcitx5 对 Category=InputMethod 的插件会
// static_cast 到 InputMethodEngine 再调用 listInputMethods()。普通 AddonInstance 上这是错误类型的虚调用,段错误
// (fcitx5 5.1.23 的 inputmethodmanager.cpp, loadDynamicEntries)。F0 因此把插件声明成 Module;F1 改成真输入法。
#pragma once

#include <functional>
#include <memory>
#include <string>

#include <fcitx-utils/event.h>
#include <fcitx-utils/eventdispatcher.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputmethodengine.h>

#include "gateway-address.h"
#include "gateway-session.h"
#include "pinyin-client.h"
#include "voice-controller.h"

namespace fcitx {
class Instance;
} // namespace fcitx

namespace pinshuo {

// 语音热键环境变量;未设置或无效时默认使用右 Shift(Shift_R)。
inline constexpr const char *kVoiceKeyEnv = "PINSHUO_VOICE_KEY";

class EngineVoiceHost;
class PinyinEngine;

// 每个输入上下文一份:Gateway 会话、拼音组合和语音控制器。输入上下文销毁时在析构里关闭会话(见 ~ContextState)。
// 语音的状态机在 VoiceController 里(不依赖 fcitx5,决策 0004),这里只留拼音的显示状态。
class ContextState : public fcitx::InputContextProperty {
public:
    ContextState(PinyinEngine *engine, fcitx::InputContext *ic, std::shared_ptr<PinyinClient> client);
    ~ContextState() override;

    GatewaySession session;
    bool composing = false; // 有预编辑
    std::string preedit;
    uint32_t cursor = 0;
    CandidatePageView page; // 当前页,由 Gateway 给出

    // 声明顺序有意义:成员按相反顺序销毁,控制器先于它用到的适配器和会话销毁。
    std::unique_ptr<EngineVoiceHost> voiceHost;
    std::unique_ptr<VoiceController> voice;
};

class PinyinEngine final : public fcitx::InputMethodEngineV2 {
public:
    PinyinEngine(fcitx::Instance *instance, const GatewayAddress &address);
    ~PinyinEngine() override;

    void keyEvent(const fcitx::InputMethodEntry &entry, fcitx::KeyEvent &event) override;
    void reset(const fcitx::InputMethodEntry &entry, fcitx::InputContextEvent &event) override;
    void deactivate(const fcitx::InputMethodEntry &entry, fcitx::InputContextEvent &event) override;

    // 鼠标点中候选窗的第 row 行(页内下标)时上屏,与按数字键相同。由候选项的 select 调用。
    void pickRow(fcitx::InputContext *ic, int row);

private:
    // 语音热键的 fcitx5 一侧:修饰键判断和 filterAndAccept;其余交给 VoiceController。
    void handleVoiceKey(fcitx::KeyEvent &event);

    // 发送一个拼音按键(虚拟键)。空格、Esc、翻页键、退格、标点等都走这里,结果由 Gateway 决定。
    // 返回按键是否被处理(为真时调用方要 filterAndAccept)。
    bool sendKey(fcitx::InputContext *ic, ContextState &state, uint32_t virtualKey);
    // 数字键 1 到 5 选词:PinyinSelect,下标是页内下标(SelectKey::Digit)。空格不走这里,见 keyEvent。
    bool selectRow(fcitx::InputContext *ic, ContextState &state, uint32_t row);
    // 应用 Gateway 的结果;返回按键是否被处理(UNHANDLED 为假)。
    bool apply(fcitx::InputContext *ic, ContextState &state, const PinyinReply &reply);
    // 调用失败:丢弃本地组合并清空显示。返回后调用方把按键交还应用。
    void failed(fcitx::InputContext *ic, ContextState &state, const CallResult &result);
    // 只清本地组合和显示,不发请求。
    void dropComposition(fcitx::InputContext *ic, ContextState &state);
    void renderUi(fcitx::InputContext *ic, const ContextState &state);

    friend class EngineVoiceHost;

    fcitx::Instance *instance_;
    std::shared_ptr<PinyinClient> client_;
    fcitx::EventDispatcher dispatcher_;
    fcitx::KeySym voiceKeySym_ = FcitxKey_Shift_R;
    fcitx::FactoryFor<ContextState> factory_;
};

} // namespace pinshuo
