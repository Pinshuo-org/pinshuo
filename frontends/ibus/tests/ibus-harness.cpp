// IBus 引擎测试:真实的 ibus-daemon(容器里临时起)+ 真实构建的 ibus-engine-pinshuo + 假 Gateway(真 gRPC,脚本应答)。
// 本进程扮演应用:创建输入上下文、设当前引擎、发按键,记录引擎发回的上屏、预编辑和候选表信号,断言它们和 Gateway 收到的请求。
//
// 用法:ibus-harness <场景> <假 Gateway 的 socket 路径>。引擎进程由守护进程按组件文件启动,
// 它继承守护进程的环境,所以 run-in-container.sh 在启动守护进程前就设好 PINSHUO_GATEWAY_ADDR。
#include <ibus.h>

#include <chrono>
#include <cstdlib>
#include <functional>
#include <iostream>
#include <memory>
#include <string>
#include <utility>
#include <vector>

#include "fake-gateway.h"
#include "fake-helper.h"
#include "watchdog.h"

namespace {

namespace pb = pinshuo::client::v1;
using pinshuo::test::FakeGateway;
using pinshuo::test::Scripted;

constexpr unsigned kScenarioSeconds = 60;
int failures = 0;

void check(bool ok, const char *what) {
    std::cout << (ok ? "PASS " : "FAIL ") << what << "\n";
    if (!ok) ++failures;
}

// 引擎发回的信号。
struct Seen {
    std::vector<std::string> commits;
    std::string preedit;       // 当前预编辑,隐藏时为空
    std::vector<std::string> shownPreedits; // 历史上显示过的所有非空预编辑
    std::vector<std::string> lookup;        // 当前候选表,隐藏时为空
} seen;

void pump(int ms) {
    const gint64 until = g_get_monotonic_time() + static_cast<gint64>(ms) * 1000;
    while (g_get_monotonic_time() < until) {
        g_main_context_iteration(nullptr, FALSE);
        g_usleep(2000);
    }
}
bool pumpUntil(const std::function<bool()> &pred, int timeoutMs = 4000) {
    const gint64 until = g_get_monotonic_time() + static_cast<gint64>(timeoutMs) * 1000;
    while (g_get_monotonic_time() < until) {
        g_main_context_iteration(nullptr, FALSE);
        if (pred()) return true;
        g_usleep(2000);
    }
    return pred();
}

// 信号的参数个数随 IBus 版本不同(update-preedit-text 多一个 mode),所以用通用闭包按下标取参数。
void onSignal(GClosure *closure, GValue *, guint n, const GValue *params, gpointer, gpointer) {
    const std::string name = static_cast<const char *>(closure->data);
    if (name == "commit-text" && n >= 2) {
        auto *text = static_cast<IBusText *>(g_value_get_object(&params[1]));
        seen.commits.emplace_back(ibus_text_get_text(text));
    } else if (name == "update-preedit-text" && n >= 4) {
        auto *text = static_cast<IBusText *>(g_value_get_object(&params[1]));
        const bool visible = g_value_get_boolean(&params[3]);
        seen.preedit = visible ? ibus_text_get_text(text) : "";
        if (!seen.preedit.empty()) seen.shownPreedits.push_back(seen.preedit);
    } else if (name == "hide-preedit-text") {
        seen.preedit.clear();
    } else if (name == "update-lookup-table" && n >= 3) {
        auto *table = static_cast<IBusLookupTable *>(g_value_get_object(&params[1]));
        const bool visible = g_value_get_boolean(&params[2]);
        seen.lookup.clear();
        if (visible) {
            for (guint i = 0; i < ibus_lookup_table_get_number_of_candidates(table); ++i) {
                seen.lookup.emplace_back(ibus_text_get_text(ibus_lookup_table_get_candidate(table, i)));
            }
        }
    } else if (name == "hide-lookup-table") {
        seen.lookup.clear();
    }
}
void connectSignal(IBusInputContext *ic, const char *name) {
    GClosure *closure = g_closure_new_simple(sizeof(GClosure), const_cast<char *>(name));
    g_closure_set_marshal(closure, onSignal);
    g_signal_connect_closure(ic, name, closure, FALSE);
}

struct App {
    IBusBus *bus = nullptr;
    IBusInputContext *ic = nullptr;
    std::unique_ptr<FakeGateway> gw;

    // 按一个键(带抬起),返回引擎是否消费。keycode 对引擎无意义。
    bool press(guint keyval, guint state = 0) {
        const bool handled = ibus_input_context_process_key_event(ic, keyval, 0, state);
        pump(60);
        return handled;
    }
    bool release(guint keyval, guint state = 0) { return press(keyval, state | IBUS_RELEASE_MASK); }
};

void setEngine(App &a, const char *engine) {
    if (!ibus_bus_set_global_engine(a.bus, engine)) std::cerr << "set_global_engine(" << engine << ") failed\n";
    pump(800); // 守护进程拉起引擎进程要一会儿
}

void pushOpenSession(FakeGateway &gw, const std::string &id) {
    Scripted<pb::OpenSessionResponse> item;
    item.response.mutable_result()->set_session_id(id);
    item.response.mutable_result()->set_protocol_version(1);
    gw.openSession.push(std::move(item));
}
void pushCloseSession(FakeGateway &gw) {
    Scripted<pb::CloseSessionResponse> item;
    item.response.mutable_result();
    gw.closeSession.push(std::move(item));
}
void pushSpeechOk(FakeGateway &gw) {
    Scripted<pb::SpeechPressResponse> press;
    press.response.mutable_result();
    gw.speechPress.push(std::move(press));
    Scripted<pb::SpeechReleaseResponse> release;
    release.response.mutable_result();
    gw.speechRelease.push(std::move(release));
}
void pushResetOk(FakeGateway &gw) {
    Scripted<pb::PinyinResetResponse> item;
    item.response.mutable_result();
    gw.pinyinReset.push(std::move(item));
}
void pushComposing(FakeGateway &gw, const std::string &preedit, const std::vector<std::string> &texts) {
    Scripted<pb::PinyinKeyResponse> item;
    auto *res = item.response.mutable_result();
    res->set_code(pb::PINYIN_OUTCOME_COMPOSING);
    res->set_preedit(preedit);
    res->set_cursor(static_cast<uint32_t>(preedit.size()));
    auto *page = res->mutable_page();
    page->set_snapshot(1);
    page->set_page_index(0);
    page->set_page_count(1);
    page->set_page_size(5);
    page->set_total(static_cast<uint32_t>(texts.size()));
    for (const auto &t : texts) page->add_texts(t);
    gw.pinyinKey.push(std::move(item));
}
void pushSelectCommitted(FakeGateway &gw, const std::string &text) {
    Scripted<pb::PinyinSelectResponse> item;
    auto *res = item.response.mutable_result();
    res->set_code(pb::PINYIN_OUTCOME_COMMITTED);
    res->set_commit_text(text);
    gw.pinyinSelect.push(std::move(item));
}
pb::SessionEvent evPhase(pb::SpeechPhase phase) {
    pb::SessionEvent ev;
    ev.set_speech_phase(phase);
    return ev;
}
pb::SessionEvent evDraft(const std::string &text) {
    pb::SessionEvent ev;
    ev.mutable_draft()->set_text(text);
    return ev;
}
pb::SessionEvent evFinal(const std::string &text) {
    pb::SessionEvent ev;
    ev.mutable_final_result()->set_text(text);
    return ev;
}
void pushChooseOk(FakeGateway &gw) {
    Scripted<pb::SpeechChooseResponse> item;
    item.response.mutable_result();
    gw.speechChoose.push(std::move(item));
}
// 多引擎的测试数据(与 voice-core-harness 的同名函数相同)。
pb::SessionEvent evLanes(const std::vector<std::pair<std::string, std::string>> &lanes) {
    pb::SessionEvent ev;
    for (const auto &lane : lanes) {
        pb::SpeechLane *out = ev.mutable_speech_lanes()->add_lanes();
        out->set_engine_id(lane.first);
        out->set_state(pb::LANE_STATE_RECOGNIZING);
        out->set_text(lane.second);
    }
    return ev;
}
pb::SessionEvent evChoice(uint64_t id, const std::vector<std::pair<std::string, std::string>> &items, uint32_t highlight) {
    pb::SessionEvent ev;
    pb::SpeechChoice *choice = ev.mutable_speech_choice();
    choice->set_choice_id(id);
    for (const auto &item : items) {
        pb::SpeechChoiceItem *out = choice->add_items();
        out->add_engine_ids(item.first);
        out->set_text(item.second);
    }
    choice->set_highlight(highlight);
    choice->set_countdown_ms(3000);
    choice->set_countdown_total_ms(3000);
    return ev;
}
std::vector<std::pair<std::string, std::string>> twoItems() { return {{"doubao", "你好"}, {"xunfei", "你号"}}; }
// 选择卡的 SpeechChoose 调用(按顺序),取 (action, index)。
std::vector<std::pair<int, uint32_t>> chooseCalls(FakeGateway &gw) {
    std::vector<std::pair<int, uint32_t>> out;
    for (const auto &call : gw.calls()) {
        if (call.method == "SpeechChoose") out.emplace_back(call.action, call.index);
    }
    return out;
}

// ---------------------------------------------------------------------------
// 场景
// ---------------------------------------------------------------------------

// 语音引擎:按住、松开、草稿、最终上屏。
void voiceHoldRelease(App &a) {
    pushOpenSession(*a.gw, "ib-1");
    pushSpeechOk(*a.gw);
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo-voice");

    check(a.press(IBUS_KEY_Shift_R), "Shift_R press is consumed and starts voice");
    check(a.gw->count("SpeechPress") == 1, "SpeechPress is called once");
    check(seen.preedit.empty(), "nothing is drawn at the instant of the press (a tap must not flash)");
    check(pumpUntil([] { return seen.preedit == "正在聆听..."; }), "the listening indicator appears once the key is held past the delay");
    check(a.release(IBUS_KEY_Shift_R), "Shift_R release is consumed and sends SpeechRelease");
    check(a.gw->count("SpeechRelease") == 1, "SpeechRelease is called once");

    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_RECOGNIZING));
    a.gw->pushEvent(evDraft("你好草稿"));
    check(pumpUntil([] { return seen.preedit == "你好草稿"; }), "the draft arrives as preedit");
    a.gw->pushEvent(evFinal("你好世界"));
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(pumpUntil([] { return !seen.commits.empty() && seen.preedit.empty(); }), "the final result is committed and the preedit cleared");
    check(seen.commits == std::vector<std::string>{"你好世界"}, "the committed text is the final result");
}

// 语音引擎对其余按键一律放行,也不碰 Gateway:不影响正常输入。
void voicePassThrough(App &a) {
    pushOpenSession(*a.gw, "ib-pass");
    pushSpeechOk(*a.gw);
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo-voice");
    // 对照:引擎确实在线。没有这条,引擎没起来时"所有键都放行"也会通过。
    check(a.press(IBUS_KEY_Shift_R), "control: the engine is running and consumes the voice key");
    check(a.release(IBUS_KEY_Shift_R), "control: and its release");
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(a.gw->count("SpeechPress") == 1, "control: SpeechPress was sent");
    pump(300);
    check(!a.press(IBUS_KEY_a), "letter a is not consumed");
    check(!a.press(IBUS_KEY_n), "letter n is not consumed");
    check(!a.press(IBUS_KEY_space), "space is not consumed");
    check(!a.press(IBUS_KEY_Return), "Return is not consumed");
    check(!a.release(IBUS_KEY_a), "a key release is not consumed");
    check(!a.press(IBUS_KEY_Shift_R, IBUS_CONTROL_MASK), "the voice key with Ctrl held is not consumed");
    check(a.gw->count("PinyinKey") == 0 && a.gw->count("PinyinSelect") == 0, "no pinyin request reaches the Gateway");
    check(seen.commits.empty() && seen.preedit.empty(), "nothing is committed or drawn");
}

// 点按:录音请求照发,但一个字都不能闪出来。
void voiceTap(App &a) {
    pushOpenSession(*a.gw, "ib-tap");
    pushSpeechOk(*a.gw);
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo-voice");
    check(a.press(IBUS_KEY_Shift_R), "press is consumed");
    check(a.release(IBUS_KEY_Shift_R), "a quick release is consumed");
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_LISTENING));
    pb::SessionEvent none;
    none.mutable_no_speech();
    a.gw->pushEvent(none);
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    pump(600);
    check(seen.shownPreedits.empty(), "a tap never shows any text, not even a hint");
    check(seen.commits.empty(), "a tap commits nothing");
}

// Esc 取消。
void voiceCancel(App &a) {
    pushOpenSession(*a.gw, "ib-cancel");
    Scripted<pb::SpeechPressResponse> press;
    press.response.mutable_result();
    a.gw->speechPress.push(std::move(press));
    Scripted<pb::SpeechCancelResponse> cancel;
    cancel.response.mutable_result();
    a.gw->speechCancel.push(std::move(cancel));
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo-voice");
    check(a.press(IBUS_KEY_Shift_R), "press starts voice");
    check(pumpUntil([] { return seen.preedit == "正在聆听..."; }), "the listening indicator appears");
    check(a.press(IBUS_KEY_Escape), "Esc is consumed while voice is active");
    check(a.gw->count("SpeechCancel") == 1, "SpeechCancel is called once");
    check(seen.preedit.empty(), "the indicator is cleared");
}

// 拼说引擎:字母开始组合,候选表只放 Gateway 给的一页,数字键选词上屏。
void pinyinCompose(App &a) {
    pushOpenSession(*a.gw, "ib-py");
    pushComposing(*a.gw, "n", {"那", "哪", "呢", "拿", "内"});
    pushSelectCommitted(*a.gw, "哪");
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo");
    check(a.press(IBUS_KEY_n), "letter n starts a composition and is consumed");
    check(seen.preedit == "n", "the preedit shows n");
    check(seen.lookup == std::vector<std::string>({"那", "哪", "呢", "拿", "内"}), "the lookup table shows the Gateway's page");
    check(a.press(IBUS_KEY_2), "digit 2 selects the second candidate");
    check(a.gw->count("PinyinSelect") == 1, "PinyinSelect is called once");
    check(seen.commits == std::vector<std::string>{"哪"}, "the selected candidate is committed");
    check(seen.preedit.empty() && seen.lookup.empty(), "the preedit and the lookup table are cleared");
    check(!a.press(IBUS_KEY_space), "with no composition, space goes to the application");
    check(!a.press(IBUS_KEY_1), "with no composition, a digit goes to the application");
}

// 拼说引擎:带 Ctrl 的字母交还应用;拼音组合中按语音键交还应用,不发 SpeechPress。
void pinyinBlocksVoice(App &a) {
    pushOpenSession(*a.gw, "ib-excl");
    pushComposing(*a.gw, "n", {"那", "哪", "呢", "拿", "内"});
    pushResetOk(*a.gw);
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo");
    check(!a.press(IBUS_KEY_n, IBUS_CONTROL_MASK), "Ctrl+n goes to the application");
    check(a.gw->count("PinyinKey") == 0, "Ctrl+n sends nothing");
    check(a.press(IBUS_KEY_n), "letter n starts a composition");
    check(!a.press(IBUS_KEY_Shift_R), "the voice key during a composition goes to the application");
    check(a.gw->count("SpeechPress") == 0, "SpeechPress is not called while composing");
    check(seen.preedit == "n", "the pinyin preedit stays intact");
}

// 失焦:拼音组合先 PinyinReset,再 CloseSession(按请求到达的先后)。
void focusOut(App &a) {
    pushOpenSession(*a.gw, "ib-focus");
    pushComposing(*a.gw, "n", {"那", "哪", "呢", "拿", "内"});
    pushResetOk(*a.gw);
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo");
    check(a.press(IBUS_KEY_n), "letter n starts a composition");
    ibus_input_context_focus_out(a.ic);
    check(pumpUntil([&a] { return a.gw->count("CloseSession") == 1; }), "focus out closes the session");
    const auto calls = a.gw->calls();
    uint64_t resetSeq = 0, closeSeq = 0;
    for (const auto &c : calls) {
        if (c.method == "PinyinReset") resetSeq = c.seq;
        if (c.method == "CloseSession") closeSeq = c.seq;
    }
    check(resetSeq != 0 && resetSeq < closeSeq, "PinyinReset comes before CloseSession");
    check(seen.preedit.empty() && seen.lookup.empty(), "the composition is cleared");
}

// 拼音和语音共用一个会话:先语音再拼音,只 OpenSession 一次。
void sharedSession(App &a) {
    pushOpenSession(*a.gw, "ib-shared");
    pushSpeechOk(*a.gw);
    pushComposing(*a.gw, "n", {"那", "哪", "呢", "拿", "内"});
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo");
    check(a.press(IBUS_KEY_Shift_R), "voice starts");
    check(a.release(IBUS_KEY_Shift_R), "voice key released");
    a.gw->pushEvent(evFinal("语音文本"));
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(pumpUntil([] { return !seen.commits.empty() && seen.preedit.empty(); }), "the voice result is committed");
    check(a.press(IBUS_KEY_n), "pinyin works right after voice");
    check(a.gw->count("OpenSession") == 1, "pinyin reuses the session opened for voice");
    check(seen.preedit == "n", "the pinyin preedit is drawn");
}

// 独立语音视图(决策 0005、0006):辅助进程在时,语音面板画在它里面,预编辑不被占用。
// 引擎进程由守护进程拉起,辅助进程的 socket 在默认位置($XDG_RUNTIME_DIR/pinshuo-ui.sock)。
pinshuo::test::FakeHelper *g_helper = nullptr;

void voiceUiPanel(App &a) {
    pushOpenSession(*a.gw, "ib-ui");
    pushSpeechOk(*a.gw); // 预热的点按
    pushSpeechOk(*a.gw); // 真正的一段
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo-voice");

    // 点按一次让引擎进程去连辅助进程(每次按下都会预热连接);点按不画任何东西。
    check(a.press(IBUS_KEY_Shift_R), "a warm-up tap: press is consumed");
    check(a.release(IBUS_KEY_Shift_R), "a warm-up tap: release is consumed");
    check(pumpUntil([] { return g_helper->helloCount() >= 1; }, 6000), "the engine process connected to the helper");
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_LISTENING));
    pb::SessionEvent none;
    none.mutable_no_speech();
    a.gw->pushEvent(none);
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED)); // 点按的这一段到此结束,下一次按下才是新的一段
    pump(500);
    check(seen.shownPreedits.empty(), "the warm-up tap drew nothing");

    check(a.press(IBUS_KEY_Shift_R), "Shift_R press starts voice");
    check(pumpUntil([] { return g_helper->sceneCount() >= 1 && seen.preedit.empty() && !seen.shownPreedits.empty(); }),
          "the helper got the listening scene and the preedit was withdrawn after SHOWN");
    check(a.release(IBUS_KEY_Shift_R), "Shift_R release is consumed");
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_RECOGNIZING));
    a.gw->pushEvent(evDraft("你好草稿"));
    check(pumpUntil([] { return g_helper->anyContentIn("你好草稿"); }), "the draft reaches the helper");
    check(seen.preedit.empty(), "the draft is not drawn as preedit");
    a.gw->pushEvent(evFinal("你好世界"));
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(pumpUntil([] {
              const auto all = g_helper->scenes();
              return !seen.commits.empty() && !all.empty() && !all.back().hasVoice;
          }),
          "the final result is committed and the panel is hidden");
    check(seen.commits == std::vector<std::string>{"你好世界"}, "the committed text is the final result");
    bool draftInPreedit = false;
    for (const auto &p : seen.shownPreedits) draftInPreedit = draftInPreedit || p == "你好草稿";
    check(!draftInPreedit, "the draft was never drawn as preedit");
}

// 选择卡打开时:引擎先接住键(不交给拼音):Down、Shift+Tab 移动,修饰键放行,字母吞掉(拼音不组合),
// 数字 2 确认第 2 项,之后的键吞掉;SpeechFinal 上屏。
void voiceChoiceKeys(App &a) {
    pushOpenSession(*a.gw, "ib-choice");
    Scripted<pb::SpeechPressResponse> press;
    press.response.mutable_result();
    a.gw->speechPress.push(std::move(press));
    for (int i = 0; i < 3; ++i) pushChooseOk(*a.gw); // MOVE 两次、CONFIRM 一次
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo");

    check(a.press(IBUS_KEY_Shift_R), "Shift_R press starts voice in the pinshuo engine");
    a.gw->pushEvent(evLanes({{"doubao", "你好"}, {"xunfei", "你号"}}));
    a.gw->pushEvent(evChoice(7, twoItems(), 0));
    check(pumpUntil([] { return seen.preedit == "[1 豆包:你好]  2 讯飞:你号"; }), "the choice is drawn in the preedit");
    check(a.press(IBUS_KEY_Down), "Down is consumed while choosing");
    check(seen.preedit == "1 豆包:你好  [2 讯飞:你号]", "Down moves the highlight at once");
    check(a.press(IBUS_KEY_Tab, IBUS_SHIFT_MASK), "Shift+Tab is consumed while choosing");
    check(seen.preedit == "[1 豆包:你好]  2 讯飞:你号", "Shift+Tab moves the highlight back");
    check(!a.press(IBUS_KEY_Shift_L), "a bare modifier passes to the application");
    check(a.press(IBUS_KEY_a), "a letter is swallowed while choosing");
    check(a.gw->count("PinyinKey") == 0, "the letter never reaches the pinyin side");
    check(a.press(IBUS_KEY_2), "digit 2 is consumed");
    check(a.release(IBUS_KEY_2), "its release is swallowed");
    check(a.press(IBUS_KEY_Return), "Return after the confirm is swallowed");
    const auto calls = chooseCalls(*a.gw);
    check(calls == std::vector<std::pair<int, uint32_t>>{{pb::CHOOSE_ACTION_MOVE, 1}, {pb::CHOOSE_ACTION_MOVE, 0}, {pb::CHOOSE_ACTION_CONFIRM, 1}},
          "MOVE 1, MOVE 0, then CONFIRM index 1 (digit 2); nothing more");
    a.gw->pushEvent(evFinal("你号"));
    a.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(pumpUntil([] { return !seen.commits.empty() && seen.preedit.empty(); }), "SpeechFinal commits and clears the preedit");
    check(seen.commits == std::vector<std::string>{"你号"}, "the committed text is the chosen one");
}

// 选择卡打开时按 Esc:SpeechCancel,不上屏。
void voiceChoiceEsc(App &a) {
    pushOpenSession(*a.gw, "ib-choice-esc");
    Scripted<pb::SpeechPressResponse> press;
    press.response.mutable_result();
    a.gw->speechPress.push(std::move(press));
    Scripted<pb::SpeechCancelResponse> cancel;
    cancel.response.mutable_result();
    a.gw->speechCancel.push(std::move(cancel));
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo-voice");

    check(a.press(IBUS_KEY_Shift_R), "press starts voice");
    a.gw->pushEvent(evChoice(3, twoItems(), 0));
    check(pumpUntil([] { return seen.preedit == "[1 豆包:你好]  2 讯飞:你号"; }), "the choice is drawn in the preedit");
    check(a.press(IBUS_KEY_Escape), "Esc is consumed while choosing");
    check(a.gw->count("SpeechCancel") == 1, "Esc sends SpeechCancel once");
    check(chooseCalls(*a.gw).empty(), "Esc sends no SpeechChoose");
    check(seen.preedit.empty() && seen.commits.empty(), "the preedit is cleared and nothing is committed");
}

// 界面辅助进程画选择卡;它报告点了第 2 项 -> CONFIRM index 1。
void voiceChoiceUi(App &a) {
    pushOpenSession(*a.gw, "ib-choice-ui");
    Scripted<pb::SpeechPressResponse> press;
    press.response.mutable_result();
    a.gw->speechPress.push(std::move(press));
    pushChooseOk(*a.gw);
    pushCloseSession(*a.gw);
    setEngine(a, "pinshuo-voice");

    check(a.press(IBUS_KEY_Shift_R), "press starts voice");
    a.gw->pushEvent(evLanes({{"doubao", "你好"}, {"xunfei", "你号"}}));
    a.gw->pushEvent(evChoice(9, twoItems(), 0));
    check(pumpUntil([] {
              const auto all = g_helper->scenes();
              return !all.empty() && all.back().hasChoice;
          }),
          "the helper gets the choice scene");
    const auto all = g_helper->scenes();
    check(seen.preedit.empty(), "the preedit stays empty while the helper shows the choice");
    check(g_helper->pushChoicePicked(all.back().seq, 1), "the helper reports a click on item 2");
    check(pumpUntil([&] { return a.gw->count("SpeechChoose") == 1; }), "the click sends SpeechChoose");
    check(chooseCalls(*a.gw) == std::vector<std::pair<int, uint32_t>>{{pb::CHOOSE_ACTION_CONFIRM, 1}}, "the click is CONFIRM index 1");
}


// 悬浮工具栏与设置入口(决策 0004):引擎启用时告诉辅助进程 Toolbar active=true;
// 引擎属性里的"设置…"被点击时发 OpenSettings(拼音引擎无 page,纯语音引擎是 "voice");引擎停用时 active=false。
bool lastToolbarActive() {
    const auto all = g_helper->toolbars();
    return !all.empty() && all.back().active;
}
void toolbarEngine(App &a) {
    setEngine(a, "pinshuo");
    check(pumpUntil([] { return lastToolbarActive(); }, 6000), "enabling the pinyin engine shows the toolbar (active=true)");
    check(g_helper->openedSettings().empty(), "no settings window is opened by itself");
    ibus_input_context_property_activate(a.ic, "pinshuo-settings", PROP_STATE_UNCHECKED);
    check(pumpUntil([] { return g_helper->openedSettings().size() == 1; }), "activating the settings property sends OpenSettings");
    const auto opened = g_helper->openedSettings();
    check(opened.size() == 1 && opened[0].empty(), "the pinyin engine opens the settings window at its default page");
}
void toolbarVoiceEngine(App &a) {
    setEngine(a, "pinshuo-voice");
    check(pumpUntil([] { return lastToolbarActive(); }, 6000), "enabling the voice engine shows the toolbar (active=true)");
    ibus_input_context_property_activate(a.ic, "pinshuo-settings", PROP_STATE_UNCHECKED);
    check(pumpUntil([] { return g_helper->openedSettings().size() == 1; }), "activating the settings property sends OpenSettings");
    const auto opened = g_helper->openedSettings();
    check(opened.size() == 1 && opened[0] == "voice", "the voice engine opens the voice page");
}
void toolbarDisable(App &a) {
    setEngine(a, "pinshuo");
    check(pumpUntil([] { return lastToolbarActive(); }, 6000), "enabling the pinyin engine shows the toolbar");
    setEngine(a, "xkb:us::eng");
    check(pumpUntil([] { return !g_helper->toolbars().empty() && !lastToolbarActive(); }, 6000),
          "switching to another engine hides the toolbar (active=false)");
}
void toolbarUnsupported(App &a) {
    setEngine(a, "pinshuo");
    check(pumpUntil([] { return g_helper->helloCount() >= 1; }, 6000), "the engine connected to the helper");
    ibus_input_context_property_activate(a.ic, "pinshuo-settings", PROP_STATE_UNCHECKED);
    pump(800);
    check(g_helper->toolbars().empty(), "a helper without the toolbar feature gets no Toolbar");
    check(g_helper->openedSettings().empty(), "a helper without the settings feature gets no OpenSettings");
}

struct Scenario {
    const char *name;
    void (*run)(App &);
    bool helper = false; // 起一个假界面辅助进程
};
const Scenario kScenarios[] = {
    {"voice-hold-release", voiceHoldRelease}, {"voice-pass-through", voicePassThrough}, {"voice-tap", voiceTap},
    {"voice-cancel", voiceCancel},            {"pinyin-compose", pinyinCompose},        {"pinyin-blocks-voice", pinyinBlocksVoice},
    {"focus-out", focusOut},                  {"shared-session", sharedSession},
    {"voice-ui-panel", voiceUiPanel, true},
    {"voice-choice-keys", voiceChoiceKeys},   {"voice-choice-esc", voiceChoiceEsc},
    {"voice-choice-ui", voiceChoiceUi, true},
    {"toolbar-engine", toolbarEngine, true},  {"toolbar-voice-engine", toolbarVoiceEngine, true},
    {"toolbar-disable", toolbarDisable, true}, {"toolbar-unsupported", toolbarUnsupported, true},
};

} // namespace

int main(int argc, char **argv) {
    if (argc != 3) {
        std::cerr << "usage: ibus-harness <scenario> <gateway-socket>\n";
        return 2;
    }
    const Scenario *scenario = nullptr;
    for (const auto &s : kScenarios) {
        if (std::string(argv[1]) == s.name) scenario = &s;
    }
    if (!scenario) {
        std::cerr << "unknown scenario: " << argv[1] << "\n";
        return 2;
    }
    App app;
    app.gw = FakeGateway::StartUnix(argv[2]);
    if (!app.gw) {
        std::cout << "FAIL fake Gateway did not start\n";
        return 1;
    }
    std::unique_ptr<pinshuo::test::FakeHelper> helper;
    if (scenario->helper) {
        const char *runtime = std::getenv("XDG_RUNTIME_DIR");
        if (!runtime) {
            std::cout << "FAIL XDG_RUNTIME_DIR is not set\n";
            return 1;
        }
        helper = pinshuo::test::FakeHelper::Start(std::string(runtime) + "/pinshuo-ui.sock");
        if (!helper) {
            std::cout << "FAIL fake helper did not start\n";
            return 1;
        }
        g_helper = helper.get();
        if (std::string(argv[1]) == "toolbar-unsupported") { // 在引擎连上来之前就声明没有这两项能力
            helper->toolbar = false;
            helper->settingsPanel = false;
        }
    }
    ibus_init();
    app.bus = ibus_bus_new();
    if (!ibus_bus_is_connected(app.bus)) {
        std::cout << "FAIL not connected to ibus-daemon\n";
        return 1;
    }
    app.ic = ibus_bus_create_input_context(app.bus, "harness");
    ibus_input_context_set_capabilities(app.ic, IBUS_CAP_PREEDIT_TEXT | IBUS_CAP_LOOKUP_TABLE | IBUS_CAP_FOCUS);
    for (const char *name : {"commit-text", "update-preedit-text", "hide-preedit-text", "update-lookup-table", "hide-lookup-table"}) {
        connectSignal(app.ic, name);
    }
    ibus_input_context_focus_in(app.ic);
    pump(200);

    pinshuo::test::armWatchdog(kScenarioSeconds);
    scenario->run(app);
    pinshuo::test::disarmWatchdog();
    std::cout << (failures == 0 ? std::string("scenario ") + argv[1] + ": passed"
                                : std::string("scenario ") + argv[1] + ": " + std::to_string(failures) + " failure(s)")
              << "\n";
    return failures == 0 ? 0 : 1;
}
