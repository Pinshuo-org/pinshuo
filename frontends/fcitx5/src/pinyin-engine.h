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

#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputmethodengine.h>

#include "gateway-address.h"
#include "gateway-session.h"
#include "pinyin-client.h"

namespace fcitx {
class Instance;
} // namespace fcitx

namespace pinshuo {

class PinyinEngine;

// 每个输入上下文一份:Gateway 会话(与语音插件共用)和拼音组合。输入上下文销毁时在析构里放手会话:
// 组合还在就先 PinyinReset;拼音是最后一个使用者时会话随之关闭(见 SessionLease)。
class ContextState : public fcitx::InputContextProperty {
public:
    ContextState(fcitx::InputContext *ic, std::shared_ptr<PinyinClient> client);
    ~ContextState() override;

    // 声明顺序有意义:lease 先于 sessionHolder 销毁(放手会话),最后才释放会话对象。
    std::shared_ptr<GatewaySession> sessionHolder;
    GatewaySession &session;
    SessionLease lease;

    bool composing = false; // 有预编辑;同一个值镜像在 session.pinyinComposing(),语音一侧读它
    std::string preedit;
    uint32_t cursor = 0;
    CandidatePageView page; // 当前页,由 Gateway 给出

    // 本地组合状态和共享标志一起改。
    void setComposing(bool value);
    // 放手会话:组合还在先重置,再放手。
    void releaseSession();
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

    fcitx::Instance *instance_;
    std::shared_ptr<PinyinClient> client_;
    fcitx::FactoryFor<ContextState> factory_;
};

} // namespace pinshuo
