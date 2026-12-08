#include "voice-addon.h"

#include <chrono>
#include <cstdlib>
#include <memory>
#include <string>
#include <vector>

#include <fcitx-utils/key.h>
#include <fcitx-utils/log.h>
#include <fcitx-utils/misc.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/statusarea.h>
#include <fcitx/text.h>
#include <fcitx/userinterfacemanager.h>

#include "status-watcher.h"
#include "ui-client.h"
#include "voice-key.h"

// 选择卡的键映射在 common 里用 X11 keysym 字面值写的(choiceKeyFromKeysym),这里核对 fcitx5 的值与之相同。
static_assert(FcitxKey_Tab == 0xff09 && FcitxKey_ISO_Left_Tab == 0xfe20 && FcitxKey_Return == 0xff0d && FcitxKey_KP_Enter == 0xff8d,
              "keysym values used by choiceKeyFromKeysym");
static_assert(FcitxKey_Escape == 0xff1b && FcitxKey_Left == 0xff51 && FcitxKey_Up == 0xff52 && FcitxKey_Right == 0xff53 &&
                  FcitxKey_Down == 0xff54,
              "keysym values used by choiceKeyFromKeysym");
static_assert(FcitxKey_KP_1 == 0xffb1 && FcitxKey_KP_9 == 0xffb9 && FcitxKey_1 == 0x31 && FcitxKey_9 == 0x39,
              "keysym values used by choiceKeyFromKeysym");
static_assert(FcitxKey_Shift_L == 0xffe1 && FcitxKey_Hyper_R == 0xffee && FcitxKey_ISO_Level3_Shift == 0xfe03,
              "keysym values used by choiceKeyFromKeysym");

namespace pinshuo {
namespace {

// 与 pinyin-engine.cpp 同值:SpeechPress/Release/Cancel 涉及后端触发,截止时间覆盖 Gateway 的后端超时。
constexpr std::chrono::milliseconds kCallTimeout{700};
constexpr std::chrono::milliseconds kSpeechCallTimeout{1500};

// 热键:环境变量 PINSHUO_VOICE_KEY,否则配置文件 voice-key(见 voice-key.h);没有或无效时用右 Alt(Alt_R)。
// 加载时读一次,之后按键时由 VoiceKeyWatcher 隔一秒再看,所以设置面板里改了键不用重启。
fcitx::KeySym resolveVoiceKey(const std::string &name) {
    if (name.empty()) return FcitxKey_Alt_R;
    const fcitx::KeySym sym = fcitx::Key::keySymFromString(name);
    if (sym == FcitxKey_None) {
        FCITX_WARN() << "pinshuo-voice: invalid voice key '" << name << "' (" << kVoiceKeyEnv << " or the " << kVoiceKeyFile << " file); using Alt_R";
        return FcitxKey_Alt_R;
    }
    return sym;
}

fcitx::KeySym resolveInitialVoiceKey(VoiceKeyWatcher &watcher) {
    std::string name;
    watcher.changed(&name);
    return resolveVoiceKey(name);
}

fcitx::KeyStates disallowedModifiersForVoice(fcitx::KeySym sym) {
    fcitx::KeyStates disallowed;
    if (sym != FcitxKey_Shift_L && sym != FcitxKey_Shift_R) disallowed |= fcitx::KeyState::Shift;
    if (sym != FcitxKey_Control_L && sym != FcitxKey_Control_R) disallowed |= fcitx::KeyState::Ctrl;
    if (sym != FcitxKey_Alt_L && sym != FcitxKey_Alt_R) disallowed |= fcitx::KeyState::Alt;
    if (sym != FcitxKey_Super_L && sym != FcitxKey_Super_R) disallowed |= fcitx::KeyState::Super;
    return disallowed;
}

} // namespace

// VoiceController 的 fcitx5 适配:预编辑画到输入上下文,上屏走 commitString,定时器和投递用 fcitx5 的事件循环。
// "拼音有没有组合"和"组合丢失"经共用的会话和拼音插件交流,本插件不碰拼音的显示状态。
class AddonVoiceHost final : public VoiceHost {
public:
    AddonVoiceHost(VoiceAddon *addon, fcitx::InputContext *ic, GatewaySession *session) : addon_(addon), ic_(ic), session_(session) {}

    bool pinyinComposing() const override { return session_->pinyinComposing(); }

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
    void clearPreedit() override { showPreedit(std::string()); }
    void commit(const std::string &text) override { ic_->commitString(text); }
    void pinyinCompositionLost() override { session_->notifyCompositionLost(); }

    std::unique_ptr<VoiceTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) override {
        auto timer = std::make_unique<Timer>();
        timer->source = addon_->instance()->eventLoop().addTimeEvent(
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
        fcitx::EventDispatcher *dispatcher = &addon_->dispatcher();
        return [dispatcher, icRef](std::function<void()> fn) { dispatcher->scheduleWithContext(icRef, std::move(fn)); };
    }

    void logInfo(const std::string &message) override { FCITX_INFO() << message; }
    void logWarn(const std::string &message) override { FCITX_WARN() << message; }

private:
    struct Timer final : VoiceTimer {
        std::unique_ptr<fcitx::EventSourceTime> source;
    };

    VoiceAddon *addon_;
    fcitx::InputContext *ic_;
    GatewaySession *session_;
};

VoiceContext::VoiceContext(VoiceAddon *addon, fcitx::InputContext *ic, std::shared_ptr<PinyinClient> client)
    : sessionHolder(SessionTable::instance().acquire(ic, client, [](const std::string &message) { FCITX_WARN() << message; })),
      host(std::make_unique<AddonVoiceHost>(addon, ic, sessionHolder.get())),
      voice(std::make_unique<VoiceController>(*sessionHolder, *host, UiClient::shared("fcitx5"))) {}

VoiceContext::~VoiceContext() { voice->shutdown(); }

VoiceAddon::VoiceAddon(fcitx::Instance *instance, const GatewayAddress &address)
    : instance_(instance),
      client_(std::make_shared<PinyinClient>(GatewayConnection(address), kCallTimeout, kSpeechCallTimeout)),
      voiceKeySym_(resolveInitialVoiceKey(voiceKeyWatcher_)),
      factory_([this](fcitx::InputContext &ic) { return new VoiceContext(this, &ic, client_); }) {
    dispatcher_.attach(&instance->eventLoop());
    instance->inputContextManager().registerProperty("pinshuo-voice", &factory_);
    // "语音设置…":没有界面辅助进程(PINSHUO_UI=off 或没有地方放 socket)时没有设置面板,也就不加这一项。
    if (UiClient *ui = UiClient::shared("fcitx5")) {
        settingsAction_.setShortText("语音设置…");
        settingsAction_.setLongText("拼说语音设置");
        settingsAction_.setIcon("configure");
        settingsAction_.connect<fcitx::SimpleAction::Activated>([ui](fcitx::InputContext *) { ui->openSettings("voice"); });
        instance->userInterfaceManager().registerAction("pinshuo-voice-settings", &settingsAction_);
        // 状态区在失焦时被 fcitx5 清空:每次获得焦点再加回来(输入法组之后,不占拼音引擎的组)。
        watchers_.push_back(instance->watchEvent(fcitx::EventType::InputContextFocusIn, fcitx::EventWatcherPhase::Default,
                                                 [this](fcitx::Event &event) {
                                                     auto &ev = static_cast<fcitx::InputContextEvent &>(event);
                                                     ev.inputContext()->statusArea().addAction(fcitx::StatusGroup::AfterInputMethod, &settingsAction_);
                                                 }));
    }

    // 输入法之前:不管当前输入法是不是拼说(甚至没有输入法),语音热键都先到这里。
    watchers_.push_back(instance->watchEvent(fcitx::EventType::InputContextKeyEvent, fcitx::EventWatcherPhase::PreInputMethod,
                                             [this](fcitx::Event &event) { onKey(static_cast<fcitx::KeyEvent &>(event)); }));
    // 失焦:停掉事件流和定时器,放手会话。下一次按热键时重新打开。
    watchers_.push_back(instance->watchEvent(fcitx::EventType::InputContextFocusOut, fcitx::EventWatcherPhase::PreInputMethod,
                                             [this](fcitx::Event &event) {
                                                 auto &ev = static_cast<fcitx::InputContextEvent &>(event);
                                                 ev.inputContext()->propertyFor(&factory_)->voice->shutdown();
                                             }));
    // 应用重置了输入框:语音进行中就取消。
    watchers_.push_back(instance->watchEvent(fcitx::EventType::InputContextReset, fcitx::EventWatcherPhase::PreInputMethod,
                                             [this](fcitx::Event &event) {
                                                 auto &ev = static_cast<fcitx::InputContextEvent &>(event);
                                                 ev.inputContext()->propertyFor(&factory_)->voice->resetByApplication();
                                             }));
    FCITX_INFO() << "pinshuo-voice: loaded (voiceKey=" << fcitx::Key::keySymToString(voiceKeySym_, fcitx::KeyStringFormat::Portable)
                 << ")";
    StatusWatcher::startShared("fcitx5");
}

VoiceAddon::~VoiceAddon() {
    watchers_.clear();
    instance_->userInterfaceManager().unregisterAction(&settingsAction_);
    dispatcher_.detach();
}

// 按键的去向:
//   - 语音热键(默认右 Alt):按下调 SpeechPress,松开调 SpeechRelease,结果经 SessionEvents 上屏。
//   - 语音进行中按 Esc:取消语音。
//   - 多引擎选择卡打开时:数字、方向、Tab、Enter、Esc 归语音(见 VoiceController::handleChoiceKey),其余非修饰键吞掉。
//   - 其余键不管。
void VoiceAddon::onKey(fcitx::KeyEvent &event) {
    fcitx::InputContext *ic = event.inputContext();
    VoiceController &voice = *ic->propertyFor(&factory_)->voice;
    // 设置面板里改了键:隔一秒看一次,改了就换。热键正按着时不换,免得松开的键对不上(识别还在进行不算按着)。
    if (voiceKeyHeld_ && !voice.active()) voiceKeyHeld_ = false; // 按着却没有语音在进行:松开事件丢了
    std::string newKeyName;
    if (!voiceKeyHeld_ && voiceKeyWatcher_.changed(&newKeyName)) {
        const fcitx::KeySym next = resolveVoiceKey(newKeyName);
        if (next != voiceKeySym_) {
            voiceKeySym_ = next;
            FCITX_INFO() << "pinshuo-voice: voiceKey=" << fcitx::Key::keySymToString(voiceKeySym_, fcitx::KeyStringFormat::Portable);
        }
    }
    if (voice.choiceActive()) {
        // 多引擎选择卡打开时键盘归语音(不论当前是哪个输入法):单独的修饰键交还应用;其余键,按下时处理,
        // 抬起时都吞掉,不让应用看到。
        const fcitx::Key raw = event.rawKey();
        const ChoiceKey key = choiceKeyFromKeysym(static_cast<uint32_t>(raw.sym()), raw.states().test(fcitx::KeyState::Shift),
                                                  raw.states().testAny(fcitx::KeyStates{fcitx::KeyState::Ctrl, fcitx::KeyState::Alt, fcitx::KeyState::Super}));
        if (key.kind == ChoiceKey::Kind::Modifier) return;
        if (!event.isRelease()) voice.handleChoiceKey(key);
        event.filterAndAccept();
        return;
    }
    if (event.rawKey().sym() == voiceKeySym_) {
        if (event.isRelease()) {
            voiceKeyHeld_ = false;
            if (voice.released()) event.filterAndAccept();
            return;
        }
        if (event.rawKey().states().testAny(disallowedModifiersForVoice(voiceKeySym_))) return;
        voiceKeyHeld_ = true;
        if (voice.pressed()) event.filterAndAccept();
        return;
    }
    if (!event.isRelease() && voice.active() && event.key().sym() == FcitxKey_Escape && voice.cancel()) event.filterAndAccept();
}

} // namespace pinshuo
