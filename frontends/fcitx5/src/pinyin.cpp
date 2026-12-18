// Pinyin plugin pinshuo: the InputMethodEngineV2 of fcitx5 (a plugin with Category=InputMethod must be this type, otherwise fcitx5 5.1.23 segfaults in listInputMethods).
#include <fcitx/action.h>
#include <fcitx/event.h>
#include <fcitx/addonfactory.h>
#include <fcitx/inputmethodengine.h>
#include <fcitx/statusarea.h>
#include <fcitx/userinterfacemanager.h>
#include "shell.h"

namespace pinshuo {
class PinyinAddon final : public fcitx::InputMethodEngineV2 {
public:
    PinyinAddon(fcitx::Instance *i, PinshuoCore *core)
        : shell_(i, core), factory_([this](fcitx::InputContext &ic) { return new Ic(shell_, &ic, false); }) {
        i->inputContextManager().registerProperty("pinshuo-pinyin", &factory_);
        settings_.setShortText("设置…");
        settings_.setLongText("拼说设置");
        settings_.setIcon("configure");
        settings_.connect<fcitx::SimpleAction::Activated>([this](fcitx::InputContext *ic) { pinshuo_pinyin_open_settings(pinyin(ic)); });
        i->userInterfaceManager().registerAction("pinshuo-settings", &settings_);
        watcher_ = i->watchEvent(fcitx::EventType::InputContextCursorRectChanged, fcitx::EventWatcherPhase::Default, [this](fcitx::Event &e) {
            pinshuo_pinyin_caret_moved(pinyin(static_cast<fcitx::InputContextEvent &>(e).inputContext()));
        });
        if (pinshuo_context_enabled()) {
            // Input context (decision 0022): update when the surrounding text changes. Content is not logged.
            contextWatcher_ = i->watchEvent(fcitx::EventType::InputContextSurroundingTextUpdated, fcitx::EventWatcherPhase::Default, [this](fcitx::Event &e) {
                pushContext(static_cast<fcitx::InputContextEvent &>(e).inputContext());
            });
            FCITX_INFO() << "pinshuo: input context collection is on";
        }
        FCITX_INFO() << "pinshuo: loaded";
        char caps[512] = {};
        if (pinshuo_core_capabilities(core, caps, sizeof caps)) FCITX_INFO() << "pinshuo: gateway capabilities " << caps;
        else FCITX_WARN() << "pinshuo: gateway capabilities unknown: " << caps; // unknown capabilities are not a load failure
    }
    ~PinyinAddon() override { shell_.instance->userInterfaceManager().unregisterAction(&settings_); }

    // Key events go to the core, which decides on key release, keys with Ctrl/Alt/Super, non-symbol keys with Shift, and non-letter keys that are not converted without a composition (it reads the modifiers from rawKey: key() is normalized and drops the Shift of letters).
    void keyEvent(const fcitx::InputMethodEntry &, fcitx::KeyEvent &e) override {
        if (pinshuo_pinyin_key(pinyin(e.inputContext()), e.key().sym(), e.rawKey().states(), e.isRelease())) e.filterAndAccept();
    }
    void activate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &e) override {
        e.inputContext()->statusArea().addAction(fcitx::StatusGroup::InputMethod, &settings_); // fcitx5 clears the status area on focus out, so add it again on each activation
        pinshuo_pinyin_set_active(pinyin(e.inputContext()), 1);
        // Push even when collection is off: a sensitive field must hand the "type only" context to the core (decision 0037), which accepts only that kind when collection is off.
        pushContext(e.inputContext());
    }
    void reset(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &e) override { pinshuo_pinyin_reset(pinyin(e.inputContext())); }
    void deactivate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &e) override { pinshuo_pinyin_set_active(pinyin(e.inputContext()), 0); }
private:
    // Field kind: password and sensitive first (the core receives 6 with the type only, no program ID and no text), then URL, email, number, terminal.
    static int fieldKind(const fcitx::InputContext *ic) {
        const auto flags = ic->capabilityFlags();
        if (flags.test(fcitx::CapabilityFlag::Password) || flags.test(fcitx::CapabilityFlag::Sensitive)) return 6;
        if (flags.test(fcitx::CapabilityFlag::Url)) return 2;
        if (flags.test(fcitx::CapabilityFlag::Email)) return 3;
        if (flags.test(fcitx::CapabilityFlag::Number)) return 4;
        if (flags.test(fcitx::CapabilityFlag::Terminal)) return 5;
        return 1;
    }
    void pushContext(fcitx::InputContext *ic) {
        const int kind = fieldKind(ic);
        // When collection (PINSHUO_CONTEXT) is off, do not read the program ID or the surrounding text: the core only looks at the type. Sensitive fields are not read either.
        const bool collect = pinshuo_context_enabled() != 0 && kind != 6;
        const auto &st = ic->surroundingText();
        // When the application provides no surrounding text, only the program ID is sent.
        const bool haveText = collect && st.isValid();
        const std::string program = collect ? ic->program() : std::string();
        pinshuo_pinyin_set_context(pinyin(ic), program.empty() ? nullptr : program.c_str(), kind, haveText ? st.text().c_str() : nullptr, haveText ? st.cursor() : 0);
    }
    PinshuoPinyin *pinyin(fcitx::InputContext *ic) { return ic->propertyFor(&factory_)->pinyin; }

    Shell shell_; // constructed first, destroyed last
    fcitx::FactoryFor<Ic> factory_;
    fcitx::SimpleAction settings_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>> watcher_;
    std::unique_ptr<fcitx::HandlerTableEntry<fcitx::EventHandler>> contextWatcher_;
};
class PinyinFactory : public fcitx::AddonFactory {
    fcitx::AddonInstance *create(fcitx::AddonManager *m) override { return load<PinyinAddon>(m, "pinshuo"); }
};

} // namespace pinshuo
FCITX_ADDON_FACTORY(pinshuo::PinyinFactory)
