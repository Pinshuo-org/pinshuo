// 语音输入测试(F2):进程内加载真实构建的插件,测试右 Alt(及 PINSHUO_VOICE_KEY)按住说话、松开识别、
// SessionEvents 草稿与最终上屏、Esc 取消、无语音、与拼音互斥和日志隐私。
//
// 多引擎(决策 0007):通道、选择卡、选择时键盘归语音(不论当前是哪个输入法)、Esc 取消、鼠标点选。
//
// 用法:voice-harness <场景> <构建目录>
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/addonmanager.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputmethodgroup.h>
#include <fcitx/inputmethodmanager.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/statusarea.h>
#include <fcitx/text.h>

#include <fcntl.h>
#include <unistd.h>

#include <algorithm>
#include <cctype>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iostream>
#include <memory>
#include <set>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#include "fake-gateway.h"
#include "fake-helper.h"
#include "gateway-address.h"
#include "ui-client.h"
#include "voice-addon.h"
#include "voice-key.h"
#include "watchdog.h"

namespace {

constexpr unsigned kScenarioSeconds = 60;
namespace pb = pinshuo::client::v1;
using pinshuo::test::Call;
using pinshuo::test::FakeGateway;
using pinshuo::test::FakeHelper;
using pinshuo::test::Scripted;

struct Recorder {
    std::vector<std::string> commits;
    std::vector<std::string> forwards;
};

class FakeField : public fcitx::InputContext {
public:
    FakeField(fcitx::InputContextManager &manager, Recorder *recorder) : fcitx::InputContext(manager, "wayland"), recorder_(recorder) {
        fcitx::CapabilityFlags caps{fcitx::CapabilityFlag::Preedit, fcitx::CapabilityFlag::FormattedPreedit,
                                    fcitx::CapabilityFlag::ClientUnfocusCommit};
        setCapabilityFlags(caps);
    }
    ~FakeField() override { destroy(); }
    const char *frontend() const override { return "wayland"; }
    void commitStringImpl(const std::string &text) override { recorder_->commits.push_back(text); }
    void deleteSurroundingTextImpl(int, unsigned int) override {}
    void forwardKeyImpl(const fcitx::ForwardKeyEvent &key) override { recorder_->forwards.push_back(key.key().toString()); }
    void updatePreeditImpl() override {}

private:
    Recorder *recorder_;
};

struct Context {
    fcitx::Instance *instance = nullptr;
    FakeGateway *gw = nullptr;
    FakeHelper *helper = nullptr; // 只有带 helper 的场景有
    std::unique_ptr<FakeField> ic;
    FakeField *active = nullptr;
    Recorder rec;
    bool addonLoaded = false;
    int failures = 0;
    std::set<std::string> shownTexts;
    std::vector<std::thread> waiters;

    ~Context() {
        for (auto &t : waiters) {
            if (t.joinable()) t.join();
        }
    }

    void check(bool ok, const std::string &what) {
        std::cout << (ok ? "PASS " : "FAIL ") << what << "\n";
        if (!ok) ++failures;
    }

    void finish() {
        active = nullptr;
        ic.reset();
        instance->exit();
    }
};

bool sendKey(Context &c, const char *keyName, bool isRelease) {
    fcitx::Key key(keyName);
    if (key.sym() == FcitxKey_None) {
        c.check(false, std::string("known key name: ") + keyName);
        return false;
    }
    fcitx::KeyEvent event(c.active, key, isRelease);
    c.active->keyEvent(event);
    const std::string shown = c.active->inputPanel().clientPreedit().toString();
    if (!shown.empty()) c.shownTexts.insert(shown);
    return event.filtered();
}

std::string preedit(Context &c) { return c.active->inputPanel().clientPreedit().toString(); }

// 在事件循环上轮询 pred,直到返回 true 或超时 2 秒后执行 cont(timedOut)。
void waitOnLoop(Context &c, std::function<bool()> pred, std::function<void(bool)> cont) {
    c.waiters.emplace_back([&c, pred = std::move(pred), cont = std::move(cont)]() {
        const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(2);
        while (std::chrono::steady_clock::now() < deadline) {
            bool done = false;
            std::atomic<bool> checked{false};
            c.instance->eventDispatcher().schedule([&]() {
                done = pred();
                checked.store(true);
            });
            while (!checked.load()) std::this_thread::sleep_for(std::chrono::milliseconds(5));
            if (done) {
                c.instance->eventDispatcher().schedule([cont]() { cont(false); });
                return;
            }
            std::this_thread::sleep_for(std::chrono::milliseconds(15));
        }
        c.instance->eventDispatcher().schedule([cont]() { cont(true); });
    });
}

// 在事件循环上等 ms 毫秒,再执行 cont。期间事件循环照常运行(延迟浮层、提示定时器都在它上面)。
void afterMs(Context &c, int ms, std::function<void()> cont) {
    const auto until = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
    c.waiters.emplace_back([&c, until, cont = std::move(cont)]() {
        std::this_thread::sleep_until(until);
        c.instance->eventDispatcher().schedule([cont]() { cont(); });
    });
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

void pushSpeechPressOk(FakeGateway &gw) {
    Scripted<pb::SpeechPressResponse> item;
    item.response.mutable_result();
    gw.speechPress.push(std::move(item));
}

void pushSpeechPressErr(FakeGateway &gw, pb::ClientErrorCode code) {
    Scripted<pb::SpeechPressResponse> item;
    item.response.mutable_error()->set_code(code);
    item.response.mutable_error()->set_message("unavailable");
    gw.speechPress.push(std::move(item));
}

void pushSpeechReleaseOk(FakeGateway &gw) {
    Scripted<pb::SpeechReleaseResponse> item;
    item.response.mutable_result();
    gw.speechRelease.push(std::move(item));
}

void pushSpeechCancelOk(FakeGateway &gw) {
    Scripted<pb::SpeechCancelResponse> item;
    item.response.mutable_result();
    gw.speechCancel.push(std::move(item));
}

void pushChooseOk(FakeGateway &gw) {
    Scripted<pb::SpeechChooseResponse> item;
    item.response.mutable_result();
    gw.speechChoose.push(std::move(item));
}

void pushPinyinComposing(FakeGateway &gw, const std::string &preeditText, const std::vector<std::string> &texts) {
    Scripted<pb::PinyinKeyResponse> item;
    auto *res = item.response.mutable_result();
    res->set_code(pb::PINYIN_OUTCOME_COMPOSING);
    res->set_preedit(preeditText);
    res->set_cursor(static_cast<uint32_t>(preeditText.size()));
    auto *page = res->mutable_page();
    page->set_snapshot(1);
    page->set_page_index(0);
    page->set_page_count(1);
    page->set_page_size(5);
    page->set_total(static_cast<uint32_t>(texts.size()));
    for (const auto &t : texts) page->add_texts(t);
    gw.pinyinKey.push(std::move(item));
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

pb::SessionEvent evNoSpeech() {
    pb::SessionEvent ev;
    ev.mutable_no_speech();
    return ev;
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

pb::SessionEvent evError(pb::ClientErrorCode code) {
    pb::SessionEvent ev;
    ev.mutable_speech_error()->set_code(code);
    ev.mutable_speech_error()->set_message("speech failed");
    return ev;
}

// ---------------------------------------------------------------------------
// 场景
// ---------------------------------------------------------------------------

void runHoldRelease(Context &c) {
    pushOpenSession(*c.gw, "voice-s1");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice and filters key");
    c.check(preedit(c).empty(), "listening indicator is not drawn at the instant of the press (tap must not flash)");
    c.check(sendKey(c, "Alt_R", false), "Alt_R auto-repeat is swallowed while held");
    c.check(c.gw->count("SpeechPress") == 1, "SpeechPress called once");

    waitOnLoop(
        c, [&c]() { return !preedit(c).empty(); },
        [&c](bool shownTimedOut) {
            c.check(!shownTimedOut, "listening indicator appears once the key is held past the delay");
            c.check(sendKey(c, "Alt_R", true), "Alt_R release filters key and triggers SpeechRelease");
            c.check(c.gw->count("SpeechRelease") == 1, "SpeechRelease called once");

            c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_RECOGNIZING));
            c.gw->pushEvent(evDraft("你好草稿"));
            waitOnLoop(
                c,
                [&c]() {
                    const std::string p = preedit(c);
                    if (!p.empty()) c.shownTexts.insert(p);
                    return p == "你好草稿";
                },
                [&c](bool timedOut) {
                    c.check(!timedOut, "draft arrived in preedit via SessionEvents");
                    c.shownTexts.insert("你好世界");
                    c.gw->pushEvent(evFinal("你好世界"));
                    c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
                    waitOnLoop(
                        c,
                        [&c]() { return !c.rec.commits.empty() && preedit(c).empty(); },
                        [&c](bool timedOut2) {
                            c.check(!timedOut2, "final result committed and preedit cleared");
                            c.check(c.rec.commits == std::vector<std::string>{"你好世界"}, "committed text matches SpeechFinal");
                            c.finish();
                        });
                });
        });
}

// 点按(按下后很快松开):录音请求照发,但界面上一个字都不能闪出来。
void runTap(Context &c) {
    pushOpenSession(*c.gw, "voice-tap");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
    c.check(sendKey(c, "Alt_R", true), "Alt_R release right away is a tap");
    c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_LISTENING));
    c.gw->pushEvent(evNoSpeech());
    c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    afterMs(c, 500, [&c]() {
        c.check(c.shownTexts.empty() && preedit(c).empty(), "a tap never shows any listening/hint text");
        c.check(c.rec.commits.empty(), "a tap commits nothing");
        c.finish();
    });
}

void runNoSpeech(Context &c) {
    pushOpenSession(*c.gw, "voice-s2");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
    waitOnLoop(
        c, [&c]() { return !preedit(c).empty(); },
        [&c](bool shownTimedOut) {
            c.check(!shownTimedOut, "listening indicator appears while held");
            c.check(sendKey(c, "Alt_R", true), "Alt_R release triggers SpeechRelease");
            c.gw->pushEvent(evNoSpeech());
            c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
            waitOnLoop(
                c, [&c]() { return preedit(c) == "没听清"; },
                [&c](bool hintTimedOut) {
                    c.check(!hintTimedOut, "no-speech after a real hold shows the hint 没听清 (not silence)");
                    waitOnLoop(
                        c, [&c]() { return preedit(c).empty(); },
                        [&c](bool timedOut) {
                            c.check(!timedOut, "the hint clears itself");
                            c.check(c.rec.commits.empty(), "no-speech commits nothing");
                            c.finish();
                        });
                });
        });
}

void runCancelEsc(Context &c) {
    pushOpenSession(*c.gw, "voice-s3");
    pushSpeechPressOk(*c.gw);
    pushSpeechCancelOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
    c.check(sendKey(c, "Escape", false), "Escape cancels voice and filters key");
    c.check(c.gw->count("SpeechCancel") == 1, "SpeechCancel called once");
    c.check(preedit(c).empty(), "preedit cleared immediately after Escape cancel");
    c.finish();
}

void runDuringComposing(Context &c) {
    pushOpenSession(*c.gw, "voice-s4");
    pushPinyinComposing(*c.gw, "n", {"那", "哪", "呢", "拿", "内"});
    Scripted<pb::PinyinResetResponse> reset;
    reset.response.mutable_result();
    c.gw->pinyinReset.push(std::move(reset));
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "n", false), "letter 'n' starts pinyin composition");
    c.check(!sendKey(c, "Alt_R", false), "Alt_R during pinyin composition does not start voice");
    c.check(c.gw->count("SpeechPress") == 0, "SpeechPress is not called while composing");
    c.check(preedit(c) == "n", "pinyin preedit stays intact");
    c.finish();
}

std::string lastCandidate(Context &c) {
    auto list = c.active->inputPanel().candidateList();
    if (!list || list->size() == 0) return std::string();
    return list->candidate(list->size() - 1).text().toString();
}

// 拼音事件流(PinyinEvents)与语音的 SessionEvents 分开:拼音插件自己开一条,不依赖语音插件有没有开流。
// 候选在 Gateway 后台整合后推来更新:快照更新的替换当前页(预编辑不变);不比当前新的忽略。
void runPinyinEventsCandidates(Context &c) {
    pushOpenSession(*c.gw, "pe-s1");
    pushPinyinComposing(*c.gw, "n", {"那", "哪", "呢", "拿", "内"}); // 快照 1,共 5 个
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "n", false), "n starts a pinyin composition");
    c.check(c.gw->count("SessionEvents") == 0, "the pinyin plugin does not open the voice SessionEvents stream");
    waitOnLoop(
        c, [&c]() { return c.gw->count("PinyinEvents") == 1; },
        [&c](bool timedOut) {
            c.check(!timedOut, "the pinyin plugin opens its own PinyinEvents stream for the session");
            const auto calls = c.gw->calls();
            for (const auto &call : calls) {
                if (call.method == "PinyinEvents") c.check(call.sessionId == "pe-s1", "PinyinEvents is opened for the pinyin session");
            }
            pb::PinyinEvent update;
            auto *page = update.mutable_candidates_updated()->mutable_page();
            page->set_snapshot(2);
            page->set_page_index(0);
            page->set_page_count(3);
            page->set_page_size(5);
            page->set_total(15);
            for (const char *t : {"那", "哪", "呢", "拿", "纳"}) page->add_texts(t);
            c.gw->pushPinyinEvent(update);
            // 事件在后台线程到达,经主线程投递后才画出来:这一页的最后一项换成了"纳"。
            waitOnLoop(
                c, [&c]() { return lastCandidate(c) == "纳"; },
                [&c](bool timedOut) {
                    c.check(!timedOut, "a candidates_updated event refreshes the shown page");
                    c.check(preedit(c) == "n", "the preedit is unchanged by the update");
                    // 不比当前新的快照:忽略,不回退。
                    pb::PinyinEvent stale;
                    auto *old = stale.mutable_candidates_updated()->mutable_page();
                    old->set_snapshot(1);
                    old->set_page_size(5);
                    old->set_page_count(1);
                    old->set_total(5);
                    for (const char *t : {"那", "哪", "呢", "拿", "旧"}) old->add_texts(t);
                    c.gw->pushPinyinEvent(stale);
                    afterMs(c, 300, [&c]() {
                        c.check(lastCandidate(c) == "纳", "an update with an older snapshot is ignored");
                        c.finish();
                    });
                });
        });
}

// Gateway 在拼音事件流里告知组合丢弃:预编辑被清掉。只开了拼音插件的流,语音没有参与。
void runPinyinEventsLost(Context &c) {
    pushOpenSession(*c.gw, "pe-s2");
    pushPinyinComposing(*c.gw, "n", {"那", "哪", "呢", "拿", "内"});
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "n", false), "n starts a pinyin composition");
    waitOnLoop(
        c, [&c]() { return c.gw->count("PinyinEvents") == 1; },
        [&c](bool timedOut) {
            c.check(!timedOut, "the PinyinEvents stream is open");
            pb::PinyinEvent lost;
            lost.mutable_composition_lost()->set_code(pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
            c.gw->pushPinyinEvent(lost);
            waitOnLoop(
                c, [&c]() { return preedit(c).empty(); },
                [&c](bool timedOut2) {
                    c.check(!timedOut2, "composition_lost on the PinyinEvents stream clears the preedit");
                    c.check(c.gw->count("SessionEvents") == 0, "no voice stream was needed");
                    c.finish();
                });
        });
}

void runPinyinAfterVoice(Context &c) {
    pushOpenSession(*c.gw, "voice-s5");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushPinyinComposing(*c.gw, "n", {"那", "哪", "呢", "拿", "内"});
    Scripted<pb::PinyinResetResponse> reset;
    reset.response.mutable_result();
    c.gw->pinyinReset.push(std::move(reset));
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
    c.check(sendKey(c, "Alt_R", true), "Alt_R release triggers SpeechRelease");
    c.shownTexts.insert("语音文本");
    c.gw->pushEvent(evFinal("语音文本"));
    c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));

    waitOnLoop(
        c,
        [&c]() { return !c.rec.commits.empty() && preedit(c).empty(); },
        [&c](bool timedOut) {
            c.check(!timedOut, "voice segment finished");
            c.check(sendKey(c, "n", false), "pinyin works right after voice ENDED");
            c.check(c.gw->count("OpenSession") == 1, "pinyin reuses the same session opened for voice");
            c.check(preedit(c) == "n", "pinyin preedit updated");
            c.finish();
        });
}

void runShiftHotkey(Context &c) {
    pushOpenSession(*c.gw, "voice-s6");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(!sendKey(c, "Alt_R", false), "Alt_R is ignored when PINSHUO_VOICE_KEY=Shift_R");
    c.check(c.gw->count("SpeechPress") == 0, "Alt_R did not trigger SpeechPress");
    c.check(sendKey(c, "Shift_R", false), "Shift_R triggers voice when configured");
    c.check(sendKey(c, "Shift_R", true), "Shift_R release triggers SpeechRelease");
    c.check(c.gw->count("SpeechPress") == 1 && c.gw->count("SpeechRelease") == 1, "Shift_R press/release reached Gateway");
    c.finish();
}

// 长期运行的插件:设置面板写了新的 voice-key,不重启,隔一秒后的下一次按键就换成新键。
void runLiveHotkeyChange(Context &c) {
    pushOpenSession(*c.gw, "voice-s8");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "the default Alt_R triggers voice before any change");
    c.check(sendKey(c, "Alt_R", true), "Alt_R release triggers SpeechRelease");
    // 第一次按键的这一轮语音先走完(点按,没有说话),再改文件。
    c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_LISTENING));
    c.gw->pushEvent(evNoSpeech());
    c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    afterMs(c, 300, [&c]() {
        const std::string file = std::string(std::getenv("XDG_CONFIG_HOME")) + "/pinshuo/voice-key";
        std::filesystem::create_directories(std::filesystem::path(file).parent_path());
        std::ofstream(file) << "Shift_R\n";
        afterMs(c, 1200, [&c]() {
            c.check(!sendKey(c, "Alt_R", false), "Alt_R is ignored after the file changed, without a restart");
            c.check(sendKey(c, "Shift_R", false), "Shift_R triggers voice after the file changed");
            c.check(sendKey(c, "Shift_R", true), "Shift_R release triggers SpeechRelease");
            c.check(c.gw->count("SpeechPress") == 2 && c.gw->count("SpeechRelease") == 2, "both presses reached Gateway");
            c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_LISTENING));
            c.gw->pushEvent(evNoSpeech());
            c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
            afterMs(c, 300, [&c]() { c.finish(); });
        });
    });
}

// 键名无效时回到右 Alt。
void runDefaultHotkey(Context &c) {
    pushOpenSession(*c.gw, "voice-s7");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(!sendKey(c, "Shift_R", false), "Shift_R is ignored when the configured key name is invalid");
    c.check(sendKey(c, "Alt_R", false), "Alt_R triggers voice when the configured key name is invalid");
    c.check(sendKey(c, "Alt_R", true), "Alt_R release triggers SpeechRelease");
    c.check(c.gw->count("SpeechPress") == 1 && c.gw->count("SpeechRelease") == 1, "Alt_R press/release reached Gateway");
    c.finish();
}

void runSpeechError(Context &c) {
    pushOpenSession(*c.gw, "voice-s7");
    pushSpeechPressErr(*c.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushCloseSession(*c.gw);

    c.check(!sendKey(c, "Alt_R", false), "Alt_R is not swallowed when SpeechPress returns error");
    c.check(preedit(c).empty(), "nothing is shown at the instant of the failed press");
    c.check(!sendKey(c, "Alt_R", false), "auto-repeat of the failed key is passed through too");
    c.check(c.gw->count("SpeechPress") == 1, "auto-repeat does not retry SpeechPress");
    waitOnLoop(
        c, [&c]() { return preedit(c) == "语音不可用"; },
        [&c](bool timedOut) {
            c.check(!timedOut, "holding the key past the delay shows the hint 语音不可用");
            c.check(!sendKey(c, "Alt_R", true), "release of the failed key is not swallowed");
            waitOnLoop(
                c, [&c]() { return preedit(c).empty(); },
                [&c](bool clearTimedOut) {
                    c.check(!clearTimedOut, "no stuck preedit after SpeechPress error");
                    c.finish();
                });
        });
}

// 语音不可用时点按 Shift(比如打大写):不能出任何提示。
void runSpeechErrorTap(Context &c) {
    pushOpenSession(*c.gw, "voice-s8");
    pushSpeechPressErr(*c.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushCloseSession(*c.gw);

    c.check(!sendKey(c, "Alt_R", false), "Alt_R is not swallowed when SpeechPress returns error");
    c.check(!sendKey(c, "Alt_R", true), "quick release is not swallowed either");
    afterMs(c, 500, [&c]() {
        c.check(c.shownTexts.empty() && preedit(c).empty(), "a tap while voice is unavailable shows no hint");
        c.finish();
    });
}

// 按住说话期间引擎报错:提示出来,不是静默。
void runSpeechErrorEvent(Context &c) {
    pushOpenSession(*c.gw, "voice-s9");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
    waitOnLoop(
        c, [&c]() { return !preedit(c).empty(); },
        [&c](bool shownTimedOut) {
            c.check(!shownTimedOut, "listening indicator appears while held");
            c.check(sendKey(c, "Alt_R", true), "Alt_R release triggers SpeechRelease");
            c.gw->pushEvent(evError(pb::CLIENT_ERROR_CODE_INTERNAL));
            c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
            waitOnLoop(
                c, [&c]() { return preedit(c) == "语音识别失败"; },
                [&c](bool hintTimedOut) {
                    c.check(!hintTimedOut, "a speech error shows the hint 语音识别失败 and ENDED does not wipe it");
                    c.check(c.rec.commits.empty(), "speech error commits nothing");
                    c.finish();
                });
        });
}

// 独立语音视图(决策 0005、0006):辅助进程在时,语音面板画在它里面,不占应用的预编辑,别的输入法的预编辑不被盖掉。
void runUiPanel(Context &c) {
    pushOpenSession(*c.gw, "voice-ui");
    pushSpeechPressOk(*c.gw);
    pushSpeechReleaseOk(*c.gw);
    pushCloseSession(*c.gw);
    // 先让辅助进程连上:连接在后台做,按下后 150 毫秒就画面板,不预热的话第一帧可能赶不上。
    pinshuo::UiClient::shared("fcitx5")->warmUp();
    waitOnLoop(
        c, [&c]() { return pinshuo::UiClient::shared("fcitx5")->usable(); },
        [&c](bool notReady) {
            c.check(!notReady, "the helper connects");
            c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
            waitOnLoop(
                c, [&c]() { return c.helper->sceneCount() >= 1 && preedit(c).empty(); },
                [&c](bool timedOut) {
                    c.check(!timedOut, "the helper got the listening scene and the preedit was withdrawn after SHOWN");
                    // 此刻预编辑归应用和别的输入法。
                    c.active->inputPanel().setClientPreedit(fcitx::Text("别的输入法的预编辑"));
                    c.check(sendKey(c, "Alt_R", true), "Alt_R release is consumed");
                    c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_RECOGNIZING));
                    c.gw->pushEvent(evDraft("你好草稿"));
                    waitOnLoop(
                        c,
                        [&c]() {
                            const std::string p = preedit(c);
                            if (!p.empty()) c.shownTexts.insert(p);
                            return c.helper->anyContentIn("你好草稿");
                        },
                        [&c](bool timedOut2) {
                            c.check(!timedOut2, "the draft reaches the helper");
                            c.check(preedit(c) == "别的输入法的预编辑", "the draft does not overwrite another input method's preedit");
                            c.gw->pushEvent(evFinal("你好世界"));
                            c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
                            waitOnLoop(
                                c,
                                [&c]() {
                                    const auto all = c.helper->scenes();
                                    return !c.rec.commits.empty() && !all.empty() && !all.back().hasVoice;
                                },
                                [&c](bool timedOut3) {
                                    c.check(!timedOut3, "the final text is committed and the panel is hidden");
                                    c.check(c.rec.commits == std::vector<std::string>{"你好世界"}, "committed text matches SpeechFinal");
                                    c.check(preedit(c) == "别的输入法的预编辑", "the other input method's preedit survives the whole segment");
                                    c.check(c.shownTexts.count("你好草稿") == 0, "the draft was never drawn into the preedit");
                                    c.finish();
                                });
                        });
                });
        });
}

// 选择卡打开:Down、Shift+Tab、Tab 移动高亮(MOVE);修饰键放行;其余键吞掉;Return 确认高亮项。
// pinshuoCurrent 为假时同样成立:选择卡的键由语音插件先接住,与当前输入法无关。
void runChoiceKeys(Context &c) {
    pushOpenSession(*c.gw, "voice-choice");
    pushSpeechPressOk(*c.gw);
    for (int i = 0; i < 3; ++i) pushChooseOk(*c.gw); // MOVE 三次
    pushChooseOk(*c.gw);                             // CONFIRM
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
    c.gw->pushEvent(evLanes({{"doubao", "你好"}, {"xunfei", "你号"}}));
    c.gw->pushEvent(evChoice(7, twoItems(), 0));
    waitOnLoop(
        c, [&c]() { return preedit(c) == "[1 豆包:你好]  2 讯飞:你号"; },
        [&c](bool timedOut) {
            c.check(!timedOut, "the choice is drawn in the preedit (no helper)");
            c.check(sendKey(c, "Down", false), "Down is filtered while choosing");
            c.check(preedit(c) == "1 豆包:你好  [2 讯飞:你号]", "Down moves the highlight at once");
            c.check(sendKey(c, "Shift+Tab", false), "Shift+Tab is filtered while choosing");
            c.check(preedit(c) == "[1 豆包:你好]  2 讯飞:你号", "Shift+Tab moves the highlight back");
            c.check(sendKey(c, "Tab", false), "Tab is filtered while choosing");
            c.check(!sendKey(c, "Shift_L", false), "a bare modifier passes to the application");
            c.check(!sendKey(c, "Shift_L", true), "a modifier release passes too");
            c.check(sendKey(c, "a", false), "an unrelated letter is swallowed");
            c.check(sendKey(c, "a", true), "its release is swallowed too");
            c.check(sendKey(c, "9", false), "a digit beyond the items is swallowed");
            c.check(sendKey(c, "Return", false), "Return is filtered while choosing");
            c.check(sendKey(c, "2", false), "a digit after the confirm is swallowed");
            c.check(sendKey(c, "Return", true), "Return release is swallowed");
            c.gw->pushEvent(evFinal("你号"));
            c.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
            waitOnLoop(
                c, [&c]() { return !c.rec.commits.empty(); },
                [&c](bool timedOut2) {
                    c.check(!timedOut2, "SpeechFinal is committed after the choice");
                    const auto calls = chooseCalls(*c.gw);
                    const std::vector<std::pair<int, uint32_t>> want = {{pb::CHOOSE_ACTION_MOVE, 1}, {pb::CHOOSE_ACTION_MOVE, 0},
                                                                        {pb::CHOOSE_ACTION_MOVE, 1}, {pb::CHOOSE_ACTION_CONFIRM, 1}};
                    c.check(calls == want, "MOVE 1, MOVE 0, MOVE 1, then CONFIRM index 1 (Return on the highlighted item)");
                    c.check(c.rec.commits == std::vector<std::string>{"你号"}, "the chosen text is committed");
                    c.check(c.rec.forwards.empty(), "no key leaked to the application while choosing");
                    c.finish();
                });
        });
}

// 选择卡打开时按 Esc:SpeechCancel,不上屏,预编辑清空。
void runChoiceEsc(Context &c) {
    pushOpenSession(*c.gw, "voice-choice-esc");
    pushSpeechPressOk(*c.gw);
    pushSpeechCancelOk(*c.gw);
    pushCloseSession(*c.gw);

    c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
    c.gw->pushEvent(evChoice(3, twoItems(), 0));
    waitOnLoop(
        c, [&c]() { return preedit(c) == "[1 豆包:你好]  2 讯飞:你号"; },
        [&c](bool timedOut) {
            c.check(!timedOut, "the choice is drawn in the preedit");
            c.check(sendKey(c, "Escape", false), "Escape is filtered while choosing");
            c.check(c.gw->count("SpeechCancel") == 1, "Escape sends SpeechCancel once");
            c.check(chooseCalls(*c.gw).empty(), "Escape sends no SpeechChoose");
            c.check(preedit(c).empty() && c.rec.commits.empty(), "the panel is cleared and nothing is committed");
            c.finish();
        });
}

// 界面辅助进程画选择卡;鼠标点第 2 项(ChoicePicked)-> CONFIRM index 1。
void runChoiceUi(Context &c) {
    pushOpenSession(*c.gw, "voice-choice-ui");
    pushSpeechPressOk(*c.gw);
    pushChooseOk(*c.gw);
    pushCloseSession(*c.gw);
    pinshuo::UiClient::shared("fcitx5")->warmUp();
    waitOnLoop(
        c, [&c]() { return pinshuo::UiClient::shared("fcitx5")->usable(); },
        [&c](bool notReady) {
            c.check(!notReady, "the helper connects");
            c.check(sendKey(c, "Alt_R", false), "Alt_R press starts voice");
            c.gw->pushEvent(evLanes({{"doubao", "你好"}, {"xunfei", "你号"}}));
            c.gw->pushEvent(evChoice(9, twoItems(), 0));
            waitOnLoop(
                c,
                [&c]() {
                    const auto all = c.helper->scenes();
                    return !all.empty() && all.back().hasChoice && all.back().choice.engineIds.size() == 2;
                },
                [&c](bool timedOut) {
                    c.check(!timedOut, "the helper gets the choice scene");
                    const auto all = c.helper->scenes();
                    c.check(!all.empty() && all.back().hasChoice && all.back().choice.texts[1] == "你号",
                            "the choice scene carries the two items");
                    c.check(preedit(c).empty(), "the preedit stays empty while the helper shows the choice");
                    const uint64_t seq = all.empty() ? 0 : all.back().seq;
                    c.check(c.helper->pushChoicePicked(seq, 1), "the helper reports a click on item 2");
                    waitOnLoop(
                        c, [&c]() { return c.gw->count("SpeechChoose") == 1; },
                        [&c](bool timedOut2) {
                            c.check(!timedOut2, "the click sends SpeechChoose");
                            const auto calls = chooseCalls(*c.gw);
                            c.check(calls == std::vector<std::pair<int, uint32_t>>{{pb::CHOOSE_ACTION_CONFIRM, 1}},
                                    "the click is CONFIRM index 1");
                            c.finish();
                        });
                });
        });
}


// 悬浮工具栏和设置入口(拼说是当前输入法):激活时辅助进程收到 Toolbar active=true,失焦时 false,再聚焦又 true;
// 状态区有拼音的"设置…"(输入法组)和语音的"语音设置…"(输入法组之后),点击各发一条 OpenSettings。
void runToolbar(Context &c) {
    waitOnLoop(
        c,
        [&c]() {
            const auto all = c.helper->toolbars();
            return !all.empty() && all.back().active;
        },
        [&c](bool timedOut) {
            c.check(!timedOut, "activating pinshuo makes the helper get Toolbar active=true (the first activation warms the helper up)");
            c.check(c.helper->toolbars().size() == 1, "exactly one Toolbar message so far");
            fcitx::Action *settings = nullptr;
            fcitx::Action *voiceSettings = nullptr;
            for (fcitx::Action *a : c.active->statusArea().actions(fcitx::StatusGroup::InputMethod)) {
                if (a->shortText(c.active) == "设置…") settings = a;
            }
            for (fcitx::Action *a : c.active->statusArea().actions(fcitx::StatusGroup::AfterInputMethod)) {
                if (a->shortText(c.active) == "语音设置…") voiceSettings = a;
            }
            c.check(settings != nullptr, "the status area has the pinyin engine's settings item in the input method group");
            c.check(voiceSettings != nullptr, "the status area has the voice addon's settings item after the input method group");
            if (settings) settings->activate(c.active);
            if (voiceSettings) voiceSettings->activate(c.active);
            waitOnLoop(
                c, [&c]() { return c.helper->openedSettings().size() >= 2; },
                [&c](bool timedOut2) {
                    c.check(!timedOut2, "both items send OpenSettings");
                    const auto pages = c.helper->openedSettings();
                    c.check(pages.size() == 2 && pages[0].empty() && pages[1] == "voice",
                            "the engine item opens the panel as it was, the voice item opens the voice page");
                    c.ic->focusOut();
                    waitOnLoop(
                        c,
                        [&c]() {
                            const auto all = c.helper->toolbars();
                            return all.size() >= 2 && !all.back().active;
                        },
                        [&c](bool timedOut3) {
                            c.check(!timedOut3, "losing focus (the engine is deactivated) sends Toolbar active=false");
                            c.ic->focusIn();
                            waitOnLoop(
                                c,
                                [&c]() {
                                    const auto all = c.helper->toolbars();
                                    return all.size() >= 3 && all.back().active;
                                },
                                [&c](bool timedOut4) {
                                    c.check(!timedOut4, "focusing again sends Toolbar active=true");
                                    c.check(c.helper->sceneCount() == 0, "none of this is a Scene");
                                    c.finish();
                                });
                        });
                });
        });
}

// 拼说装了但不是当前输入法:工具栏不活动(不发 active=true);语音的"语音设置…"仍在状态区,点击照常发 OpenSettings。
void runToolbarImeInactive(Context &c) {
    pinshuo::UiClient::shared("fcitx5")->warmUp();
    waitOnLoop(
        c, [&c]() { return pinshuo::UiClient::shared("fcitx5")->usable(); },
        [&c](bool notReady) {
            c.check(!notReady, "the helper connects");
            c.check(c.helper->toolbars().empty(), "no Toolbar message while pinshuo is not the current input method");
            fcitx::Action *voiceSettings = nullptr;
            for (fcitx::Action *a : c.active->statusArea().actions(fcitx::StatusGroup::AfterInputMethod)) {
                if (a->shortText(c.active) == "语音设置…") voiceSettings = a;
            }
            c.check(voiceSettings != nullptr, "the voice addon's settings item is still in the status area");
            if (voiceSettings) voiceSettings->activate(c.active);
            waitOnLoop(
                c, [&c]() { return !c.helper->openedSettings().empty(); },
                [&c](bool timedOut) {
                    c.check(!timedOut && c.helper->openedSettings()[0] == "voice", "it opens the voice page");
                    c.check(c.helper->toolbars().empty(), "still no Toolbar message");
                    c.finish();
                });
        });
}

// 辅助进程不报告 toolbar:激活了也不发。
void runToolbarUnsupported(Context &c) {
    // 辅助进程的能力在 main() 里、第一次激活之前就关掉了(激活会立刻开始连接)。
    pinshuo::UiClient::shared("fcitx5")->warmUp();
    waitOnLoop(
        c, [&c]() { return pinshuo::UiClient::shared("fcitx5")->usable(); },
        [&c](bool notReady) {
            c.check(!notReady, "the helper connects");
            c.ic->focusOut();
            c.ic->focusIn();
            for (fcitx::Action *a : c.active->statusArea().allActions()) {
                if (a->shortText(c.active) == "设置…") a->activate(c.active);
            }
            waitOnLoop(
                c, []() { return false; },
                [&c](bool) {
                    c.check(c.helper->toolbars().empty(), "no Toolbar message to a helper without a toolbar");
                    c.check(c.helper->openedSettings().empty(), "no OpenSettings to a helper without a settings panel");
                    c.finish();
                });
        });
}

// 安装形态:语音插件总是装;拼音插件可以不装(voice-only),拼说也可以装了但不是当前输入法(ime-inactive)。
struct Scenario {
    const char *name;
    const char *voiceKeyEnv;
    void (*run)(Context &);
    bool pinyinInstalled = true;
    bool pinshuoCurrent = true;
    bool helper = false; // 起一个假界面辅助进程
    const char *voiceKeyFile = nullptr; // 写进配置目录 voice-key 的内容(设置面板"快捷键"页写的文件)
};

const Scenario kScenarios[] = {
    {"hold-release", nullptr, runHoldRelease},
    {"tap", nullptr, runTap},
    {"no-speech", nullptr, runNoSpeech},
    {"cancel-esc", nullptr, runCancelEsc},
    {"during-composing", nullptr, runDuringComposing},
    {"pinyin-after-voice", nullptr, runPinyinAfterVoice},
    {"shift-hotkey", "Shift_R", runShiftHotkey},
    // 设置面板写的 voice-key 文件改了热键;环境变量优先;文件里的名字无效就回到右 Alt。
    {"file-hotkey", nullptr, runShiftHotkey, true, true, false, "Shift_R\n"},
    {"env-over-file-hotkey", "Shift_R", runShiftHotkey, true, true, false, "Pause\n"},
    {"live-hotkey-change", nullptr, runLiveHotkeyChange},
    {"bad-file-hotkey", nullptr, runDefaultHotkey, true, true, false, "NoSuchKey\n"},
    {"speech-error", nullptr, runSpeechError},
    {"speech-error-tap", nullptr, runSpeechErrorTap},
    {"speech-error-event", nullptr, runSpeechErrorEvent},
    // 语音是全局的(决策 0004):拼说不是当前输入法、甚至没装拼音插件,热键照样工作。
    {"pinyin-events-candidates", nullptr, runPinyinEventsCandidates},
    {"pinyin-events-lost", nullptr, runPinyinEventsLost},
    {"ime-inactive", nullptr, runHoldRelease, true, false},
    {"voice-only", nullptr, runHoldRelease, false, false},
    {"ui-panel", nullptr, runUiPanel, true, true, true},
    {"choice-keys", nullptr, runChoiceKeys},
    {"choice-ime-inactive", nullptr, runChoiceKeys, true, false},
    {"choice-esc", nullptr, runChoiceEsc},
    {"choice-ui", nullptr, runChoiceUi, true, true, true},
    {"toolbar", nullptr, runToolbar, true, true, true},
    {"toolbar-ime-inactive", nullptr, runToolbarImeInactive, true, false, true},
    {"toolbar-unsupported", nullptr, runToolbarUnsupported, true, true, true},
};

class StderrCapture {
public:
    explicit StderrCapture(const std::string &path) {
        saved_ = dup(STDERR_FILENO);
        const int fd = open(path.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0600);
        if (fd >= 0) {
            dup2(fd, STDERR_FILENO);
            close(fd);
        }
    }
    ~StderrCapture() {
        std::fflush(stderr);
        if (saved_ >= 0) {
            dup2(saved_, STDERR_FILENO);
            close(saved_);
        }
    }

private:
    int saved_ = -1;
};

std::string readFile(const std::string &path) {
    std::ifstream in(path);
    return std::string(std::istreambuf_iterator<char>(in), std::istreambuf_iterator<char>());
}

bool isAsciiAlpha(unsigned char ch) { return std::isalpha(ch) != 0; }

bool containsWord(const std::string &haystack, const std::string &needle) {
    if (needle.empty()) return false;
    const bool asciiWord = std::all_of(needle.begin(), needle.end(), [](unsigned char c) { return isAsciiAlpha(c); });
    size_t pos = 0;
    while ((pos = haystack.find(needle, pos)) != std::string::npos) {
        if (!asciiWord) return true;
        const bool leftOk = pos == 0 || !isAsciiAlpha(static_cast<unsigned char>(haystack[pos - 1]));
        const size_t end = pos + needle.size();
        const bool rightOk = end == haystack.size() || !isAsciiAlpha(static_cast<unsigned char>(haystack[end]));
        if (leftOk && rightOk) return true;
        pos += 1;
    }
    return false;
}

void setInputMethodGroup(fcitx::Instance &instance, bool pinshuoCurrent) {
    fcitx::InputMethodGroup group("Default");
    group.setDefaultLayout("us");
    if (pinshuoCurrent) {
        group.inputMethodList().emplace_back("pinshuo");
        group.setDefaultInputMethod("pinshuo");
    } else {
        // 只有一个普通键盘布局:当前输入法不是拼说(pinshuo 输入法条目没进组)。
        group.inputMethodList().emplace_back("keyboard-us");
        group.setDefaultInputMethod("keyboard-us");
    }
    instance.inputMethodManager().setGroup(std::move(group));
    instance.inputMethodManager().setDefaultInputMethod(pinshuoCurrent ? "pinshuo" : "keyboard-us");
}

} // namespace

int main(int argc, char **argv) {
    if (argc != 3) {
        std::cerr << "usage: voice-harness <scenario> <build-dir>\n";
        return 2;
    }
    const std::string name = argv[1];
    const std::string buildDir = argv[2];
    const Scenario *scenario = nullptr;
    for (const auto &s : kScenarios) {
        if (name == s.name) {
            scenario = &s;
            break;
        }
    }
    if (!scenario) {
        std::cerr << "unknown scenario: " << name << "\n";
        return 2;
    }

    char tmpl[] = "/tmp/pinshuo-voice.XXXXXX";
    if (!mkdtemp(tmpl)) {
        std::perror("mkdtemp");
        return 2;
    }
    const std::filesystem::path scratch = tmpl;
    const auto home = scratch / "home";
    const auto data = scratch / "data";
    const auto config = scratch / "config";
    const auto cache = scratch / "cache";
    const auto runtime = scratch / "run";
    for (const auto &dir : {home, data / "fcitx5" / "addon", data / "fcitx5" / "inputmethod", config, cache, runtime}) {
        std::filesystem::create_directories(dir);
    }
    std::filesystem::permissions(runtime, std::filesystem::perms::owner_all);
    std::filesystem::copy_file(std::filesystem::path(buildDir) / "pinshuo-voice.conf", data / "fcitx5" / "addon" / "pinshuo-voice.conf");
    if (scenario->pinyinInstalled) {
        std::filesystem::copy_file(std::filesystem::path(buildDir) / "pinshuo.conf", data / "fcitx5" / "addon" / "pinshuo.conf");
        std::filesystem::copy_file(std::filesystem::path(buildDir) / "inputmethod" / "pinshuo.conf",
                                   data / "fcitx5" / "inputmethod" / "pinshuo.conf");
    }
    setenv("HOME", home.c_str(), 1);
    setenv("XDG_CONFIG_HOME", config.c_str(), 1);
    setenv("XDG_DATA_HOME", data.c_str(), 1);
    setenv("XDG_CACHE_HOME", cache.c_str(), 1);
    setenv("XDG_RUNTIME_DIR", runtime.c_str(), 1);
    if (scenario->voiceKeyFile) {
        std::filesystem::create_directories(config / "pinshuo");
        std::ofstream(config / "pinshuo" / pinshuo::kVoiceKeyFile) << scenario->voiceKeyFile;
    }
    if (scenario->voiceKeyEnv) {
        setenv(pinshuo::kVoiceKeyEnv, scenario->voiceKeyEnv, 1);
    } else {
        unsetenv(pinshuo::kVoiceKeyEnv);
    }

    auto gateway = FakeGateway::StartUnix((scratch / "gateway.sock").string());
    if (!gateway) {
        std::cout << "FAIL fake Gateway did not start\n";
        return 1;
    }
    setenv(pinshuo::kGatewayAddrEnv, gateway->target().c_str(), 1);

    // 辅助进程的 socket 在默认位置($XDG_RUNTIME_DIR/pinshuo-ui.sock):插件按默认配置找得到它。
    std::unique_ptr<FakeHelper> helper;
    if (scenario->helper) {
        helper = FakeHelper::Start((runtime / "pinshuo-ui.sock").string());
        if (!helper) {
            std::cout << "FAIL fake helper did not start\n";
            return 1;
        }
        if (name == "toolbar-unsupported") {
            helper->toolbar = false;
            helper->settingsPanel = false;
        }
    }

    const std::string logPath = (scratch / "fcitx.log").string();
    Context ctx;
    ctx.gw = gateway.get();
    ctx.helper = helper.get();
    {
        StderrCapture capture(logPath);
        char program[] = "voice-harness";
        char daemon[] = "-D";
        char *args[] = {program, daemon, nullptr};
        fcitx::Instance instance(2, args);
        ctx.instance = &instance;
        instance.addonManager().registerDefaultLoader(nullptr);
        instance.eventDispatcher().schedule([&]() {
            setInputMethodGroup(instance, scenario->pinshuoCurrent);
            const bool voiceLoaded = instance.addonManager().addon("pinshuo-voice", false) != nullptr;
            const bool pinyinLoaded = instance.addonManager().addon("pinshuo", false) != nullptr;
            ctx.addonLoaded = voiceLoaded && pinyinLoaded == scenario->pinyinInstalled;
            ctx.ic = std::make_unique<FakeField>(instance.inputContextManager(), &ctx.rec);
            ctx.active = ctx.ic.get();
            ctx.active->focusIn();
            scenario->run(ctx);
        });
        pinshuo::test::armWatchdog(kScenarioSeconds);
        instance.exec();
        pinshuo::test::disarmWatchdog();
    }

    const std::string log = readFile(logPath);
    ctx.check(ctx.addonLoaded, "fcitx5 loaded the pinshuo-voice addon (and the pinshuo addon only when installed)");
    bool leaked = false;
    for (const std::string &t : ctx.shownTexts) {
        if (!t.empty() && t != "正在聆听..." && t != "正在识别..." && containsWord(log, t)) {
            leaked = true;
        }
    }
    ctx.check(!leaked, "the log holds no voice draft or final text");
    if (ctx.failures > 0) {
        std::cout << "--- fcitx5 log ---\n" << log << "--- end of log ---\n";
    }
    helper.reset();
    gateway.reset();
    std::error_code ignored;
    std::filesystem::remove_all(scratch, ignored);
    std::cout << (ctx.failures == 0 ? "scenario " + name + ": passed"
                                   : "scenario " + name + ": " + std::to_string(ctx.failures) + " failure(s)")
              << "\n";
    return ctx.failures == 0 ? 0 : 1;
}
