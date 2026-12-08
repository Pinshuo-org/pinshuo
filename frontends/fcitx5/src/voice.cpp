// 语音插件 pinshuo-voice:普通的 AddonInstance(Category=Module),在输入法之前拦截语音热键,所以不要求拼说是当前输入法。
#include <fcitx/action.h>
#include <fcitx/addonfactory.h>
#include <fcitx/addoninstance.h>
#include <fcitx/statusarea.h>
#include <fcitx/userinterfacemanager.h>
#include "shell.h"

namespace pinshuo {
class VoiceAddon final : public fcitx::AddonInstance {
public:
    VoiceAddon(fcitx::Instance *i, PinshuoCore *core)
        : shell_(i, core), factory_([this](fcitx::InputContext &ic) { return new Ic(shell_, &ic, true); }) {
        i->inputContextManager().registerProperty("pinshuo-voice", &factory_);
        if (pinshuo_core_ui_enabled(core)) { // 没有界面辅助进程时没有设置面板,也就不加这一项
            settings_.setShortText("语音设置…");
            settings_.setLongText("拼说语音设置");
            settings_.setIcon("configure");
            settings_.connect<fcitx::SimpleAction::Activated>([this](fcitx::InputContext *ic) { pinshuo_voice_open_settings(voice(ic)); });
            i->userInterfaceManager().registerAction("pinshuo-voice-settings", &settings_);
            watch(fcitx::EventType::InputContextFocusIn, fcitx::EventWatcherPhase::Default, [this](fcitx::InputContextEvent &e) {
                e.inputContext()->statusArea().addAction(fcitx::StatusGroup::AfterInputMethod, &settings_); // 失焦时状态区被清空,每次获得焦点再加
            });
        }
        // 输入法之前:不管当前输入法是不是拼说,语音热键都先到这里。
        watch(fcitx::EventType::InputContextKeyEvent, fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::InputContextEvent &e) {
            auto &k = static_cast<fcitx::KeyEvent &>(e);
            if (pinshuo_voice_key(voice(k.inputContext()), k.key().sym(), k.rawKey().sym(), k.rawKey().states(), k.isRelease())) k.filterAndAccept();
        });
        watch(fcitx::EventType::InputContextFocusOut, fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::InputContextEvent &e) { pinshuo_voice_focus_out(voice(e.inputContext())); });
        watch(fcitx::EventType::InputContextReset, fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::InputContextEvent &e) { pinshuo_voice_reset(voice(e.inputContext())); });
        char key[64] = {};
        pinshuo_core_voice_key_name(core, key, sizeof key);
        FCITX_INFO() << "pinshuo-voice: loaded (voiceKey=" << key << ")";
        if (!pinshuo_voice_wired()) FCITX_WARN() << "pinshuo-voice: the voice state machine is not wired in the core yet; the hotkey does nothing";
    }
    ~VoiceAddon() override { shell_.instance->userInterfaceManager().unregisterAction(&settings_); }
private:
    PinshuoVoice *voice(fcitx::InputContext *ic) { return ic->propertyFor(&factory_)->voice; }
    template <class F> void watch(fcitx::EventType type, fcitx::EventWatcherPhase phase, F f) {
        watchers_.push_back(shell_.instance->watchEvent(type, phase, [f](fcitx::Event &e) { f(static_cast<fcitx::InputContextEvent &>(e)); }));
    }

    Shell shell_; // 最先构造、最后销毁
    fcitx::FactoryFor<Ic> factory_;
    fcitx::SimpleAction settings_;
    std::vector<std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>> watchers_;
};
class VoiceFactory : public fcitx::AddonFactory {
    fcitx::AddonInstance *create(fcitx::AddonManager *m) override { return load<VoiceAddon>(m, "pinshuo-voice"); }
};

} // namespace pinshuo
FCITX_ADDON_FACTORY(pinshuo::VoiceFactory)
