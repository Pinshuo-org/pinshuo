// Voice plugin pinshuo-voice: a regular AddonInstance (Category=Module) that intercepts the voice hotkey before the input method, so Pinshuo does not have to be the current input method.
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
        pinshuo_dictation_open(shell_.plugin, &anywhere_);
        // Continuous recording commits into whichever input context has focus.
        watch(fcitx::EventType::InputContextFocusIn, fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::InputContextEvent &e) { pinshuo_voice_focus_in(voice(e.inputContext())); });
        if (pinshuo_core_ui_enabled(core)) { // without the UI helper process there is no settings panel, so this entry is not added
            settings_.setShortText("语音设置…");
            settings_.setLongText("拼说语音设置");
            settings_.setIcon("configure");
            settings_.connect<fcitx::SimpleAction::Activated>([this](fcitx::InputContext *ic) { pinshuo_voice_open_settings(voice(ic)); });
            i->userInterfaceManager().registerAction("pinshuo-voice-settings", &settings_);
            watch(fcitx::EventType::InputContextFocusIn, fcitx::EventWatcherPhase::Default, [this](fcitx::InputContextEvent &e) {
                e.inputContext()->statusArea().addAction(fcitx::StatusGroup::AfterInputMethod, &settings_); // the status area is cleared on focus out, so add it again on each focus in
            });
        }
        // Before the input method: the voice hotkey arrives here first, whether or not Pinshuo is the current input method.
        watch(fcitx::EventType::InputContextKeyEvent, fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::InputContextEvent &e) {
            auto &k = static_cast<fcitx::KeyEvent &>(e);
            if (pinshuo_voice_key(voice(k.inputContext()), k.key().sym(), k.rawKey().sym(), k.rawKey().states(), k.isRelease())) k.filterAndAccept();
        });
        watch(fcitx::EventType::InputContextFocusOut, fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::InputContextEvent &e) { pinshuo_voice_focus_out(voice(e.inputContext())); });
        watch(fcitx::EventType::InputContextReset, fcitx::EventWatcherPhase::PreInputMethod, [this](fcitx::InputContextEvent &e) { pinshuo_voice_reset(voice(e.inputContext())); });
        char key[64] = {};
        pinshuo_core_voice_key_name(core, key, sizeof key);
        FCITX_INFO() << "pinshuo-voice: loaded (voiceKey=" << key << ")";
    }
    ~VoiceAddon() override {
        pinshuo_dictation_close(); // before anywhere_ goes
        shell_.instance->userInterfaceManager().unregisterAction(&settings_);
    }
private:
    PinshuoVoice *voice(fcitx::InputContext *ic) { return ic->propertyFor(&factory_)->voice; }
    template <class F> void watch(fcitx::EventType type, fcitx::EventWatcherPhase phase, F f) {
        watchers_.push_back(shell_.instance->watchEvent(type, phase, [f](fcitx::Event &e) { f(static_cast<fcitx::InputContextEvent &>(e)); }));
    }

    Shell shell_; // constructed first, destroyed last
    Ic anywhere_{shell_};
    fcitx::FactoryFor<Ic> factory_;
    fcitx::SimpleAction settings_;
    std::vector<std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>>> watchers_;
};
class VoiceFactory : public fcitx::AddonFactory {
    fcitx::AddonInstance *create(fcitx::AddonManager *m) override { return load<VoiceAddon>(m, "pinshuo-voice"); }
};

} // namespace pinshuo
FCITX_ADDON_FACTORY(pinshuo::VoiceFactory)
