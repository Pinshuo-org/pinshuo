// 语音的壳集成测试:进程内 fcitx5 + 真插件(C++ 壳)+ 真 Rust 核心(里面是核心的 VoiceController)+ 假 Gateway 子进程。
// 语音状态机本身(按下、松开、点按、草稿、没听清、多引擎选择卡……)在 frontends/core 的 Rust 测试里(voice_core.rs 等);
// 这里只测壳和核心接起来之后:热键从按键事件到 SpeechPress/Release、结果回到主线程上屏、热键配置、生命周期。
//
// 用法:voice-shell-harness <场景> <构建目录> [--installed]
#include "harness.h"

namespace {
using namespace pt;

const fcitx::Key kAltR(FcitxKey_Alt_R);

std::vector<Step> holdRelease() {
    return {{0, [](Ctx &c) {
                 check(c.keyRaw(kAltR), "pressing the voice key (Alt_R) is taken by the voice addon");
                 check(c.keyRaw(kAltR), "key repeat while held is taken");
                 check(count(c.gwlog(), "SpeechPress") == 1 && has(c.gwlog(), "OpenSession s1 frontend=fcitx5"), "one SpeechPress on a session opened by frontend fcitx5");
                 check(c.pre().empty(), "nothing is drawn at the instant of the press");
             }},
            {100, [](Ctx &c) { check(c.pre().empty(), "a short press shows nothing yet (the indicator waits 150 ms)"); }},
            {160, [](Ctx &c) {
                 check(!c.pre().empty(), "after the delay the indicator is drawn in the preedit (" + c.pre() + ")");
                 check(has(c.gwlog(), "SessionEvents s1"), "the SessionEvents stream was opened");
             }},
            {150, [](Ctx &c) {
                 check(has(c.pre(), "你"), "the draft from the Gateway reaches the preedit");
                 check(c.keyRaw(kAltR, true), "releasing the voice key is taken");
             }},
            {400, [](Ctx &c) {
                 check(has(c.gwlog(), "SpeechRelease s1"), "SpeechRelease reached the Gateway");
                 check(c.rec.commits == std::vector<std::string>{"你好"}, "the final result was committed once through the application's commit");
                 check(c.pre().empty(), "the preedit is cleared after the commit");
                 check(c.rec.threads.size() == 1 && *c.rec.threads.begin() == c.mainThread, "preedit and commit happened on the fcitx5 main thread, not the stream's thread");
                 check(count(c.gwlog(), "OpenSession") == 1, "the whole dictation used one session");
             }}};
}

std::vector<Step> tap() {
    return {{0, [](Ctx &c) {
                 c.rec.shownPreedits.clear();
                 c.keyRaw(kAltR);
             }},
            {60, [](Ctx &c) { check(c.keyRaw(kAltR, true), "releasing within 150 ms is taken (a tap)"); }},
            {120, [](Ctx &c) { check(c.rec.shownPreedits.empty() && c.pre().empty(), "past the 150 ms mark a tap has not flashed the indicator (the Gateway's draft comes at 200 ms)"); }},
            {500, [](Ctx &c) {
                 check(has(c.gwlog(), "SpeechPress s1") && has(c.gwlog(), "SpeechRelease s1"), "press and release both reached the Gateway");
                 check(c.rec.commits == std::vector<std::string>{"你好"}, "the final result is still committed");
             }}};
}

std::vector<Step> cancelEsc() {
    return {{0, [](Ctx &c) { c.keyRaw(kAltR); }},
            {250, [](Ctx &c) {
                 check(has(c.pre(), "你"), "dictation is in progress with a draft");
                 check(!c.key("Escape", true), "the Esc release is not taken");
                 check(c.key("Escape"), "Esc during dictation is taken by the voice addon");
                 check(has(c.gwlog(), "SpeechCancel s1"), "SpeechCancel reached the Gateway");
                 check(c.pre().empty(), "the indicator is cleared");
             }},
            {300, [](Ctx &c) { check(c.rec.commits.empty(), "nothing was committed"); }},
            {0, [](Ctx &c) { check(!c.key("Escape"), "Esc with no dictation goes to the application"); }}};
}

std::vector<Step> duringComposing() {
    return {{0, [](Ctx &c) {
        c.key("n");
        check(c.pre() == "n", "a pinyin composition is going");
        check(!c.keyRaw(kAltR), "the voice key goes back to the application while pinyin is composing");
        check(count(c.gwlog(), "SpeechPress") == 0, "no SpeechPress was sent");
        check(c.pre() == "n", "the composition is untouched");
        c.key("Escape");
        check(c.keyRaw(kAltR), "after the composition ended the voice key is taken again");
        check(count(c.gwlog(), "OpenSession") == 1, "pinyin and voice share one session on the input context");
    }}};
}

std::vector<Step> pinyinAfterVoice() {
    return {{0, [](Ctx &c) { c.keyRaw(kAltR); }},
            {60, [](Ctx &c) { c.keyRaw(kAltR, true); }},
            {400, [](Ctx &c) {
                 check(c.key("n") && c.pre() == "n", "pinyin works after a dictation");
                 check(count(c.gwlog(), "OpenSession") == 1, "on the same session");
             }}};
}

std::vector<Step> appReset() {
    return {{0, [](Ctx &c) { c.keyRaw(kAltR); }},
            {250, [](Ctx &c) {
                 c.ic->reset();
                 check(has(c.gwlog(), "SpeechCancel s1"), "an application reset cancels the dictation");
                 check(c.pre().empty(), "the indicator is cleared");
             }},
            {300, [](Ctx &c) { check(c.rec.commits.empty(), "nothing was committed"); }}};
}

std::vector<Step> focusOut() {
    return {{0, [](Ctx &c) { c.keyRaw(kAltR); }},
            {100, [](Ctx &c) { c.ic->focusOut(); }},
            {500, [](Ctx &c) {
                 check(c.pre().empty() && c.rec.commits.empty(), "events that arrive after the focus left (the draft, at 200 ms) are not drawn");
                 check(has(c.gwlog(), "CloseSession s1"), "the session is closed when the voice side lets go");
             }}};
}

std::vector<Step> destroyedBeforeEvent() {
    return {{0, [](Ctx &c) { c.keyRaw(kAltR); }},
            {60, [](Ctx &c) { c.ic.reset(); }}, // 输入框销毁;200 ms 的草稿事件还在路上
            {500, [](Ctx &c) {
                 check(c.rec.commits.empty(), "the late event of a destroyed input context is dropped");
                 check(has(c.gwlog(), "CloseSession s1"), "the session was closed when the input context went away");
             }}};
}

std::vector<Step> modifiers() {
    return {{0, [](Ctx &c) {
        check(!c.keyRaw(fcitx::Key(FcitxKey_Alt_R, fcitx::KeyStates(fcitx::KeyState::Ctrl))), "Ctrl+Alt_R is not the voice key");
        check(!c.keyRaw(fcitx::Key(FcitxKey_Alt_R, fcitx::KeyStates(fcitx::KeyState::Shift))), "Shift+Alt_R is not the voice key");
        check(!c.keyRaw(fcitx::Key(FcitxKey_Alt_L)), "Alt_L is not the voice key");
        check(count(c.gwlog(), "SpeechPress") == 0, "none of them started a dictation");
        check(c.keyRaw(fcitx::Key(FcitxKey_Alt_R, fcitx::KeyStates(fcitx::KeyState::Alt))), "Alt_R carrying its own Alt state is the voice key");
    }}};
}

// 热键来自环境变量 PINSHUO_VOICE_KEY(main 里按场景设置)。
std::vector<Step> hotkeyEnv() {
    return {{0, [](Ctx &c) {
        check(!c.keyRaw(kAltR), "with PINSHUO_VOICE_KEY=Pause the default Alt_R no longer starts a dictation");
        check(c.keyRaw(fcitx::Key(FcitxKey_Pause)), "Pause is the voice key now");
        check(count(c.gwlog(), "SpeechPress") == 1, "exactly one SpeechPress");
        check(c.keyRaw(fcitx::Key(FcitxKey_Pause), true), "its release is taken");
    }}};
}

std::vector<Step> hotkeyInvalid() {
    return {{0, [](Ctx &c) { check(c.keyRaw(kAltR), "an unknown key name falls back to Alt_R"); }}};
}

// 设置面板改了 voice-key 文件:隔一秒内生效,不用重启。
std::vector<Step> hotkeyLiveChange() {
    return {{0, [](Ctx &c) {
                 check(c.keyRaw(kAltR) && c.keyRaw(kAltR, true), "Alt_R is the voice key at first");
                 fs::create_directories(fs::path(getenv("XDG_CONFIG_HOME")) / "pinshuo");
                 std::ofstream(fs::path(getenv("XDG_CONFIG_HOME")) / "pinshuo" / "voice-key") << "Pause\n";
             }},
            {500, [](Ctx &c) { check(c.keyRaw(kAltR), "within the check interval the old key still works"); c.keyRaw(kAltR, true); }},
            {1200, [](Ctx &c) {
                 check(!c.keyRaw(kAltR), "after the interval the changed file takes effect: Alt_R is not the voice key");
                 check(c.keyRaw(fcitx::Key(FcitxKey_Pause)), "Pause is");
                 c.keyRaw(fcitx::Key(FcitxKey_Pause), true);
             }}};
}

std::vector<Step> privacy() { // 听写文字(草稿和最终结果)不进日志:检查放在 main 里,这里只负责走一遍完整的听写
    return {{0, [](Ctx &c) { c.keyRaw(kAltR); }},
            {250, [](Ctx &c) { c.keyRaw(kAltR, true); }},
            {400, [](Ctx &c) { check(c.rec.commits == std::vector<std::string>{"你好"}, "the dictation completed"); }}};
}

struct Scenario {
    const char *name;
    std::vector<Step> (*steps)();
    const char *voiceKeyEnv; // nullptr: 不设
};
const std::vector<Scenario> kScenarios = {
    {"hold-release", holdRelease, nullptr},   {"tap", tap, nullptr},
    {"cancel-esc", cancelEsc, nullptr},       {"during-composing", duringComposing, nullptr},
    {"pinyin-after-voice", pinyinAfterVoice, nullptr}, {"app-reset", appReset, nullptr},
    {"focus-out", focusOut, nullptr},         {"destroyed-before-event", destroyedBeforeEvent, nullptr},
    {"modifiers", modifiers, nullptr},        {"hotkey-env", hotkeyEnv, "Pause"},
    {"hotkey-invalid", hotkeyInvalid, "NoSuchKeyName"}, {"hotkey-live-change", hotkeyLiveChange, nullptr},
    {"privacy", privacy, nullptr},
};
} // namespace

int main(int argc, char **argv) {
    if (argc < 3) {
        std::cerr << "usage: voice-shell-harness <scenario> <build-dir> [--installed]\n";
        return 2;
    }
    const Scenario *scenario = nullptr;
    for (const Scenario &s : kScenarios)
        if (std::string(argv[1]) == s.name) scenario = &s;
    if (!scenario) {
        std::cerr << "unknown scenario: " << argv[1] << "\n";
        return 2;
    }
    Sandbox box(argv[2], argc > 3 && std::string(argv[3]) == "--installed");
    Gateway gateway(box.dir);
    if (!gateway.ready()) {
        std::cout << "FAIL the fake Gateway did not start\n";
        return 1;
    }
    setenv("PINSHUO_GATEWAY_ADDR", gateway.target().c_str(), 1);
    if (scenario->voiceKeyEnv) setenv("PINSHUO_VOICE_KEY", scenario->voiceKeyEnv, 1);

    Ctx ctx;
    ctx.gw = &gateway;
    const std::string fcitxLog = runSteps(ctx, box.dir, scenario->steps());
    check(has(fcitxLog, "pinshuo-voice: loaded"), "the voice addon loaded");
    check(!has(fcitxLog, "internal error"), "no panic was caught in the core");
    check(!has(fcitxLog, "not wired"), "the log does not say the voice side is unwired");
    // 日志隐私:听写文字(草稿"你"、最终"你好")和输入框里显示过的任何文字都不进日志。
    check(!has(fcitxLog, "你好") && !has(fcitxLog, "你"), "the log holds no dictated text (neither draft nor final result)");
    if (std::string(scenario->name) == "hotkey-invalid") check(has(fcitxLog, "invalid voice key 'NoSuchKeyName'"), "the invalid key name is warned about in the log");
    if (failures > 0) std::cout << "--- fcitx5 log ---\n" << fcitxLog << "--- gateway log ---\n" << gateway.log() << "--- end ---\n";
    std::cout << "voice " << scenario->name << (failures == 0 ? ": passed" : ": " + std::to_string(failures) + " failure(s)") << "\n";
    return failures == 0 ? 0 : 1;
}
