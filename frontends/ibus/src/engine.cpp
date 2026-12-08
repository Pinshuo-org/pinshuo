// IBus 引擎进程 ibus-engine-pinshuo(决策 0004)。
//
// IBus 的引擎是 ibus-daemon 启动的独立进程,同一时间只有一个当前引擎,所以拼音和语音在同一个进程里、共用一个会话。
// 一个可执行文件提供两个引擎,用 --engine 选一个,各有自己的组件文件(可以分开安装):
//   pinshuo        拼音加语音
//   pinshuo-voice  只有语音;其余按键全部放行(返回 FALSE),不影响用户的正常输入
// 语音在 IBus 上只在这个引擎是当前引擎时才有入口(守护进程只把键发给当前引擎,见决策 0004 的"IBus 限制的核对结果"),
// 所以它不是全局的,这与 fcitx5 的 pinshuo-voice 插件不同。
//
// 引擎实例对应一个"输入上下文"(会话键 = 实例地址)。框架无关的部分在 frontends/common:
// 语音状态机 VoiceController、拼音状态机 PinyinController、会话 GatewaySession;这里只做 IBus 一侧:
// 热键的修饰键判断、预编辑和候选表怎么画、上屏、定时器(GLib)、线程投递(g_idle_add)。
#include <ibus.h>

#include <chrono>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <optional>
#include <string>

#include "gateway-address.h"
#include "gateway-connection.h"
#include "pinyin-client.h"
#include "pinyin-controller.h"
#include "status-watcher.h"
#include "ui-client.h"
#include "voice-controller.h"
#include "voice-key.h"

namespace {

using pinshuo::GatewaySession;
using pinshuo::PinyinController;
using pinshuo::UiClient;
using pinshuo::VoiceController;

// 与 fcitx5 插件同值:截止时间覆盖 Gateway 的后端超时。
constexpr std::chrono::milliseconds kCallTimeout{700};
constexpr std::chrono::milliseconds kSpeechCallTimeout{1500};
constexpr std::chrono::milliseconds kCapabilityTimeout{2000};

struct Globals {
    std::shared_ptr<pinshuo::PinyinClient> client;
    bool withPinyin = true; // 引擎 pinshuo 为真,pinshuo-voice 为假
    guint voiceKey = IBUS_KEY_Alt_R;
    pinshuo::VoiceKeyWatcher voiceKeyWatcher;
    bool voiceKeyHeld = false; // 热键正按着(按下被处理、还没松开)
} g;

// 热键:环境变量 PINSHUO_VOICE_KEY,否则配置文件 voice-key(见 voice-key.h);没有或无效时用右 Alt(Alt_R)。
// 启动时读一次,之后按键时由 VoiceKeyWatcher 隔一秒再看,所以设置面板里改了键不用重启引擎。
guint resolveVoiceKey(const std::string &name) {
    if (name.empty()) return IBUS_KEY_Alt_R;
    const guint key = ibus_keyval_from_name(name.c_str());
    if (key == IBUS_KEY_VoidSymbol) {
        g_warning("pinshuo: invalid voice key '%s' (%s or the %s file); using Alt_R", name.c_str(), pinshuo::kVoiceKeyEnv, pinshuo::kVoiceKeyFile);
        return IBUS_KEY_Alt_R;
    }
    return key;
}

// 语音热键本身以外的修饰键按住时,热键不触发(与 fcitx5 一侧一致)。
guint disallowedModifiersForVoice(guint key) {
    guint mask = 0;
    if (key != IBUS_KEY_Shift_L && key != IBUS_KEY_Shift_R) mask |= IBUS_SHIFT_MASK;
    if (key != IBUS_KEY_Control_L && key != IBUS_KEY_Control_R) mask |= IBUS_CONTROL_MASK;
    if (key != IBUS_KEY_Alt_L && key != IBUS_KEY_Alt_R) mask |= IBUS_MOD1_MASK;
    if (key != IBUS_KEY_Super_L && key != IBUS_KEY_Super_R) mask |= IBUS_SUPER_MASK;
    return mask;
}

constexpr guint kPinyinBlockingMask = IBUS_SHIFT_MASK | IBUS_CONTROL_MASK | IBUS_MOD1_MASK | IBUS_SUPER_MASK;
// 选择卡里带这些修饰键的数字和方向键按 Other 处理(见 choiceKeyFromKeysym)。
constexpr guint kChordMask = IBUS_CONTROL_MASK | IBUS_MOD1_MASK | IBUS_SUPER_MASK;

// 选择卡的键映射在 common 里用 X11 keysym 字面值写的;IBus 的 IBUS_KEY_* 与之同值,这里核对。
static_assert(IBUS_KEY_Tab == 0xff09 && IBUS_KEY_ISO_Left_Tab == 0xfe20 && IBUS_KEY_Return == 0xff0d && IBUS_KEY_KP_Enter == 0xff8d,
              "keysym values used by choiceKeyFromKeysym");
static_assert(IBUS_KEY_Escape == 0xff1b && IBUS_KEY_Left == 0xff51 && IBUS_KEY_Up == 0xff52 && IBUS_KEY_Right == 0xff53 &&
                  IBUS_KEY_Down == 0xff54,
              "keysym values used by choiceKeyFromKeysym");
static_assert(IBUS_KEY_KP_1 == 0xffb1 && IBUS_KEY_KP_9 == 0xffb9 && IBUS_KEY_1 == 0x31 && IBUS_KEY_9 == 0x39,
              "keysym values used by choiceKeyFromKeysym");
static_assert(IBUS_KEY_Shift_L == 0xffe1 && IBUS_KEY_Hyper_R == 0xffee && IBUS_KEY_ISO_Level3_Shift == 0xfe03,
              "keysym values used by choiceKeyFromKeysym");

IBusText *underlined(const std::string &text) {
    IBusText *t = ibus_text_new_from_string(text.c_str());
    ibus_text_append_attribute(t, IBUS_ATTR_TYPE_UNDERLINE, IBUS_ATTR_UNDERLINE_SINGLE, 0, static_cast<guint>(ibus_text_get_length(t)));
    return t;
}

// 预编辑和候选表的绘制,语音和拼音共用(同一时间只有一方在画,互斥由会话保证)。
void drawPreedit(IBusEngine *engine, const std::string &text, int byteCursor) {
    if (text.empty()) {
        ibus_engine_hide_preedit_text(engine);
        return;
    }
    IBusText *t = underlined(text);
    const guint cursor = static_cast<guint>(g_utf8_pointer_to_offset(text.c_str(), text.c_str() + byteCursor));
    ibus_engine_update_preedit_text(engine, t, cursor, TRUE);
}

struct GlibTimerState {
    guint id = 0;
    bool done = false;
};

class GlibTimer final : public pinshuo::UiTimer {
public:
    explicit GlibTimer(std::shared_ptr<GlibTimerState> state) : state_(std::move(state)) {}
    ~GlibTimer() override {
        if (!state_->done) g_source_remove(state_->id); // 取消:destroy notify 释放闭包
    }

private:
    std::shared_ptr<GlibTimerState> state_;
};

struct TimerClosure {
    std::function<void()> fn;
    std::shared_ptr<GlibTimerState> state;
};

struct PostClosure {
    std::weak_ptr<bool> hostAlive;
    std::function<void()> fn;
};

// 语音和拼音的适配器共用:一次性定时器、回到主线程。
std::unique_ptr<pinshuo::UiTimer> glibStartTimer(std::chrono::milliseconds delay, std::function<void()> fn) {
    auto state = std::make_shared<GlibTimerState>();
    auto *closure = new TimerClosure{std::move(fn), state};
    state->id = g_timeout_add_full(
        G_PRIORITY_DEFAULT, static_cast<guint>(delay.count()),
        [](gpointer data) -> gboolean {
            auto *c = static_cast<TimerClosure *>(data);
            c->state->done = true;
            c->fn();
            return G_SOURCE_REMOVE;
        },
        closure, [](gpointer data) { delete static_cast<TimerClosure *>(data); });
    return std::make_unique<GlibTimer>(std::move(state));
}

// 可从事件流的后台线程调用:g_idle_add 是线程安全的。引擎实例销毁后到达的任务,靠 alive 丢弃。
std::function<void(std::function<void()>)> glibPoster(std::weak_ptr<bool> alive) {
    return [alive](std::function<void()> fn) {
        auto *c = new PostClosure{alive, std::move(fn)};
        g_idle_add_full(
            G_PRIORITY_DEFAULT,
            [](gpointer data) -> gboolean {
                auto *p = static_cast<PostClosure *>(data);
                if (p->hostAlive.lock()) p->fn();
                return G_SOURCE_REMOVE;
            },
            c, [](gpointer data) { delete static_cast<PostClosure *>(data); });
    };
}

class IbusVoiceHost final : public pinshuo::VoiceHost {
public:
    IbusVoiceHost(IBusEngine *engine, GatewaySession *session) : engine_(engine), session_(session) {}

    bool pinyinComposing() const override { return session_->pinyinComposing(); }
    void showPreedit(const std::string &text) override {
        drawPreedit(engine_, text, static_cast<int>(text.size()));
        ibus_engine_hide_lookup_table(engine_);
        session_->bumpPanelEpoch();
    }
    void clearPreedit() override { showPreedit(std::string()); }
    void commit(const std::string &text) override { ibus_engine_commit_text(engine_, ibus_text_new_from_string(text.c_str())); }
    void pinyinCompositionLost() override { session_->notifyCompositionLost(); }

    std::unique_ptr<pinshuo::UiTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) override {
        return glibStartTimer(delay, std::move(fn));
    }

    std::function<void(std::function<void()>)> mainThreadPoster() override { return glibPoster(alive_); }

    void logInfo(const std::string &message) override { g_message("%s", message.c_str()); }
    void logWarn(const std::string &message) override { g_warning("%s", message.c_str()); }

private:
    IBusEngine *engine_;
    GatewaySession *session_;
    std::shared_ptr<bool> alive_ = std::make_shared<bool>(true);
};

class IbusPinyinHost final : public pinshuo::PinyinHost {
public:
    explicit IbusPinyinHost(IBusEngine *engine) : engine_(engine) {}

    void render(const pinshuo::PinyinView &view) override {
        // systemUi 为假:界面辅助进程的候选卡片在画预编辑和候选,这里全部收起。
        if (!view.composing || !view.systemUi) {
            ibus_engine_hide_preedit_text(engine_);
            ibus_engine_hide_lookup_table(engine_);
            return;
        }
        drawPreedit(engine_, view.preedit, static_cast<int>(view.cursor <= view.preedit.size() ? view.cursor : view.preedit.size()));
        if (view.page.texts.empty()) {
            ibus_engine_hide_lookup_table(engine_);
            return;
        }
        // 候选表只放 Gateway 给的这一页;翻页和高亮都由 Gateway 决定。
        const guint size = static_cast<guint>(view.page.texts.size());
        IBusLookupTable *table = ibus_lookup_table_new(size, 0, TRUE, FALSE);
        for (const std::string &text : view.page.texts) ibus_lookup_table_append_candidate(table, ibus_text_new_from_string(text.c_str()));
        ibus_lookup_table_set_cursor_pos(table, view.page.highlightInPage < size ? view.page.highlightInPage : size - 1);
        ibus_engine_update_lookup_table(engine_, table, TRUE);
    }
    void commit(const std::string &text) override { ibus_engine_commit_text(engine_, ibus_text_new_from_string(text.c_str())); }

    // IBus 的 set_cursor_location 给的矩形。没收到过(或四个值全是 0)就是未知。X11 下是屏幕坐标;
    // 是不是全局坐标由 CardView 按平台判断。
    std::optional<pinshuo::CaretRect> caretRect() const override { return caret_; }
    void setCaret(int x, int y, int width, int height) {
        if (x == 0 && y == 0 && width == 0 && height == 0) {
            caret_.reset();
            return;
        }
        pinshuo::CaretRect rect;
        rect.x = static_cast<float>(x);
        rect.y = static_cast<float>(y);
        rect.width = static_cast<float>(width);
        rect.height = static_cast<float>(height);
        caret_ = rect;
    }

    std::unique_ptr<pinshuo::UiTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) override {
        return glibStartTimer(delay, std::move(fn));
    }
    std::function<void(std::function<void()>)> mainThreadPoster() override { return glibPoster(alive_); }

    void logInfo(const std::string &message) override { g_message("%s", message.c_str()); }
    void logWarn(const std::string &message) override { g_warning("%s", message.c_str()); }

private:
    IBusEngine *engine_;
    std::optional<pinshuo::CaretRect> caret_;
    std::shared_ptr<bool> alive_ = std::make_shared<bool>(true);
};

// 一个引擎实例的状态,第一次回调时创建。声明顺序有意义:成员按相反顺序销毁,控制器先于它们用到的适配器和会话。
struct EngineState {
    std::shared_ptr<GatewaySession> session;
    std::unique_ptr<IbusVoiceHost> voiceHost;
    std::unique_ptr<VoiceController> voice;
    std::unique_ptr<IbusPinyinHost> pinyinHost;
    std::unique_ptr<PinyinController> pinyin; // 只有 pinshuo 引擎有

    EngineState(IBusEngine *engine, const void *key) {
        session = pinshuo::SessionTable::instance().acquire(key, g.client, [](const std::string &m) { g_warning("%s", m.c_str()); });
        voiceHost = std::make_unique<IbusVoiceHost>(engine, session.get());
        voice = std::make_unique<VoiceController>(*session, *voiceHost, UiClient::shared("ibus"));
        if (g.withPinyin) {
            pinyinHost = std::make_unique<IbusPinyinHost>(engine);
            pinyin = std::make_unique<PinyinController>(*session, *pinyinHost, UiClient::shared("ibus"));
        }
    }
    ~EngineState() {
        // 先放手拼音一侧(组合中先 PinyinReset),再停语音;会话由最后一个放手的关闭。
        pinyin.reset();
        voice->shutdown();
    }
};

} // namespace

extern "C" {

typedef struct _PinshuoEngine {
    IBusEngine parent;
    EngineState *state;
} PinshuoEngine;
typedef struct _PinshuoEngineClass {
    IBusEngineClass parent;
} PinshuoEngineClass;

GType pinshuo_engine_get_type(void);
G_DEFINE_TYPE(PinshuoEngine, pinshuo_engine, IBUS_TYPE_ENGINE)

#define PINSHUO_ENGINE(o) (reinterpret_cast<PinshuoEngine *>(o))

static EngineState &stateOf(IBusEngine *engine) {
    PinshuoEngine *self = PINSHUO_ENGINE(engine);
    if (!self->state) self->state = new EngineState(engine, engine);
    return *self->state;
}

// 按键的去向:
//   - 语音热键(默认右 Alt):按下 SpeechPress,松开 SpeechRelease,结果经 SessionEvents 上屏。
//   - 语音进行中按 Esc:取消。
//   - 其余:pinshuo 引擎交给拼音(PinyinController 分流);pinshuo-voice 引擎一律放行(返回 FALSE)。
static gboolean engine_process_key_event(IBusEngine *engine, guint keyval, guint keycode, guint state) {
    (void)keycode;
    EngineState &s = stateOf(engine);
    const bool release = (state & IBUS_RELEASE_MASK) != 0;
    // 设置面板里改了键:隔一秒看一次,改了就换。热键正按着时不换,免得松开的键对不上(识别还在进行不算按着)。
    if (g.voiceKeyHeld && !s.voice->active()) g.voiceKeyHeld = false; // 按着却没有语音在进行:松开事件丢了
    std::string newKeyName;
    if (!g.voiceKeyHeld && g.voiceKeyWatcher.changed(&newKeyName)) g.voiceKey = resolveVoiceKey(newKeyName);
    if (s.voice->choiceActive()) {
        // 多引擎选择卡打开时键盘归语音:单独的修饰键交还应用;其余键按下时处理,抬起时都吞掉。
        const pinshuo::ChoiceKey key = pinshuo::choiceKeyFromKeysym(keyval, (state & IBUS_SHIFT_MASK) != 0, (state & kChordMask) != 0);
        if (key.kind == pinshuo::ChoiceKey::Kind::Modifier) return FALSE;
        if (!release) s.voice->handleChoiceKey(key);
        return TRUE;
    }
    if (keyval == g.voiceKey) {
        if (release) {
            g.voiceKeyHeld = false;
            return s.voice->released();
        }
        if (state & disallowedModifiersForVoice(g.voiceKey)) return FALSE;
        g.voiceKeyHeld = true;
        return s.voice->pressed();
    }
    if (release) return FALSE;
    if (s.voice->active()) return keyval == IBUS_KEY_Escape && s.voice->cancel();
    if (!s.pinyin) return FALSE;
    if (state & kPinyinBlockingMask) return FALSE; // 带 Shift、Ctrl、Alt、Super 的键交还应用
    return s.pinyin->key(keyval);
}

// 悬浮工具栏的活动状态:引擎成为(不再是)当前输入法。有拼音的引擎走拼音控制器,只有语音的引擎走语音控制器;没有界面辅助进程时什么也不做。
// 用 enable/disable 而不是 focus_in/out:工具栏表示"当前输入法是拼说",在窗口之间切焦点(包括点到设置面板)时它应该留着。
static void setToolbarActive(EngineState &s, bool active) {
    if (s.pinyin) {
        s.pinyin->setEngineActive(active);
    } else {
        s.voice->setEngineActive(active);
    }
}

// 引擎属性里的"设置…"按钮(IBus 面板里引擎名旁边的菜单)。点击触发 property_activate。
static void registerSettingsProperty(IBusEngine *engine) {
    IBusPropList *list = ibus_prop_list_new();
    IBusText *label = ibus_text_new_from_string("设置…");
    IBusText *tooltip = ibus_text_new_from_string("拼说设置");
    IBusProperty *prop = ibus_property_new("pinshuo-settings", PROP_TYPE_NORMAL, label, "preferences-system", tooltip, TRUE, TRUE,
                                           PROP_STATE_UNCHECKED, nullptr);
    ibus_prop_list_append(list, prop);
    ibus_engine_register_properties(engine, list);
}

static void engine_enable(IBusEngine *engine) {
    setToolbarActive(stateOf(engine), true);
    registerSettingsProperty(engine);
}
static void engine_focus_in(IBusEngine *engine) {
    setToolbarActive(stateOf(engine), true);
    registerSettingsProperty(engine);
}
static void engine_property_activate(IBusEngine *engine, const gchar *name, guint) {
    if (!name || std::strcmp(name, "pinshuo-settings") != 0) return;
    EngineState &s = stateOf(engine);
    // 只有语音的引擎打开语音页;有拼音的引擎打开第一页(上次的页)。
    if (s.pinyin) {
        s.pinyin->openSettings();
    } else {
        s.voice->openSettings("voice");
    }
}

// 失焦或停用:拼音重置组合并放手,语音停掉事件流并放手。下一次输入时重新打开会话。
static void releaseAll(IBusEngine *engine) {
    EngineState &s = stateOf(engine);
    if (s.pinyin) s.pinyin->release();
    s.voice->shutdown();
}
static void engine_focus_out(IBusEngine *engine) { releaseAll(engine); }
static void engine_disable(IBusEngine *engine) {
    releaseAll(engine);
    setToolbarActive(stateOf(engine), false);
}
static void engine_reset(IBusEngine *engine) {
    EngineState &s = stateOf(engine);
    s.voice->resetByApplication();
    if (s.pinyin) s.pinyin->resetByApplication();
}
// 鼠标点中候选表的一行:index 是页内下标,与按数字键相同。
static void engine_candidate_clicked(IBusEngine *engine, guint index, guint button, guint state) {
    (void)button;
    (void)state;
    EngineState &s = stateOf(engine);
    if (s.pinyin) s.pinyin->pickRow(static_cast<int>(index));
}

// 应用报告光标位置:拼音的候选卡片跟着走。语音面板在固定位置,不用它。
static void engine_set_cursor_location(IBusEngine *engine, gint x, gint y, gint w, gint h) {
    EngineState &s = stateOf(engine);
    if (!s.pinyin) return;
    s.pinyinHost->setCaret(x, y, w, h);
    s.pinyin->caretMoved();
}

static void engine_finalize(GObject *object) {
    PinshuoEngine *self = PINSHUO_ENGINE(object);
    delete self->state;
    self->state = nullptr;
    G_OBJECT_CLASS(pinshuo_engine_parent_class)->finalize(object);
}

static void pinshuo_engine_class_init(PinshuoEngineClass *klass) {
    G_OBJECT_CLASS(klass)->finalize = engine_finalize;
    IBusEngineClass *ec = IBUS_ENGINE_CLASS(klass);
    ec->process_key_event = engine_process_key_event;
    ec->focus_out = engine_focus_out;
    ec->disable = engine_disable;
    ec->enable = engine_enable;
    ec->focus_in = engine_focus_in;
    ec->property_activate = engine_property_activate;
    ec->reset = engine_reset;
    ec->candidate_clicked = engine_candidate_clicked;
    ec->set_cursor_location = engine_set_cursor_location;
}
static void pinshuo_engine_init(PinshuoEngine *self) { self->state = nullptr; }

} // extern "C"

namespace {

void onDisconnected(IBusBus *, gpointer) { ibus_quit(); }

} // namespace

// 用法:ibus-engine-pinshuo --engine pinshuo|pinshuo-voice [--ibus]
//   --ibus  由 ibus-daemon 按组件文件的 <exec> 启动(安装后的方式):只请求总线名,组件已由守护进程读过。
//   不带    自己向守护进程注册组件(开发时手动运行)。
int main(int argc, char **argv) {
    std::string engineName = "pinshuo";
    bool launchedByDaemon = false;
    for (int i = 1; i < argc; ++i) {
        if (std::strcmp(argv[i], "--ibus") == 0) {
            launchedByDaemon = true;
        } else if (std::strcmp(argv[i], "--engine") == 0 && i + 1 < argc) {
            engineName = argv[++i];
        }
    }
    if (engineName != "pinshuo" && engineName != "pinshuo-voice") {
        std::fprintf(stderr, "ibus-engine-pinshuo: unknown engine '%s'\n", engineName.c_str());
        return 2;
    }
    g.withPinyin = engineName == "pinshuo";
    {
        std::string name;
        g.voiceKeyWatcher.changed(&name);
        g.voiceKey = resolveVoiceKey(name);
    }

    // 没有 Gateway 地址的前端要明确报错,不用默认地址凑合运行(与 fcitx5 插件一致)。
    pinshuo::GatewayAddress address;
    std::string error;
    if (!pinshuo::parseGatewayAddress(std::getenv(pinshuo::kGatewayAddrEnv), &address, &error)) {
        std::fprintf(stderr, "ibus-engine-pinshuo: not started: %s\n", error.c_str());
        return 1;
    }
    g.client = std::make_shared<pinshuo::PinyinClient>(pinshuo::GatewayConnection(address), kCallTimeout, kSpeechCallTimeout);
    pinshuo::client::v1::GetCapabilitiesResponse response;
    if (!g.client->connection().getCapabilities(kCapabilityTimeout, &response, &error)) {
        // 能力未知不是启动失败:输入照常进行,按键时再经 Gateway 判断。
        g_warning("pinshuo: gateway capabilities unknown: %s", error.c_str());
    }
    // 常驻读 Gateway 状态,转给界面辅助进程的托盘。Gateway 此刻连不上也没关系:监视会报"连不上"并重连。
    pinshuo::StatusWatcher::startShared("ibus");

    ibus_init();
    IBusBus *bus = ibus_bus_new();
    if (!ibus_bus_is_connected(bus)) {
        std::fprintf(stderr, "ibus-engine-pinshuo: not connected to the ibus daemon\n");
        return 1;
    }
    g_signal_connect(bus, "disconnected", G_CALLBACK(onDisconnected), nullptr);
    IBusFactory *factory = ibus_factory_new(ibus_bus_get_connection(bus));
    ibus_factory_add_engine(factory, engineName.c_str(), pinshuo_engine_get_type());
    if (launchedByDaemon) {
        ibus_bus_request_name(bus, g.withPinyin ? "org.pinshuo.IBus.Pinyin" : "org.pinshuo.IBus.Voice", 0);
    } else {
        IBusComponent *component =
            ibus_component_new(g.withPinyin ? "org.pinshuo.IBus.Pinyin" : "org.pinshuo.IBus.Voice", "Pinshuo", "0.1", "MIT", "pinshuo", "", "", "pinshuo");
        ibus_component_add_engine(component, ibus_engine_desc_new(engineName.c_str(), g.withPinyin ? "Pinshuo" : "Pinshuo Voice",
                                                                  g.withPinyin ? "Pinyin and voice input" : "Voice input only", "zh", "MIT",
                                                                  "pinshuo", "", "default"));
        if (!ibus_bus_register_component(bus, component)) {
            std::fprintf(stderr, "ibus-engine-pinshuo: register_component failed\n");
            return 1;
        }
    }
    ibus_main();
    return 0;
}
