#include "pinyin-engine.h"

#include <algorithm>
#include <chrono>
#include <memory>
#include <string>

#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx-utils/log.h>
#include <fcitx/candidatelist.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/text.h>

namespace pinshuo {
namespace {

// 每次 gRPC 调用的截止时间。设为 700 ms 以覆盖 Gateway 默认 500 ms 的后端超时,避免前端先取消导致 Gateway 丢弃在途请求。
constexpr std::chrono::milliseconds kCallTimeout{700};
// 语音控制 RPC(SpeechPress/SpeechRelease/SpeechCancel)涉及后端 xdotool/Wine 触发与 GetHealth 探测,
// 截止时间设为 1500 ms 以覆盖 Gateway 500 ms 的后端请求超时。
constexpr std::chrono::milliseconds kSpeechCallTimeout{1500};
// 加载时的能力查询(见 F0)。超时只让能力状态未知,插件照常加载。
constexpr std::chrono::milliseconds kCapabilityTimeout{2000};

std::string describeCapabilities(const client::v1::GetCapabilitiesResponse &response) {
    std::string text;
    for (const auto &status : response.capabilities()) {
        if (!text.empty()) text += ' ';
        text += client::v1::Capability_Name(status.capability()) + "=" + client::v1::ServiceState_Name(status.state());
    }
    return text;
}

} // namespace

// 候选窗的一行。点击时与按数字键相同:上屏该行。
class PinyinCandidate : public fcitx::CandidateWord {
public:
    PinyinCandidate(PinyinEngine *engine, int row, const std::string &text) : CandidateWord(fcitx::Text(text)), engine_(engine), row_(row) {}
    void select(fcitx::InputContext *ic) const override { engine_->pickRow(ic, row_); }

private:
    PinyinEngine *engine_;
    int row_;
};

// PinyinController 的 fcitx5 适配:预编辑和候选窗画到输入上下文,上屏走 commitString。
class FcitxPinyinHost final : public PinyinHost {
public:
    FcitxPinyinHost(PinyinEngine *engine, fcitx::InputContext *ic) : engine_(engine), ic_(ic) {}

    void render(const PinyinView &view) override {
        fcitx::InputPanel &panel = ic_->inputPanel();
        panel.reset();
        if (view.composing) {
            fcitx::Text preedit(view.preedit, fcitx::TextFormatFlag::Underline);
            if (view.cursor <= view.preedit.size()) preedit.setCursor(static_cast<int>(view.cursor));
            panel.setClientPreedit(preedit);
            panel.setPreedit(preedit);
            if (!view.page.texts.empty()) {
                // 候选窗只显示 Gateway 给的这一页;翻页和高亮都由 Gateway 决定。
                const int size = static_cast<int>(view.page.texts.size());
                auto list = std::make_unique<fcitx::CommonCandidateList>();
                list->setPageSize(size);
                fcitx::KeyList labels;
                for (int i = 0; i < std::min(size, kSelectKeys); ++i) {
                    labels.push_back(fcitx::Key(static_cast<fcitx::KeySym>(FcitxKey_1 + i)));
                }
                list->setSelectionKey(labels);
                for (int i = 0; i < size; ++i) list->append<PinyinCandidate>(engine_, i, view.page.texts[i]);
                list->setCursorIndex(std::min(static_cast<int>(view.page.highlightInPage), size - 1));
                panel.setCandidateList(std::move(list));
            }
        }
        ic_->updatePreedit();
        ic_->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    }
    void commit(const std::string &text) override { ic_->commitString(text); }
    void logInfo(const std::string &message) override { FCITX_INFO() << message; }
    void logWarn(const std::string &message) override { FCITX_WARN() << message; }

private:
    static constexpr int kSelectKeys = 5; // 数字键 1 到 5

    PinyinEngine *engine_;
    fcitx::InputContext *ic_;
};

ContextState::ContextState(PinyinEngine *engine, fcitx::InputContext *ic, std::shared_ptr<PinyinClient> client)
    : sessionHolder(SessionTable::instance().acquire(ic, client, [](const std::string &message) { FCITX_WARN() << message; })),
      host(std::make_unique<FcitxPinyinHost>(engine, ic)),
      controller(std::make_unique<PinyinController>(*sessionHolder, *host)) {}

ContextState::~ContextState() = default;

PinyinEngine::PinyinEngine(fcitx::Instance *instance, const GatewayAddress &address)
    : instance_(instance),
      client_(std::make_shared<PinyinClient>(GatewayConnection(address), kCallTimeout, kSpeechCallTimeout)),
      factory_([this](fcitx::InputContext &ic) { return new ContextState(this, &ic, client_); }) {
    instance->inputContextManager().registerProperty("pinshuo-pinyin", &factory_);
    FCITX_INFO() << "pinshuo: loaded";
    client::v1::GetCapabilitiesResponse response;
    std::string error;
    if (!client_->connection().getCapabilities(kCapabilityTimeout, &response, &error)) {
        // 能力未知不是加载失败:输入照常进行,按键时再经 Gateway 判断。
        FCITX_WARN() << "pinshuo: gateway capabilities unknown: " << error;
        return;
    }
    FCITX_INFO() << "pinshuo: gateway capabilities " << describeCapabilities(response);
}

PinyinEngine::~PinyinEngine() = default;

// 按键的去向(分流在 PinyinController::key,语音热键不在这里:pinshuo-voice 插件在输入法之前拦截它):
// 这里只做 fcitx5 一侧的事:抬起不处理;带 Shift、Ctrl、Alt、Super 的键交还应用(与 Gateway 的 UNHANDLED 约定一致,且不发请求)。
// 必须看 rawKey():KeyEvent::key() 是 normalize() 后的键,会把字母的 Shift 去掉。
void PinyinEngine::keyEvent(const fcitx::InputMethodEntry &, fcitx::KeyEvent &event) {
    if (event.isRelease()) return;
    if (event.rawKey().states().testAny(
            fcitx::KeyStates({fcitx::KeyState::Shift, fcitx::KeyState::Ctrl, fcitx::KeyState::Alt, fcitx::KeyState::Super}))) {
        return;
    }
    ContextState &state = *event.inputContext()->propertyFor(&factory_);
    if (state.controller->key(static_cast<uint32_t>(event.key().sym()))) event.filterAndAccept();
}

// 应用重置了输入框:拼音组合重置,会话保留。语音的取消由语音插件处理。
void PinyinEngine::reset(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) {
    event.inputContext()->propertyFor(&factory_)->controller->resetByApplication();
}

// 失焦、切换输入法:重置组合并放手会话(语音仍占用时会话保留)。下一次输入时重新打开。
void PinyinEngine::deactivate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) {
    event.inputContext()->propertyFor(&factory_)->controller->release();
}

void PinyinEngine::pickRow(fcitx::InputContext *ic, int row) { ic->propertyFor(&factory_)->controller->pickRow(row); }

} // namespace pinshuo
