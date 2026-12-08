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
#include <optional>
#include <new>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include <signal.h>
#include <stdlib.h>
#include <sys/wait.h>
#include <unistd.h>

#include <cerrno>
#include <fstream>

#include <sys/stat.h>

#include "card-view.h"
#include "fake-gateway.h"
#include "fake-helper.h"
#include "gateway-address.h"
#include "gateway-session.h"
#include "pinyin-client.h"
#include "pinyin-controller.h"
#include "candidate-ui.h"
#include "speech-engines.h"
#include "voice-key.h"
#include "ui-client.h"
#include "voice-controller.h"
#include "watchdog.h"

namespace {

namespace pb = pinshuo::client::v1;
using pinshuo::test::FakeGateway;
using pinshuo::test::FakeHelper;
using pinshuo::test::HelperReply;
using pinshuo::test::Call;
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

    explicit Rig(pinshuo::UiClient *ui = nullptr) {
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
        voice = std::make_unique<pinshuo::VoiceController>(*session, *host, ui);
    }
};


// 假界面辅助进程加连着它的 UiClient。临时目录放 socket。要比用它的 Rig 活得久(先声明)。
struct UiRig {
    std::string dir;
    std::string socket;
    std::unique_ptr<FakeHelper> helper;
    std::unique_ptr<pinshuo::UiClient> client;

    // startHelper 为假时只配好客户端(socket 上没人),用来测辅助进程缺席。
    explicit UiRig(bool startHelper = true, bool preview = false, const std::string &helperPath = "",
                   pinshuo::ui::v1::Platform platform = pinshuo::ui::v1::PLATFORM_LINUX_X11) {
        char tmpl[] = "/tmp/pinshuo-ui-XXXXXX";
        if (!mkdtemp(tmpl)) {
            std::cout << "FAIL could not create a temp dir\n";
            std::exit(1);
        }
        dir = tmpl;
        socket = dir + "/ui.sock";
        if (startHelper) {
            helper = FakeHelper::Start(socket);
            if (!helper) {
                std::cout << "FAIL fake helper did not start\n";
                std::exit(1);
            }
        }
        pinshuo::UiConfig config;
        config.socketPath = socket;
        config.helperPath = helperPath; // 空:不拉起,只连已有的
        config.frontendId = "test";
        config.platform = platform;
        config.preview = preview;
        client = std::make_unique<pinshuo::UiClient>(config);
    }
    ~UiRig() {
        client.reset();
        // 拉起的辅助进程(ui-launch)留着一个 pid 文件:收拾掉。
        std::ifstream pidFile(socket + ".pid");
        long pid = 0;
        if (pidFile >> pid && pid > 1) kill(static_cast<pid_t>(pid), SIGTERM);
        unlink((socket + ".pid").c_str());
        helper.reset();
        unlink(socket.c_str());
        rmdir(dir.c_str());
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
pb::SessionEvent evLevel(float level) {
    pb::SessionEvent ev;
    ev.mutable_speech_level()->set_level(level);
    return ev;
}
pb::SessionEvent evNoSpeech() {
    pb::SessionEvent ev;
    ev.mutable_no_speech();
    return ev;
}
void pushChooseOk(FakeGateway &gw) {
    Scripted<pb::SpeechChooseResponse> item;
    item.response.mutable_result();
    gw.speechChoose.push(std::move(item));
}
void pushChooseErr(FakeGateway &gw, pb::ClientErrorCode code) {
    Scripted<pb::SpeechChooseResponse> item;
    item.response.mutable_error()->set_code(code);
    item.response.mutable_error()->set_message("no such choice");
    gw.speechChoose.push(std::move(item));
}

// 多引擎的测试数据。
struct LaneSpec {
    std::string engine;
    pb::LaneState state;
    std::string text;
};
struct ItemSpec {
    std::vector<std::string> engines;
    std::string text;
};
struct RecordSpec {
    std::string engine;
    uint32_t picks;
    uint32_t won;
};
void addRecord(google::protobuf::RepeatedPtrField<pb::EngineRecord> *out, const std::vector<RecordSpec> &record) {
    for (const RecordSpec &r : record) {
        pb::EngineRecord *item = out->Add();
        item->set_engine_id(r.engine);
        item->set_picks(r.picks);
        item->set_won(r.won);
    }
}
pb::SessionEvent evLanes(const std::vector<LaneSpec> &lanes, const std::vector<RecordSpec> &record = {}) {
    pb::SessionEvent ev;
    addRecord(ev.mutable_speech_lanes()->mutable_record(), record);
    for (const LaneSpec &lane : lanes) {
        pb::SpeechLane *out = ev.mutable_speech_lanes()->add_lanes();
        out->set_engine_id(lane.engine);
        out->set_state(lane.state);
        out->set_text(lane.text);
    }
    return ev;
}
pb::SessionEvent evChoice(uint64_t id, const std::vector<ItemSpec> &items, uint32_t highlight, uint32_t countdownMs,
                          uint32_t differences = 0, const std::vector<RecordSpec> &record = {}) {
    pb::SessionEvent ev;
    pb::SpeechChoice *choice = ev.mutable_speech_choice();
    addRecord(choice->mutable_record(), record);
    choice->set_choice_id(id);
    for (const ItemSpec &item : items) {
        pb::SpeechChoiceItem *out = choice->add_items();
        for (const std::string &engine : item.engines) out->add_engine_ids(engine);
        out->set_text(item.text);
    }
    choice->set_highlight(highlight);
    choice->set_auto_index(0);
    choice->set_countdown_ms(countdownMs);
    choice->set_countdown_total_ms(3000);
    choice->set_differences(differences);
    return ev;
}
std::vector<ItemSpec> twoItems() {
    return {ItemSpec{{"doubao"}, "你好"}, ItemSpec{{"xunfei"}, "你号"}};
}
pinshuo::ChoiceKey keyOf(pinshuo::ChoiceKey::Kind kind, int digit = 0) {
    pinshuo::ChoiceKey key;
    key.kind = kind;
    key.digit = digit;
    return key;
}
std::vector<Call> callsNamed(FakeGateway &gw, const std::string &method) {
    std::vector<Call> out;
    for (const Call &call : gw.calls()) {
        if (call.method == method) out.push_back(call);
    }
    return out;
}
// 按下语音键并确认开了会话、事件流;之后 Gateway 推的多引擎事件由测试自己放。
void beginSegment(Rig &r) {
    pushOpenSession(*r.gw, "choice-1");
    pushSpeechPressOk(*r.gw);
    check(r.voice->pressed(), "press starts a segment for the choice tests");
}
// 推一个选择并等它打开。
void startChoice(Rig &r, uint64_t id, const std::vector<ItemSpec> &items, uint32_t highlight, uint32_t differences = 0) {
    r.gw->pushEvent(evChoice(id, items, highlight, 3000, differences));
    r.host->pumpUntil([&] { return r.voice->choiceActive(); });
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


// ---------------------------------------------------------------------------
// 界面辅助进程(独立语音视图,决策 0005、0006)
// ---------------------------------------------------------------------------

bool waitScenes(Rig &r, UiRig &ui, int n) {
    return r.host->pumpUntil([&] { return ui.helper->sceneCount() >= n; });
}

// 按下并等辅助进程连上、画出"正在聆听"、收到 SHOWN。返回时预编辑已收起。
bool startShown(Rig &r, UiRig &ui) {
    pushOpenSession(*r.gw, "ui-1");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushSpeechCancelOk(*r.gw);
    pushCloseSession(*r.gw);
    if (!r.voice->pressed()) return false;
    if (!r.host->pumpUntil([&] { return ui.client->usable(); })) return false;
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    return r.host->pumpUntil([&] { return r.host->preedit.empty() && ui.helper->sceneCount() >= 1; });
}

// 辅助进程确认显示后,语音面板只在辅助进程里:草稿、最终结果都不再占预编辑。
void uiShown() {
    UiRig ui;
    Rig r(ui.client.get());
    check(startShown(r, ui), "the helper connects, gets the listening scene and the preedit is withdrawn after SHOWN");
    check(ui.helper->lastFrontendId() == "test", "the frontend id reaches the helper in FrontendHello");
    check(r.host->shown.size() == 1 && r.host->shown[0] == "正在聆听...", "the preedit showed the indicator only until SHOWN arrived");
    auto scenes = ui.helper->scenes();
    check(scenes[0].hasVoice && scenes[0].phase == pb::SPEECH_PHASE_LISTENING && scenes[0].seq == 1, "scene 1 is the listening voice panel");

    check(r.voice->released(), "release is consumed");
    check(r.host->preedit.empty(), "the recognizing indicator does not touch the preedit while the helper shows the panel");
    check(waitScenes(r, ui, 2) && ui.helper->scenes()[1].phase == pb::SPEECH_PHASE_RECOGNIZING, "scene 2 is the recognizing panel");

    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_RECOGNIZING));
    r.gw->pushEvent(evDraft("你好草稿"));
    check(r.host->pumpUntil([&] { return ui.helper->anyContentIn("你好草稿"); }), "the draft goes to the helper");
    check(r.host->preedit.empty(), "the draft is not drawn into the preedit");
    r.host->preedit = "别的输入法的预编辑"; // 辅助进程在显示时,预编辑归应用和别的输入法
    r.gw->pushEvent(evFinal("你好世界"));
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.host->commits.empty() && !r.voice->active(); }), "the final text is committed");
    check(r.host->pumpUntil([&] {
              const auto all = ui.helper->scenes();
              return !all.empty() && !all.back().hasVoice && !all.back().hasCard;
          }),
          "a scene without any panel (hide) follows the final result");
    {
        // 结束前,辅助进程先拿到"草稿 + 最终文字"(它用两者做校验动画),再收到收起。
        const auto all = ui.helper->scenes();
        check(all.size() >= 2 && all[all.size() - 2].hasVoice && all[all.size() - 2].phase == pb::SPEECH_PHASE_ENDED &&
                  all[all.size() - 2].outcome == pinshuo::ui::v1::VOICE_OUTCOME_FINAL && all[all.size() - 2].draft == "你好草稿" &&
                  all[all.size() - 2].finalText == "你好世界",
              "the helper gets an ENDED/FINAL panel with the last draft and the final text before the hide");
        check(all.back().exit == pinshuo::ui::v1::EXIT_STYLE_LINGER, "the hide after a final result lingers");
    }
    check(r.host->preedit == "别的输入法的预编辑" && r.host->shown.size() == 1,
          "voice never touched the preedit after SHOWN: another input method's preedit survives the whole segment");
    check(!anyWarningContains(*r.host, "你好"), "no recognized text in warnings");
}

// 输入电平:Gateway 推来的电平只更新辅助进程面板的音量条;预编辑里没有音量条,所以不碰它。
// 电平只在按住时有效:松开(识别中)的面板不带电平,下一段从 0 开始。
void uiLevel() {
    UiRig ui;
    Rig r(ui.client.get());
    check(startShown(r, ui), "the panel is shown by the helper");
    check(ui.helper->scenes()[0].level == 0.0f, "the first scene starts at level 0 (no level event yet)");

    r.gw->pushEvent(evLevel(0.4f));
    check(r.host->pumpUntil([&] { return !ui.helper->scenes().empty() && ui.helper->scenes().back().level > 0.39f; }),
          "a level event reaches the helper panel as VoicePanel.level");
    r.gw->pushEvent(evLevel(0.8f));
    check(r.host->pumpUntil([&] { return ui.helper->scenes().back().level > 0.79f; }), "the next level updates the bar again");
    check(r.host->preedit.empty() && r.host->shown.size() == 1, "level updates never touch the preedit while the helper shows the panel");
    // 草稿到来时重画面板,音量条的值保留。
    r.gw->pushEvent(evDraft("带音量的草稿"));
    check(r.host->pumpUntil([&] { return ui.helper->anyContentIn("带音量的草稿"); }), "the draft reaches the helper");
    check(ui.helper->scenes().back().level > 0.79f, "the redraw keeps the current level");

    check(r.voice->released(), "release is consumed");
    check(r.host->pumpUntil([&] { return ui.helper->scenes().back().phase == pb::SPEECH_PHASE_RECOGNIZING; }), "recognizing scene sent");
    check(ui.helper->scenes().back().level == 0.0f, "the recognizing panel carries no level");
    const size_t before = ui.helper->scenes().size();
    r.gw->pushEvent(evLevel(0.6f)); // 松开后迟到的电平:忽略
    r.host->pumpUntil([&] { return false; }, 200);
    check(ui.helper->scenes().size() == before, "a late level event after release sends no scene");
}

// 没有辅助进程(纯预编辑):电平事件被忽略,预编辑不变。
void levelWithoutHelper() {
    Rig r;
    pushOpenSession(*r.gw, "lvl-1");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushSpeechCancelOk(*r.gw);
    pushCloseSession(*r.gw);
    check(r.voice->pressed(), "press starts voice");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(r.host->preedit == "正在聆听...", "the indicator is drawn in the preedit");
    const size_t drawn = r.host->shown.size();
    r.gw->pushEvent(evLevel(0.7f));
    r.host->pumpUntil([&] { return false; }, 200);
    check(r.host->shown.size() == drawn && r.host->preedit == "正在聆听...", "a level event does not redraw the preedit");
}

// 辅助进程回 FAILED:系统界面(预编辑)继续显示,草稿也画在预编辑里。
void uiFailed() {
    UiRig ui;
    ui.helper->reply = HelperReply::Failed;
    Rig r(ui.client.get());
    pushOpenSession(*r.gw, "ui-f");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushSpeechCancelOk(*r.gw);
    pushCloseSession(*r.gw);
    check(r.voice->pressed(), "press starts voice");
    check(r.host->pumpUntil([&] { return ui.client->usable(); }), "the helper connects");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(waitScenes(r, ui, 1), "the scene reaches the helper");
    r.host->pumpUntil([&] { return false; }, 300); // 让 FAILED 回来
    check(r.host->preedit == "正在聆听...", "after FAILED the indicator stays in the preedit");
    r.gw->pushEvent(evDraft("失败时的草稿"));
    check(r.host->pumpUntil([&] { return r.host->preedit == "失败时的草稿"; }), "after FAILED the draft is drawn in the preedit");
}

// 已经显示后,新 Scene 在 200 毫秒内没有结果:预编辑立刻接手,画当前内容。
void uiTimeout() {
    UiRig ui;
    Rig r(ui.client.get());
    check(startShown(r, ui), "the panel is shown by the helper");
    ui.helper->reply = HelperReply::Silent;
    r.gw->pushEvent(evDraft("没人回话的草稿"));
    check(r.host->pumpUntil([&] { return ui.helper->anyContentIn("没人回话的草稿"); }), "the draft scene reaches the silent helper");
    check(r.host->preedit.empty(), "inside the 200 ms the helper's panel is trusted: the preedit stays empty");
    check(r.host->pendingTimers() >= 1, "a result timer is pending");
    r.host->fireTimers(pinshuo::kSceneResultTimeout);
    check(r.host->preedit == "没人回话的草稿", "after the timeout the preedit takes over with the current draft");
}

// 辅助进程崩溃(流断开):预编辑立刻接手。
void uiLinkLost() {
    UiRig ui;
    Rig r(ui.client.get());
    check(startShown(r, ui), "the panel is shown by the helper");
    r.gw->pushEvent(evDraft("崩溃前的草稿"));
    check(r.host->pumpUntil([&] { return ui.helper->anyContentIn("崩溃前的草稿"); }), "the draft reaches the helper");
    ui.helper->dropStream();
    check(r.host->pumpUntil([&] { return r.host->preedit == "崩溃前的草稿"; }), "when the stream drops the preedit takes over at once");
    check(!ui.client->usable(), "the client is no longer usable");
}

// 辅助进程没有覆盖层能力:不依赖它。预编辑照常画,一个 Scene 也不发。
void uiNoOverlay() {
    UiRig ui;
    ui.helper->overlay = false;
    Rig r(ui.client.get());
    pushOpenSession(*r.gw, "ui-n");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushCloseSession(*r.gw);
    check(r.voice->pressed(), "press starts voice");
    check(r.host->pumpUntil([&] { return ui.helper->helloCount() >= 1; }), "the client connects and says hello");
    r.host->pumpUntil([&] { return false; }, 300);
    check(!ui.client->usable(), "a helper that cannot overlay is not used");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(r.host->preedit == "正在聆听...", "the preedit shows the panel as before");
    check(ui.helper->sceneCount() == 0, "no scene is sent to a helper that cannot overlay");
}

// 预览模式:辅助进程不能覆盖也发 Scene(开发用),但系统界面照旧,SHOWN 也不收预编辑。
void uiPreview() {
    UiRig ui(true, true);
    ui.helper->overlay = false;
    Rig r(ui.client.get());
    pushOpenSession(*r.gw, "ui-p");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushCloseSession(*r.gw);
    check(r.voice->pressed(), "press starts voice");
    check(r.host->pumpUntil([&] { return ui.client->usable(); }), "preview mode uses a helper that cannot overlay");
    check(!ui.client->canReplaceSystemUi(), "but it may not replace the system UI");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(waitScenes(r, ui, 1), "the scene is sent");
    r.host->pumpUntil([&] { return false; }, 300);
    check(r.host->preedit == "正在聆听...", "SHOWN from a helper that cannot overlay does not withdraw the preedit");
}

// 版本不同:关流,退回预编辑。
void uiVersionMismatch() {
    UiRig ui;
    ui.helper->version = 2;
    Rig r(ui.client.get());
    pushOpenSession(*r.gw, "ui-v");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushCloseSession(*r.gw);
    check(r.voice->pressed(), "press starts voice");
    check(r.host->pumpUntil([&] { return ui.helper->helloCount() >= 1; }), "the client says hello");
    r.host->pumpUntil([&] { return false; }, 300);
    check(!ui.client->usable(), "a helper with another protocol version is not used");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(r.host->preedit == "正在聆听..." && ui.helper->sceneCount() == 0, "the preedit shows the panel and no scene is sent");
}

// 辅助进程不在:就是没有这一层。
void uiAbsent() {
    UiRig ui(false);
    Rig r(ui.client.get());
    pushOpenSession(*r.gw, "ui-a");
    pushSpeechPressOk(*r.gw);
    pushSpeechReleaseOk(*r.gw);
    pushCloseSession(*r.gw);
    check(r.voice->pressed(), "press starts voice with no helper running");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(r.host->preedit == "正在聆听...", "the preedit shows the panel");
    check(r.voice->released(), "release is consumed");
    check(r.host->preedit == "正在识别...", "the recognizing indicator is in the preedit");
    check(!ui.client->usable(), "the client is not usable");
}

// 面板上的取消(鼠标)等同按 Esc:发 SpeechCancel,语音结束。
void uiCancel() {
    UiRig ui;
    Rig r(ui.client.get());
    check(startShown(r, ui), "the panel is shown by the helper");
    check(ui.helper->pushCancel(), "the helper sends CancelRequested");
    check(r.host->pumpUntil([&] { return r.gw->count("SpeechCancel") == 1; }), "SpeechCancel reaches the gateway");
    check(!r.voice->active(), "voice is no longer active");
    check(waitScenes(r, ui, 2) && !ui.helper->scenes().back().hasVoice, "the panel is hidden");
}

// 短提示("没听清")是 ENDED 面板,outcome=NO_SPEECH;到时收起。
void uiHint() {
    UiRig ui;
    Rig r(ui.client.get());
    check(startShown(r, ui), "the panel is shown by the helper");
    r.voice->released();
    r.gw->pushEvent(evNoSpeech());
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.voice->active() && ui.helper->sceneCount() >= 3; }), "the hint scene is sent");
    const auto last = ui.helper->scenes().back();
    check(last.hasVoice && last.phase == pb::SPEECH_PHASE_ENDED && last.outcome == pinshuo::ui::v1::VOICE_OUTCOME_NO_SPEECH,
          "the hint is an ENDED panel with outcome NO_SPEECH");
    check(r.host->preedit.empty(), "the hint is not drawn in the preedit while the helper shows it");
    r.host->fireTimers(pinshuo::kHintDuration);
    check(waitScenes(r, ui, 4) && !ui.helper->scenes().back().hasVoice, "the hint panel is hidden when the hint time is over");
}

// 两个输入上下文共用一个辅助进程:先失焦那个的收起不能收掉后到那个的面板。
void uiOwnerHide() {
    UiRig ui;
    Rig a(ui.client.get());
    Rig b(ui.client.get());
    check(startShown(a, ui), "context A shows its panel");
    pushOpenSession(*b.gw, "ui-b");
    pushSpeechPressOk(*b.gw);
    pushCloseSession(*b.gw);
    check(b.voice->pressed(), "context B starts voice");
    b.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(b.host->pumpUntil([&] { return ui.helper->sceneCount() >= 2; }), "context B's panel reaches the helper");
    const int before = ui.helper->sceneCount();
    a.voice->shutdown(); // A 失焦
    a.host->pumpUntil([&] { return false; }, 300);
    check(ui.helper->sceneCount() == before, "A losing focus sends no hide while B owns the panel");
    check(ui.helper->scenes().back().hasVoice, "B's panel is still the last scene");
}

// 前端拉起辅助进程:socket 上没人时,按 helperPath 拉起(脱离本进程,不留僵尸),连上后照常使用。
void uiLaunch() {
    char self[4096];
    const ssize_t n = readlink("/proc/self/exe", self, sizeof(self) - 1);
    std::string dir = n > 0 ? std::string(self, static_cast<size_t>(n)) : std::string();
    dir = dir.substr(0, dir.rfind('/'));
    UiRig ui(false, false, dir + "/fake-helper-server");
    check(!ui.client->usable(), "nothing listens before the first use");
    Rig r(ui.client.get());
    pushOpenSession(*r.gw, "ui-l");
    pushSpeechPressOk(*r.gw);
    pushCloseSession(*r.gw);
    check(r.voice->pressed(), "press starts voice and returns at once, without waiting for the helper to start");
    check(r.host->pumpUntil([&] { return ui.client->usable(); }, 8000), "the client launched the helper and connected to it");
    // 辅助进程脱离了本进程:它不是我们的子进程,也没有留下僵尸。
    errno = 0;
    check(waitpid(-1, nullptr, WNOHANG) == -1 && errno == ECHILD, "the launched helper is not a child of this process (no zombie)");
    r.host->fireTimers(pinshuo::kVoiceShowDelay);
    check(r.host->shown.size() == 1, "the indicator is drawn into the preedit first");
    check(r.host->pumpUntil([&] { return r.host->preedit.empty(); }, 3000),
          "the launched helper answers SHOWN and the preedit is withdrawn (the panel is in the helper)");
}

// 真辅助进程(pinshuo-ui,Rust + Qt,另一个容器里跑):socket 由 PINSHUO_TEST_UI_SOCKET 给出。
// 这个场景不在 run-in-container.sh core 的清单里:它需要外面先起好辅助进程,由 ui-interop 目标统一编排。
// 验证两件事:1) C++ 客户端和 Rust 服务端按契约互通(握手、版本、能力、SceneResult 的状态和 seq);
// 2) 真实渲染下每个 Scene 的 SceneResult 在契约的 200 毫秒内到达。耗时只打印数字,不打印内容。
void uiRealHelper() {
    const char *socket = getenv("PINSHUO_TEST_UI_SOCKET");
    if (!socket || !*socket) {
        check(false, "PINSHUO_TEST_UI_SOCKET names the running helper's socket");
        return;
    }
    pinshuo::UiConfig config;
    config.socketPath = socket;
    config.frontendId = "test";
    config.preview = true; // 辅助进程原型报告 overlay=false:只有预览模式才会连它
    pinshuo::UiClient client(config);

    // --- 1. 直接用 UiClient:每个 Scene 的结果和耗时 ---
    struct Got {
        uint64_t seq;
        pinshuo::ui::v1::DisplayState state;
        pinshuo::ui::v1::DisplayFailure failure;
        std::chrono::steady_clock::time_point at;
    };
    std::mutex mu;
    std::condition_variable cv;
    std::vector<Got> got;
    pinshuo::UiHandlers handlers;
    handlers.sceneResult = [&](uint64_t seq, pinshuo::ui::v1::DisplayState state, pinshuo::ui::v1::DisplayFailure failure) {
        std::lock_guard<std::mutex> lock(mu);
        got.push_back({seq, state, failure, std::chrono::steady_clock::now()});
        cv.notify_all();
    };
    const uint64_t sub = client.subscribe(std::move(handlers), [](std::function<void()> fn) { fn(); });
    client.warmUp();
    for (int i = 0; i < 200 && !client.usable(); ++i) std::this_thread::sleep_for(std::chrono::milliseconds{25});
    // 辅助进程跑在有 layer-shell 的合成器里(PINSHUO_TEST_UI_OVERLAY=1)就必须报告能覆盖;否则(offscreen 等)必须报告不能。
    const char *overlayEnv = getenv("PINSHUO_TEST_UI_OVERLAY");
    const bool overlay = overlayEnv && std::string(overlayEnv) == "1";
    check(client.usable(), "the real helper accepts the handshake (version 1, capabilities read)");
    check(client.canReplaceSystemUi() == overlay, overlay ? "the helper in a layer-shell compositor reports overlay=true" : "the helper without an overlay reports overlay=false");

    struct Step {
        const char *what;
        pb::SpeechPhase phase;
        const char *draft;
        pinshuo::ui::v1::VoiceOutcome outcome;
        const char *finalText;
        bool hide;
    };
    const Step steps[] = {
        {"listening", pb::SPEECH_PHASE_LISTENING, "", pinshuo::ui::v1::VOICE_OUTCOME_UNSPECIFIED, "", false},
        {"draft", pb::SPEECH_PHASE_LISTENING, "今天天气怎么样", pinshuo::ui::v1::VOICE_OUTCOME_UNSPECIFIED, "", false},
        {"recognizing", pb::SPEECH_PHASE_RECOGNIZING, "今天天气怎么样", pinshuo::ui::v1::VOICE_OUTCOME_UNSPECIFIED, "", false},
        {"ended", pb::SPEECH_PHASE_ENDED, "", pinshuo::ui::v1::VOICE_OUTCOME_FINAL, "今天天气怎么样", false},
        {"hide", pb::SPEECH_PHASE_ENDED, "", pinshuo::ui::v1::VOICE_OUTCOME_UNSPECIFIED, "", true},
    };
    std::string timings;
    for (const Step &step : steps) {
        const auto sentAt = std::chrono::steady_clock::now();
        uint64_t seq = 0;
        if (step.hide) {
            client.hide(sub, pinshuo::ui::v1::EXIT_STYLE_LINGER);
            std::lock_guard<std::mutex> lock(mu);
            seq = got.empty() ? 0 : got.back().seq + 1; // hide 不返回 seq:下一个就是它
        } else {
            pinshuo::ui::v1::Scene scene;
            pinshuo::ui::v1::VoicePanel *panel = scene.mutable_voice();
            panel->set_phase(step.phase);
            panel->set_draft(step.draft);
            panel->set_outcome(step.outcome);
            panel->set_final_text(step.finalText);
            seq = client.show(sub, std::move(scene));
        }
        check(seq != 0, (std::string("the real helper takes the scene: ") + step.what).c_str());
        std::unique_lock<std::mutex> lock(mu);
        const bool arrived = cv.wait_for(lock, std::chrono::seconds{3}, [&] {
            for (const Got &g : got) if (g.seq == seq) return true;
            return false;
        });
        check(arrived, (std::string("a SceneResult arrives: ") + step.what).c_str());
        if (!arrived) continue;
        for (const Got &g : got) {
            if (g.seq != seq) continue;
            const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(g.at - sentAt).count();
            timings += std::string(step.what) + "=" + std::to_string(ms) + "ms ";
            const pinshuo::ui::v1::DisplayState want = step.hide ? pinshuo::ui::v1::DISPLAY_STATE_HIDDEN : pinshuo::ui::v1::DISPLAY_STATE_SHOWN;
            check(g.state == want, (std::string("the result state is as contracted: ") + step.what).c_str());
            check(g.failure == pinshuo::ui::v1::DISPLAY_FAILURE_UNSPECIFIED, (std::string("no failure reason: ") + step.what).c_str());
            check(ms < pinshuo::kSceneResultTimeout.count(), (std::string("the result is inside the 200 ms deadline: ") + step.what).c_str());
        }
        lock.unlock();
        // 让辅助进程的快照定时器(450 毫秒,在最后一个 Scene 之后)有机会截图:草稿那一步多等一会儿。
        if (std::string(step.what) == "recognizing") std::this_thread::sleep_for(std::chrono::milliseconds{900});
    }
    std::cout << "TIMINGS " << timings << "\n";

    // 候选卡片带位置:真辅助进程要按契约收下 Placement 和带 card 的 Scene,并在期限内回 SHOWN。
    {
        const auto sentAt = std::chrono::steady_clock::now();
        pinshuo::ui::v1::Placement where;
        where.set_caret_known(true);
        where.mutable_caret()->set_x(120);
        where.mutable_caret()->set_y(80);
        where.mutable_caret()->set_width(2);
        where.mutable_caret()->set_height(20);
        pinshuo::ui::v1::Scene scene;
        pinshuo::ui::v1::CandidateCard *card = scene.mutable_card();
        card->set_preedit("jintian");
        card->set_cursor(7);
        card->set_run_text("今天");
        pb::CandidatePage *page = card->mutable_page();
        page->set_page_size(5);
        page->set_page_count(1);
        page->set_total(3);
        for (const char *text : {"今天", "金田", "近天"}) page->add_texts(text);
        const uint64_t seq = client.show(sub, std::move(scene), &where);
        check(seq != 0, "the real helper takes a card scene with a placement");
        std::unique_lock<std::mutex> lock(mu);
        const bool arrived = cv.wait_for(lock, std::chrono::seconds{3}, [&] {
            for (const Got &g : got) if (g.seq == seq) return true;
            return false;
        });
        check(arrived, "a SceneResult arrives for the card");
        for (const Got &g : got) {
            if (g.seq != seq) continue;
            const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(g.at - sentAt).count();
            std::cout << "TIMINGS card=" << ms << "ms\n";
            check(g.state == pinshuo::ui::v1::DISPLAY_STATE_SHOWN, "the card is SHOWN");
            check(ms < pinshuo::kSceneResultTimeout.count(), "the card result is inside the 200 ms deadline");
        }
        lock.unlock();
        std::this_thread::sleep_for(std::chrono::milliseconds{600}); // 快照定时器有机会截图
    }

    // 悬浮工具栏和设置入口:真辅助进程报告这两项能力;Toolbar{active} 和 OpenSettings 不是 Scene,不回 SceneResult,
    // 发出去之后流还活着(之后的 Scene 照常得到结果)。工具栏的渲染由脚本在共享目录里查 toolbar.png。
    {
        check(client.supportsToolbar(), "the real helper reports the toolbar capability");
        check(client.supportsSettingsPanel(), "the real helper reports the settings panel capability");
        client.setToolbarActive(sub, true);
        client.openSettings("voice");
        std::this_thread::sleep_for(std::chrono::milliseconds{1500}); // 淡入、截图
        pinshuo::ui::v1::Scene scene;
        pinshuo::ui::v1::CandidateCard *card = scene.mutable_card();
        card->set_preedit("a");
        card->set_cursor(1);
        pb::CandidatePage *page = card->mutable_page();
        page->set_page_size(5);
        page->set_page_count(1);
        page->set_total(1);
        page->add_texts("啊");
        const uint64_t seq = client.show(sub, std::move(scene));
        check(seq != 0, "the stream is alive after Toolbar and OpenSettings");
        std::unique_lock<std::mutex> lock(mu);
        const bool arrived = cv.wait_for(lock, std::chrono::seconds{3}, [&] {
            for (const Got &g : got) if (g.seq == seq) return true;
            return false;
        });
        check(arrived, "a SceneResult still arrives after Toolbar and OpenSettings");
        lock.unlock();
    }
    client.unsubscribe(sub); // 取消订阅同时撤回这个订阅的工具栏

    // --- 2. 完整流程(控制器、视图、定时器),预览模式:系统界面照旧,但不得有"辅助进程没显示"的退回 ---
    {
        Rig r(&client);
        pushOpenSession(*r.gw, "ui-real");
        pushSpeechPressOk(*r.gw);
        pushSpeechReleaseOk(*r.gw);
        pushCloseSession(*r.gw);
        check(r.voice->pressed(), "press starts voice with the real helper");
        r.host->fireTimers(pinshuo::kVoiceShowDelay);
        if (overlay) {
            // 真的 SHOWN 且能覆盖:预编辑收起,草稿只在辅助进程的面板里,不再画进预编辑。
            check(r.host->pumpUntil([&] { return r.host->preedit.empty(); }), "SHOWN from the real overlay helper withdraws the preedit");
            r.gw->pushEvent(evDraft("真辅助进程的草稿"));
            r.host->pumpUntil([&] { return false; }, 500);
            check(r.host->preedit.empty(), "the draft is not drawn into the preedit while the helper shows the panel");
            bool drawn = false;
            for (const auto &text : r.host->shown) if (text.find("真辅助进程的草稿") != std::string::npos) drawn = true;
            check(!drawn, "the draft never went through the preedit");
        } else {
            r.gw->pushEvent(evDraft("真辅助进程的草稿"));
            check(r.host->pumpUntil([&] { return r.host->preedit == "真辅助进程的草稿"; }), "preview mode: the system preedit stays as it is");
            r.host->pumpUntil([&] { return false; }, 400);
        }
        check(!anyWarningContains(*r.host, "not shown by helper") && !anyWarningContains(*r.host, "no scene result"),
              "the real helper answered every scene (no fall-back warning)");
        check(r.voice->released(), "release is consumed");
        r.gw->pushEvent(evFinal("真辅助进程的最终文字"));
        r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
        check(r.host->pumpUntil([&] { return !r.host->commits.empty() && !r.voice->active(); }), "the final text is committed");
        check(r.host->commits == std::vector<std::string>{"真辅助进程的最终文字"}, "the committed text is the final result");
        r.host->pumpUntil([&] { return false; }, 300);
        check(!anyWarningContains(*r.host, "not shown by helper") && !anyWarningContains(*r.host, "no scene result"),
              "no fall-back warning after the end either");
    }
}


// ---------------------------------------------------------------------------
// 候选卡片(拼音一侧,CardView):条件、累计行、位置、退回系统界面
// ---------------------------------------------------------------------------

// 假的拼音适配层:记下每次 render 的内容;定时器、回到主线程、日志借 FakeHost 的。
class FakePinyinHost final : public pinshuo::PinyinHost {
public:
    explicit FakePinyinHost(FakeHost &base) : base_(base) {}

    std::vector<pinshuo::PinyinView> renders;
    std::vector<std::string> commits;
    std::optional<pinshuo::CaretRect> caret = pinshuo::CaretRect{100, 200, 2, 20};

    void render(const pinshuo::PinyinView &view) override { renders.push_back(view); }
    void commit(const std::string &text) override { commits.push_back(text); }
    std::optional<pinshuo::CaretRect> caretRect() const override { return caret; }
    std::unique_ptr<pinshuo::UiTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) override {
        return base_.startTimer(delay, std::move(fn));
    }
    std::function<void(std::function<void()>)> mainThreadPoster() override { return base_.mainThreadPoster(); }
    void logInfo(const std::string &) override {}
    void logWarn(const std::string &message) override { base_.logWarn(message); }

    bool systemUiDrawn() const { return !renders.empty() && renders.back().composing && renders.back().systemUi; }
    bool withdrawn() const { return !renders.empty() && renders.back().composing && !renders.back().systemUi; }

private:
    FakeHost &base_;
};

struct PRig : Rig {
    std::unique_ptr<FakePinyinHost> phost;
    std::unique_ptr<pinshuo::PinyinController> pinyin;

    explicit PRig(pinshuo::UiClient *ui) : Rig(ui) {
        phost = std::make_unique<FakePinyinHost>(*host);
        pinyin = std::make_unique<pinshuo::PinyinController>(*session, *phost, ui);
    }
};

constexpr uint32_t kKeyEscape = 0xff1b;

void pushKeyComposing(FakeGateway &gw, const std::string &preedit, const std::vector<std::string> &texts) {
    Scripted<pb::PinyinKeyResponse> item;
    auto *result = item.response.mutable_result();
    result->set_code(pb::PINYIN_OUTCOME_COMPOSING);
    result->set_preedit(preedit);
    result->set_cursor(static_cast<uint32_t>(preedit.size()));
    if (!texts.empty()) {
        auto *page = result->mutable_page();
        page->set_snapshot(1);
        page->set_page_count(1);
        page->set_page_size(5);
        page->set_total(static_cast<uint32_t>(texts.size()));
        for (const auto &t : texts) page->add_texts(t);
    }
    gw.pinyinKey.push(std::move(item));
}
void pushKeyCancelled(FakeGateway &gw) {
    Scripted<pb::PinyinKeyResponse> item;
    item.response.mutable_result()->set_code(pb::PINYIN_OUTCOME_CANCELLED);
    gw.pinyinKey.push(std::move(item));
}
void pushSelectCommitted(FakeGateway &gw, const std::string &text) {
    Scripted<pb::PinyinSelectResponse> item;
    auto *result = item.response.mutable_result();
    result->set_code(pb::PINYIN_OUTCOME_COMMITTED);
    result->set_commit_text(text);
    gw.pinyinSelect.push(std::move(item));
}

bool anyPinyinWarning(const FakeHost &host, const std::string &text) { return anyWarningContains(host, text); }

// 先让辅助进程连上(确定性:否则第一个键和连接谁先到不一定),再按一个键,Gateway 回预编辑 "ni" 和三个候选。
// expectShown 为真时返回前已处理 SHOWN。
bool startCard(PRig &r, UiRig &ui, bool expectShown = true) {
    pushOpenSession(*r.gw, "card-1");
    pushCloseSession(*r.gw);
    ui.client->warmUp();
    if (!r.host->pumpUntil([&] { return ui.client->usable(); })) return false;
    pushKeyComposing(*r.gw, "ni", {"你", "尼", "泥"});
    if (!r.pinyin->key('n')) return false;
    if (!expectShown) return true;
    return r.host->pumpUntil([&] { return ui.helper->sceneCount() >= 1 && r.phost->withdrawn(); });
}

// 条件都满足:卡片在辅助进程里,位置先于 Scene 到达,系统候选窗在 SHOWN 之后收起;累计行跨词累计。
void cardShown() {
    UiRig ui;
    PRig r(ui.client.get());
    check(startCard(r, ui), "the helper connects, gets the card and the system candidates are withdrawn after SHOWN");
    check(ui.helper->sceneCount() == 1, "one key produced one scene");
    const auto first = ui.helper->scenes()[0];
    check(first.hasCard && !first.hasVoice, "the scene carries a card and no voice panel");
    check(first.cardPreedit == "ni" && first.cardTexts.size() == 3 && first.cardTexts[0] == "你" && first.cardRun.empty(),
          "the card has the preedit and the candidate page, and no run text yet");
    const auto where = ui.helper->placements();
    check(where.size() == 1 && where[0].known && where[0].x == 100 && where[0].y == 200 && where[0].width == 2 && where[0].height == 20,
          "the caret rectangle is sent as the placement");
    check(where.size() == 1 && where[0].scenesBefore == 0, "the placement arrives before the scene");

    pushSelectCommitted(*r.gw, "你");
    check(r.pinyin->key('1'), "a digit picks the first candidate");
    check(r.phost->commits == std::vector<std::string>{"你"}, "the picked word is committed");
    check(waitScenes(r, ui, 2), "the between-words scene reaches the helper");
    const auto between = ui.helper->scenes()[1];
    check(between.hasCard && between.cardPreedit.empty() && between.cardTexts.empty() && between.cardRun == "你" &&
              between.exit == pinshuo::ui::v1::EXIT_STYLE_LINGER,
          "between two words the card is only the run text, and it lingers");
    check(!r.phost->renders.back().composing, "nothing is composing between the words");

    pushKeyComposing(*r.gw, "h", {"好", "和"});
    check(r.pinyin->key('h'), "the next word starts");
    check(r.phost->withdrawn(), "inside a run the system candidates stay withdrawn at once (no flash between words)");
    check(waitScenes(r, ui, 3) && ui.helper->scenes()[2].cardRun == "你" && ui.helper->scenes()[2].cardPreedit == "h",
          "the next card carries the run text so far");
    pushSelectCommitted(*r.gw, "好");
    check(r.pinyin->key('1'), "the second word is picked");
    check(waitScenes(r, ui, 4) && ui.helper->scenes()[3].cardRun == "你好", "the run text accumulates the committed words");

    // 空闲:累计行在辅助进程里淡出的同时,前端也结束这一轮。
    check(r.host->fireTimers(pinshuo::kRunIdle) >= 1, "the idle timer is armed after a commit");
    check(waitScenes(r, ui, 5) && !ui.helper->scenes()[4].hasCard && ui.helper->scenes()[4].exit == pinshuo::ui::v1::EXIT_STYLE_LINGER,
          "when the run goes idle the card is dismissed with the linger exit");
    pushKeyComposing(*r.gw, "n", {"你"});
    check(r.pinyin->key('n'), "a new word starts after the idle time");
    check(waitScenes(r, ui, 6) && ui.helper->scenes()[5].cardRun.empty(), "a new run starts with an empty run text");

    check(!anyPinyinWarning(*r.host, "你") && !anyPinyinWarning(*r.host, "ni"), "no input content appears in the log");
}

// 多拼音后端的来源信息(决策 0014)经前端原样进卡片 Scene;单后端的结果里没有这些字段,Scene 也没有。
void cardCarriesPinyinSources() {
    UiRig ui;
    PRig r(ui.client.get());
    pushOpenSession(*r.gw, "card-src");
    pushCloseSession(*r.gw);
    ui.client->warmUp();
    check(r.host->pumpUntil([&] { return ui.client->usable(); }), "the helper connects");
    {
        Scripted<pb::PinyinKeyResponse> item;
        auto *result = item.response.mutable_result();
        result->set_code(pb::PINYIN_OUTCOME_COMPOSING);
        result->set_preedit("ni");
        result->set_cursor(2);
        auto *page = result->mutable_page();
        page->set_snapshot(1);
        page->set_page_count(1);
        page->set_page_size(5);
        page->set_total(2);
        page->add_texts("你");
        page->add_texts("霓虹");
        page->add_sources()->add_engine_ids("a");
        page->mutable_sources(0)->add_engine_ids("b");
        page->add_sources()->add_engine_ids("b");
        auto *la = page->add_lanes();
        la->set_engine_id("a");
        la->set_state(pb::PINYIN_LANE_STATE_ACTIVE);
        auto *lb = page->add_lanes();
        lb->set_engine_id("b");
        lb->set_state(pb::PINYIN_LANE_STATE_DROPPED);
        page->set_preferred(pb::PREFERRED_REASON_CONSENSUS);
        r.gw->pinyinKey.push(std::move(item));
    }
    check(r.pinyin->key('n'), "the first key is handled");
    check(r.host->pumpUntil([&] { return ui.helper->sceneCount() >= 1; }), "the scene reaches the helper");
    const auto scene = ui.helper->scenes()[0];
    check(scene.cardSources == std::vector<std::string>{"a,b", "b"}, "each candidate carries the engines that gave it");
    check(scene.cardLanes == std::vector<std::string>{"a", "b!"}, "the lanes carry who took part and who dropped out");
    check(scene.cardPreferred == pb::PREFERRED_REASON_CONSENSUS, "the reason for the first candidate is passed on");

    // 没有来源信息的页:Scene 里也没有。
    pushKeyComposing(*r.gw, "nih", {"你", "尼"});
    check(r.pinyin->key('h'), "the second key is handled");
    check(r.host->pumpUntil([&] { return ui.helper->sceneCount() >= 2; }), "the second scene reaches the helper");
    const auto plain = ui.helper->scenes()[1];
    check(plain.cardSources.empty() && plain.cardLanes.empty() && plain.cardPreferred == 0, "a single-backend page adds nothing to the scene");
}

// 辅助进程不能跟随光标:不发卡片,系统候选窗照旧。
void cardNoFollow() {
    UiRig ui;
    ui.helper->caretFollow = false;
    PRig r(ui.client.get());
    check(startCard(r, ui, false), "keys are consumed");
    r.host->pumpUntil([&] { return false; }, 300);
    check(ui.client->usable() && ui.client->canReplaceSystemUi() && !ui.client->canFollowCaret(), "the helper can overlay but cannot follow the caret");
    check(ui.helper->sceneCount() == 0 && ui.helper->placements().empty(), "no card and no placement is sent");
    check(r.phost->systemUiDrawn(), "the system candidates are drawn");
}

// Wayland:框架给的光标矩形不是全局坐标,不发卡片。
void cardWayland() {
    UiRig ui(true, false, "", pinshuo::ui::v1::PLATFORM_LINUX_WAYLAND);
    PRig r(ui.client.get());
    check(startCard(r, ui, false), "keys are consumed");
    r.host->pumpUntil([&] { return false; }, 300);
    check(ui.client->canFollowCaret(), "the helper itself could follow a caret");
    check(ui.helper->sceneCount() == 0 && ui.helper->placements().empty(), "but on Wayland no card and no placement is sent");
    check(r.phost->systemUiDrawn(), "the system candidates are drawn");
}

// Wayland + 辅助进程能自己定位系统候选窗(KWin):发卡片,不带光标;系统候选窗照常画(合成器要看到它),SHOWN 也不收起。
void cardWaylandLocator() {
    UiRig ui(true, false, "", pinshuo::ui::v1::PLATFORM_LINUX_WAYLAND);
    ui.helper->locatesPopup = true;
    PRig r(ui.client.get());
    check(startCard(r, ui, false), "keys are consumed");
    check(r.host->pumpUntil([&] { return ui.helper->sceneCount() >= 1; }), "the card is sent on Wayland when the helper locates the system popup");
    check(ui.client->locatesSystemPopup(), "the client knows the helper locates the popup");
    const auto first = ui.helper->scenes()[0];
    check(first.hasCard && first.cardPreedit == "ni" && first.cardTexts.size() == 3, "the card carries the preedit and the candidates");
    const auto where = ui.helper->placements();
    check(where.size() == 1 && !where[0].known, "the placement says no caret is known (the framework's rectangle is window-relative)");
    r.host->pumpUntil([&] { return false; }, 300); // SHOWN 已经到了
    check(!r.phost->withdrawn() && r.phost->systemUiDrawn(), "SHOWN does not withdraw the system candidates: the compositor needs them to locate the card");
    r.phost->caret = pinshuo::CaretRect{300, 400, 2, 20};
    r.pinyin->caretMoved();
    r.host->pumpUntil([&] { return false; }, 200);
    check(ui.helper->placements().size() == 1, "caret movements are not forwarded on Wayland");
    check(!anyPinyinWarning(*r.host, "ni"), "no input content appears in the log");
}

// 拿不到光标:不发;光标一旦有了,caretMoved 就把卡片发出去并收起系统窗。
void cardNoCaret() {
    UiRig ui;
    PRig r(ui.client.get());
    r.phost->caret.reset();
    check(startCard(r, ui, false), "keys are consumed");
    r.host->pumpUntil([&] { return false; }, 300);
    check(ui.helper->sceneCount() == 0, "without a caret no card is sent");
    check(r.phost->systemUiDrawn(), "the system candidates are drawn");
    r.phost->caret = pinshuo::CaretRect{10, 20, 1, 16};
    r.pinyin->caretMoved();
    check(r.host->pumpUntil([&] { return ui.helper->sceneCount() >= 1 && r.phost->withdrawn(); }),
          "when the caret becomes known the card is sent and the system candidates are withdrawn");
}

// 光标动了:只发新位置,不重发 Scene。
void cardCaretMoves() {
    UiRig ui;
    PRig r(ui.client.get());
    check(startCard(r, ui), "the card is shown");
    r.phost->caret = pinshuo::CaretRect{300, 400, 2, 20};
    r.pinyin->caretMoved();
    check(r.host->pumpUntil([&] { return ui.helper->placements().size() >= 2; }), "the new caret reaches the helper");
    const auto where = ui.helper->placements();
    check(where.back().x == 300 && where.back().y == 400 && where.back().scenesBefore == 1, "it is a placement on its own, after the one scene");
    check(ui.helper->sceneCount() == 1, "no new scene is sent for a caret move");
    r.pinyin->caretMoved(); // 位置没变:什么也不发
    r.host->pumpUntil([&] { return false; }, 150);
    check(ui.helper->placements().size() == 2, "an unchanged caret sends nothing");
    // 光标丢了:系统候选窗接手,卡片收起。
    r.phost->caret.reset();
    r.pinyin->caretMoved();
    check(r.phost->systemUiDrawn(), "a lost caret gives the system candidates back at once");
    check(r.host->pumpUntil([&] { return ui.helper->sceneCount() >= 2; }) && !ui.helper->scenes().back().hasCard, "and the card is dismissed");
}

// 辅助进程回 FAILED:系统候选窗不收起(或收回),日志只有原因。
void cardFailed() {
    UiRig ui;
    ui.helper->reply = HelperReply::Failed;
    PRig r(ui.client.get());
    check(startCard(r, ui, false), "keys are consumed");
    check(r.host->pumpUntil([&] { return ui.helper->sceneCount() >= 1; }), "the card is sent");
    r.host->pumpUntil([&] { return false; }, 300);
    check(r.phost->systemUiDrawn(), "FAILED leaves the system candidates drawn");
    check(anyPinyinWarning(*r.host, "not shown by helper"), "the fall-back is logged");
    check(!anyPinyinWarning(*r.host, "ni") && !anyPinyinWarning(*r.host, "你"), "the log has no input content");
}

// 辅助进程不回话:先显示过的,200 毫秒后系统候选窗回来。
void cardTimeout() {
    UiRig ui;
    PRig r(ui.client.get());
    check(startCard(r, ui), "the card is shown");
    ui.helper->reply = HelperReply::Silent;
    pushKeyComposing(*r.gw, "nih", {"你好"});
    check(r.pinyin->key('h'), "another key");
    check(r.phost->withdrawn(), "while the answer is pending the system candidates stay withdrawn");
    check(waitScenes(r, ui, 2), "the next card reaches the helper");
    r.host->fireTimers(pinshuo::kSceneResultTimeout);
    check(r.phost->systemUiDrawn(), "without an answer in 200 ms the system candidates come back");
    check(anyPinyinWarning(*r.host, "no scene result in time"), "the timeout is logged");
}

// 流断了:系统候选窗回来。
void cardLinkLost() {
    UiRig ui;
    PRig r(ui.client.get());
    check(startCard(r, ui), "the card is shown");
    ui.helper->dropStream();
    check(r.host->pumpUntil([&] { return r.phost->systemUiDrawn(); }), "when the helper goes away the system candidates come back");
    check(!ui.client->usable(), "the client is no longer usable");
}

// 一轮的结束:失焦、Esc、非字母键。
void cardRunEnds() {
    UiRig ui;
    PRig r(ui.client.get());
    check(startCard(r, ui), "the card is shown");
    pushSelectCommitted(*r.gw, "你");
    check(r.pinyin->key('1') && waitScenes(r, ui, 2) && ui.helper->scenes()[1].cardRun == "你", "a word is picked and the run starts");

    // 非字母键(空格)交还应用,一轮结束。
    check(!r.pinyin->key(' '), "a space with no composition goes back to the application");
    check(waitScenes(r, ui, 3) && !ui.helper->scenes()[2].hasCard && ui.helper->scenes()[2].exit == pinshuo::ui::v1::EXIT_STYLE_IMMEDIATE,
          "it ends the run: the card is dismissed at once");
    pushKeyComposing(*r.gw, "h", {"好"});
    check(r.pinyin->key('h') && waitScenes(r, ui, 4) && ui.helper->scenes()[3].cardRun.empty(), "the next run starts with an empty run text");

    // Esc:组合取消,没有上屏,一轮结束。
    pushKeyCancelled(*r.gw);
    check(r.pinyin->key(kKeyEscape), "Esc cancels the composition");
    check(waitScenes(r, ui, 5) && !ui.helper->scenes()[4].hasCard && ui.helper->scenes()[4].exit == pinshuo::ui::v1::EXIT_STYLE_IMMEDIATE,
          "cancelling dismisses the card at once");

    // 失焦:release 放手会话,卡片收起。
    pushKeyComposing(*r.gw, "n", {"你"});
    check(r.pinyin->key('n') && waitScenes(r, ui, 6), "a new word shows a card");
    Scripted<pb::PinyinResetResponse> reset;
    reset.response.mutable_result();
    r.gw->pinyinReset.push(std::move(reset));
    r.pinyin->release();
    check(waitScenes(r, ui, 7) && !ui.helper->scenes()[6].hasCard && ui.helper->scenes()[6].exit == pinshuo::ui::v1::EXIT_STYLE_IMMEDIATE,
          "losing focus dismisses the card at once");
}

// 辅助进程不在:就是没有这一层。
void cardNoHelper() {
    UiRig ui(false);
    PRig r(ui.client.get());
    pushOpenSession(*r.gw, "card-n");
    pushCloseSession(*r.gw);
    pushKeyComposing(*r.gw, "ni", {"你", "尼"});
    check(r.pinyin->key('n'), "a key is consumed with no helper running");
    check(r.phost->systemUiDrawn() && r.phost->renders.back().page.texts.size() == 2, "the system candidates are drawn as before");
    check(!ui.client->usable(), "the client is not usable");
}


// ---------------------------------------------------------------------------
// 悬浮工具栏和设置入口:Toolbar、OpenSettings(不受 SceneResult 规则约束)
// ---------------------------------------------------------------------------

bool lastToolbar(UiRig &ui, bool active) {
    const auto all = ui.helper->toolbars();
    return !all.empty() && all.back().active == active;
}

// 拼说成为当前输入法:辅助进程收到 active=true;不再是:收到 false。工具栏消息不带 seq,也不影响 Scene 的序号。
void toolbarActive() {
    UiRig ui;
    PRig r(ui.client.get());
    ui.client->warmUp();
    check(r.host->pumpUntil([&] { return ui.client->usable(); }), "the helper connects");
    check(ui.client->supportsToolbar() && ui.client->supportsSettingsPanel(), "the client knows the helper has a toolbar and a settings panel");
    check(ui.helper->toolbars().empty(), "nothing is sent while no input method is active");
    r.pinyin->setEngineActive(true);
    check(r.host->pumpUntil([&] { return lastToolbar(ui, true); }), "activating the engine sends Toolbar active=true");
    r.pinyin->setEngineActive(true);
    r.host->pumpUntil([&] { return false; }, 150);
    check(ui.helper->toolbars().size() == 1, "an unchanged state is not sent again");
    r.pinyin->setEngineActive(false);
    check(r.host->pumpUntil([&] { return lastToolbar(ui, false); }), "deactivating the engine sends Toolbar active=false");
    check(ui.helper->toolbars().size() == 2 && ui.helper->sceneCount() == 0, "two Toolbar messages and no Scene were sent");
    check(ui.helper->toolbars()[0].badge.empty() && ui.helper->toolbars()[0].busyLabel.empty(), "the toolbar has no badge and no busy label");
}

// 激活本身会让辅助进程开始连接(第一次激活时不阻塞),连上后收到当前状态。
void toolbarActivateConnects() {
    UiRig ui;
    PRig r(ui.client.get());
    check(!ui.client->usable(), "the client has not connected yet");
    r.pinyin->setEngineActive(true);
    check(r.host->pumpUntil([&] { return lastToolbar(ui, true); }), "activating warms the client up and the state arrives once it is connected");
    check(ui.helper->toolbars().size() == 1, "the state is sent once");
}

// 每个订阅者各记各的:任一个活动则活动;订阅者销毁(输入上下文销毁)时它的状态撤销。
void toolbarTwoContexts() {
    UiRig ui;
    PRig a(ui.client.get());
    auto b = std::make_unique<PRig>(ui.client.get());
    a.pinyin->setEngineActive(true);
    check(a.host->pumpUntil([&] { return lastToolbar(ui, true); }), "the first context becomes active");
    b->pinyin->setEngineActive(true);
    b->pinyin->setEngineActive(false);
    a.host->pumpUntil([&] { return false; }, 200);
    check(ui.helper->toolbars().size() == 1, "another context coming and going does not change the overall state");
    b->pinyin->setEngineActive(true);
    a.pinyin->setEngineActive(false);
    a.host->pumpUntil([&] { return false; }, 200);
    check(ui.helper->toolbars().size() == 1, "the overall state stays active while any context is active");
    b.reset(); // 输入上下文销毁
    check(a.host->pumpUntil([&] { return lastToolbar(ui, false); }), "when the last active context is destroyed the toolbar goes inactive");
}

// 辅助进程重新连上:补发当前状态(重连有 3 秒的重试间隔)。
void toolbarResentAfterReconnect() {
    UiRig ui;
    PRig r(ui.client.get());
    r.pinyin->setEngineActive(true);
    check(r.host->pumpUntil([&] { return lastToolbar(ui, true); }), "the toolbar is active");
    ui.helper->dropStream();
    check(r.host->pumpUntil([&] { return !ui.client->usable(); }), "the link is lost");
    r.host->pumpUntil([&] { return false; }, 3300); // kRetryDelay
    ui.client->warmUp();
    check(r.host->pumpUntil([&] { return ui.helper->helloCount() >= 2; }, 5000), "the client connects again");
    check(r.host->pumpUntil([&] { return ui.helper->toolbars().size() >= 2 && ui.helper->toolbars().back().active; }),
          "the current state (active) is sent again on the new connection");
    // 重连时什么都没有活动:不必发(辅助进程的工具栏默认收起)。
    r.pinyin->setEngineActive(false);
    check(r.host->pumpUntil([&] { return lastToolbar(ui, false); }), "the toolbar goes inactive");
    const size_t before = ui.helper->toolbars().size();
    ui.helper->dropStream();
    check(r.host->pumpUntil([&] { return !ui.client->usable(); }), "the link is lost again");
    r.host->pumpUntil([&] { return false; }, 3300);
    ui.client->warmUp();
    check(r.host->pumpUntil([&] { return ui.helper->helloCount() >= 3; }, 5000), "the client connects a third time");
    r.host->pumpUntil([&] { return false; }, 200);
    check(ui.helper->toolbars().size() == before, "an inactive state is not sent on a new connection");
}

// 辅助进程没报告 toolbar:不发。设置入口同理。
void toolbarUnsupported() {
    UiRig ui;
    ui.helper->toolbar = false;
    ui.helper->settingsPanel = false;
    PRig r(ui.client.get());
    r.pinyin->setEngineActive(true);
    check(r.host->pumpUntil([&] { return ui.client->usable(); }), "the helper connects");
    check(!ui.client->supportsToolbar() && !ui.client->supportsSettingsPanel(), "the client knows the helper cannot do either");
    r.pinyin->setEngineActive(false);
    r.pinyin->setEngineActive(true);
    r.pinyin->openSettings();
    r.host->pumpUntil([&] { return false; }, 300);
    check(ui.helper->toolbars().empty(), "no Toolbar is sent to a helper without a toolbar");
    check(ui.helper->openedSettings().empty(), "no OpenSettings is sent to a helper without a settings panel");
}

// 辅助进程不在(没装、PINSHUO_UI=off 对应的 ui 为空):什么也不发,也不出错。
void toolbarNoHelper() {
    UiRig ui(false);
    PRig r(ui.client.get());
    r.pinyin->setEngineActive(true);
    r.pinyin->setEngineActive(false);
    r.pinyin->openSettings();
    PRig none(nullptr); // 没有 UiClient
    none.pinyin->setEngineActive(true);
    none.pinyin->openSettings();
    check(!ui.client->usable(), "the client is not usable");
    check(true, "activating, deactivating and opening settings without a helper do nothing");
}

// "设置…":已连上就直接发;页面 id 原样带过去。
void settingsOpen() {
    UiRig ui;
    PRig r(ui.client.get());
    ui.client->warmUp();
    check(r.host->pumpUntil([&] { return ui.client->usable(); }), "the helper connects");
    r.pinyin->openSettings();
    check(r.host->pumpUntil([&] { return ui.helper->openedSettings().size() == 1; }), "the status-area item sends OpenSettings");
    check(ui.helper->openedSettings()[0].empty(), "without a page the helper picks (the last one or the first)");
    Rig v(ui.client.get());
    v.voice->openSettings("voice");
    check(v.host->pumpUntil([&] { return ui.helper->openedSettings().size() == 2; }), "the voice item sends OpenSettings too");
    check(ui.helper->openedSettings()[1] == "voice", "and asks for the voice page");
    check(ui.helper->sceneCount() == 0, "opening the settings is not a Scene");
}

// 还没连上就点"设置…":先拉起(连接),连上后发出,不丢。
void settingsOpenWhileOffline() {
    UiRig ui;
    check(!ui.client->usable(), "the client has not connected");
    ui.client->openSettings("toolbar");
    check(ui.helper != nullptr && [&] {
        for (int i = 0; i < 300; ++i) {
            if (!ui.helper->openedSettings().empty()) return true;
            std::this_thread::sleep_for(std::chrono::milliseconds(10));
        }
        return false;
    }(), "OpenSettings is delivered once the connection is up");
    check(ui.helper->openedSettings().size() == 1 && ui.helper->openedSettings()[0] == "toolbar", "exactly once, with the page");
}

// 连不上:这次的请求丢掉,不会等到很久以后辅助进程起来时突然弹出。
void settingsDroppedWhenUnreachable() {
    UiRig ui(false);
    ui.client->openSettings("voice");
    std::this_thread::sleep_for(std::chrono::milliseconds(800)); // 探测连接失败
    check(!ui.client->usable(), "the helper is unreachable");
    ui.helper = FakeHelper::Start(ui.socket);
    check(ui.helper != nullptr, "the helper starts later");
    std::this_thread::sleep_for(std::chrono::milliseconds(3500)); // 过了重试间隔
    ui.client->warmUp();
    for (int i = 0; i < 300 && ui.helper->helloCount() == 0; ++i) std::this_thread::sleep_for(std::chrono::milliseconds(10));
    std::this_thread::sleep_for(std::chrono::milliseconds(200));
    check(ui.helper->helloCount() == 1, "the client connects to the late helper");
    check(ui.helper->openedSettings().empty(), "the old request was dropped, nothing pops up");
}

struct Scenario {
    const char *name;
    void (*run)();
};

// ---------------------------------------------------------------------------
// 多引擎(决策 0007):通道、选择卡、键盘归语音、鼠标点选、过期的选择。
// ---------------------------------------------------------------------------

// 键值翻译:X11 keysym 到 ChoiceKey。
void choiceKeysyms() {
    auto kindOf = [](uint32_t sym, bool shift = false, bool chord = false) { return pinshuo::choiceKeyFromKeysym(sym, shift, chord); };
    using K = pinshuo::ChoiceKey::Kind;
    check(kindOf(0x31).kind == K::Digit && kindOf(0x31).digit == 1, "keysym 1 is digit 1");
    check(kindOf(0x39).kind == K::Digit && kindOf(0x39).digit == 9, "keysym 9 is digit 9");
    check(kindOf(0xffb3).kind == K::Digit && kindOf(0xffb3).digit == 3, "keypad 3 is digit 3");
    check(kindOf(0xff54).kind == K::Next && kindOf(0xff53).kind == K::Next, "Down and Right move to the next item");
    check(kindOf(0xff52).kind == K::Previous && kindOf(0xff51).kind == K::Previous, "Up and Left move to the previous item");
    check(kindOf(0xff09).kind == K::Next && kindOf(0xff09, true).kind == K::Previous, "Tab next, Shift+Tab previous");
    check(kindOf(0xfe20).kind == K::Previous, "ISO_Left_Tab is previous");
    check(kindOf(0xff0d).kind == K::Confirm && kindOf(0xff8d).kind == K::Confirm, "Return and KP_Enter confirm");
    check(kindOf(0xff1b).kind == K::Cancel, "Escape cancels");
    check(kindOf(0xffe1).kind == K::Modifier && kindOf(0xffe4).kind == K::Modifier && kindOf(0xffeb).kind == K::Modifier,
          "Shift_L, Control_R and Super_L are modifiers");
    check(kindOf(0x61).kind == K::Other && kindOf(0x30).kind == K::Other, "a letter and 0 are other keys");
    check(kindOf(0x32, false, true).kind == K::Other, "Ctrl/Alt/Super with a digit is other, not a pick");
}

// 多引擎、没有助手:通道和选择卡画在预编辑里,格式固定。
void choiceFallbackPreedit() {
    Rig r;
    beginSegment(r);
    r.gw->pushEvent(evLanes({LaneSpec{"doubao", pb::LANE_STATE_RECOGNIZING, "你好"},
                             LaneSpec{"xunfei", pb::LANE_STATE_RECOGNIZING, ""}}));
    check(r.host->pumpUntil([&] { return r.host->preedit == "豆包:你好  讯飞:…"; }),
          "two lanes are drawn in the preedit as one line per engine, a silent lane shows an ellipsis");
    startChoice(r, 5, twoItems(), 0, 1);
    check(r.host->preedit == "[1 豆包:你好]  2 讯飞:你号  (1 处不同)",
          "the choice is drawn in the preedit with the highlighted item in brackets and the difference count");
    check(r.voice->choiceActive(), "the choice is open");
    check(!anyWarningContains(*r.host, "你好"), "no recognized text in warnings");
}

// 数字键选中并确认;确认之后到 SpeechFinal 之前的键只吞掉;SpeechFinal 上屏并结束面板。
void choiceDigit() {
    Rig r;
    beginSegment(r);
    pushChooseOk(*r.gw);
    pushCloseSession(*r.gw);
    startChoice(r, 7, twoItems(), 0);
    check(!r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Modifier)), "a bare modifier is not consumed");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Other)), "an unrelated letter is swallowed");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 9)) && callsNamed(*r.gw, "SpeechChoose").empty(),
          "a digit beyond the items is swallowed without a call");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 2)), "digit 2 is consumed");
    check(r.host->pumpUntil([&] { return callsNamed(*r.gw, "SpeechChoose").size() == 1; }), "one SpeechChoose is sent");
    const auto calls = callsNamed(*r.gw, "SpeechChoose");
    check(calls[0].choiceId == 7 && calls[0].action == pb::CHOOSE_ACTION_CONFIRM && calls[0].index == 1,
          "digit 2 confirms index 1 of choice 7");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 1)) && callsNamed(*r.gw, "SpeechChoose").size() == 1,
          "after the confirm, further keys are swallowed without a second call");
    r.gw->pushEvent(evFinal("你号"));
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.host->commits.empty() && !r.voice->active(); }),
          "SpeechFinal commits the chosen text and ENDED ends the segment");
    check(r.host->commits == std::vector<std::string>{"你号"}, "the committed text is the chosen one");
    check(!r.voice->choiceActive() && r.host->preedit.empty(), "the choice is closed and the preedit is cleared");
    check(!r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 1)), "with no choice open the keys go back to the application");
}

// 下、Tab、上 移动高亮(本地立即变),每次都发 MOVE;Enter 确认高亮项。
void choiceMoveConfirm() {
    Rig r;
    beginSegment(r);
    pushChooseOk(*r.gw);
    pushChooseOk(*r.gw);
    pushChooseOk(*r.gw);
    pushChooseOk(*r.gw);
    startChoice(r, 7, twoItems(), 0);
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Next)), "Down is consumed");
    check(r.host->preedit == "1 豆包:你好  [2 讯飞:你号]", "the highlight moves at once, before the Gateway answers");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Next)), "Tab is consumed");
    check(r.host->preedit == "[1 豆包:你好]  2 讯飞:你号", "the highlight wraps to the first item");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Previous)), "Shift+Tab is consumed");
    check(r.host->preedit == "1 豆包:你好  [2 讯飞:你号]", "the highlight wraps back to the last item");
    const auto moves = callsNamed(*r.gw, "SpeechChoose");
    check(moves.size() == 3 && moves[0].action == pb::CHOOSE_ACTION_MOVE && moves[0].index == 1 && moves[1].index == 0 &&
              moves[2].index == 1 && moves[2].choiceId == 7,
          "each move sends MOVE for the new index with choice 7");
    // Gateway 的回推确认高亮(倒计时已停止):这次不改变画面。
    r.gw->pushEvent(evChoice(7, twoItems(), 1, 0));
    check(r.host->pumpUntil([&] { return r.voice->choiceActive(); }) && r.host->preedit == "1 豆包:你好  [2 讯飞:你号]",
          "the Gateway's echo keeps the highlight");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Confirm)), "Enter is consumed");
    const auto all = callsNamed(*r.gw, "SpeechChoose");
    check(all.size() == 4 && all[3].action == pb::CHOOSE_ACTION_CONFIRM && all[3].index == 1 && all[3].choiceId == 7,
          "Enter confirms the highlighted item (index 1) of choice 7, after the moves");
    check(all[3].seq > all[2].seq, "CONFIRM is sent after the last MOVE");
}

// Esc 取消:SpeechCancel,不上屏;会话随 shutdown 关闭。
void choiceEscCancel() {
    Rig r;
    beginSegment(r);
    pushSpeechCancelOk(*r.gw);
    pushCloseSession(*r.gw);
    startChoice(r, 7, twoItems(), 0);
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Cancel)), "Esc is consumed");
    check(r.gw->count("SpeechCancel") == 1, "Esc sends SpeechCancel once");
    check(r.host->commits.empty(), "nothing is committed after Esc");
    check(!r.voice->choiceActive() && !r.voice->active() && r.host->preedit.empty(), "Esc clears the choice and the panel");
    check(callsNamed(*r.gw, "SpeechChoose").empty(), "Esc sends no SpeechChoose");
    r.voice->shutdown();
    check(r.gw->count("CloseSession") == 1, "the session closes cleanly at shutdown");
}

// 选择卡打开时键盘归语音:非修饰键吞掉、修饰键放行,都不发 RPC。
void choiceSwallowsKeys() {
    Rig r;
    beginSegment(r);
    startChoice(r, 7, twoItems(), 0);
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Other)), "other keys are swallowed while choosing");
    check(!r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Modifier)), "modifiers are handed back to the application");
    check(r.gw->count("SpeechChoose") == 0 && r.gw->count("PinyinKey") == 0, "neither key sends an RPC");
    check(r.voice->choiceActive(), "the choice stays open");
}

// 过期的选择:编号更小的、已确认之后的、段结束之后的回推都忽略。
void choiceStale() {
    Rig r;
    beginSegment(r);
    pushChooseOk(*r.gw);
    startChoice(r, 5, twoItems(), 0);
    r.gw->pushEvent(evChoice(4, {ItemSpec{{"doubao"}, "旧"}, ItemSpec{{"xunfei"}, "旧二"}}, 1, 3000));
    r.gw->pushEvent(evChoice(5, twoItems(), 1, 0)); // 标记:之前那条已处理
    check(r.host->pumpUntil([&] { return r.host->preedit == "1 豆包:你好  [2 讯飞:你号]"; }),
          "an older choice is ignored and the current one is kept");
    check(r.host->preedit.find("旧") == std::string::npos, "the older choice never reaches the preedit");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 1)), "digit 1 confirms");
    check(r.host->pumpUntil([&] { return callsNamed(*r.gw, "SpeechChoose").size() == 1; }), "one CONFIRM is sent");
    // 已确认、等 SpeechFinal 的时候,同一个选择的回推不能再打开它。
    r.gw->pushEvent(evChoice(5, twoItems(), 0, 3000));
    check(r.host->pumpUntil([&] { return callsNamed(*r.gw, "SpeechChoose").size() == 1 && r.voice->choiceActive(); }),
          "a repeat of the confirmed choice is ignored");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 2)) && callsNamed(*r.gw, "SpeechChoose").size() == 1,
          "a key after the confirm is still swallowed without a call");
    r.gw->pushEvent(evFinal("你号"));
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    r.host->pumpUntil([&] { return !r.voice->active(); });
    // 段结束之后迟到的选择:忽略。用一个语音错误做标记(它在段外会显示提示)。
    r.gw->pushEvent(evChoice(6, twoItems(), 0, 3000));
    pb::SessionEvent marker;
    marker.mutable_speech_error()->set_code(pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    r.gw->pushEvent(marker);
    check(r.host->pumpUntil([&] { return r.host->preedit == "语音不可用"; }), "the marker error is handled after the late choice");
    check(!r.voice->choiceActive(), "a choice that arrives after the segment ended is ignored");
    check(r.host->commits == std::vector<std::string>{"你号"}, "only the one final result is committed");
}

// 确认时 Gateway 说没有这次选择(UNKNOWN_SESSION):面板收起,段结束,不留选择。
void choiceSessionGone() {
    Rig r;
    beginSegment(r);
    pushChooseErr(*r.gw, pb::CLIENT_ERROR_CODE_UNKNOWN_SESSION);
    startChoice(r, 7, twoItems(), 0);
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 1)), "digit 1 is consumed even when the Gateway refuses");
    check(r.gw->count("SpeechChoose") == 1, "one CONFIRM was attempted");
    check(!r.voice->choiceActive() && !r.voice->active(), "the choice and the segment end cleanly");
    check(r.host->preedit.empty() && r.host->commits.empty(), "the panel is cleared and nothing is committed");
    check(!r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 1)), "after that the keys belong to the application");
}

// 语音键还按着时选择出现:抬起不再送到语音(键盘归选择卡),之后的新一段要能正常开始。
void choiceWhileHeld() {
    Rig r;
    pushOpenSession(*r.gw, "choice-held");
    pushSpeechPressOk(*r.gw);
    pushSpeechPressOk(*r.gw);
    pushChooseOk(*r.gw);
    pushCloseSession(*r.gw);
    check(r.voice->pressed(), "press starts a segment");
    startChoice(r, 7, twoItems(), 0);
    check(!r.voice->released() && r.gw->count("SpeechRelease") == 0,
          "the release of the held key after the choice opened is not a SpeechRelease");
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Digit, 1)), "digit 1 confirms the choice");
    r.gw->pushEvent(evFinal("你好世界"));
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.host->commits.empty() && !r.voice->active(); }), "the segment ends");
    check(r.voice->pressed() && r.gw->count("SpeechPress") == 2, "the next press starts a new segment (not taken for auto-repeat)");
}

// 通道快照:单独的一条不算多引擎(不画通道)。
void choiceLanesOneEngine() {
    Rig r;
    beginSegment(r);
    r.gw->pushEvent(evLanes({LaneSpec{"doubao", pb::LANE_STATE_RECOGNIZING, "你好"}}));
    r.gw->pushEvent(evDraft("草稿"));
    check(r.host->pumpUntil([&] { return r.host->preedit == "草稿"; }),
          "a single lane does not replace the single-engine preedit");
}

// 界面辅助进程:通道进 Scene.voice.lanes;选择卡进 Scene.voice.choice;移动高亮后倒计时为 0。
void choiceUiScene() {
    UiRig ui;
    Rig r(ui.client.get());
    beginSegment(r);
    pushChooseOk(*r.gw);
    r.gw->pushEvent(evLanes({LaneSpec{"doubao", pb::LANE_STATE_RECOGNIZING, "你好"},
                             LaneSpec{"xunfei", pb::LANE_STATE_RECOGNIZING, "你号"}}));
    check(r.host->pumpUntil([&] {
              const auto all = ui.helper->scenes();
              return !all.empty() && all.back().lanes.size() == 2;
          }),
          "the lanes reach Scene.voice.lanes");
    {
        const auto last = ui.helper->scenes().back();
        check(last.lanes[0].engineId == "doubao" && last.lanes[0].text == "你好" && last.lanes[0].state == pb::LANE_STATE_RECOGNIZING,
              "lane 1 carries engine, state and text");
        check(last.lanes[1].engineId == "xunfei" && last.lanes[1].text == "你号", "lane 2 carries engine and text");
    }
    startChoice(r, 7, twoItems(), 0, 1);
    check(r.host->pumpUntil([&] {
              const auto all = ui.helper->scenes();
              return !all.empty() && all.back().hasChoice;
          }),
          "the choice reaches Scene.voice.choice");
    {
        const auto last = ui.helper->scenes().back();
        check(last.lanes.empty(), "the choice replaces the lanes view");
        check(last.choice.engineIds == std::vector<std::string>{"doubao", "xunfei"} && last.choice.texts == std::vector<std::string>{"你好", "你号"},
              "the choice items carry their engines and texts");
        check(last.choice.highlight == 0 && last.choice.countdownMs == 3000 && last.choice.countdownTotalMs == 3000 &&
                  last.choice.differences == 1,
              "highlight, countdown and differences are carried");
        check(last.phase == pb::SPEECH_PHASE_RECOGNIZING, "the panel stays in the recognizing phase while choosing");
    }
    check(r.voice->handleChoiceKey(keyOf(pinshuo::ChoiceKey::Kind::Next)), "Down moves the highlight");
    check(r.host->pumpUntil([&] {
              const auto all = ui.helper->scenes();
              return !all.empty() && all.back().hasChoice && all.back().choice.highlight == 1 && all.back().choice.countdownMs == 0;
          }),
          "after MOVE the scene shows the highlight on item 2 and no countdown");
    check(r.host->preedit.empty(), "the preedit stays empty while the helper shows the choice");
    check(!anyWarningContains(*r.host, "你好"), "no recognized text in warnings");
}

// 选中率条的数据:SpeechLanes.record 进通道 Scene 的 voice.record;选择卡没带 record 时沿用通道带来的,带了就用新的;
// 没有历史时(空)Scene 里也是空的。
void choiceRecord() {
    UiRig ui;
    Rig r(ui.client.get());
    beginSegment(r);
    auto recordOf = [&](const char *engine) {
        const auto all = ui.helper->scenes();
        std::pair<uint32_t, uint32_t> out{999, 999};
        if (all.empty()) return out;
        for (const auto &rec : all.back().record) {
            if (rec.engineId == engine) out = {rec.picks, rec.won};
        }
        return out;
    };
    // 没有历史:通道 Scene 不带 record。
    r.gw->pushEvent(evLanes({LaneSpec{"doubao", pb::LANE_STATE_LISTENING, "你"}, LaneSpec{"xunfei", pb::LANE_STATE_LISTENING, "你"}}));
    check(r.host->pumpUntil([&] { return !ui.helper->scenes().empty() && ui.helper->scenes().back().lanes.size() == 2; }),
          "the lanes scene is shown");
    check(ui.helper->scenes().back().record.empty(), "no history: the lanes scene carries no record");
    // 有历史:每个引擎一项,顺序与通道快照带来的一致。
    r.gw->pushEvent(evLanes({LaneSpec{"doubao", pb::LANE_STATE_RECOGNIZING, "你好"}, LaneSpec{"xunfei", pb::LANE_STATE_RECOGNIZING, "你号"}},
                            {RecordSpec{"doubao", 5, 3}, RecordSpec{"xunfei", 5, 2}}));
    check(r.host->pumpUntil([&] { return ui.helper->scenes().back().record.size() == 2; }), "the lanes record reaches Scene.voice.record");
    check(recordOf("doubao") == std::make_pair(5u, 3u) && recordOf("xunfei") == std::make_pair(5u, 2u), "picks and won are carried per engine");
    check(ui.helper->scenes().back().record[0].engineId == "doubao", "the record keeps the engines' order");
    // 选择卡没带 record:沿用通道的(选择卡出现时界面还要画这一条)。
    r.gw->pushEvent(evChoice(7, twoItems(), 0, 3000, 1));
    check(r.host->pumpUntil([&] { return ui.helper->scenes().back().hasChoice; }), "the choice scene is shown");
    check(recordOf("doubao") == std::make_pair(5u, 3u), "a choice without a record keeps the last known one");
    // 选择卡带了新的 record:用新的(Gateway 回推时的更新)。
    r.gw->pushEvent(evChoice(7, twoItems(), 1, 0, 1, {RecordSpec{"doubao", 6, 3}, RecordSpec{"xunfei", 6, 3}}));
    check(r.host->pumpUntil([&] { return ui.helper->scenes().back().hasChoice && ui.helper->scenes().back().choice.highlight == 1; }),
          "the echo scene is shown");
    check(recordOf("xunfei") == std::make_pair(6u, 3u), "a record on the choice replaces the older one");
    check(!anyWarningContains(*r.host, "你好"), "no recognized text in warnings");
}

// 鼠标:辅助进程报告点了选择卡的第 2 项 -> CONFIRM。过期的 scene_seq 忽略。
void choiceMouse() {
    UiRig ui;
    Rig r(ui.client.get());
    beginSegment(r);
    pushChooseOk(*r.gw);
    pushChooseOk(*r.gw);
    startChoice(r, 7, twoItems(), 0);
    uint64_t choiceSeq = 0;
    check(r.host->pumpUntil([&] {
              for (const auto &s : ui.helper->scenes()) {
                  if (s.hasChoice) choiceSeq = s.seq;
              }
              return choiceSeq != 0;
          }),
          "the helper gets the choice scene");
    check(ui.helper->pushChoicePicked(choiceSeq + 100, 0), "a click for a scene that never carried a choice is sent");
    check(ui.helper->pushChoicePicked(choiceSeq, 1), "a click on the choice scene is sent");
    check(r.host->pumpUntil([&] { return callsNamed(*r.gw, "SpeechChoose").size() == 1; }), "the click sends one SpeechChoose");
    const auto calls = callsNamed(*r.gw, "SpeechChoose");
    check(calls[0].choiceId == 7 && calls[0].action == pb::CHOOSE_ACTION_CONFIRM && calls[0].index == 1,
          "the click confirms index 1 of choice 7 (the click for an unknown scene was ignored)");
    r.gw->pushEvent(evFinal("你号"));
    r.gw->pushEvent(evPhase(pb::SPEECH_PHASE_ENDED));
    check(r.host->pumpUntil([&] { return !r.host->commits.empty() && !r.voice->active(); }), "the final result ends the segment");
    check(r.host->commits == std::vector<std::string>{"你号"}, "the clicked text is committed");
}

// 引擎偏好(决策 0007 的引擎切换):每次按下重读,来源是环境变量 PINSHUO_SPEECH_ENGINES 或配置文件。
// 每个场景一个进程,自己建一个临时配置目录,XDG_CONFIG_HOME 指向它。
std::string gConfigHome;

// 建一个临时 XDG_CONFIG_HOME,清掉环境变量,返回 pinshuo 目录。
std::string useConfigHome() {
    char tmpl[] = "/tmp/pinshuo-engines-XXXXXX";
    if (mkdtemp(tmpl) == nullptr) {
        std::cout << "FAIL cannot create a temporary config directory\n";
        std::exit(1);
    }
    gConfigHome = tmpl;
    setenv("XDG_CONFIG_HOME", gConfigHome.c_str(), 1);
    unsetenv("PINSHUO_SPEECH_ENGINES");
    const std::string dir = gConfigHome + "/pinshuo";
    mkdir(dir.c_str(), 0700);
    return dir;
}

void writePreference(const std::string &dir, const std::string &text) {
    std::ofstream out(dir + "/speech-engines", std::ios::trunc);
    out << text;
}

void removePreference(const std::string &dir) {
    std::remove((dir + "/speech-engines").c_str());
}

// 第 index 次 SpeechPress 带来的引擎偏好。
std::vector<std::string> enginesOfPress(FakeGateway &gw, size_t index) {
    const auto presses = callsNamed(gw, "SpeechPress");
    if (index >= presses.size()) return {"<missing press>"};
    return presses[index].speechEngines;
}

// 按下失败也会送出 SpeechPress,所以用失败的按下来观察每次带的偏好;松开后再按才是新的一次按下。
void pressAndRelease(Rig &r) {
    r.voice->pressed();
    r.voice->released();
}

// 文件:每次按下重读,改了下一次就生效;没有文件时不带偏好。
void speechEnginesFile() {
    Rig r;
    const std::string dir = useConfigHome();
    writePreference(dir, "doubao,sensevoice\n");
    pushOpenSession(*r.gw, "core-engines-file");
    pushSpeechPressErr(*r.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushSpeechPressErr(*r.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushSpeechPressErr(*r.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushCloseSession(*r.gw);

    pressAndRelease(r);
    check(enginesOfPress(*r.gw, 0) == std::vector<std::string>({"doubao", "sensevoice"}), "the press carries the engines from the file");
    writePreference(dir, "xunfei + azure");
    pressAndRelease(r);
    check(enginesOfPress(*r.gw, 1) == std::vector<std::string>({"xunfei", "azure"}), "the next press re-reads the file");
    removePreference(dir);
    pressAndRelease(r);
    check(enginesOfPress(*r.gw, 2).empty(), "without a file the press carries no preference");
    removePreference(dir);
}

// 环境变量非空时优先于文件;环境变量只有分隔符时当作没有,回到文件。
void speechEnginesEnv() {
    Rig r;
    const std::string dir = useConfigHome();
    writePreference(dir, "doubao");
    pushOpenSession(*r.gw, "core-engines-env");
    pushSpeechPressErr(*r.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushSpeechPressErr(*r.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushSpeechPressErr(*r.gw, pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE);
    pushCloseSession(*r.gw);

    setenv("PINSHUO_SPEECH_ENGINES", "sensevoice, azure", 1);
    pressAndRelease(r);
    check(enginesOfPress(*r.gw, 0) == std::vector<std::string>({"sensevoice", "azure"}), "the environment variable overrides the file");
    setenv("PINSHUO_SPEECH_ENGINES", " , ", 1);
    pressAndRelease(r);
    check(enginesOfPress(*r.gw, 1) == std::vector<std::string>({"doubao"}), "an environment variable with no ids falls back to the file");
    unsetenv("PINSHUO_SPEECH_ENGINES");
    removePreference(dir);
}

// 解析:逗号、加号、空白分隔,去两端空白,丢空项,按首次出现去重;不认识的 id 原样保留。
void speechEnginesParse() {
    check(pinshuo::parseSpeechEngines("doubao, sensevoice+doubao\txunfei\n,, +") ==
              std::vector<std::string>({"doubao", "sensevoice", "xunfei"}),
          "ids are split, trimmed and de-duplicated in order");
    check(pinshuo::parseSpeechEngines("local, doubao+sensevoice") == std::vector<std::string>({"sensevoice", "doubao"}),
          "the old name local reads as sensevoice and de-duplicates with the new name");
    check(pinshuo::parseSpeechEngines("  ").empty(), "blank text has no ids");
    check(pinshuo::parseSpeechEngines("my-custom_backend") == std::vector<std::string>({"my-custom_backend"}),
          "an unknown id is kept as written");
}

// "按住说话"的键名:环境变量非空时只看它(哪怕无效,由前端回退),否则读配置文件 voice-key 的第一个词,都没有是空串。
void voiceKeyName() {
    const std::string dir = useConfigHome();
    unsetenv("PINSHUO_VOICE_KEY");
    bool fromEnv = true;
    check(pinshuo::readVoiceKeyName(&fromEnv).empty() && !fromEnv, "without env or file there is no key name");
    {
        std::ofstream out(dir + "/voice-key", std::ios::trunc);
        out << "  Pause  extra\n";
    }
    check(pinshuo::readVoiceKeyName(&fromEnv) == "Pause" && !fromEnv, "the file gives the first word");
    setenv("PINSHUO_VOICE_KEY", "Shift_R", 1);
    check(pinshuo::readVoiceKeyName(&fromEnv) == "Shift_R" && fromEnv, "the environment variable overrides the file");
    setenv("PINSHUO_VOICE_KEY", "   ", 1);
    check(pinshuo::readVoiceKeyName(&fromEnv) == "Pause" && !fromEnv, "a blank environment variable falls back to the file");
    unsetenv("PINSHUO_VOICE_KEY");
    std::remove((dir + "/voice-key").c_str());
    // 长期运行时的变化:隔一个间隔才重读,名字变了才报告。
    {
        pinshuo::VoiceKeyWatcher w;
        std::string name = "x";
        const auto t0 = pinshuo::VoiceKeyWatcher::Clock::now();
        check(w.changed(&name, t0) && name.empty(), "the first call reports the starting name");
        std::ofstream(dir + "/voice-key", std::ios::trunc) << "Pause\n";
        check(!w.changed(&name, t0 + std::chrono::milliseconds(200)), "no re-read inside the interval");
        check(w.changed(&name, t0 + std::chrono::milliseconds(1100)) && name == "Pause", "a change shows up after the interval");
        check(!w.changed(&name, t0 + std::chrono::milliseconds(2300)), "an unchanged name is not reported again");
        std::remove((dir + "/voice-key").c_str());
        check(w.changed(&name, t0 + std::chrono::milliseconds(3500)) && name.empty(), "removing the file is a change back to the default");
    }
    check(pinshuo::parseVoiceKeyName("\t Alt_R \n").compare("Alt_R") == 0, "the name is trimmed");
    check(pinshuo::parseVoiceKeyName(" \n").empty(), "blank text has no name");
}

// 设置"候选窗样式"(配置文件 candidate-ui):system 时不发卡片,系统候选窗照常画;默认(没有文件)和 custom 用卡片。
void cardSystemSetting() {
    const std::string dir = useConfigHome();
    {
        std::ofstream out(dir + "/candidate-ui", std::ios::trunc);
        out << "system\n";
    }
    {
        UiRig ui;
        PRig r(ui.client.get());
        check(startCard(r, ui, false), "keys are consumed");
        r.host->pumpUntil([&] { return false; }, 300);
        check(ui.client->usable() && ui.client->canFollowCaret(), "the helper could show a card");
        check(ui.helper->sceneCount() == 0 && ui.helper->placements().empty(), "but with the system setting no card and no placement is sent");
        check(r.phost->systemUiDrawn(), "the system candidates are drawn");
    }
    {
        std::ofstream out(dir + "/candidate-ui", std::ios::trunc);
        out << "custom\n";
    }
    {
        UiRig ui;
        PRig r(ui.client.get());
        check(startCard(r, ui), "the custom setting shows the card and withdraws the system candidates");
    }
    std::remove((dir + "/candidate-ui").c_str());
    {
        UiRig ui;
        PRig r(ui.client.get());
        check(startCard(r, ui), "with no setting file the card is the default");
    }
    check(pinshuo::candidateUiIsSystem("system\n") && pinshuo::candidateUiIsSystem("  system extra") && !pinshuo::candidateUiIsSystem("") &&
              !pinshuo::candidateUiIsSystem("System") && !pinshuo::candidateUiIsSystem("custom") && !pinshuo::candidateUiIsSystem("garbage"),
          "only the word system selects the system candidates; anything else is the default");
}

const Scenario kScenarios[] = {
    {"hold-release", holdRelease}, {"tap", tap},           {"composing-blocks", composingBlocks},
    {"press-fails", pressFails},   {"cancel-esc", cancelEsc}, {"destroyed-before-event", destroyedBeforeEvent},
    {"shared-session", sharedSession}, {"lease-shared", leaseShared}, {"voice-active-mirror", voiceActiveMirror},
    {"stale-stream", staleStream},     {"hint-invalidated-by-pinyin", hintInvalidatedByPinyin},
    {"ui-shown", uiShown}, {"ui-level", uiLevel}, {"level-no-helper", levelWithoutHelper},             {"ui-failed", uiFailed},   {"ui-timeout", uiTimeout},     {"ui-link-lost", uiLinkLost},
    {"ui-no-overlay", uiNoOverlay},    {"ui-preview", uiPreview}, {"ui-version-mismatch", uiVersionMismatch},
    {"ui-absent", uiAbsent},           {"ui-cancel", uiCancel},   {"ui-hint", uiHint},           {"ui-owner-hide", uiOwnerHide},
    {"ui-launch", uiLaunch},
    {"card-shown", cardShown}, {"card-pinyin-sources", cardCarriesPinyinSources},         {"card-no-follow", cardNoFollow}, {"card-wayland", cardWayland}, {"card-wayland-locator", cardWaylandLocator}, {"card-no-caret", cardNoCaret},
    {"card-caret-moves", cardCaretMoves}, {"card-failed", cardFailed},   {"card-timeout", cardTimeout}, {"card-link-lost", cardLinkLost},
    {"card-run-ends", cardRunEnds},    {"card-no-helper", cardNoHelper},
    {"toolbar-active", toolbarActive}, {"toolbar-activate-connects", toolbarActivateConnects}, {"toolbar-two-contexts", toolbarTwoContexts},
    {"toolbar-resent", toolbarResentAfterReconnect}, {"toolbar-unsupported", toolbarUnsupported}, {"toolbar-no-helper", toolbarNoHelper},
    {"settings-open", settingsOpen}, {"settings-offline", settingsOpenWhileOffline}, {"settings-dropped", settingsDroppedWhenUnreachable},
    {"choice-keysyms", choiceKeysyms}, {"choice-fallback", choiceFallbackPreedit}, {"choice-digit", choiceDigit},
    {"choice-move-confirm", choiceMoveConfirm}, {"choice-esc", choiceEscCancel}, {"choice-swallow", choiceSwallowsKeys},
    {"choice-stale", choiceStale}, {"choice-session-gone", choiceSessionGone}, {"lanes-one-engine", choiceLanesOneEngine},
    {"choice-ui-scene", choiceUiScene}, {"choice-record", choiceRecord}, {"choice-mouse", choiceMouse}, {"choice-while-held", choiceWhileHeld},
    {"speech-engines-file", speechEnginesFile}, {"speech-engines-env", speechEnginesEnv}, {"speech-engines-parse", speechEnginesParse},
    {"voice-key-name", voiceKeyName}, {"card-system-setting", cardSystemSetting},
    {"ui-real-helper", uiRealHelper}, // 需要外部辅助进程,不在 core 清单里;见 ui-interop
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
