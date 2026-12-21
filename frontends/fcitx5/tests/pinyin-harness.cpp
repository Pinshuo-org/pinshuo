// Shell integration tests for pinyin input: in-process fcitx5 + the real plugin (C++ shell) + the real Rust core + a fake Gateway child process (a Rust executable).
// The pinyin state machine itself (key routing, candidate selection, timeouts, lost composition, ...) is tested in the core's Rust tests (frontends/core/tests/pinyin_scenarios.rs etc.);
// this only tests that the shell translates fcitx5's events correctly: whether keys reach the core, whether preedit and candidates are drawn in the input field, commits, lifecycle events, and returning to the main thread.
//
// Usage: pinyin-harness <scenario> <build-dir> [--installed]   One process per scenario. The scenario table is kScenarios; run-in-container.sh runs them one by one.
#include "harness.h"

namespace {
using namespace pt;

enum class Mode { Fake, NoServer };

std::vector<std::string> page1() { return {"你", "泥", "尼", "拟", "逆"}; }

// ---- Input and display ----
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

// ---- Pinyin lifecycle after a commit (decision 0071) ----
// A commit opens a window of five seconds. Backspace as the next key is the person undoing it: the core tells the Gateway once (PinyinReset with retract=1) and passes the key on to the application.
// Any other key, or the end of the window, settles it: one SpeechOutcome of kind PINYIN_SETTLED (3), and a Backspace after that retracts nothing.
std::vector<Step> commitBackspace() {
    return {{0, [](Ctx &c) {
                 c.type({"n", "i"});
                 check(c.key("1") && c.rec.commits == std::vector<std::string>{"你"}, "digit 1 commits the first candidate");
                 check(!c.key("BackSpace"), "BackSpace right after the commit goes to the application (it deletes the committed text)");
             }},
            {300, [](Ctx &c) {
                 const std::string g = c.gwlog();
                 check(count(g, "retract=1") == 1 && has(g, "PinyinReset s1 retract=1"), "the Gateway was told once that the commit was undone");
                 check(count(g, "SpeechOutcome") == 0, "an undone commit is not also reported as settled");
                 check(!c.key("BackSpace"), "a second BackSpace goes to the application too");
             }},
            {300, [](Ctx &c) {
                 const std::string g = c.gwlog();
                 check(count(g, "retract=1") == 1, "and does not retract again");
                 check(count(g, "SpeechOutcome") == 0, "nothing was reported as settled");
             }}};
}

std::vector<Step> commitSettle() {
    return {{0, [](Ctx &c) {
                 c.type({"n", "i"});
                 check(c.key("1") && c.rec.commits == std::vector<std::string>{"你"}, "digit 1 commits the first candidate");
                 check(c.key("n"), "another letter starts the next composition");
             }},
            {300, [](Ctx &c) {
                 const std::string g = c.gwlog();
                 check(count(g, "SpeechOutcome s1 kind=3") == 1, "the commit was reported settled, once, as soon as another key came");
                 check(count(g, "retract=1") == 0, "and nothing was retracted");
                 c.key("Escape");
                 check(c.key("n") && c.key("i") && c.key("1"), "a second commit follows");
             }},
            // No key after the second commit: the window ends by itself after five seconds.
            {5600, [](Ctx &c) {
                 const std::string g = c.gwlog();
                 check(count(g, "SpeechOutcome s1 kind=3") == 2, "the second commit was reported settled when its window ran out");
                 check(!c.key("BackSpace"), "a BackSpace after the window goes to the application");
             }},
            {300, [](Ctx &c) {
                 check(count(c.gwlog(), "retract=1") == 0, "and retracts nothing: the window had closed");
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
        list->candidate(2).select(c.ic.get()); // mouse click on row 3
        check(c.rec.commits == std::vector<std::string>{"尼"}, "clicking row 2 commits that candidate");
        check(c.pre().empty() && c.cands().empty(), "the panel is cleared");
        check(has(c.gwlog(), "PinyinSelect s1 idx=2"), "clicking sent PinyinSelect with the row as the in-page index");
    }}};
}

// ---- Lifecycle ----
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

// ---- Input context (decision 0022) ----
// The field's program name (Field) is "wayland". Surrounding text "拼说测试文字" with the caret after the 4th character: 4 characters before the caret.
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
        // fcitx5 by default does not hand keys to the input method in a password field, so no PinyinKey arrives here; in either case, no context may leave the frontend.
        // The core's "sensitive field carries only the type" branch is covered separately by the input_context and Gateway tests.
        // If a key does arrive, the context may only be "no program ID, no text, kind 6 (sensitive)", nothing else (decision 0037).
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
                 c.ic.reset(); // input field destroyed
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

// ---- Return to the main thread ----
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

// ---- Failure paths ----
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
        const bool taken = c.key("q"); // the fake Gateway delays the answer to q by 1200 ms; the frontend's deadline is 700 ms
        const long long took = nowMs() - start;
        check(took >= 600 && took < 1100, "the key came back at the 700 ms deadline, not after the Gateway's 1200 ms (took " + std::to_string(took) + " ms)");
        check(!taken && c.pre().empty(), "the late answer is not used: the key goes to the application");
    }}};
}

std::vector<Step> log() {
    return {{0, [](Ctx &c) {
        for (const char *letter : {"x", "v", "k", "w"}) c.key(letter); // xvkw: not like any pinyin, and not ordinary text that would appear in the log (z and q are the fake Gateway's special letters)
        check(c.pre() == "xvkw", "the probe letters went through the panel");
    }}};
}

// ---- Image paste, step 1 (ADR 0067) ----
// PINSHUO_IMAGE_TEST_FILE names a PNG and Ctrl+Alt+I puts it on the clipboard through `wl-copy` and shows a notice through `notify-send`. Here both programs are fakes that record what they were given
// (main() puts them first in PATH and sets PSIMG_DIR); nothing touches a real clipboard or screen.
std::string imgFile(const char *name) {
    std::ifstream in(fs::path(getenv("PSIMG_DIR")) / name, std::ios::binary);
    std::ostringstream out;
    out << in.rdbuf();
    return out.str();
}

std::vector<Step> imageTrigger() {
    return {{0, [](Ctx &c) {
                 check(c.keyRaw(fcitx::Key("Control+Alt+i")), "Ctrl+Alt+I is taken by the input method");
                 check(c.pre().empty() && c.cands().empty(), "it starts no composition");
                 check(count(c.gwlog(), "PinyinKey") == 0 && count(c.gwlog(), "OpenSession") == 0, "and nothing reached the Gateway (the picture never leaves this machine)");
             }},
            {500, [](Ctx &c) {
                 (void)c;
                 check(has(imgFile("wl-copy.args"), "--type image/png"), "wl-copy was started to write image/png");
                 const std::string stdinSeen = imgFile("wl-copy.stdin");
                 check(stdinSeen.size() == 16 && stdinSeen.compare(1, 3, "PNG") == 0, "and it was fed the picture file itself (16 bytes, PNG signature)");
                 check(has(imgFile("notify.log"), "按 Ctrl+V"), "the person was told to press Ctrl+V");
             }}};
}

std::vector<Step> imageOff() {
    return {{0, [](Ctx &c) {
                 check(!c.keyRaw(fcitx::Key("Control+Alt+i")), "with no test picture set the key goes to the application");
             }},
            {300, [](Ctx &c) {
                 (void)c;
                 check(imgFile("wl-copy.args").empty() && imgFile("notify.log").empty(), "and neither the writer nor the notice ran");
             }}};
}

std::vector<Step> imageSensitive() {
    return {{0, [](Ctx &c) {
                 c.ic->focusOut();
                 // Sensitive, not Password: fcitx5 does not hand keys to the input method in a password field at all, which would make this scenario pass without the core's own check.
                 c.ic->setCapabilityFlags(c.ic->capabilityFlags() | fcitx::CapabilityFlag::Sensitive);
                 c.ic->focusIn(); // activation reports the field kind to the core
                 check(!c.keyRaw(fcitx::Key("Control+Alt+i")), "in a sensitive field the key is not taken");
             }},
            {300, [](Ctx &c) {
                 (void)c;
                 check(imgFile("wl-copy.args").empty() && imgFile("notify.log").empty(), "the writer did not run and no notice was shown");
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
    {"commit-backspace", commitBackspace, Mode::Fake}, {"commit-settle", commitSettle, Mode::Fake},
    {"unhandled", unhandled, Mode::Fake},         {"click", click, Mode::Fake},
    {"focus-out", focusOut, Mode::Fake},          {"app-reset", appReset, Mode::Fake},
    {"destroy", destroy, Mode::Fake},             {"switch-im", switchIm, Mode::Fake},
    {"settings-action", settingsAction, Mode::Fake}, {"lost-async", lostAsync, Mode::Fake},
    {"gateway-down", gatewayDown, Mode::NoServer}, {"timeout", timeout, Mode::Fake},
    {"log", log, Mode::Fake},
    {"context", context, Mode::Fake},             {"context-off", contextOff, Mode::Fake},
    {"context-sensitive", contextSensitive, Mode::Fake},
    {"image-trigger", imageTrigger, Mode::Fake},  {"image-off", imageOff, Mode::Fake},
    {"image-sensitive", imageSensitive, Mode::Fake},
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
    // The input context is off by default; only these two scenarios turn it on (it must be set before fcitx5 loads the plugin).
    const std::string scenarioName = argv[1];
    if (scenarioName == "context" || scenarioName == "context-sensitive") setenv("PINSHUO_CONTEXT", "1", 1);
    else unsetenv("PINSHUO_CONTEXT");
    Sandbox box(argv[2], installed);
    // Image paste scenarios: fake wl-copy and notify-send first in PATH, a 16-byte file with a PNG signature, and a Wayland display name (only its presence matters to the core). Set before fcitx5 starts.
    unsetenv("PINSHUO_IMAGE_TEST_FILE");
    if (scenarioName.rfind("image-", 0) == 0) {
        const fs::path dir = box.dir / "img";
        fs::create_directories(dir / "bin");
        for (const char *program : {"wl-copy", "notify-send"}) {
            const bool writer = std::string(program) == "wl-copy";
            std::ofstream script(dir / "bin" / program);
            script << "#!/bin/sh\necho \"$@\" >> \"$PSIMG_DIR/" << (writer ? "wl-copy.args" : "notify.log") << "\"\n";
            if (writer) script << "cat > \"$PSIMG_DIR/wl-copy.stdin\"\n";
            script.close();
            fs::permissions(dir / "bin" / program, fs::perms::owner_all);
        }
        for (const char *name : {"wl-copy.args", "wl-copy.stdin", "notify.log"}) std::ofstream(dir / name).close();
        std::ofstream(dir / "test.png", std::ios::binary).write("\x89PNG\r\n\x1a\n01234567", 16);
        setenv("PSIMG_DIR", dir.c_str(), 1);
        setenv("PATH", ((dir / "bin").string() + ":" + getenv("PATH")).c_str(), 1);
        setenv("WAYLAND_DISPLAY", "pinshuo-test-display", 1);
        // The core would otherwise ask the real desktop's RemoteDesktop portal for a keyboard grant, which opens a permission dialog on the developer's screen.
        setenv("PINSHUO_IMAGE_PORTAL", "0", 1);
        if (scenarioName != "image-off") setenv("PINSHUO_IMAGE_TEST_FILE", (dir / "test.png").c_str(), 1);
    }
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
    // The install check may have only the pinyin package installed, so the voice plugin is required to load only in the build tree.
    if (!installed) check(voiceLoaded && has(fcitxLog, "pinshuo-voice: loaded"), "fcitx5 also loaded the pinshuo-voice addon (one Rust core between them)");
    check(!has(fcitxLog, "internal error"), "no panic was caught in the core");
    // Log privacy: every candidate text and every preedit (any length) shown in the input field must not appear in the log as a complete run of letters.
    bool leakedCandidate = false, leakedPinyin = false;
    for (const std::string &text : ctx.rec.shownCandidates) leakedCandidate = leakedCandidate || containsWord(fcitxLog, text);
    for (const std::string &text : ctx.rec.shownPreedits) leakedPinyin = leakedPinyin || containsWord(fcitxLog, text);
    check(!leakedCandidate, "the log holds no candidate text (every candidate shown, any length)");
    check(!leakedPinyin, "the log holds no pinyin letters of the preedit (every preedit shown, any length)");
    // Self-check: the matcher finds a complete word and ignores substrings inside other words; otherwise the two checks above would either do nothing or report false positives.
    check(containsWord("pinshuo: preedit ni", "ni") && containsWord("x:n", "n") && !containsWord("Loaded addon unicode", "ni") && !containsWord("ning", "n"),
          "the log word matcher finds a whole word and ignores it inside another word");
    // Log privacy: the surrounding text must not appear in the fcitx5 log.
    check(!has(fcitxLog, "拼说测试文字") && !has(fcitxLog, "测试"), "the log holds no surrounding text");
    if (std::string(scenario->name) == "log") check(ctx.rec.shownPreedits.count("xvkw") > 0, "the probe sequence xvkw really was shown, so the log check is not idle");
    if (failures > 0) std::cout << "--- fcitx5 log ---\n" << fcitxLog << "--- gateway log ---\n" << (gateway ? gateway->log() : "") << "--- end ---\n";
    std::cout << "scenario " << scenario->name << (failures == 0 ? ": passed" : ": " + std::to_string(failures) + " failure(s)") << "\n";
    return failures == 0 ? 0 : 1;
}
