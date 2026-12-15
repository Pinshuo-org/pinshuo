// 拼音输入的壳集成测试:进程内 fcitx5 + 真的插件(C++ 壳)+ 真的 Rust 核心 + 假 Gateway 子进程(Rust 可执行文件)。
// 拼音状态机本身(按键分流、选词、超时、组合丢失……)在核心的 Rust 测试里(frontends/core/tests/pinyin_scenarios.rs 等);
// 这里只测"壳把 fcitx5 的东西翻对了":按键有没有进核心、预编辑和候选窗有没有画到输入框、上屏、生命周期事件、回主线程。
//
// 用法:pinyin-harness <场景> <构建目录> [--installed]   每个场景一个进程。场景表见 kScenarios,run-in-container.sh 逐个运行。
#include "harness.h"

namespace {
using namespace pt;

enum class Mode { Fake, NoServer };

std::vector<std::string> page1() { return {"你", "泥", "尼", "拟", "逆"}; }

// ---- 输入和显示 ----
std::vector<Step> composing() {
    return {{0, [](Ctx &c) {
        check(c.key("n"), "letter n is taken by the input method");
        check(c.pre() == "n" && c.cands() == page1(), "the fcitx5 panel shows the Gateway's preedit and its first page of candidates");
        check(c.highlight() == 0, "the candidate cursor is on the highlighted row");
        c.key("i");
        check(c.pre() == "ni", "the preedit follows the Gateway: ni");
        check(c.key("1"), "digit 1 is taken while composing");
        check(c.rec.commits == std::vector<std::string>{"你"}, "digit 1 commits the first candidate through the application's commit");
        check(c.pre().empty() && c.cands().empty(), "preedit and candidates are cleared after the commit");
        check(!c.key("1"), "a digit with no composition goes back to the application");
        const std::string g = c.gwlog();
        check(count(g, "OpenSession") == 1 && has(g, "frontend=fcitx5"), "the Gateway saw one OpenSession from frontend fcitx5");
        check(count(g, "PinyinKey s1") == 2 && has(g, "PinyinSelect s1 idx=0 snap=2"), "two PinyinKey and one PinyinSelect with the page's snapshot reached the Gateway");
        check(count(g, "PinyinKey") == 2, "the digit with no composition sent no request");
    }}};
}

std::vector<Step> highlightPaging() {
    return {{0, [](Ctx &c) {
        c.type({"n", "i"});
        c.key("Down");
        check(c.pre() == "ni" && c.highlight() == 1, "Down moves the candidate cursor to row 1 (the Gateway decides)");
        c.key("Page_Down");
        check((c.cands() == std::vector<std::string>{"呢", "妮"}) && c.highlight() == 1, "Page_Down shows the Gateway's second page");
        c.key("Page_Up");
        check(c.cands() == page1() && c.highlight() == 1, "Page_Up goes back to page 1");
        check(c.key("space"), "space is taken");
        check(c.rec.commits == std::vector<std::string>{"泥"}, "space commits what the Gateway answers (the highlighted candidate)");
        const std::string g = c.gwlog();
        check(has(g, "vk=0x28") && has(g, "vk=0x22") && has(g, "vk=0x21") && has(g, "vk=0x20"), "Down, Page_Down, Page_Up and space were sent as virtual keys");
    }}};
}

std::vector<Step> backspaceEscape() {
    return {{0, [](Ctx &c) {
        check(!c.key("BackSpace"), "BackSpace with no composition goes to the application");
        c.type({"n", "i"});
        check(c.key("BackSpace") && c.pre() == "n", "BackSpace is taken while composing and shortens the preedit");
        check(c.key("BackSpace") && c.pre().empty() && c.cands().empty(), "BackSpace on the last letter clears the panel");
        c.type({"n", "i"});
        check(c.key("Escape") && c.pre().empty() && c.cands().empty(), "Escape cancels the composition");
        check(c.rec.commits.empty(), "nothing was committed");
    }}};
}

std::vector<Step> modifiers() {
    return {{0, [](Ctx &c) {
        for (const char *chord : {"Control+n", "Shift+n", "Alt+n", "Super+n"})
            check(!c.key(chord), std::string(chord) + " goes to the application");
        check(!c.key("n", true), "a key release is not handled");
        check(count(c.gwlog(), "OpenSession") == 0 && count(c.gwlog(), "PinyinKey") == 0, "none of them reached the Gateway (not even an OpenSession)");
        check(c.pre().empty(), "the panel stays empty");
        check(c.key("n"), "the plain letter is taken afterwards");
        check(!c.key("Control+n"), "Ctrl+n during a composition still goes to the application");
        check(c.pre() == "n", "and the composition is untouched");
    }}};
}

std::vector<Step> unhandled() {
    return {{0, [](Ctx &c) {
        for (const char *k : {"1", "space", "Return", "Tab", "F1"}) check(!c.key(k), std::string(k) + " with no composition goes to the application");
        check(c.gwlog().empty() || count(c.gwlog(), "PinyinKey") == 0, "no request was sent for them");
        c.key("n");
        check(!c.key("F1"), "F1 (no virtual key) during a composition goes to the application");
        check(!c.key("Tab") && c.pre() == "n", "Tab is asked of the Gateway, answered UNHANDLED: goes to the application, composition stays");
        check(has(c.gwlog(), "vk=0x9"), "Tab did reach the Gateway");
    }}};
}

std::vector<Step> click() {
    return {{0, [](Ctx &c) {
        c.type({"n", "i"});
        auto list = c.ic->inputPanel().candidateList();
        check(list && list->size() == 5, "five candidates are shown");
        if (!list) return;
        list->candidate(2).select(c.ic.get()); // 鼠标点中第 3 行
        check(c.rec.commits == std::vector<std::string>{"尼"}, "clicking row 2 commits that candidate");
        check(c.pre().empty() && c.cands().empty(), "the panel is cleared");
        check(has(c.gwlog(), "PinyinSelect s1 idx=2"), "clicking sent PinyinSelect with the row as the in-page index");
    }}};
}

// ---- 生命周期 ----
std::vector<Step> focusOut() {
    return {{0, [](Ctx &c) {
        c.type({"n", "i"});
        c.ic->focusOut();
        check(c.pre().empty() && c.cands().empty(), "focus out clears the panel");
        const std::string g = c.gwlog();
        check(has(g, "PinyinReset s1") && has(g, "CloseSession s1") && at(g, "PinyinReset s1") < at(g, "CloseSession s1"), "focus out sends PinyinReset, then CloseSession");
        c.ic->focusIn();
        check(c.key("n") && has(c.gwlog(), "OpenSession s2"), "typing after the focus returns opens a new session s2");
    }}};
}

// ---- 输入上下文(决策 0022) ----
// 输入框(Field)的程序名是 "wayland"。周围文字 "拼说测试文字" 光标在第 4 个字符后:光标前 4 个字。
void giveSurroundingText(Ctx &c) {
    c.ic->setCapabilityFlags(c.ic->capabilityFlags() | fcitx::CapabilityFlag::SurroundingText);
    c.ic->surroundingText().setText("拼说测试文字", 4, 4);
    c.ic->updateSurroundingText();
}

std::vector<Step> context() {
    return {{0, [](Ctx &c) {
        giveSurroundingText(c);
        c.type({"n", "i"});
        const std::string g = c.gwlog();
        check(has(g, "PinyinKey s1 vk=0x4e ctx=app:true,before:4"), "the first key of the composition carries the context: the app and the 4 characters before the caret");
        check(!has(g, "PinyinKey s1 vk=0x49 ctx="), "the second key of the same composition carries none");
        check(c.key("1") && c.rec.commits == std::vector<std::string>{"你"}, "typing is not affected: digit 1 commits the first candidate");
    }}};
}

std::vector<Step> contextOff() {
    return {{0, [](Ctx &c) {
        giveSurroundingText(c);
        c.type({"n", "i"});
        check(count(c.gwlog(), "PinyinKey") == 2 && !has(c.gwlog(), "ctx="), "collection is off by default: no key carries a context");
    }}};
}

std::vector<Step> contextSensitive() {
    return {{0, [](Ctx &c) {
        c.ic->setCapabilityFlags(c.ic->capabilityFlags() | fcitx::CapabilityFlag::Password);
        giveSurroundingText(c);
        c.type({"n", "i"});
        // fcitx5 自己在密码框里默认不把键交给输入法,所以这里一个 PinyinKey 都不会到;不论哪种情况,都不能有上下文离开前端。
        // 核心里"敏感输入框只带类型"的分支由 input_context 和 Gateway 的测试单独覆盖。
        // 万一有键到了:上下文只能是"没有程序标识、没有文字、类型 6(敏感)",别的都不行(决策 0037)。
        const std::string g = c.gwlog();
        check(!has(g, "ctx=") || (has(g, "ctx=app:false,before:0,kind:6") && !has(g, "ctx=app:true")),
              "a password field sends the kind only, never the app or any text");
    }}};
}

std::vector<Step> appReset() {
    return {{0, [](Ctx &c) {
        c.type({"n", "i"});
        c.ic->reset();
        check(c.pre().empty() && c.cands().empty(), "an application reset clears the panel");
        const std::string g = c.gwlog();
        check(has(g, "PinyinReset s1") && !has(g, "CloseSession"), "it resets the composition and keeps the session");
        check(c.key("n") && count(c.gwlog(), "OpenSession") == 1, "typing afterwards reuses the session");
    }}};
}

std::vector<Step> destroy() {
    return {{0, [](Ctx &c) {
                 c.type({"n", "i"});
                 c.ic.reset(); // 输入框销毁
                 const std::string g = c.gwlog();
                 check(has(g, "PinyinReset s1") && has(g, "CloseSession s1") && at(g, "PinyinReset s1") < at(g, "CloseSession s1"), "destroying the input context resets, then closes the session");
             }},
            {300, [](Ctx &c) { check(count(c.gwlog(), "CloseSession") == 1, "the event loop keeps running and nothing is closed twice"); }}};
}

std::vector<Step> switchIm() {
    return {{0, [](Ctx &c) {
        c.type({"n", "i"});
        c.instance->setCurrentInputMethod("pinshuo-alt");
        check(c.pre().empty() && c.cands().empty(), "switching the input method clears the panel");
        const std::string g = c.gwlog();
        check(has(g, "PinyinReset s1") && has(g, "CloseSession s1") && at(g, "PinyinReset s1") < at(g, "CloseSession s1"), "switching away resets, then closes session s1");
        c.instance->setCurrentInputMethod("pinshuo");
        check(c.key("n") && has(c.gwlog(), "OpenSession s2"), "switching back and typing opens session s2");
    }}};
}

std::vector<Step> settingsAction() {
    return {{0, [](Ctx &c) {
        bool found = false, voiceFound = false;
        for (fcitx::Action *action : c.ic->statusArea().allActions()) {
            found = found || action->shortText(c.ic.get()) == "设置…";
            voiceFound = voiceFound || action->shortText(c.ic.get()) == "语音设置…";
        }
        check(found, "activating the input method puts \"设置…\" into the status area");
        check(!voiceFound, "the voice addon adds no \"语音设置…\" when the UI helper is off");
    }}};
}

// ---- 回主线程 ----
std::vector<Step> lostAsync() {
    return {{0, [](Ctx &c) {
                 c.key("z");
                 check(c.pre() == "z", "z starts a composition");
                 c.rec.threads.clear();
             }},
            {600, [](Ctx &c) {
                 check(has(c.gwlog(), "EventPush s1 composition_lost"), "the Gateway pushed composition_lost on the PinyinEvents stream (tokio side)");
                 check(c.pre().empty() && c.cands().empty(), "the event reached the panel: preedit and candidates are cleared");
                 check(c.rec.threads.size() == 1 && *c.rec.threads.begin() == c.mainThread, "the panel was updated on the fcitx5 main thread, not the tokio thread");
             }}};
}

// ---- 失败路径 ----
std::vector<Step> gatewayDown() {
    return {{0, [](Ctx &c) {
        const long long start = nowMs();
        const bool taken = c.key("n");
        const long long took = nowMs() - start;
        check(!taken && c.pre().empty(), "with no Gateway the key goes back to the application and nothing is shown");
        check(took < 1500, "the key returned within the call deadline (took " + std::to_string(took) + " ms)");
    }}};
}

std::vector<Step> timeout() {
    return {{0, [](Ctx &c) {
        const long long start = nowMs();
        const bool taken = c.key("q"); // 假 Gateway 把 q 的应答延迟 1200 ms,前端的截止时间是 700 ms
        const long long took = nowMs() - start;
        check(took >= 600 && took < 1100, "the key came back at the 700 ms deadline, not after the Gateway's 1200 ms (took " + std::to_string(took) + " ms)");
        check(!taken && c.pre().empty(), "the late answer is not used: the key goes to the application");
    }}};
}

std::vector<Step> log() {
    return {{0, [](Ctx &c) {
        for (const char *letter : {"x", "v", "k", "w"}) c.key(letter); // xvkw:不像任何拼音,也不会出现在日志的普通文字里(z、q 是假 Gateway 的特殊字母)
        check(c.pre() == "xvkw", "the probe letters went through the panel");
    }}};
}

struct Scenario {
    const char *name;
    std::vector<Step> (*steps)();
    Mode mode;
};

const std::vector<Scenario> kScenarios = {
    {"composing", composing, Mode::Fake},         {"highlight-paging", highlightPaging, Mode::Fake},
    {"backspace-escape", backspaceEscape, Mode::Fake}, {"modifiers", modifiers, Mode::Fake},
    {"unhandled", unhandled, Mode::Fake},         {"click", click, Mode::Fake},
    {"focus-out", focusOut, Mode::Fake},          {"app-reset", appReset, Mode::Fake},
    {"destroy", destroy, Mode::Fake},             {"switch-im", switchIm, Mode::Fake},
    {"settings-action", settingsAction, Mode::Fake}, {"lost-async", lostAsync, Mode::Fake},
    {"gateway-down", gatewayDown, Mode::NoServer}, {"timeout", timeout, Mode::Fake},
    {"log", log, Mode::Fake},
    {"context", context, Mode::Fake},             {"context-off", contextOff, Mode::Fake},
    {"context-sensitive", contextSensitive, Mode::Fake},
};

} // namespace

int main(int argc, char **argv) {
    if (argc < 3) {
        std::cerr << "usage: pinyin-harness <scenario> <build-dir> [--installed]\n";
        return 2;
    }
    const Scenario *scenario = nullptr;
    for (const Scenario &s : kScenarios)
        if (std::string(argv[1]) == s.name) scenario = &s;
    if (!scenario) {
        std::cerr << "unknown scenario: " << argv[1] << "\n";
        return 2;
    }
    const bool installed = argc > 3 && std::string(argv[3]) == "--installed";
    // 输入上下文默认关闭;只有这两个场景打开它(必须在 fcitx5 加载插件之前设置)。
    const std::string scenarioName = argv[1];
    if (scenarioName == "context" || scenarioName == "context-sensitive") setenv("PINSHUO_CONTEXT", "1", 1);
    else unsetenv("PINSHUO_CONTEXT");
    Sandbox box(argv[2], installed);
    std::unique_ptr<Gateway> gateway;
    if (scenario->mode == Mode::Fake) {
        gateway = std::make_unique<Gateway>(box.dir);
        if (!gateway->ready()) {
            std::cout << "FAIL the fake Gateway did not start\n";
            return 1;
        }
        setenv("PINSHUO_GATEWAY_ADDR", gateway->target().c_str(), 1);
    } else {
        setenv("PINSHUO_GATEWAY_ADDR", ("unix:" + (box.dir / "nobody-listens.sock").string()).c_str(), 1);
    }

    Ctx ctx;
    ctx.gw = gateway.get();
    bool loaded = false, voiceLoaded = false;
    const std::string fcitxLog = runSteps(ctx, box.dir, scenario->steps(), [&](Ctx &c) {
        loaded = c.instance->addonManager().addon("pinshuo", false) != nullptr;
        voiceLoaded = c.instance->addonManager().addon("pinshuo-voice", false) != nullptr;
    });

    check(loaded && has(fcitxLog, "pinshuo: loaded"), "fcitx5 loaded the pinshuo addon");
    // 安装检查里可能只装了拼音包,所以语音插件只在构建树里要求加载。
    if (!installed) check(voiceLoaded && has(fcitxLog, "pinshuo-voice: loaded"), "fcitx5 also loaded the pinshuo-voice addon (one Rust core between them)");
    check(!has(fcitxLog, "internal error"), "no panic was caught in the core");
    // 日志隐私:输入框显示过的每个候选文字和每个预编辑(任意长度)都不得作为完整字母串出现在日志里。
    bool leakedCandidate = false, leakedPinyin = false;
    for (const std::string &text : ctx.rec.shownCandidates) leakedCandidate = leakedCandidate || containsWord(fcitxLog, text);
    for (const std::string &text : ctx.rec.shownPreedits) leakedPinyin = leakedPinyin || containsWord(fcitxLog, text);
    check(!leakedCandidate, "the log holds no candidate text (every candidate shown, any length)");
    check(!leakedPinyin, "the log holds no pinyin letters of the preedit (every preedit shown, any length)");
    // 自检:匹配器找得到完整的词,忽略藏在别的词里的子串,否则上面两条要么空转要么误报。
    check(containsWord("pinshuo: preedit ni", "ni") && containsWord("x:n", "n") && !containsWord("Loaded addon unicode", "ni") && !containsWord("ning", "n"),
          "the log word matcher finds a whole word and ignores it inside another word");
    // 日志隐私:周围文字不得出现在 fcitx5 日志里。
    check(!has(fcitxLog, "拼说测试文字") && !has(fcitxLog, "测试"), "the log holds no surrounding text");
    if (std::string(scenario->name) == "log") check(ctx.rec.shownPreedits.count("xvkw") > 0, "the probe sequence xvkw really was shown, so the log check is not idle");
    if (failures > 0) std::cout << "--- fcitx5 log ---\n" << fcitxLog << "--- gateway log ---\n" << (gateway ? gateway->log() : "") << "--- end ---\n";
    std::cout << "scenario " << scenario->name << (failures == 0 ? ": passed" : ": " + std::to_string(failures) + " failure(s)") << "\n";
    return failures == 0 ? 0 : 1;
}
