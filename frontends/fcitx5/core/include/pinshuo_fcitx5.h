/* C ABI of the Pinshuo fcitx5 frontend core (libpinshuo_fcitx5_core.so, a Rust cdylib). Hand-written; each entry
 * corresponds one-to-one with a #[no_mangle] function in src/lib.rs.
 *
 * Division of work: this library owns all of the logic (Gateway connection, pinyin and voice state machines, hotkeys,
 * modifier checks, the UI helper process). The C++ shell (../src) only maps fcitx5 objects onto the calls and callbacks
 * below: key events in, preedit and candidate window out, commit, timers, and hand-off to the main thread.
 *
 * Threads: apart from PinshuoHost.poster_post and poster_free, all calls and callbacks run on fcitx5's main thread.
 * The process holds only one core instance: the pinyin and voice plugins dlopen the same library (same directory,
 * same soname) and share sessions per input context.
 * Panics do not cross the ABI: every entry point is wrapped in catch_unwind, and on error it returns 0 / NULL and
 * writes one line to stderr (function name only).
 *
 * Strings are NUL-terminated UTF-8, valid only for the duration of the call (a receiver that needs to keep them must copy them).
 */
#ifndef PINSHUO_FCITX5_H
#define PINSHUO_FCITX5_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Modifier bits: same values as fcitx5's KeyState (the shell has a static_assert), also the X11 modifier masks. */
#define PINSHUO_MOD_SHIFT 0x01u
#define PINSHUO_MOD_CTRL 0x04u
#define PINSHUO_MOD_ALT 0x08u
#define PINSHUO_MOD_SUPER 0x40u

typedef struct PinshuoCore PinshuoCore;     /* Only one per process, reference counted */
typedef struct PinshuoPlugin PinshuoPlugin; /* One fcitx5 plugin (pinyin or voice) attached to the core */
typedef struct PinshuoPinyin PinshuoPinyin; /* Pinyin for one input context */
typedef struct PinshuoVoice PinshuoVoice;   /* Voice for one input context */
typedef struct PinshuoTask PinshuoTask;     /* A task to run on the main thread: the shell calls pinshuo_task_free exactly once when it gets it; running it (pinshuo_task_run) is optional, at most once */

/* Preedit and candidate window to draw. When show is 0 it clears (other fields are ignored); the user sees the preedit underlined. */
typedef struct PinshuoView {
    int show;
    const char *preedit;
    int cursor; /* Byte offset; -1 means do not set the cursor */
    uint32_t n_candidates;
    const char *const *candidates; /* Current page, n_candidates items; 0 items when the preedit has no candidates (voice) */
    int highlight;                 /* Highlighted row, already clamped to [0, n_candidates) */
    int n_labels;                  /* Selection key labels 1..n_labels */
} PinshuoView;

typedef struct PinshuoRect {
    float x, y, width, height;
} PinshuoRect;

/* Callbacks implemented by the shell. ic is the ic_user the shell gave when it created the context (the shell's per-input-context object). */
typedef struct PinshuoHost {
    void (*render)(void *ic, const PinshuoView *view);
    void (*commit)(void *ic, const char *text);
    /* Caret rectangle (integer pixels converted to float); returns 0 if it was never set. */
    int (*caret_rect)(void *ic, PinshuoRect *out);
    /* One-shot timer: runs task on the main thread after delay_us microseconds (the shell takes ownership of task, see PinshuoTask). Returns a handle; the core destroys it with cancel_timer (required even after it has fired).
     * The precision must be 1 microsecond: when fcitx5's addTimeEvent precision argument is 0, an 80 ms timer was measured to fire only after about 200 ms. */
    void *(*start_timer)(void *ic, uint64_t delay_us, PinshuoTask *task);
    void (*cancel_timer)(void *timer);
    /* Creates, on the main thread, a poster that "returns to this input context's main thread" (holds a weak reference to the input context). */
    void *(*poster_new)(void *ic);
    /* Any thread: hands task to the main thread. If the input context is destroyed or the scheduler has been torn down, the shell does not run it and only frees task. */
    void (*poster_post)(void *poster, PinshuoTask *task);
    void (*poster_free)(void *poster);
    /* level: 0 info, 1 warning, 2 error. The content holds only method names, status codes and error codes; no pinyin, candidates or recognized text. */
    void (*log)(int level, const char *msg);
    /* Converts an X11 key name ("Alt_R", "Pause") to a keysym; returns 0 if unknown. The voice hotkey name comes from configuration, and the keysym table is fcitx5's own, so the core does not keep a copy. */
    uint32_t (*keysym_from_name)(const char *name);
    /* Identifier of the program that owns the input context (fcitx5's InputContext::program(): the app_id on Wayland, WM_CLASS on X11). Writes it to out (NUL-terminated,
     * truncated to cap) and returns 1; returns 0 if it cannot be obtained or is empty. Used by the voice suffix blocklist. Contents are not logged and are not affected by the PINSHUO_CONTEXT switch (read once, at commit time). */
    int (*program)(void *ic, char *out, size_t cap);
    /* Kind of the focused input field, as a value of the client protocol's InputFieldKind (1 normal, 2 URL, 3 email, 4 number, 5 terminal, 6 sensitive: password or sensitive-content field).
     * The voice plugin refuses to start in kind 6 (decision 0037 addendum). Appended last, as the ABI only grows. */
    int (*field_kind)(void *ic);
    /* The local read path (ADR 0062 phase 2): writes up to max_chars characters of the text right before the cursor to out (NUL-terminated, UTF-8, cap bytes including the NUL) and returns 1.
     * Returns 0 when the application gives no surrounding text (or the text would not fit in cap, which is never silently cut). An empty string with return 1 means the cursor is at the start.
     * The text stays in the process: the core only compares it with what it committed, never sends it to the Gateway and never logs it, whatever PINSHUO_CONTEXT says. Appended last. */
    int (*text_before_cursor)(void *ic, uint32_t max_chars, char *out, size_t cap);
} PinshuoHost;

/* ---- Core ---------------------------------------------------------------------------------------------------- */

/* Gets the single core instance of the process (reference +1). Reads the environment variable PINSHUO_GATEWAY_ADDR; returns NULL if it is missing or invalid, and writes the reason to err (NUL-terminated, truncated).
 * The first acquisition starts Gateway status monitoring (shown in the tray through the UI helper process). */
PinshuoCore *pinshuo_core_acquire(char *err, size_t err_len);
/* Reference -1. */
void pinshuo_core_release(PinshuoCore *core);
/* An identifier that stays constant within one library instance (both plugins getting the same value shows they share one instance). */
uint64_t pinshuo_core_instance_id(const PinshuoCore *core);
/* Queries the capabilities from Gateway once (waits at most 2 seconds) and writes the result to out: returns 1 on success ("CAPABILITY_PINYIN=SERVICE_STATE_AVAILABLE ..."),
 * returns 0 on failure (one sentence of explanation). */
int pinshuo_core_capabilities(PinshuoCore *core, char *out, size_t out_len);
/* Whether the UI helper process is enabled (PINSHUO_UI is not off). Voice's "Voice settings..." is added to the status area only when enabled. */
int pinshuo_core_ui_enabled(PinshuoCore *core);
/* Current name of the voice hotkey (for example Alt_R), written to out, used in the load log. */
void pinshuo_core_voice_key_name(PinshuoCore *core, char *out, size_t out_len);

/* ---- Plugins ---------------------------------------------------------------------------------------------------- */

/* Registers the shell's callback table as one plugin. The contents of host are copied. */
PinshuoPlugin *pinshuo_plugin_new(PinshuoCore *core, const PinshuoHost *host);
/* Shutdown: afterwards the core calls no shell callback (including poster_post and poster_free), and waits for all in-flight posts to return.
 * The shell must call this before tearing down the scheduler and unloading the shell library, and before that it must first destroy all PinshuoPinyin / PinshuoVoice objects in the input contexts. */
void pinshuo_plugin_close(PinshuoPlugin *plugin);
void pinshuo_plugin_free(PinshuoPlugin *plugin);

/* ---- Pinyin ---------------------------------------------------------------------------------------------------- */

/* ic_key: address of the input context (pinyin and voice share one Gateway session by it); ic_user: the first argument of the callbacks. */
PinshuoPinyin *pinshuo_pinyin_new(PinshuoPlugin *plugin, uintptr_t ic_key, void *ic_user);
/* Destroys it: if a composition is in progress, PinyinReset first; the session is closed when the last user lets go. */
void pinshuo_pinyin_free(PinshuoPinyin *pinyin);
/* One key press. sym is the normalized key symbol; raw_states are the raw modifiers (Shift, Ctrl, Alt, Super keys are handed back to the application).
 * Returns 1: the key was handled (the shell does filterAndAccept); 0: handed back to the application. Key release events return 0. */
int pinshuo_pinyin_key(PinshuoPinyin *pinyin, uint32_t sym, uint32_t raw_states, int is_release);
/* The mouse clicked row row of the candidate window (index within the page). */
void pinshuo_pinyin_pick(PinshuoPinyin *pinyin, int row);
/* The application reset the input field: if a composition is in progress, PinyinReset and clear it; the session is kept. */
void pinshuo_pinyin_reset(PinshuoPinyin *pinyin);
/* Pinshuo becomes (active=1) or stops being (active=0) the current input method. When it stops, the composition is reset first and the session is released. */
void pinshuo_pinyin_set_active(PinshuoPinyin *pinyin, int active);
/* Whether input context is collected (environment variable PINSHUO_CONTEXT, default 0). When 0 the shell need not read the surrounding text. */
int pinshuo_context_enabled(void);
/* Input context (decision 0022): called on focus change and when the surrounding text changes. app_id and text may be NULL (not available); field_kind is an InputFieldKind value
 * (0 unknown, 1 normal, 2 URL, 3 email, 4 number, 5 terminal, 6 sensitive; for sensitive the core sends nothing); cursor_chars is the number of characters before the cursor in text.
 * The content is sent to the local Gateway only with the first key of a composition, to re-rank candidates, and is not logged. */
void pinshuo_pinyin_set_context(PinshuoPinyin *pinyin, const char *app_id, int field_kind, const char *text, uint32_t cursor_chars);
/* The caret rectangle changed. */
void pinshuo_pinyin_caret_moved(PinshuoPinyin *pinyin);
/* "Settings...": asks the UI helper process to open the settings panel. */
void pinshuo_pinyin_open_settings(PinshuoPinyin *pinyin);

/* ---- Voice ---------------------------------------------------------------------------------------------------- */

/* Voice intercepts the hotkey before the input method does, so key events carry two symbols: the "normalized key" and the "raw key".
 * The core decides which key the hotkey is, which modifiers disable it, who gets the keyboard while the choice card is open, and Esc cancel. */
PinshuoVoice *pinshuo_voice_new(PinshuoPlugin *plugin, uintptr_t ic_key, void *ic_user);
/* The input context got focus: continuous recording commits into it from now on. */
void pinshuo_voice_focus_in(PinshuoVoice *voice);
/* Continuous recording (decision 0078). ic_user is a shell object bound to no input context: the core passes it only to start_timer and poster_new, whose tasks must run
 * whatever happens to any input context. It must stay alive until pinshuo_dictation_close, which cancels a recording in progress. */
void pinshuo_dictation_open(PinshuoPlugin *plugin, void *ic_user);
void pinshuo_dictation_close(void);
void pinshuo_voice_free(PinshuoVoice *voice);
/* Returns 1: the key belongs to voice (the shell does filterAndAccept); 0: not ours. */
int pinshuo_voice_key(PinshuoVoice *voice, uint32_t sym, uint32_t raw_sym, uint32_t raw_states, int is_release);
/* Focus out: stops the event stream and timers, and releases the session. */
void pinshuo_voice_focus_out(PinshuoVoice *voice);
/* The application reset the input field: cancels voice if it is in progress. */
void pinshuo_voice_reset(PinshuoVoice *voice);
/* "Voice settings..." in the status area. */
void pinshuo_voice_open_settings(PinshuoVoice *voice);
/* Whether voice is wired up (1: the voice state machine in the core is connected to these entry points). */
int pinshuo_voice_wired(void);

/* ---- Tasks ---------------------------------------------------------------------------------------------------- */

void pinshuo_task_run(PinshuoTask *task);
void pinshuo_task_free(PinshuoTask *task);

#ifdef __cplusplus
}
#endif
#endif
