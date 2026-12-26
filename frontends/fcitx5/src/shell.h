// fcitx5 shell (shared by both plugins): translates the callbacks of the Rust core (core/, header pinshuo_fcitx5.h) into fcitx5 calls. Translation only, no business logic.
#pragma once
#include <memory>
#include <fcitx-utils/event.h>
#include <fcitx-utils/eventdispatcher.h>
#include <fcitx-utils/log.h>
#include <fcitx-utils/misc.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputcontextproperty.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include "pinshuo_fcitx5.h"

// The modifier bits in the header must match fcitx5's (the core checks Shift, Ctrl, Alt and Super with these bits).
static_assert(PINSHUO_MOD_SHIFT == uint32_t(fcitx::KeyState::Shift) && PINSHUO_MOD_CTRL == uint32_t(fcitx::KeyState::Ctrl) &&
              PINSHUO_MOD_ALT == uint32_t(fcitx::KeyState::Alt) && PINSHUO_MOD_SUPER == uint32_t(fcitx::KeyState::Super));

namespace pinshuo {
struct Shell;
// Field kind as a value of the client protocol's InputFieldKind: password and sensitive first (6), then URL, email, number, terminal. Used by the pinyin context and by the voice refusal in sensitive fields.
inline int fieldKind(const fcitx::InputContext *ic) {
    const auto flags = ic->capabilityFlags();
    if (flags.test(fcitx::CapabilityFlag::Password) || flags.test(fcitx::CapabilityFlag::Sensitive)) return 6;
    if (flags.test(fcitx::CapabilityFlag::Url)) return 2;
    if (flags.test(fcitx::CapabilityFlag::Email)) return 3;
    if (flags.test(fcitx::CapabilityFlag::Number)) return 4;
    if (flags.test(fcitx::CapabilityFlag::Terminal)) return 5;
    return 1;
}
// One per input context: the matching pinyin or voice handle in the core, also the ic argument of the callbacks. On destruction the core releases the session (PinyinReset first if the composition still exists).
struct Ic : fcitx::InputContextProperty {
    Ic(Shell &s, fcitx::InputContext *c, bool voiceKind);
    explicit Ic(Shell &s) : shell(s), ic(nullptr) {} // bound to no input context: only for timers and posts (continuous recording)
    ~Ic() override;
    Shell &shell;
    fcitx::InputContext *ic;
    PinshuoPinyin *pinyin = nullptr;
    PinshuoVoice *voice = nullptr;
};

// The part common to a plugin in the shell. Members are destroyed in reverse declaration order: the plugin's input contexts (factory) are destroyed before it, so no context is left in the core when it is destructed.
struct Shell {
    Shell(fcitx::Instance *i, PinshuoCore *c) : instance(i), core(c) {
        dispatcher.attach(&i->eventLoop());
        plugin = pinshuo_plugin_new(c, &hostOps);
    }
    ~Shell() {
        pinshuo_plugin_close(plugin); // afterwards the core no longer calls the shell (including posts from background threads); waits for in-flight posts to return
        dispatcher.detach();
        pinshuo_plugin_free(plugin);
        pinshuo_core_release(core);
    }
    fcitx::Instance *instance;
    PinshuoCore *core;
    fcitx::EventDispatcher dispatcher;
    PinshuoPlugin *plugin;
    static const PinshuoHost hostOps;
};
inline Ic::Ic(Shell &s, fcitx::InputContext *c, bool voiceKind) : shell(s), ic(c) {
    if (voiceKind) voice = pinshuo_voice_new(s.plugin, reinterpret_cast<uintptr_t>(c), this);
    else pinyin = pinshuo_pinyin_new(s.plugin, reinterpret_cast<uintptr_t>(c), this);
}
inline Ic::~Ic() { pinshuo_pinyin_free(pinyin); pinshuo_voice_free(voice); }
// Reads PINSHUO_GATEWAY_ADDR (read by the core); rejects loading if it is missing or invalid; otherwise creates plugin A.
template <class A> fcitx::AddonInstance *load(fcitx::AddonManager *m, const char *tag) {
    char err[256] = {};
    PinshuoCore *core = pinshuo_core_acquire(err, sizeof err);
    if (!core) { FCITX_ERROR() << tag << ": not loaded: " << err; return nullptr; }
    return new A(m->instance(), core);
}

} // namespace pinshuo
