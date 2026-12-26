// Callback table of the shell: core -> fcitx5. (Each of the pinyin and voice plugin libraries builds its own copy.)
#include "shell.h"

#include <algorithm>
#include <cstring>
#include <fcitx-utils/utf8.h>

namespace pinshuo {
namespace {
struct Candidate : fcitx::CandidateWord { // a row clicked in the candidate window: passed to the core (same as pressing its number key)
    Candidate(Ic *s, int row, const char *t) : CandidateWord(fcitx::Text(t)), s_(s), row_(row) {}
    void select(fcitx::InputContext *) const override { pinshuo_pinyin_pick(s_->pinyin, row_); }
    Ic *s_;
    int row_;
};

struct Poster { fcitx::EventDispatcher *dispatcher; fcitx::TrackableObjectReference<fcitx::InputContext> ic; bool anyContext; };
using Timer = std::unique_ptr<fcitx::EventSourceTime>;
// A task is released exactly once after it is handed to the shell; if it is dropped (the input context is gone or the dispatcher is torn down), the shared_ptr deleter releases it.
std::shared_ptr<PinshuoTask> own(PinshuoTask *t) { return {t, pinshuo_task_free}; }
Ic *of(void *u) { return static_cast<Ic *>(u); }
void render(void *u, const PinshuoView *v) {
    fcitx::InputContext *ic = of(u)->ic;
    fcitx::InputPanel &panel = ic->inputPanel();
    panel.reset();
    if (v->show) {
        fcitx::Text pre(v->preedit, fcitx::TextFormatFlag::Underline);
        if (v->cursor >= 0) pre.setCursor(v->cursor);
        panel.setClientPreedit(pre);
        panel.setPreedit(pre);
        if (v->n_candidates) {
            auto list = std::make_unique<fcitx::CommonCandidateList>();
            list->setPageSize(v->n_candidates);
            fcitx::KeyList labels;
            for (int i = 0; i < v->n_labels; ++i) labels.push_back(fcitx::Key(static_cast<fcitx::KeySym>(FcitxKey_1 + i)));
            list->setSelectionKey(labels);
            for (uint32_t i = 0; i < v->n_candidates; ++i) list->append<Candidate>(static_cast<Ic *>(u), int(i), v->candidates[i]);
            list->setCursorIndex(v->highlight);
            panel.setCandidateList(std::move(list));
        }
    }
    ic->updatePreedit();
    ic->updateUserInterface(fcitx::UserInterfaceComponent::InputPanel);
}
int caretRect(void *u, PinshuoRect *out) {
    const fcitx::Rect &r = of(u)->ic->cursorRect();
    *out = {float(r.left()), float(r.top()), float(r.width()), float(r.height())};
    return !(r.left() == 0 && r.top() == 0 && r.right() == 0 && r.bottom() == 0); // all four edges are 0 when it was never set
}
void *startTimer(void *u, uint64_t us, PinshuoTask *t) {
    auto task = own(t);
    // The precision must be 1 microsecond: with 0, fcitx5 delays an 80 ms timer until about 200 ms.
    return new Timer(of(u)->shell.instance->eventLoop().addTimeEvent(
        CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + us, 1, [task](fcitx::EventSourceTime *, uint64_t) { pinshuo_task_run(task.get()); return false; }));
}
void *posterNew(void *u) {
    Ic *s = of(u);
    if (!s->ic) return new Poster{&s->shell.dispatcher, {}, true};
    return new Poster{&s->shell.dispatcher, s->ic->watch(), false};
}
void posterPost(void *p, PinshuoTask *t) {
    auto task = own(t);
    auto *po = static_cast<Poster *>(p);
    auto run = [task] { pinshuo_task_run(task.get()); };
    if (po->anyContext) po->dispatcher->schedule(run);
    else po->dispatcher->scheduleWithContext(po->ic, run);
}

// The local read path (ADR 0062 phase 2): the last max_chars characters before the cursor, from fcitx5's surrounding text. Nothing here logs the text; it goes only into out.
int textBeforeCursor(void *u, uint32_t maxChars, char *out, size_t cap) {
    const fcitx::InputContext *ic = of(u)->ic;
    if (cap == 0 || !ic->capabilityFlags().test(fcitx::CapabilityFlag::SurroundingText)) return 0;
    const fcitx::SurroundingText &st = ic->surroundingText();
    if (!st.isValid()) return 0;
    const std::string &text = st.text();
    // cursor() counts characters, not bytes; take the characters [cursor - maxChars, cursor).
    const size_t cursor = std::min<size_t>(st.cursor(), fcitx::utf8::length(text));
    const size_t first = cursor > maxChars ? cursor - maxChars : 0;
    const size_t from = fcitx::utf8::ncharByteLength(text.c_str(), first);
    const size_t to = fcitx::utf8::ncharByteLength(text.c_str(), cursor);
    if (to < from || to - from >= cap) return 0; // would not fit: refuse rather than cut
    std::memcpy(out, text.data() + from, to - from);
    out[to - from] = '\0';
    return 1;
}

} // namespace
const PinshuoHost Shell::hostOps = {
    render,
    [](void *u, const char *text) { of(u)->ic->commitString(text); },
    caretRect,
    startTimer,
    [](void *timer) { delete static_cast<Timer *>(timer); },
    posterNew,
    posterPost,
    [](void *p) { delete static_cast<Poster *>(p); },
    [](int level, const char *msg) { if (level == 0) FCITX_INFO() << msg; else if (level == 1) FCITX_WARN() << msg; else FCITX_ERROR() << msg; },
    [](const char *name) { return uint32_t(fcitx::Key::keySymFromString(name)); }, // convert the voice hotkey name (the X11 key name in the config) to a key value
    [](void *u, char *out, size_t cap) { // program ID needed by the voice suffix blocklist
        const std::string &program = of(u)->ic->program();
        if (cap == 0 || program.empty()) return 0;
        const size_t n = std::min(program.size(), cap - 1);
        std::memcpy(out, program.data(), n);
        out[n] = '\0';
        return 1;
    },
    [](void *u) { return fieldKind(of(u)->ic); }, // kind of the focused field: voice is refused in a sensitive one
    textBeforeCursor,
};

} // namespace pinshuo
