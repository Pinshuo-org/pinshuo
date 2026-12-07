/* IBus 最小引擎试验(决策 0004 的"IBus 限制"核对)。
 *
 * 一个什么都不改的直通引擎 "pinshuo-voice-exp":收到的每个按键都写进日志文件,然后返回 FALSE(不处理,键继续交给应用)。
 * F12 是唯一例外:它上屏"语音",返回 TRUE。用来验证三件事(见 client.c):
 *   1. 引擎只在"它是当前输入法的那个输入上下文"里收到按键;
 *   2. 直通(返回 FALSE)不干扰正常输入;
 *   3. 引擎当前时可以上屏。
 * 它不连 Gateway,没有语音:只验证 IBus 的按键分发。
 */
#include <ibus.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static FILE *logfile;

#define EXP_TYPE_ENGINE (exp_engine_get_type())
typedef struct { IBusEngine parent; } ExpEngine;
typedef struct { IBusEngineClass parent; } ExpEngineClass;
GType exp_engine_get_type(void);
G_DEFINE_TYPE(ExpEngine, exp_engine, IBUS_TYPE_ENGINE)

static void note(const char *what, guint value) {
    fprintf(logfile, "%s %u\n", what, value);
    fflush(logfile);
}

static gboolean exp_process_key_event(IBusEngine *engine, guint keyval, guint keycode, guint state) {
    (void)keycode;
    if (state & IBUS_RELEASE_MASK) {
        note("release", keyval);
        return FALSE;
    }
    note("key", keyval);
    if (keyval == IBUS_KEY_F12) {
        ibus_engine_commit_text(engine, ibus_text_new_from_static_string("语音"));
        return TRUE;
    }
    return FALSE;
}
static void exp_focus_in(IBusEngine *e) { (void)e; note("focus-in", 0); }
static void exp_focus_out(IBusEngine *e) { (void)e; note("focus-out", 0); }
static void exp_enable(IBusEngine *e) { (void)e; note("enable", 0); }
static void exp_disable(IBusEngine *e) { (void)e; note("disable", 0); }
static void exp_reset(IBusEngine *e) { (void)e; note("reset", 0); }

static void exp_engine_class_init(ExpEngineClass *klass) {
    IBusEngineClass *engine_class = IBUS_ENGINE_CLASS(klass);
    engine_class->process_key_event = exp_process_key_event;
    engine_class->focus_in = exp_focus_in;
    engine_class->focus_out = exp_focus_out;
    engine_class->enable = exp_enable;
    engine_class->disable = exp_disable;
    engine_class->reset = exp_reset;
}
static void exp_engine_init(ExpEngine *engine) { (void)engine; }

/* 用法:engine [--ibus] <日志路径>。
 * 带 --ibus:由 ibus-daemon 按组件文件(pinshuo-exp.xml 的 exec)启动,这是真实安装的方式;
 * 不带:自己向守护进程注册组件。 */
int main(int argc, char **argv) {
    gboolean launched_by_daemon = FALSE;
    const char *path = "engine.log";
    for (int i = 1; i < argc; ++i) {
        if (strcmp(argv[i], "--ibus") == 0) {
            launched_by_daemon = TRUE;
        } else {
            path = argv[i];
        }
    }
    logfile = fopen(path, "w");
    if (!logfile) {
        perror("fopen");
        return 1;
    }
    ibus_init();
    IBusBus *bus = ibus_bus_new();
    /* 守护进程刚起来时地址文件可能还没写好:重试几秒。 */
    for (int tries = 0; !ibus_bus_is_connected(bus) && tries < 50; ++tries) {
        g_usleep(100000);
        g_object_unref(bus);
        bus = ibus_bus_new();
    }
    if (!ibus_bus_is_connected(bus)) {
        fprintf(stderr, "engine: not connected to the ibus daemon\n");
        return 1;
    }
    IBusFactory *factory = ibus_factory_new(ibus_bus_get_connection(bus));
    ibus_factory_add_engine(factory, "pinshuo-voice-exp", EXP_TYPE_ENGINE);
    if (launched_by_daemon) {
        ibus_bus_request_name(bus, "org.pinshuo.Experiment", 0);
    } else {
        IBusComponent *component = ibus_component_new("org.pinshuo.Experiment", "Pinshuo voice experiment", "0.1", "MIT", "pinshuo",
                                                      "", "", "pinshuo");
        ibus_component_add_engine(component, ibus_engine_desc_new("pinshuo-voice-exp", "Pinshuo Voice (experiment)",
                                                                  "Pass-through engine for the IBus key-dispatch experiment", "zh",
                                                                  "MIT", "pinshuo", "", "default"));
        if (!ibus_bus_register_component(bus, component)) {
            fprintf(stderr, "engine: register_component failed\n");
            return 1;
        }
    }
    note("ready", 0);
    ibus_main();
    return 0;
}
