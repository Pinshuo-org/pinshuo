#include "pinyin-engine.h"

#include <algorithm>
#include <chrono>
#include <ctime>
#include <memory>
#include <optional>
#include <string>

#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx-utils/log.h>
#include <fcitx-utils/misc.h>
#include <fcitx/candidatelist.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/statusarea.h>
#include <fcitx/userinterfacemanager.h>
#include <fcitx/text.h>

#include "status-watcher.h"
#include "ui-client.h"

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
        // systemUi 为假:界面辅助进程的候选卡片在画预编辑和候选,这里什么都不放(应用里也没有内嵌预编辑)。
        if (view.composing && view.systemUi) {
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

    // fcitx5 的光标矩形是整数像素,没设置过时四个边全是 0。X11 下是根窗口坐标;是不是全局坐标由 CardView 按平台判断。
    std::optional<CaretRect> caretRect() const override {
        const fcitx::Rect &rect = ic_->cursorRect();
        if (rect.left() == 0 && rect.top() == 0 && rect.right() == 0 && rect.bottom() == 0) return std::nullopt;
        CaretRect caret;
        caret.x = static_cast<float>(rect.left());
        caret.y = static_cast<float>(rect.top());
        caret.width = static_cast<float>(rect.width());
        caret.height = static_cast<float>(rect.height());
        return caret;
    }

    std::unique_ptr<UiTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) override {
        auto timer = std::make_unique<Timer>();
        timer->source = engine_->instance()->eventLoop().addTimeEvent(
            CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + std::chrono::duration_cast<std::chrono::microseconds>(delay).count(), 0,
            [fn = std::move(fn)](fcitx::EventSourceTime *, uint64_t) {
                fn();
                return false;
            });
        return timer;
    }

    std::function<void(std::function<void()>)> mainThreadPoster() override {
        // InputContext 的弱引用只能在主线程上取,所以在这里取;返回的函数可以在 UiClient 的后台线程里调用。
        fcitx::TrackableObjectReference<fcitx::InputContext> icRef = ic_->watch();
        fcitx::EventDispatcher *dispatcher = &engine_->dispatcher();
        return [dispatcher, icRef](std::function<void()> fn) { dispatcher->scheduleWithContext(icRef, std::move(fn)); };
    }

private:
    struct Timer final : UiTimer {
        std::unique_ptr<fcitx::EventSourceTime> source;
    };

    static constexpr int kSelectKeys = 5; // 数字键 1 到 5

    PinyinEngine *engine_;
    fcitx::InputContext *ic_;
};

ContextState::ContextState(PinyinEngine *engine, fcitx::InputContext *ic, std::shared_ptr<PinyinClient> client)
    : sessionHolder(SessionTable::instance().acquire(ic, client, [](const std::string &message) { FCITX_WARN() << message; })),
      host(std::make_unique<FcitxPinyinHost>(engine, ic)),
      controller(std::make_unique<PinyinController>(*sessionHolder, *host, UiClient::shared("fcitx5"))) {}

ContextState::~ContextState() = default;

PinyinEngine::PinyinEngine(fcitx::Instance *instance, const GatewayAddress &address)
    : instance_(instance),
      client_(std::make_shared<PinyinClient>(GatewayConnection(address), kCallTimeout, kSpeechCallTimeout)),
      factory_([this](fcitx::InputContext &ic) { return new ContextState(this, &ic, client_); }) {
    dispatcher_.attach(&instance->eventLoop());
    instance->inputContextManager().registerProperty("pinshuo-pinyin", &factory_);
    settingsAction_.setShortText("设置…");
    settingsAction_.setLongText("拼说设置");
    settingsAction_.setIcon("configure");
    settingsAction_.connect<fcitx::SimpleAction::Activated>(
        [this](fcitx::InputContext *ic) { ic->propertyFor(&factory_)->controller->openSettings(); });
    instance->userInterfaceManager().registerAction("pinshuo-settings", &settingsAction_);
    // 光标动了:候选卡片跟着走。组合中才有卡片,不在组合中控制器什么也不做。
    watchers_.push_back(instance->watchEvent(fcitx::EventType::InputContextCursorRectChanged, fcitx::EventWatcherPhase::Default,
                                             [this](fcitx::Event &event) {
                                                 auto &ev = static_cast<fcitx::InputContextEvent &>(event);
                                                 ev.inputContext()->propertyFor(&factory_)->controller->caretMoved();
                                             }));
    FCITX_INFO() << "pinshuo: loaded";
    // 常驻读 Gateway 状态,转给界面辅助进程的托盘。Gateway 此刻连不上也没关系:监视会报"连不上"并重连。
    StatusWatcher::startShared("fcitx5");
    client::v1::GetCapabilitiesResponse response;
    std::string error;
    if (!client_->connection().getCapabilities(kCapabilityTimeout, &response, &error)) {
        // 能力未知不是加载失败:输入照常进行,按键时再经 Gateway 判断。
        FCITX_WARN() << "pinshuo: gateway capabilities unknown: " << error;
        return;
    }
    FCITX_INFO() << "pinshuo: gateway capabilities " << describeCapabilities(response);
}

PinyinEngine::~PinyinEngine() {
    instance_->userInterfaceManager().unregisterAction(&settingsAction_);
    watchers_.clear();
    dispatcher_.detach();
}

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

// 拼说成为这个输入上下文的当前输入法:悬浮工具栏显示(经界面辅助进程,没有辅助进程时什么也不做),状态区出现"设置…"。
void PinyinEngine::activate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) {
    fcitx::InputContext *ic = event.inputContext();
    ic->statusArea().addAction(fcitx::StatusGroup::InputMethod, &settingsAction_);
    ic->propertyFor(&factory_)->controller->setEngineActive(true);
}

// 应用重置了输入框:拼音组合重置,会话保留。语音的取消由语音插件处理。
void PinyinEngine::reset(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) {
    event.inputContext()->propertyFor(&factory_)->controller->resetByApplication();
}

// 失焦、切换输入法:重置组合并放手会话(语音仍占用时会话保留)。下一次输入时重新打开。
void PinyinEngine::deactivate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &event) {
    ContextState &state = *event.inputContext()->propertyFor(&factory_);
    state.controller->release();
    state.controller->setEngineActive(false);
}

void PinyinEngine::pickRow(fcitx::InputContext *ic, int row) { ic->propertyFor(&factory_)->controller->pickRow(row); }

} // namespace pinshuo
