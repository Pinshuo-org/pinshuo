// 语音核心(VoiceController + GatewaySession)的测试,不含任何输入法框架。
//
// 这个可执行文件只链接 pinshuo_core,不链接 fcitx5。它能编译、能运行,就是"语音状态机与框架无关"的证据(决策 0004)。
// 适配层是一个假的 VoiceHost:预编辑记在内存里,定时器由测试手动触发,"主线程"是测试自己的队列。
// Gateway 是 tests/fake-gateway 的真 gRPC 服务端,所以走的是和插件一样的 SessionEvents 流和同步调用。
//
// 用法:voice-core-harness <场景>   场景名见 kScenarios;每个场景一个进程。
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <deque>
#include <functional>
#include <iostream>
#include <memory>
#include <new>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "fake-gateway.h"
#include "gateway-address.h"
#include "gateway-session.h"
#include "pinyin-client.h"
#include "voice-controller.h"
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

// 假的框架适配层。
class FakeHost final : public pinshuo::VoiceHost {
public:
    // 测试可读写的状态。
    bool composing = false;
    std::string preedit;                 // 当前预编辑,空表示没有
    std::vector<std::string> shown;      // 历史上显示过的所有非空文字
    std::vector<std::string> commits;    // 上屏的文字
    int compositionLostCalls = 0;
    std::vector<std::string> warnings;   // 日志里的警告,检查不含识别文字

    bool pinyinComposing() const override { return composing; }
    void showPreedit(const std::string &text) override {
        preedit = text;
        if (!text.empty()) shown.push_back(text);
    }
    void clearPreedit() override { preedit.clear(); }
    void commit(const std::string &text) override { commits.push_back(text); }
    void pinyinCompositionLost() override { ++compositionLostCalls; composing = false; }

    std::unique_ptr<pinshuo::VoiceTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) override {
        auto timer = std::make_unique<Timer>();
        timer->state = std::make_shared<TimerState>();
        timer->state->delay = delay;
        timer->state->fn = std::move(fn);
        timers_.push_back(timer->state);
        return timer;
    }

    std::function<void(std::function<void()>)> mainThreadPoster() override {
        return [this](std::function<void()> fn) {
            std::lock_guard<std::mutex> lock(mu_);
            queue_.push_back(std::move(fn));
            cv_.notify_all();
        };
    }

    void logInfo(const std::string &) override {}
    void logWarn(const std::string &message) override { warnings.push_back(message); }

    // 触发所有还没取消、延迟不超过 upTo 的定时器(按创建顺序),每个只触发一次。返回触发了几个。
    int fireTimers(std::chrono::milliseconds upTo = std::chrono::milliseconds{10000}) {
        int fired = 0;
        auto current = timers_; // 回调里可能再创建定时器
        for (auto &t : current) {
            if (t->cancelled || t->fired || t->delay > upTo) continue;
            t->fired = true;
            ++fired;
            t->fn();
        }
        return fired;
    }
    // 还在等待触发的定时器数。
    int pendingTimers() const {
        int n = 0;
        for (const auto &t : timers_) {
            if (!t->cancelled && !t->fired) ++n;
        }
        return n;
    }

    // 执行"主线程"队列里已有的任务。返回执行了几个。
    int drain() {
        std::deque<std::function<void()>> work;
        {
            std::lock_guard<std::mutex> lock(mu_);
            work.swap(queue_);
        }
        for (auto &fn : work) fn();
        return static_cast<int>(work.size());
    }
    // 一直 drain,直到 pred 为真或超时(毫秒)。返回 pred 是否成立。
    bool pumpUntil(const std::function<bool()> &pred, int timeoutMs = 3000) {
        const auto until = std::chrono::steady_clock::now() + std::chrono::milliseconds(timeoutMs);
        while (true) {
            drain();
            if (pred()) return true;
            if (std::chrono::steady_clock::now() >= until) return false;
            std::unique_lock<std::mutex> lock(mu_);
            cv_.wait_for(lock, std::chrono::milliseconds(10));
        }
    }

private:
    struct TimerState {
        std::chrono::milliseconds delay{0};
        std::function<void()> fn;
        bool cancelled = false;
        bool fired = false;
    };
    struct Timer final : pinshuo::VoiceTimer {
        ~Timer() override {
            if (state) state->cancelled = true;
        }
        std::shared_ptr<TimerState> state;
    };

    std::vector<std::shared_ptr<TimerState>> timers_;
    std::mutex mu_;
    std::condition_variable cv_;
    std::deque<std::function<void()>> queue_;
};

// 一个被测的语音核心:假 Gateway、会话、假适配层、控制器。
struct Rig {
    std::unique_ptr<FakeGateway> gw;
    std::shared_ptr<pinshuo::PinyinClient> client;
    std::unique_ptr<FakeHost> host;
    std::unique_ptr<pinshuo::GatewaySession> session;
    std::unique_ptr<pinshuo::VoiceController> voice;

    Rig() {
        gw = FakeGateway::StartLoopback();
        if (!gw) {
            std::cout << "FAIL fake Gateway did not start\n";
            std::exit(1);
        }
        pinshuo::GatewayAddress address;
        address.target = gw->target();
        client = std::make_shared<pinshuo::PinyinClient>(pinshuo::GatewayConnection(address), std::chrono::milliseconds{700},
                                                         std::chrono::milliseconds{1500});
        host = std::make_unique<FakeHost>();
        FakeHost *h = host.get();
        session = std::make_unique<pinshuo::GatewaySession>(client, [h](const std::string &m) { h->logWarn(m); });
        voice = std::make_unique<pinshuo::VoiceController>(*session, *host);
    }
};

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

bool anyWarningContains(const FakeHost &host, const std::string &text) {
    for (const auto &w : host.warnings) {
        if (w.find(text) != std::string::npos) return true;
    }
    return false;
}

// ---------------------------------------------------------------------------
// 场景
// ---------------------------------------------------------------------------

// 按住、松开、草稿、最终结果:和 fcitx5 的 hold-release 同一条路径,但没有 fcitx5。
void holdRelease() {
    Rig r;
    pushOpenSession(*r.gw, "core-1");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushCloseSession(*r.gw);

    check(r.voice->pressed(), "press starts voice and consumes the key");
    check(r.host->preedit.empty(), "nothing is drawn at the instant of the press");
    check(r.voice->pressed(), "auto-repeat is consumed while held");
    check(r.gw->count("SpeechPress") == 1, "SpeechPress is called once");
    check(r.host->pendingTimers() == 1, "one show-delay timer is pending");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(r.host->preedit == "正在聆听...", "the listening indicator is drawn once the delay is over");

    check(r.voice->released(), "release is consumed");
    check(r.gw->count("SpeechRelease") == 1, "SpeechRelease is called once");
    check(r.host->preedit == "正在识别...", "the recognizing indicator is drawn after release");

    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_RECOGNIZING));
    r.gw->pushEvent(evDraft("你好草稿"));
    check(r.host->pumpUntil([&] { return r.host->preedit == "你好草稿"; }), "the draft arrives through SessionEvents");
    r.gw->pushEvent(evFinal("你好世界"));
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.host->commits.empty() && r.host->preedit.empty() && !r.voice->active(); }),
          "the final result is committed and the preedit is cleared");
    check(r.host->commits == std::vector<std::string>{"你好世界"}, "the committed text is the final result");
    check(!anyWarningContains(*r.host, "你好"), "no recognized text appears in the log");
}

// 点按:录音请求照发,但一个字都不能闪出来,定时器被取消。
void tap() {
    Rig r;
    pushOpenSession(*r.gw, "core-tap");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushCloseSession(*r.gw);

    check(r.voice->pressed(), "press starts voice");
    check(r.voice->released(), "a quick release is consumed");
    check(r.host->pendingTimers() == 0, "the show-delay timer is cancelled by the release");
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_LISTENING));
    r.gw->pushEvent(evNoSpeech());
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.voice->active(); }), "the segment ends");
    r.host->drain();
    r.host->fireTimers();
    check(r.host->shown.empty(), "a tap never shows any text, not even a hint");
    check(r.host->commits.empty(), "a tap commits nothing");
}

// 拼音有组合时,语音键不处理,也不发 SpeechPress。
void composingBlocks() {
    Rig r;
    r.host->composing = true;
    check(!r.voice->pressed(), "the key goes back to the application while pinyin is composing");
    check(r.gw->count("SpeechPress") == 0 && r.gw->count("OpenSession") == 0, "no request is sent while composing");
}

// SpeechPress 失败:键交还应用;按住超过延迟才提示;点按不提示;提示后自行清除。
void pressFails() {
    Rig r;
    pushOpenSession(*r.gw, "core-fail");
    pushSpeechPressErr(*r.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushCloseSession(*r.gw);

    check(!r.voice->pressed(), "a failed press is not consumed");
    check(!r.voice->pressed(), "auto-repeat of the failed key is not consumed either");
    check(r.gw->count("SpeechPress") == 1, "auto-repeat does not retry SpeechPress");
    check(r.host->preedit.empty(), "nothing is drawn at the instant of the failure");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(r.host->preedit == "语音不可用", "holding past the delay shows the hint");
    check(!r.voice->released(), "the release of the failed key is not consumed");
    r.host->fireTimers(pinshuo::kHintDuration);
    check(r.host->preedit.empty(), "the hint clears itself");
}

// Esc 取消:发 SpeechCancel,清掉界面,之后不再画任何东西。
void cancelEsc() {
    Rig r;
    pushOpenSession(*r.gw, "core-cancel");
    pushSpeechPressOk(*r.gw);
    pushSpeechCancelOk(*r.gw);
    pushCloseSession(*r.gw);

    check(r.voice->pressed(), "press starts voice");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(r.host->preedit == "正在聆听...", "the listening indicator is drawn");
    check(r.voice->cancel(), "cancel is accepted while voice is active");
    check(r.gw->count("SpeechCancel") == 1, "SpeechCancel is called once");
    check(r.host->preedit.empty() && !r.voice->active(), "the indicator is cleared and voice is idle");
    check(r.host->pendingTimers() == 0, "no timer is left behind");
    check(!r.voice->released(), "the later key release is not consumed");
}

// 控制器先于它的事件销毁:事件流的后台线程交回的任务看到控制器已失效,必须丢弃,不能再画界面或上屏。
// 控制器放在静态缓冲区里,只调用析构函数、不释放内存:对象的内存保持完好,保护一旦失效,迟到的结果一定会被上屏,
// 测试就能看出来。(放在堆上释放后,内存被分配器覆写,结果取决于运气。)
void destroyedBeforeEvent() {
    Rig r;
    r.voice.reset(); // 这个场景用自己的控制器
    pushOpenSession(*r.gw, "core-gone");
    pushSpeechPressOk(*r.gw);
    pushCloseSession(*r.gw);

    alignas(pinshuo::VoiceController) static unsigned char storage[sizeof(pinshuo::VoiceController)];
    auto *voice = new (storage) pinshuo::VoiceController(*r.session, *r.host);
    check(voice->pressed(), "press starts voice");
    // 最终结果不看 active_:保护失效时,迟到的文字会被上屏。
    r.gw->pushEvent(evFinal("不该出现的结果"));
    // 等后台线程把任务交到队列里(不执行),然后销毁控制器,再执行。
    std::this_thread::sleep_for(std::chrono::milliseconds(500));
    voice->~VoiceController();
    const int ran = r.host->drain();
    check(ran >= 2, "the status event and the final result were handed to the main thread before the controller was destroyed");
    check(r.host->shown.empty() && r.host->commits.empty(), "the late event is dropped: nothing is drawn or committed");
}

// 会话共享:语音打开的会话,拼音一侧的 GatewaySession 用户看到的是同一个 id;关闭时按需先 PinyinReset。
void sharedSession() {
    Rig r;
    pushOpenSession(*r.gw, "core-shared");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushCloseSession(*r.gw);

    check(!r.session->isOpen(), "no session before the first use");
    check(r.voice->pressed(), "press starts voice");
    check(r.session->isOpen() && r.session->id() == "core-shared", "voice opened the session that pinyin would share");
    check(r.session->ensureOpen() && r.gw->count("OpenSession") == 1, "ensureOpen reuses the open session");
    r.voice->released();
    r.voice->shutdown();
    r.session->close(false);
    check(!r.session->isOpen(), "close forgets the session");
    check(r.gw->count("CloseSession") == 1 && r.gw->count("PinyinReset") == 0, "closing without a composition sends no PinyinReset");
}


// 会话的使用权:拼音和语音各占一份,最后一个放手的才关闭会话,先放手的不能把另一个脚下的会话关掉。
void leaseShared() {
    {
        Rig r;
        pushOpenSession(*r.gw, "core-lease-1");
        pushSpeechPressOk(*r.gw);
        pushCloseSession(*r.gw);
        pinshuo::SessionLease pinyin(*r.session);
        pinyin.acquire();
        pinyin.acquire(); // 幂等
        check(r.session->users() == 1, "acquiring twice counts once");
        check(r.voice->pressed(), "press starts voice");
        check(r.session->users() == 2, "pinyin and voice both hold the session");
        r.voice->shutdown();
        check(r.session->isOpen() && r.gw->count("CloseSession") == 0, "voice letting go keeps the session while pinyin still holds it");
        pinyin.reset();
        check(!r.session->isOpen() && r.gw->count("CloseSession") == 1, "the last user to let go closes the session");
    }
    {
        Rig r;
        pushOpenSession(*r.gw, "core-lease-2");
        pushSpeechPressOk(*r.gw);
        pushCloseSession(*r.gw);
        pinshuo::SessionLease pinyin(*r.session);
        pinyin.acquire();
        check(r.voice->pressed(), "press starts voice (second order)");
        pinyin.reset();
        check(r.session->isOpen() && r.gw->count("CloseSession") == 0, "pinyin letting go keeps the session while voice still holds it");
        r.voice->shutdown();
        check(!r.session->isOpen() && r.gw->count("CloseSession") == 1, "voice, the last user, closes the session");
    }
}

// 语音进行中的标志镜像在会话上,拼音一侧读它。
void voiceActiveMirror() {
    Rig r;
    pushOpenSession(*r.gw, "core-mirror");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushSpeechPressOk(*r.gw);
    pushSpeechCancelOk(*r.gw);
    pushCloseSession(*r.gw);

    check(!r.session->voiceActive(), "idle before the first press");
    check(r.voice->pressed(), "press starts voice");
    check(r.session->voiceActive(), "the session shows voice as active");
    r.voice->released();
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.voice->active(); }), "the segment ends");
    check(!r.session->voiceActive(), "the session shows voice as idle after the segment ends");
    check(r.voice->pressed(), "a second press starts voice again");
    check(r.session->voiceActive(), "active again");
    check(r.voice->cancel() && !r.session->voiceActive(), "cancel clears the flag");
}

// 会话在别处被遗忘并重开(例如拼音一侧遇到 UNKNOWN_SESSION):语音的旧事件流订阅的是不存在的会话,必须作废重开。
void staleStream() {
    Rig r;
    pushOpenSession(*r.gw, "core-A");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushOpenSession(*r.gw, "core-B");
    pushSpeechPressOk(*r.gw);
    pushCloseSession(*r.gw);

    check(r.voice->pressed(), "first press on session A");
    r.voice->released();
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.voice->active(); }), "the first segment ends");
    check(r.gw->count("SessionEvents") == 1, "one event stream so far");

    r.session->forget(); // 别处遗忘了会话
    check(r.voice->pressed(), "press after the session was forgotten opens session B");
    check(r.session->id() == "core-B", "the session is now B");
    check(r.gw->count("SessionEvents") == 2, "the stale stream was replaced by a new one");
    const auto calls = r.gw->calls();
    std::string lastStream;
    for (const auto &c : calls) {
        if (c.method == "SessionEvents") lastStream = c.sessionId;
    }
    check(lastStream == "core-B", "the new stream subscribes to session B");
    // 假 Gateway 的所有事件流共用一个队列:等旧流的服务端处理函数发现取消并退出(它每 20 ms 看一次),再推事件,
    // 否则旧流可能抢走它(这是假 Gateway 的特性,真 Gateway 的事件按会话分开)。
    std::this_thread::sleep_for(std::chrono::milliseconds(300));
    r.gw->pushEvent(evFinal("乙会话的结果"));
    check(r.host->pumpUntil([&] { return !r.host->commits.empty(); }), "an event for session B reaches the controller");
}

// 拼音重画过面板后,语音之前画的短提示不再有效:到时不能把拼音刚画的东西清掉。
void hintInvalidatedByPinyin() {
    Rig r;
    pushOpenSession(*r.gw, "core-hint");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushCloseSession(*r.gw);

    check(r.voice->pressed(), "press starts voice");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    r.voice->released();
    r.gw->pushEvent(evNoSpeech());
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return r.host->preedit == "没听清" && !r.voice->active(); }), "the hint is shown after a held press with no speech");

    r.session->bumpPanelEpoch(); // 拼音重画了面板
    r.host->preedit = "ni";      // 拼音画的组合
    r.host->fireTimers(pinshuo::kHintDuration);
    check(r.host->preedit == "ni", "the stale hint timer does not clear what pinyin drew");
}

struct Scenario {
    const char *name;
    void (*run)();
};

const Scenario kScenarios[] = {
    {"hold-release", holdRelease}, {"tap", tap},           {"composing-blocks", composingBlocks},
    {"press-fails", pressFails},   {"cancel-esc", cancelEsc}, {"destroyed-before-event", destroyedBeforeEvent},
    {"shared-session", sharedSession}, {"lease-shared", leaseShared}, {"voice-active-mirror", voiceActiveMirror},
    {"stale-stream", staleStream},     {"hint-invalidated-by-pinyin", hintInvalidatedByPinyin},
};

} // namespace

int main(int argc, char **argv) {
    if (argc != 2) {
        std::cerr << "usage: voice-core-harness <scenario>\n";
        return 2;
    }
    const std::string name = argv[1];
    for (const auto &s : kScenarios) {
        if (name != s.name) continue;
        pinshuo::test::armWatchdog(kScenarioSeconds);
        s.run();
        pinshuo::test::disarmWatchdog();
        std::cout << (failures == 0 ? "scenario " + name + ": passed" : "scenario " + name + ": " + std::to_string(failures) + " failure(s)")
                  << "\n";
        return failures == 0 ? 0 : 1;
    }
    std::cerr << "unknown scenario: " << name << "\n";
    return 2;
}
