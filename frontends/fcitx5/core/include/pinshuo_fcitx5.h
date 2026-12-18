/* 拼说 fcitx5 前端核心(libpinshuo_fcitx5_core.so,Rust cdylib)的 C ABI。手写,与 src/lib.rs 里的 #[no_mangle] 一一对应。
 *
 * 分工:这个库管全部逻辑(Gateway 连接、拼音和语音状态机、热键、修饰键判断、界面辅助进程);C++ 壳(../src)只把
 * fcitx5 的对象翻成下面的调用和回调:按键进来、预编辑和候选窗画出去、上屏、定时器、回到主线程。
 *
 * 线程:除 PinshuoHost.poster_post 和 poster_free 外,所有调用和回调都在 fcitx5 的主线程上。
 * 进程里只有一个核心实例:pinyin 和 voice 两个插件 dlopen 到同一个库(同一目录、同一 soname),按输入上下文共用会话。
 * panic 不会越过 ABI:每个入口都用 catch_unwind 兜住,出错时返回 0 / NULL 并往 stderr 写一行(只有函数名)。
 *
 * 字符串都是 NUL 结尾的 UTF-8,只在调用期间有效(接收方要保留就自己复制)。
 */
#ifndef PINSHUO_FCITX5_H
#define PINSHUO_FCITX5_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* 修饰键位:与 fcitx5 的 KeyState 数值相同(壳里有 static_assert),也是 X11 的修饰键掩码。 */
#define PINSHUO_MOD_SHIFT 0x01u
#define PINSHUO_MOD_CTRL 0x04u
#define PINSHUO_MOD_ALT 0x08u
#define PINSHUO_MOD_SUPER 0x40u

typedef struct PinshuoCore PinshuoCore;     /* 进程里唯一,引用计数 */
typedef struct PinshuoPlugin PinshuoPlugin; /* 一个 fcitx5 插件(pinyin 或 voice)接到核心上 */
typedef struct PinshuoPinyin PinshuoPinyin; /* 一个输入上下文里的拼音 */
typedef struct PinshuoVoice PinshuoVoice;   /* 一个输入上下文里的语音 */
typedef struct PinshuoTask PinshuoTask;     /* 要在主线程上运行的任务:壳拿到后恰好调一次 pinshuo_task_free;运行(pinshuo_task_run)可有可无,最多一次 */

/* 要画的预编辑和候选窗。show 为 0 时清空(其余字段忽略);用户看到的预编辑带下划线。 */
typedef struct PinshuoView {
    int show;
    const char *preedit;
    int cursor; /* 字节偏移;-1 表示不设置光标 */
    uint32_t n_candidates;
    const char *const *candidates; /* 当前页,n_candidates 项;预编辑里没有候选(语音)时为 0 项 */
    int highlight;                 /* 高亮行,已限制在 [0, n_candidates) 内 */
    int n_labels;                  /* 选择键标签 1..n_labels */
} PinshuoView;

typedef struct PinshuoRect {
    float x, y, width, height;
} PinshuoRect;

/* 壳实现的回调。ic 是壳在创建上下文时给的 ic_user(壳里的每输入上下文对象)。 */
typedef struct PinshuoHost {
    void (*render)(void *ic, const PinshuoView *view);
    void (*commit)(void *ic, const char *text);
    /* 光标矩形(整数像素转 float);没有设置过时返回 0。 */
    int (*caret_rect)(void *ic, PinshuoRect *out);
    /* 一次性定时器:delay_us 微秒后在主线程运行 task(壳拿到 task 的所有权,见 PinshuoTask)。返回句柄;核心用 cancel_timer 销毁(触发过也要)。
     * 精度必须是 1 微秒:fcitx5 的 addTimeEvent 精度参数给 0 时,80 毫秒的定时器实测在约 200 毫秒才触发。 */
    void *(*start_timer)(void *ic, uint64_t delay_us, PinshuoTask *task);
    void (*cancel_timer)(void *timer);
    /* 主线程上创建一个"回到这个输入上下文的主线程"的投递器(持有输入上下文的弱引用)。 */
    void *(*poster_new)(void *ic);
    /* 任意线程:把 task 交到主线程。输入上下文已销毁或调度器已拆除时壳不运行、只释放 task。 */
    void (*poster_post)(void *poster, PinshuoTask *task);
    void (*poster_free)(void *poster);
    /* level:0 信息,1 警告,2 错误。内容只有方法名、状态码、错误码,没有拼音、候选和识别文字。 */
    void (*log)(int level, const char *msg);
    /* X11 键名("Alt_R"、"Pause")转键值;不认识返回 0。语音热键的名字来自配置,键值表是 fcitx5 自己的,核心不抄一份。 */
    uint32_t (*keysym_from_name)(const char *name);
    /* 输入上下文所属程序的标识(fcitx5 的 InputContext::program():Wayland 的 app_id、X11 的 WM_CLASS)。写进 out(NUL 结尾,
     * 超出 cap 截断)并返回 1;拿不到或为空返回 0。语音后缀黑名单用,内容不进日志,不受 PINSHUO_CONTEXT 开关影响(只在上屏时读一次)。 */
    int (*program)(void *ic, char *out, size_t cap);
} PinshuoHost;

/* ---- 核心 ---------------------------------------------------------------------------------------------------- */

/* 取进程里唯一的核心实例(引用 +1)。读环境变量 PINSHUO_GATEWAY_ADDR;缺失或无效时返回 NULL,原因写进 err(NUL 结尾,截断)。
 * 第一次获取时启动 Gateway 状态监视(经界面辅助进程的托盘显示)。 */
PinshuoCore *pinshuo_core_acquire(char *err, size_t err_len);
/* 引用 -1。 */
void pinshuo_core_release(PinshuoCore *core);
/* 同一个库实例里恒定的编号(两个插件拿到的相同才说明共用一个实例)。 */
uint64_t pinshuo_core_instance_id(const PinshuoCore *core);
/* 向 Gateway 查一次能力(最多等 2 秒),结果写进 out:成功返回 1("CAPABILITY_PINYIN=SERVICE_STATE_AVAILABLE ..."),
 * 失败返回 0(一句说明)。 */
int pinshuo_core_capabilities(PinshuoCore *core, char *out, size_t out_len);
/* 界面辅助进程是否启用(PINSHUO_UI 不是 off)。语音的"语音设置…"只在启用时加到状态区。 */
int pinshuo_core_ui_enabled(PinshuoCore *core);
/* 语音热键的当前名字(例如 Alt_R),写进 out,用于加载日志。 */
void pinshuo_core_voice_key_name(PinshuoCore *core, char *out, size_t out_len);

/* ---- 插件 ---------------------------------------------------------------------------------------------------- */

/* 把壳的回调表登记成一个插件。host 的内容被复制。 */
PinshuoPlugin *pinshuo_plugin_new(PinshuoCore *core, const PinshuoHost *host);
/* 关闭:之后核心不再调用壳的任何回调(包括 poster_post 和 poster_free),并等正在进行的投递全部返回。
 * 壳必须在拆除调度器和卸载壳库之前调用,且这之前要先销毁所有输入上下文里的 PinshuoPinyin / PinshuoVoice。 */
void pinshuo_plugin_close(PinshuoPlugin *plugin);
void pinshuo_plugin_free(PinshuoPlugin *plugin);

/* ---- 拼音 ---------------------------------------------------------------------------------------------------- */

/* ic_key:输入上下文的地址(拼音和语音按它共用同一个 Gateway 会话);ic_user:回调的第一个参数。 */
PinshuoPinyin *pinshuo_pinyin_new(PinshuoPlugin *plugin, uintptr_t ic_key, void *ic_user);
/* 销毁:组合还在就先 PinyinReset,最后一个使用者放手时关闭会话。 */
void pinshuo_pinyin_free(PinshuoPinyin *pinyin);
/* 一个按键。sym 是归一化后的键符号,raw_states 是原始修饰键(Shift、Ctrl、Alt、Super 的键交还应用)。
 * 返回 1:键已处理(壳要 filterAndAccept);0:交还应用。抬起事件返回 0。 */
int pinshuo_pinyin_key(PinshuoPinyin *pinyin, uint32_t sym, uint32_t raw_states, int is_release);
/* 鼠标点中候选窗的第 row 行(页内下标)。 */
void pinshuo_pinyin_pick(PinshuoPinyin *pinyin, int row);
/* 应用重置了输入框:组合中就 PinyinReset 并清空,会话保留。 */
void pinshuo_pinyin_reset(PinshuoPinyin *pinyin);
/* 拼说成为(active=1)或不再是(active=0)当前输入法。不再是时先重置组合并放手会话。 */
void pinshuo_pinyin_set_active(PinshuoPinyin *pinyin, int active);
/* 是否采集输入上下文(环境变量 PINSHUO_CONTEXT,默认 0)。为 0 时壳不必读周围文字。 */
int pinshuo_context_enabled(void);
/* 输入上下文(决策 0022):聚焦和周围文字变化时调用。app_id、text 可为 NULL(拿不到);field_kind 是 InputFieldKind 的取值
 * (0 未知、1 普通、2 网址、3 邮箱、4 数字、5 终端、6 敏感,敏感时核心什么也不带);cursor_chars 是 text 里光标前的字符数。
 * 内容只随一次组合的第一个按键发给本机 Gateway 用来重排候选,不进日志。 */
void pinshuo_pinyin_set_context(PinshuoPinyin *pinyin, const char *app_id, int field_kind, const char *text, uint32_t cursor_chars);
/* 光标矩形变了。 */
void pinshuo_pinyin_caret_moved(PinshuoPinyin *pinyin);
/* "设置…":让界面辅助进程打开设置面板。 */
void pinshuo_pinyin_open_settings(PinshuoPinyin *pinyin);

/* ---- 语音 ---------------------------------------------------------------------------------------------------- */

/* 语音在输入法之前拦截热键,所以按键给的是"归一化键"和"原始键"两个符号。热键是哪个键、哪些修饰键让它失效、
 * 选择卡打开时键盘归谁、Esc 取消,都由核心判断。 */
PinshuoVoice *pinshuo_voice_new(PinshuoPlugin *plugin, uintptr_t ic_key, void *ic_user);
void pinshuo_voice_free(PinshuoVoice *voice);
/* 返回 1:键归语音(壳 filterAndAccept);0:不管。 */
int pinshuo_voice_key(PinshuoVoice *voice, uint32_t sym, uint32_t raw_sym, uint32_t raw_states, int is_release);
/* 失焦:停掉事件流和定时器,放手会话。 */
void pinshuo_voice_focus_out(PinshuoVoice *voice);
/* 应用重置了输入框:语音进行中就取消。 */
void pinshuo_voice_reset(PinshuoVoice *voice);
/* 状态区的"语音设置…"。 */
void pinshuo_voice_open_settings(PinshuoVoice *voice);
/* 语音是否已接上(1:核心里的语音状态机已接到这些入口)。 */
int pinshuo_voice_wired(void);

/* ---- 任务 ---------------------------------------------------------------------------------------------------- */

void pinshuo_task_run(PinshuoTask *task);
void pinshuo_task_free(PinshuoTask *task);

#ifdef __cplusplus
}
#endif
#endif
