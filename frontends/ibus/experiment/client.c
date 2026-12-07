/* 试验的客户端一侧:扮演应用(两个输入上下文 A 和 B),向 ibus-daemon 发按键,检查引擎收到了什么。
 * 用法:client <引擎日志路径>。每个检查打印 PASS 或 FAIL;有失败时退出码为 1。
 */
#include <ibus.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int failures;
static char *committed; /* A 上收到的上屏文字 */

static void check(gboolean ok, const char *what) {
    printf("%s %s\n", ok ? "PASS" : "FAIL", what);
    if (!ok) ++failures;
}

static void pump(int ms) {
    gint64 until = g_get_monotonic_time() + (gint64)ms * 1000;
    while (g_get_monotonic_time() < until) g_main_context_iteration(NULL, FALSE), g_usleep(2000);
}

static void on_commit(IBusInputContext *ic, IBusText *text, gpointer data) {
    (void)ic; (void)data;
    g_free(committed);
    committed = g_strdup(ibus_text_get_text(text));
}

static char *slurp(const char *path) {
    char *content = NULL;
    g_file_get_contents(path, &content, NULL, NULL);
    return content ? content : g_strdup("");
}

/* 引擎日志里 "key <keyval>" 出现了几次。 */
static int count_key(const char *path, guint keyval) {
    char *log = slurp(path);
    char needle[32];
    snprintf(needle, sizeof needle, "key %u\n", keyval);
    int n = 0;
    for (const char *p = log; (p = strstr(p, needle)); p += strlen(needle)) ++n;
    g_free(log);
    return n;
}

static IBusInputContext *new_context(IBusBus *bus, const char *name) {
    IBusInputContext *ic = ibus_bus_create_input_context(bus, name);
    ibus_input_context_set_capabilities(ic, IBUS_CAP_FOCUS);
    pump(200);
    return ic;
}

static void set_global(IBusBus *bus, const char *engine) {
    if (!ibus_bus_set_global_engine(bus, engine)) fprintf(stderr, "set_global_engine(%s) failed\n", engine);
    pump(500);
}

/* 在 ctx 上按一下 keyval,返回按键是否被消费;之后让事件走完。 */
static gboolean press(IBusInputContext *ctx, guint keyval, guint keycode) {
    gboolean handled = ibus_input_context_process_key_event(ctx, keyval, keycode, 0);
    pump(200);
    return handled;
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: client <engine-log>\n");
        return 2;
    }
    const char *log = argv[1];
    ibus_init();
    IBusBus *bus = ibus_bus_new();
    check(ibus_bus_is_connected(bus), "connected to ibus-daemon");

    /* 两个"应用"的输入上下文。IBus 的默认是全局引擎:所有输入上下文用同一个当前引擎。 */
    IBusInputContext *a = new_context(bus, "app-a");
    IBusInputContext *b = new_context(bus, "app-b");
    g_signal_connect(a, "commit-text", G_CALLBACK(on_commit), NULL);
    ibus_input_context_focus_in(a);
    pump(200);

    /* 1. 拼说语音引擎是当前引擎:收到按键,直通不干扰输入,能上屏。 */
    set_global(bus, "pinshuo-voice-exp");
    check(!press(a, IBUS_KEY_a, 38), "engine current: an ordinary key is not consumed (pass-through leaves typing intact)");
    check(count_key(log, IBUS_KEY_a) == 1, "engine current: the engine received the key");
    check(press(a, IBUS_KEY_F12, 96), "engine current: the engine consumes F12");
    check(committed && strcmp(committed, "语音") == 0, "engine current: its commit reached the focused context");

    /* 2. 全局引擎对所有输入上下文生效:换到另一个应用的上下文,键照样到。 */
    ibus_input_context_focus_in(b);
    pump(200);
    press(b, IBUS_KEY_x, 53);
    check(count_key(log, IBUS_KEY_x) == 1, "engine current: another application's context reaches the same engine (global engine mode)");

    /* 3. 用户切到别的引擎:拼说语音引擎收不到任何键。这是 IBus 里语音不能全局的原因(决策 0004)。 */
    set_global(bus, "xkb:us::eng");
    press(b, IBUS_KEY_y, 29);
    press(a, IBUS_KEY_y, 29);
    check(count_key(log, IBUS_KEY_y) == 0, "another engine current: the voice engine receives no key at all (voice is not global)");

    /* 4. 切回来:又收到。 */
    set_global(bus, "pinshuo-voice-exp");
    press(b, IBUS_KEY_z, 52);
    check(count_key(log, IBUS_KEY_z) == 1, "switched back: the engine receives keys again");

    printf(failures ? "ibus experiment: %d failure(s)\n" : "ibus experiment: all checks passed\n", failures);
    return failures ? 1 : 0;
}
