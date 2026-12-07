#include "pinyin-engine.h"

#include <algorithm>
#include <chrono>
#include <cstdlib>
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

// Windows 虚拟键码(client.proto 的 KeyEvent.virtual_key 约定)。这里列的是 mapKey 用到的编辑键和导航键。
constexpr uint32_t kVkBackspace = 0x08;
constexpr uint32_t kVkTab = 0x09;
constexpr uint32_t kVkReturn = 0x0D;
constexpr uint32_t kVkEscape = 0x1B;
constexpr uint32_t kVkSpace = 0x20;
constexpr uint32_t kVkPageUp = 0x21;
constexpr uint32_t kVkPageDown = 0x22;
constexpr uint32_t kVkEnd = 0x23;
constexpr uint32_t kVkHome = 0x24;
constexpr uint32_t kVkLeft = 0x25;
constexpr uint32_t kVkUp = 0x26;
constexpr uint32_t kVkRight = 0x27;
constexpr uint32_t kVkDown = 0x28;
constexpr uint32_t kVkInsert = 0x2D;
constexpr uint32_t kVkDelete = 0x2E;
// 小键盘数字 0 到 9 是 VK_NUMPAD0(0x60)到 VK_NUMPAD9(0x69)。
constexpr uint32_t kVkNumpad0 = 0x60;

// 选词数字键 1 到 5:PinyinSelect,下标是页内下标。Gateway 的页大小是 5;数字 0、6 到 9 不是选词键(见 keyEvent)。
constexpr uint32_t kFirstSelectDigit = '1';
constexpr uint32_t kLastSelectDigit = '5';

// 键符号 → Windows 虚拟键码。返回 0 表示没有对应的虚拟键:该键不发给 Gateway,交还应用。
//
// 映射表与 Gateway 键路径(gateway/src/frontend/pinyin.rs 的 key_locked)对齐。组合中 Gateway 收到的每个键都由
// Gateway 决定结果:上下键和翻页移动高亮,0 和 6 到 9 回未处理,其余交给引擎(退格、回车、Esc、标点……)。
// 所以这里把所有有虚拟键的键都发过去,而不是只挑插件自己认识的几个。没有虚拟键的功能键(F1 到 F12、Caps Lock、
// 小键盘运算符等)不在表里:它们从来不进入 Gateway,交还应用。这是声明的范围,见 README 的按键表。
uint32_t mapKey(fcitx::KeySym sym) {
    const uint32_t s = static_cast<uint32_t>(sym);
    if (s >= 'a' && s <= 'z') return s - 'a' + 'A'; // 字母:虚拟键是大写字母
    if (s >= 'A' && s <= 'Z') return s;
    if (s >= '0' && s <= '9') return s; // 主键盘数字
    if (s >= static_cast<uint32_t>(FcitxKey_KP_0) && s <= static_cast<uint32_t>(FcitxKey_KP_9)) {
        return kVkNumpad0 + (s - static_cast<uint32_t>(FcitxKey_KP_0));
    }
    if (sym == FcitxKey_space) return kVkSpace;
    if (sym == FcitxKey_BackSpace) return kVkBackspace;
    if (sym == FcitxKey_Tab) return kVkTab;
    if (sym == FcitxKey_Return || sym == FcitxKey_KP_Enter) return kVkReturn;
    if (sym == FcitxKey_Escape) return kVkEscape;
    if (sym == FcitxKey_Page_Up) return kVkPageUp;
    if (sym == FcitxKey_Page_Down) return kVkPageDown;
    if (sym == FcitxKey_End) return kVkEnd;
    if (sym == FcitxKey_Home) return kVkHome;
    if (sym == FcitxKey_Left) return kVkLeft;
    if (sym == FcitxKey_Up) return kVkUp;
    if (sym == FcitxKey_Right) return kVkRight;
    if (sym == FcitxKey_Down) return kVkDown;
    if (sym == FcitxKey_Insert) return kVkInsert;
    if (sym == FcitxKey_Delete) return kVkDelete;
    // 美式键盘的标点(不带 Shift 的位置),虚拟键是 VK_OEM_*。'-' 和 '=' 在 Gateway 里不是翻页键,只是普通的键。
    if (sym == FcitxKey_semicolon) return 0xBA;    // VK_OEM_1
    if (sym == FcitxKey_equal) return 0xBB;        // VK_OEM_PLUS
    if (sym == FcitxKey_comma) return 0xBC;        // VK_OEM_COMMA
    if (sym == FcitxKey_minus) return 0xBD;        // VK_OEM_MINUS
    if (sym == FcitxKey_period) return 0xBE;       // VK_OEM_PERIOD
    if (sym == FcitxKey_slash) return 0xBF;        // VK_OEM_2
    if (sym == FcitxKey_grave) return 0xC0;        // VK_OEM_3
    if (sym == FcitxKey_bracketleft) return 0xDB;  // VK_OEM_4
    if (sym == FcitxKey_backslash) return 0xDC;    // VK_OEM_5
    if (sym == FcitxKey_bracketright) return 0xDD; // VK_OEM_6
    if (sym == FcitxKey_apostrophe) return 0xDE;   // VK_OEM_7
    return 0;
}

bool isLetter(uint32_t virtualKey) { return virtualKey >= 'A' && virtualKey <= 'Z'; }

fcitx::KeySym resolveVoiceKey() {
    const char *raw = std::getenv(kVoiceKeyEnv);
    if (!raw || raw[0] == '\0') return FcitxKey_Shift_R;
    const fcitx::KeySym sym = fcitx::Key::keySymFromString(raw);
    if (sym == FcitxKey_None) {
        FCITX_WARN() << "pinshuo: invalid " << kVoiceKeyEnv << "; using Shift_R";
        return FcitxKey_Shift_R;
    }
    return sym;
}

fcitx::KeyStates disallowedModifiersForVoice(fcitx::KeySym sym) {
    fcitx::KeyStates disallowed;
    if (sym != FcitxKey_Shift_L && sym != FcitxKey_Shift_R) disallowed |= fcitx::KeyState::Shift;
    if (sym != FcitxKey_Control_L && sym != FcitxKey_Control_R) disallowed |= fcitx::KeyState::Ctrl;
    if (sym != FcitxKey_Alt_L && sym != FcitxKey_Alt_R) disallowed |= fcitx::KeyState::Alt;
    if (sym != FcitxKey_Super_L && sym != FcitxKey_Super_R) disallowed |= fcitx::KeyState::Super;
    return disallowed;
}

// 结束会话:先停止语音(事件流、定时器、状态),再在组合未结束时先 PinyinReset,最后 CloseSession(Gateway 会一并释放语音)。
// 不碰输入上下文,所以析构时也能调用。
void closeSession(ContextState &state) {
    state.voice->shutdown();
    state.session.close(state.composing);
}

std::string describeCapabilities(const client::v1::GetCapabilitiesResponse &response) {
    std::string text;
    for (const auto &status : response.capabilities()) {
        if (!text.empty()) text += ' ';
        text += client::v1::Capability_Name(status.capability()) + "=" + client::v1::ServiceState_Name(status.state());
    }
    return text;
}

} // namespace

// VoiceController 的 fcitx5 适配:预编辑画到输入上下文,上屏走 commitString,定时器和投递用 fcitx5 的事件循环。
class EngineVoiceHost final : public VoiceHost {
public:
    EngineVoiceHost(PinyinEngine *engine, fcitx::InputContext *ic, ContextState *state) : engine_(engine), ic_(ic), state_(state) {}

    bool pinyinComposing() const override { return state_->composing; }

    void showPreedit(const std::string &text) override {
        fcitx::InputPanel &panel = ic_->inputPanel();
        panel.reset();
        if (!text.empty()) {
            fcitx::Text shown(text, fcitx::TextFormatFlag::Underline);
            shown.setCursor(static_cast<int>(text.size()));
            panel.setClientPreedit(shown);
            panel.setPreedit(shown);
        }
        ic_->updatePreedit();
        ic_->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
    }
    void clearPreedit() override { engine_->dropComposition(ic_, *state_); }
    void commit(const std::string &text) override { ic_->commitString(text); }
    void pinyinCompositionLost() override { engine_->dropComposition(ic_, *state_); }

    std::unique_ptr<VoiceTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) override {
        auto timer = std::make_unique<Timer>();
        timer->source = engine_->instance_->eventLoop().addTimeEvent(
            CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + std::chrono::duration_cast<std::chrono::microseconds>(delay).count(), 0,
            [fn = std::move(fn)](fcitx::EventSourceTime *, uint64_t) {
                fn();
                return false;
            });
        return timer;
    }

    std::function<void(std::function<void()>)> mainThreadPoster() override {
        // InputContext 的弱引用只能在主线程上取,所以在这里取;返回的函数可以在事件流的后台线程里调用。
        fcitx::TrackableObjectReference<fcitx::InputContext> icRef = ic_->watch();
        fcitx::EventDispatcher *dispatcher = &engine_->dispatcher_;
        return [dispatcher, icRef](std::function<void()> fn) { dispatcher->scheduleWithContext(icRef, std::move(fn)); };
    }

    void logInfo(const std::string &message) override { FCITX_INFO() << message; }
    void logWarn(const std::string &message) override { FCITX_WARN() << message; }

private:
    struct Timer final : VoiceTimer {
        std::unique_ptr<fcitx::EventSourceTime> source;
    };

    PinyinEngine *engine_;
    fcitx::InputContext *ic_;
    ContextState *state_;
};

ContextState::ContextState(PinyinEngine *engine, fcitx::InputContext *ic, std::shared_ptr<PinyinClient> client)
    : session(std::move(client), [](const std::string &message) { FCITX_WARN() << message; }),
      voiceHost(std::make_unique<EngineVoiceHost>(engine, ic, this)),
      voice(std::make_unique<VoiceController>(session, *voiceHost)) {}

ContextState::~ContextState() { closeSession(*this); }

// 候选窗的一行。点击时与按数字键相同:上屏该行。
class PinyinCandidate : public fcitx::CandidateWord {
public:
    PinyinCandidate(PinyinEngine *engine, int row, const std::string &text) : CandidateWord(fcitx::Text(text)), engine_(engine), row_(row) {}
    void select(fcitx::InputContext *ic) const override { engine_->pickRow(ic, row_); }

private:
    PinyinEngine *engine_;
    int row_;
};

PinyinEngine::PinyinEngine(fcitx::Instance *instance, const GatewayAddress &address)
    : instance_(instance),
      client_(std::make_shared<PinyinClient>(GatewayConnection(address), kCallTimeout, kSpeechCallTimeout)),
      voiceKeySym_(resolveVoiceKey()),
      factory_([this](fcitx::InputContext &ic) { return new ContextState(this, &ic, client_); }) {
    dispatcher_.attach(&instance->eventLoop());
    instance->inputContextManager().registerProperty("pinshuo-pinyin", &factory_);
    FCITX_INFO() << "pinshuo: loaded (voiceKey=" << fcitx::Key::keySymToString(voiceKeySym_, fcitx::KeyStringFormat::Portable)
                 << ")";
    client::v1::GetCapabilitiesResponse response;
    std::string error;
    if (!client_->connection().getCapabilities(kCapabilityTimeout, &response, &error)) {
        // 能力未知不是加载失败:输入照常进行,按键时再经 Gateway 判断。
        FCITX_WARN() << "pinshuo: gateway capabilities unknown: " << error;
        return;
    }
    FCITX_INFO() << "pinshuo: gateway capabilities " << describeCapabilities(response);
}

PinyinEngine::~PinyinEngine() { dispatcher_.detach(); }

// 按键的去向。它与 Gateway 键路径的分工见 README 的按键表;要点:
//   - 语音热键(默认右 Shift):按下调 SpeechPress,松开调 SpeechRelease,结果经 SessionEvents 上屏。
//   - 没有组合:只有字母开始组合(PinyinKey),其余键交还应用且不发请求。Gateway 对这些键的回答也是未处理。
//   - 组合中,空格:PinyinKey(0x20)。Gateway 选中高亮项(SelectKey::Space)。插件不替它选。
//   - 组合中,数字 1 到 5:PinyinSelect(页内下标, 快照)。Gateway 选中该页第 n 个(SelectKey::Digit)。
//     该页没有第 n 个时数字被吞掉,组合不变(与 Gateway 的 composing 回答一致)。
//   - 组合中,其余有虚拟键的键(字母、0 和 6 到 9、方向键、翻页键、退格、回车、Esc、标点……):PinyinKey。
//     结果由 Gateway 决定;UNHANDLED 时交还应用。
void PinyinEngine::keyEvent(const fcitx::InputMethodEntry &, fcitx::KeyEvent &event) {
    if (event.rawKey().sym() == voiceKeySym_) {
        handleVoiceKey(event);
        return;
    }

    // 抬起不处理;带 Shift、Ctrl、Alt、Super 的键交还应用(与 Gateway 的 UNHANDLED 约定一致,且不发请求)。
    // 必须看 rawKey():KeyEvent::key() 是 normalize() 后的键,会把字母的 Shift 去掉。
    if (event.isRelease()) return;
    if (event.rawKey().states().testAny(
            fcitx::KeyStates({fcitx::KeyState::Shift, fcitx::KeyState::Ctrl, fcitx::KeyState::Alt, fcitx::KeyState::Super}))) {
        return;
    }

    fcitx::InputContext *ic = event.inputContext();
    ContextState &state = *ic->propertyFor(&factory_);
    if (state.voice->active()) {
        if (event.key().sym() == FcitxKey_Escape && state.voice->cancel()) event.filterAndAccept();
        return;
    }

    const uint32_t virtualKey = mapKey(event.key().sym());
    if (virtualKey == 0) return;

    if (!state.composing) {
        // 没有组合:只有字母开始组合,其余键交还应用且不发请求。
        if (isLetter(virtualKey) && sendKey(ic, state, virtualKey)) event.filterAndAccept();
        return;
    }
    if (virtualKey == kVkSpace) {
        // 空格不走 PinyinSelect:Gateway 的空格键路径是 SelectKey::Space,插件发 PinyinKey(0x20) 让它走同一条路径。
        if (sendKey(ic, state, kVkSpace)) event.filterAndAccept();
        return;
    }
    if (virtualKey >= kFirstSelectDigit && virtualKey <= kLastSelectDigit) {
        const uint32_t row = virtualKey - kFirstSelectDigit;
        if (row >= state.page.texts.size()) {
            // 该页没有这个候选:数字被吞掉,组合不变(与 Gateway 和 taijie 一致)。
            event.filterAndAccept();
            return;
        }
        if (selectRow(ic, state, row)) event.filterAndAccept();
        return;
    }
    if (sendKey(ic, state, virtualKey)) event.filterAndAccept();
}

void PinyinEngine::reset(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) {
    // 应用重置了输入框:若在语音中则取消语音;若在拼音组合中则重置组合;会话保留。
    fcitx::InputContext *ic = event.inputContext();
    ContextState &state = *ic->propertyFor(&factory_);
    state.voice->resetByApplication();
    if (state.composing && state.session.isOpen()) {
        const CallResult result = state.session.client().pinyinReset(state.session.id());
        if (!result.ok()) FCITX_WARN() << "pinshuo: " << result.detail;
    }
    dropComposition(ic, state);
}

void PinyinEngine::deactivate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) {
    // 失焦、切换输入法:重置组合并关闭会话。下一次输入时重新打开。
    fcitx::InputContext *ic = event.inputContext();
    ContextState &state = *ic->propertyFor(&factory_);
    closeSession(state);
    dropComposition(ic, state);
}

void PinyinEngine::pickRow(fcitx::InputContext *ic, int row) {
    ContextState &state = *ic->propertyFor(&factory_);
    if (!state.composing || row < 0 || static_cast<size_t>(row) >= state.page.texts.size()) return;
    selectRow(ic, state, static_cast<uint32_t>(row));
}

void PinyinEngine::handleVoiceKey(fcitx::KeyEvent &event) {
    ContextState &state = *event.inputContext()->propertyFor(&factory_);
    if (event.isRelease()) {
        if (state.voice->released()) event.filterAndAccept();
        return;
    }
    if (event.rawKey().states().testAny(disallowedModifiersForVoice(voiceKeySym_))) return;
    if (state.voice->pressed()) event.filterAndAccept();
}

bool PinyinEngine::sendKey(fcitx::InputContext *ic, ContextState &state, uint32_t virtualKey) {
    if (!state.session.ensureOpen()) return false;
    PinyinReply reply;
    const CallResult result = state.session.client().pinyinKey(state.session.id(), virtualKey, &reply);
    if (!result.ok()) {
        failed(ic, state, result);
        return false;
    }
    return apply(ic, state, reply);
}

bool PinyinEngine::selectRow(fcitx::InputContext *ic, ContextState &state, uint32_t row) {
    PinyinReply reply;
    const CallResult result = state.session.client().pinyinSelect(state.session.id(), row, state.page.snapshot, &reply);
    if (!result.ok()) {
        failed(ic, state, result);
        return false;
    }
    apply(ic, state, reply);
    return true;
}

bool PinyinEngine::apply(fcitx::InputContext *ic, ContextState &state, const PinyinReply &reply) {
    if (reply.compositionLost) {
        // 组合在 Gateway 上已丢失:清空预编辑和候选。之后用户可以继续输入。
        FCITX_INFO() << "pinshuo: composition lost on the gateway; preedit cleared";
        dropComposition(ic, state);
    }
    if (reply.outcome == client::v1::PINYIN_OUTCOME_UNHANDLED) {
        // 未处理:组合不变,按键交还应用。
        return false;
    }
    if (reply.outcome == client::v1::PINYIN_OUTCOME_COMMITTED && !reply.commitText.empty()) {
        ic->commitString(reply.commitText);
    }
    state.composing = !reply.preedit.empty();
    state.preedit = reply.preedit;
    state.cursor = reply.cursor;
    state.page = (state.composing && reply.hasPage) ? reply.page : CandidatePageView{};
    renderUi(ic, state);
    return true;
}

void PinyinEngine::failed(fcitx::InputContext *ic, ContextState &state, const CallResult &result) {
    FCITX_WARN() << "pinshuo: " << result.detail << "; the key goes to the application";
    if (result.kind == CallResult::Kind::Business && result.errorCode == client::v1::CLIENT_ERROR_CODE_UNKNOWN_SESSION) {
        // Gateway 不再认得这个会话(例如它重启过):下一次按键重新打开。
        state.session.forget();
    }
    dropComposition(ic, state);
}

void PinyinEngine::dropComposition(fcitx::InputContext *ic, ContextState &state) {
    state.voice->clearHint(); // 面板要重画了:语音的短提示不再有效
    state.composing = false;
    state.preedit.clear();
    state.cursor = 0;
    state.page = CandidatePageView{};
    renderUi(ic, state);
}

void PinyinEngine::renderUi(fcitx::InputContext *ic, const ContextState &state) {
    fcitx::InputPanel &panel = ic->inputPanel();
    panel.reset();
    if (state.composing) {
        fcitx::Text preedit(state.preedit, fcitx::TextFormatFlag::Underline);
        if (state.cursor <= state.preedit.size()) preedit.setCursor(static_cast<int>(state.cursor));
        panel.setClientPreedit(preedit);
        panel.setPreedit(preedit);
        if (!state.page.texts.empty()) {
            // 候选窗只显示 Gateway 给的这一页;翻页和高亮都由 Gateway 决定。
            const int size = static_cast<int>(state.page.texts.size());
            auto list = std::make_unique<fcitx::CommonCandidateList>();
            list->setPageSize(size);
            fcitx::KeyList labels;
            for (int i = 0; i < std::min(size, static_cast<int>(kLastSelectDigit - kFirstSelectDigit + 1)); ++i) {
                labels.push_back(fcitx::Key(static_cast<fcitx::KeySym>(FcitxKey_1 + i)));
            }
            list->setSelectionKey(labels);
            for (int i = 0; i < size; ++i) list->append<PinyinCandidate>(this, i, state.page.texts[i]);
            list->setCursorIndex(std::min(static_cast<int>(state.page.highlightInPage), size - 1));
            panel.setCandidateList(std::move(list));
        }
    }
    ic->updatePreedit();
    ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
}

} // namespace pinshuo
