// 壳的回调表:核心 → fcitx5。(拼音和语音两个插件库各编一份。)
#include "shell.h"

#include <algorithm>
#include <cstring>

namespace pinshuo {
namespace {
struct Candidate : fcitx::CandidateWord { // 点中候选窗的一行:交给核心(与按数字键相同)
    Candidate(Ic *s, int row, const char *t) : CandidateWord(fcitx::Text(t)), s_(s), row_(row) {}
    void select(fcitx::InputContext *) const override { pinshuo_pinyin_pick(s_->pinyin, row_); }
    Ic *s_;
    int row_;
};

struct Poster { fcitx::EventDispatcher *dispatcher; fcitx::TrackableObjectReference<fcitx::InputContext> ic; };
using Timer = std::unique_ptr<fcitx::EventSourceTime>;
// 任务交给壳后恰好释放一次;丢弃(输入上下文没了、调度器拆了)时由 shared_ptr 的删除器释放。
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
    return !(r.left() == 0 && r.top() == 0 && r.right() == 0 && r.bottom() == 0); // 没设置过时四个边全是 0
}
void *startTimer(void *u, uint64_t us, PinshuoTask *t) {
    auto task = own(t);
    // 精度必须是 1 微秒:给 0 时 fcitx5 把 80 ms 的定时器拖到约 200 ms 才触发。
    return new Timer(of(u)->shell.instance->eventLoop().addTimeEvent(
        CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + us, 1, [task](fcitx::EventSourceTime *, uint64_t) { pinshuo_task_run(task.get()); return false; }));
}
void *posterNew(void *u) { return new Poster{&static_cast<Ic *>(u)->shell.dispatcher, static_cast<Ic *>(u)->ic->watch()}; }
void posterPost(void *p, PinshuoTask *t) {
    auto task = own(t);
    auto *po = static_cast<Poster *>(p);
    po->dispatcher->scheduleWithContext(po->ic, [task] { pinshuo_task_run(task.get()); });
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
    [](const char *name) { return uint32_t(fcitx::Key::keySymFromString(name)); }, // 语音热键的名字(配置里的 X11 键名)转键值
    [](void *u, char *out, size_t cap) { // 语音后缀黑名单要的程序标识
        const std::string &program = of(u)->ic->program();
        if (cap == 0 || program.empty()) return 0;
        const size_t n = std::min(program.size(), cap - 1);
        std::memcpy(out, program.data(), n);
        out[n] = '\0';
        return 1;
    },
};

} // namespace pinshuo
