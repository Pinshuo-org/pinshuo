// 拼音插件 pinshuo:fcitx5 的 InputMethodEngineV2(Category=InputMethod 的插件必须是它,否则 fcitx5 5.1.23 在 listInputMethods 上段错误)。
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
            // 输入上下文(决策 0022):周围文字变了就更新。内容不进日志。
            contextWatcher_ = i->watchEvent(fcitx::EventType::InputContextSurroundingTextUpdated, fcitx::EventWatcherPhase::Default, [this](fcitx::Event &e) {
                pushContext(static_cast<fcitx::InputContextEvent &>(e).inputContext());
            });
            FCITX_INFO() << "pinshuo: input context collection is on";
        }
        FCITX_INFO() << "pinshuo: loaded";
        char caps[512] = {};
        if (pinshuo_core_capabilities(core, caps, sizeof caps)) FCITX_INFO() << "pinshuo: gateway capabilities " << caps;
        else FCITX_WARN() << "pinshuo: gateway capabilities unknown: " << caps; // 能力未知不是加载失败
    }
    ~PinyinAddon() override { shell_.instance->userInterfaceManager().unregisterAction(&settings_); }

    // 键事件交给核心:抬起、带 Ctrl/Alt/Super 的键、带 Shift 的非符号键、没有组合时不会被转换的非字母键由它判断(看 rawKey 的修饰键:key() 已归一化,去掉了字母的 Shift)。
    void keyEvent(const fcitx::InputMethodEntry &, fcitx::KeyEvent &e) override {
        if (pinshuo_pinyin_key(pinyin(e.inputContext()), e.key().sym(), e.rawKey().states(), e.isRelease())) e.filterAndAccept();
    }
    void activate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &e) override {
        e.inputContext()->statusArea().addAction(fcitx::StatusGroup::InputMethod, &settings_); // fcitx5 失焦时清空状态区,每次激活再加
        pinshuo_pinyin_set_active(pinyin(e.inputContext()), 1);
        // 没开采集时也要推:敏感输入框要把"只有类型"的上下文交给核心(决策 0037),核心在没开采集时只认这一种。
        pushContext(e.inputContext());
    }
    void reset(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &e) override { pinshuo_pinyin_reset(pinyin(e.inputContext())); }
    void deactivate(const fcitx::InputMethodEntry &, fcitx::InputContextEvent &e) override { pinshuo_pinyin_set_active(pinyin(e.inputContext()), 0); }
private:
    // 输入框类型:密码和敏感优先(核心收到 6 只带类型,不带程序标识和文字),再看网址、邮箱、数字、终端。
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
        // 没开采集(PINSHUO_CONTEXT)时不读程序标识和周围文字:核心只看类型。敏感输入框也不读它们。
        const bool collect = pinshuo_context_enabled() != 0 && kind != 6;
        const auto &st = ic->surroundingText();
        // 应用没有提供周围文字时只带程序标识。
        const bool haveText = collect && st.isValid();
        const std::string program = collect ? ic->program() : std::string();
        pinshuo_pinyin_set_context(pinyin(ic), program.empty() ? nullptr : program.c_str(), kind, haveText ? st.text().c_str() : nullptr, haveText ? st.cursor() : 0);
    }
    PinshuoPinyin *pinyin(fcitx::InputContext *ic) { return ic->propertyFor(&factory_)->pinyin; }

    Shell shell_; // 最先构造、最后销毁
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
