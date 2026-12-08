// fcitx5 壳(两个插件共用):把 Rust 核心(core/,头文件 pinshuo_fcitx5.h)的回调翻成 fcitx5 的调用。只翻译,没有业务逻辑。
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

// 头文件里的修饰键位必须与 fcitx5 的一致(核心按这些位判断 Shift、Ctrl、Alt、Super)。
static_assert(PINSHUO_MOD_SHIFT == uint32_t(fcitx::KeyState::Shift) && PINSHUO_MOD_CTRL == uint32_t(fcitx::KeyState::Ctrl) &&
              PINSHUO_MOD_ALT == uint32_t(fcitx::KeyState::Alt) && PINSHUO_MOD_SUPER == uint32_t(fcitx::KeyState::Super));

namespace pinshuo {
struct Shell;
// 每个输入上下文一份:核心里对应的拼音或语音句柄,也是回调的 ic 参数。销毁时核心放手会话(组合还在就先 PinyinReset)。
struct Ic : fcitx::InputContextProperty {
    Ic(Shell &s, fcitx::InputContext *c, bool voiceKind);
    ~Ic() override;
    Shell &shell;
    fcitx::InputContext *ic;
    PinshuoPinyin *pinyin = nullptr;
    PinshuoVoice *voice = nullptr;
};

// 一个插件在壳里的共同部分。成员按声明顺序销毁的反序:插件的输入上下文(factory)在它之前销毁,所以析构时核心里已没有上下文。
struct Shell {
    Shell(fcitx::Instance *i, PinshuoCore *c) : instance(i), core(c) {
        dispatcher.attach(&i->eventLoop());
        plugin = pinshuo_plugin_new(c, &hostOps);
    }
    ~Shell() {
        pinshuo_plugin_close(plugin); // 之后核心不再调用壳(含后台线程里的投递);等在途的投递返回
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
// 读 PINSHUO_GATEWAY_ADDR(核心读),缺失或无效时拒绝加载;否则创建插件 A。
template <class A> fcitx::AddonInstance *load(fcitx::AddonManager *m, const char *tag) {
    char err[256] = {};
    PinshuoCore *core = pinshuo_core_acquire(err, sizeof err);
    if (!core) { FCITX_ERROR() << tag << ": not loaded: " << err; return nullptr; }
    return new A(m->instance(), core);
}

} // namespace pinshuo
