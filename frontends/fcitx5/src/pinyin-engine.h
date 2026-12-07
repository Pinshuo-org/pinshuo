// 拼音输入法:fcitx5 的 InputMethodEngineV2,按键经 PinyinClient 交给 Gateway,把预编辑、候选窗和上屏文字画到输入上下文里。
//
// 为什么是 InputMethodEngineV2(而不是普通 AddonInstance):fcitx5 对 Category=InputMethod 的插件会
// static_cast 到 InputMethodEngine 再调用 listInputMethods()。普通 AddonInstance 上这是错误类型的虚调用,段错误
// (fcitx5 5.1.23 的 inputmethodmanager.cpp, loadDynamicEntries)。F0 因此把插件声明成 Module;F1 改成真输入法。
#pragma once

#include <memory>
#include <string>

#include <fcitx-utils/eventdispatcher.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputmethodengine.h>

#include "gateway-address.h"
#include "pinyin-client.h"

namespace fcitx {
class Instance;
} // namespace fcitx

namespace pinshuo {

// 语音热键环境变量;未设置或无效时默认使用右 Shift(Shift_R)。
inline constexpr const char *kVoiceKeyEnv = "PINSHUO_VOICE_KEY";

// 每个输入上下文一份:会话 ID、拼音组合和当前语音段。输入上下文销毁时在析构里关闭会话(见 ~ContextState)。
class ContextState : public fcitx::InputContextProperty {
public:
    explicit ContextState(std::shared_ptr<PinyinClient> client) : client_(std::move(client)) {}
    ~ContextState() override;

    std::shared_ptr<PinyinClient> client_;
    std::string sessionId; // 空表示没有打开的会话
    bool composing = false; // 有预编辑
    std::string preedit;
    uint32_t cursor = 0;
    CandidatePageView page; // 当前页,由 Gateway 给出

    bool voiceKeyDown = false;
    bool voiceActive = false;
    std::string voiceDraft; // 仅在内存中显示,绝不写入日志
    uint64_t lastEventSeq = 0;
    std::unique_ptr<SessionEventStream> eventStream;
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
    bool ensureSession(ContextState &state);
    bool ensureEventStream(fcitx::InputContext *ic, ContextState &state);
    void closeEventStream(ContextState &state);

    void handleVoiceKey(fcitx::KeyEvent &event);
    bool startVoice(fcitx::InputContext *ic, ContextState &state);
    void handleSessionEvent(fcitx::InputContext *ic, const std::string &sessionId, const client::v1::SessionEvent &event);
    void handleEventStreamEnded(fcitx::InputContext *ic, const std::string &sessionId, bool ok);
    void renderVoiceUi(fcitx::InputContext *ic, const ContextState &state, bool listening, bool recognizing);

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

    std::shared_ptr<PinyinClient> client_;
    fcitx::EventDispatcher dispatcher_;
    fcitx::KeySym voiceKeySym_ = FcitxKey_Shift_R;
    fcitx::FactoryFor<ContextState> factory_;
};

} // namespace pinshuo
