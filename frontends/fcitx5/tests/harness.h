// Shared part of the fcitx5 shell integration tests: an in-process fcitx5 (real plugins, real Rust core), a recording fake input field, a fake Gateway child process,
// the sandbox directory and environment, and assertions. One process per scenario (each process has one fcitx5 instance).
//
// The peer is the standalone Rust executable pinshuo-fcitx5-fake-gateway (see ../fake-gateway): each line of its call log is `<method> <session> [details]`.
// The assertions here look at only two things: the state the user sees in the input field (preedit, candidate window, commit, whether a key was swallowed), and the fake Gateway's call log.
// Exit code 0: all assertions passed; 1: an assertion failed (or the watchdog timed out); 2: usage error.
#pragma once

#include <fcitx-utils/event.h>
#include <fcitx-utils/eventdispatcher.h>
#include <fcitx-utils/key.h>
#include <fcitx/action.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputmethodgroup.h>
#include <fcitx/inputmethodmanager.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/statusarea.h>

#include <fcntl.h>
#include <signal.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

#include <chrono>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iostream>
#include <set>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

namespace pt {
namespace fs = std::filesystem;

inline int failures = 0;
inline void check(bool ok, const std::string &what) {
    std::cout << (ok ? "PASS " : "FAIL ") << what << std::endl;
    if (!ok) ++failures;
}

// Watchdog: reports FAIL and exits when the event loop hangs (the scenario's own time limit).
inline void armWatchdog(unsigned seconds) {
    signal(SIGALRM, [](int) {
        const char msg[] = "FAIL watchdog: the scenario hung\n";
        (void)!write(STDOUT_FILENO, msg, sizeof msg - 1);
        _exit(1);
    });
    alarm(seconds);
}

inline std::string slurp(const fs::path &p) {
    std::ifstream in(p);
    std::stringstream text;
    text << in.rdbuf();
    return text.str();
}
inline bool has(const std::string &text, const std::string &needle) { return text.find(needle) != std::string::npos; }
inline size_t count(const std::string &text, const std::string &needle) {
    size_t n = 0;
    for (size_t at = text.find(needle); at != std::string::npos; at = text.find(needle, at + needle.size())) ++n;
    return n;
}
inline size_t at(const std::string &text, const std::string &needle) { return text.find(needle); }

// Whether word appears in text as a complete run of letters (neither neighbour is an ASCII letter). An "ni" that happens to occur in fcitx5's own log (such as in "unicode") is not a leak.
inline bool containsWord(const std::string &text, const std::string &word) {
    auto letter = [](char c) { return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z'); };
    if (word.empty()) return false;
    for (size_t p = text.find(word); p != std::string::npos; p = text.find(word, p + 1)) {
        const size_t end = p + word.size();
        if ((p == 0 || !letter(text[p - 1])) && (end >= text.size() || !letter(text[end]))) return true;
    }
    return false;
}

inline long long nowMs() {
    return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now().time_since_epoch()).count();
}

// Fake Gateway child process. Terminated in the destructor.
class Gateway {
public:
    // When tcp is true, listen on 127.0.0.1:<port>; otherwise listen on a unix socket in the directory.
    Gateway(const fs::path &dir, bool tcp = false, int port = 0) : log_(dir / "gateway.log") {
        target_ = tcp ? "127.0.0.1:" + std::to_string(port) : "unix:" + (dir / "gateway.sock").string();
        int out[2];
        if (pipe(out) != 0) return;
        pid_ = fork();
        if (pid_ == 0) {
            prctl(PR_SET_PDEATHSIG, SIGKILL);
            dup2(out[1], STDOUT_FILENO);
            close(out[0]);
            close(out[1]);
            execl(PINSHUO_FAKE_GATEWAY, PINSHUO_FAKE_GATEWAY, "--listen", target_.c_str(), "--log", log_.c_str(), (char *)nullptr);
            _exit(127);
        }
        close(out[1]);
        char line[16] = {};
        ready_ = read(out[0], line, sizeof line - 1) > 0 && has(line, "ready");
        close(out[0]);
    }
    ~Gateway() {
        if (pid_ > 0) {
            kill(pid_, SIGTERM);
            waitpid(pid_, nullptr, 0);
        }
    }
    bool ready() const { return ready_; }
    // The value of PINSHUO_GATEWAY_ADDR.
    const std::string &target() const { return target_; }
    std::string log() const { return slurp(log_); }

private:
    pid_t pid_ = -1;
    bool ready_ = false;
    fs::path log_;
    std::string target_;
};

// What is recorded: commits, forwarded keys, and the threads that call the input field's callbacks (the core's rendering and commits must run on the fcitx5 main thread).
struct Rec {
    std::vector<std::string> commits;
    std::set<std::thread::id> threads;
    std::set<std::string> shownPreedits, shownCandidates; // used by the log privacy check
};

class Field : public fcitx::InputContext {
public:
    Field(fcitx::InputContextManager &manager, Rec *rec) : fcitx::InputContext(manager, "wayland"), rec_(rec) {
        setCapabilityFlags({fcitx::CapabilityFlag::Preedit, fcitx::CapabilityFlag::FormattedPreedit, fcitx::CapabilityFlag::ClientUnfocusCommit});
    }
    ~Field() override { destroy(); }
    const char *frontend() const override { return "wayland"; }
    void commitStringImpl(const std::string &text) override {
        rec_->commits.push_back(text);
        rec_->threads.insert(std::this_thread::get_id());
    }
    void deleteSurroundingTextImpl(int, unsigned int) override {}
    void forwardKeyImpl(const fcitx::ForwardKeyEvent &) override {}
    void updatePreeditImpl() override {
        rec_->threads.insert(std::this_thread::get_id());
        const std::string pre = inputPanel().clientPreedit().toString();
        if (!pre.empty()) rec_->shownPreedits.insert(pre);
        if (auto list = inputPanel().candidateList())
            for (int i = 0; i < list->size(); ++i) rec_->shownCandidates.insert(list->candidate(i).text().toString());
    }

private:
    Rec *rec_;
};

// The run environment of one scenario: the input field, the fake Gateway, and the state the user sees.
struct Ctx {
    fcitx::Instance *instance = nullptr;
    std::unique_ptr<Field> ic;
    Rec rec;
    Gateway *gw = nullptr;
    std::thread::id mainThread = std::this_thread::get_id();

    // Returns whether the input method swallowed the key (a key not swallowed goes back to the application).
    bool key(const char *name, bool release = false) {
        fcitx::KeyEvent event(ic.get(), fcitx::Key(name), release);
        ic->keyEvent(event);
        return event.filtered();
    }
    // Any key (key symbol plus modifiers), used for the voice hotkey.
    bool keyRaw(fcitx::Key k, bool release = false) {
        fcitx::KeyEvent event(ic.get(), k, release);
        ic->keyEvent(event);
        return event.filtered();
    }
    std::string pre() { return ic->inputPanel().clientPreedit().toString(); }
    std::vector<std::string> cands() {
        std::vector<std::string> out;
        if (auto list = ic->inputPanel().candidateList())
            for (int i = 0; i < list->size(); ++i) out.push_back(list->candidate(i).text().toString());
        return out;
    }
    int highlight() { // highlighted row in the candidate window; -1 when there is no candidate window
        auto list = ic->inputPanel().candidateList();
        return list && list->size() > 0 ? list->cursorIndex() : -1;
    }
    std::string gwlog() { return gw ? gw->log() : std::string(); }
    void type(std::initializer_list<const char *> names) {
        for (const char *name : names) key(name);
    }
};

// Step script run in the event loop: each step runs delayMs after the previous one. The event loop keeps running while waiting, so timers and posts from Rust background threads to the main thread are all handled.
struct Step {
    int delayMs;
    std::function<void(Ctx &)> fn;
};

// Sandbox: temporary directory, XDG environment, and only the plugins and input method entries of this test are visible to fcitx5.
class Sandbox {
public:
    Sandbox(const fs::path &buildDir, bool installed) {
        char tmpl[] = "/tmp/pinshuo-fcitx5-test.XXXXXX";
        if (mkdtemp(tmpl) == nullptr) std::abort();
        dir = tmpl;
        const fs::path data = dir / "data" / "fcitx5";
        for (const auto &d : {dir / "home", data / "addon", data / "inputmethod", dir / "config", dir / "cache", dir / "run"}) fs::create_directories(d);
        fs::permissions(dir / "run", fs::perms::owner_all);
        // installed: use the installed files (the confs in buildDir/install find the libraries in fcitx5's own library directory); otherwise use the ones in the build tree (libraries by absolute path).
        const fs::path conf = installed ? buildDir / "install" : buildDir;
        fs::copy_file(conf / "pinshuo.conf", data / "addon" / "pinshuo.conf");
        fs::copy_file(conf / "pinshuo-voice.conf", data / "addon" / "pinshuo-voice.conf");
        fs::copy_file(buildDir / "inputmethod" / "pinshuo.conf", data / "inputmethod" / "pinshuo.conf");
        // A second input method entry used only by tests: the same plugin under a different name, serving as the "other input method" for switching. Written only to the temporary directory, never into the package.
        std::ofstream(data / "inputmethod" / "pinshuo-alt.conf") << "[InputMethod]\nName=PinshuoAlt\nLangCode=zh_CN\nAddon=pinshuo\nConfigurable=False\n";
        setenv("HOME", (dir / "home").c_str(), 1);
        setenv("XDG_CONFIG_HOME", (dir / "config").c_str(), 1);
        setenv("XDG_DATA_HOME", (dir / "data").c_str(), 1);
        setenv("XDG_CACHE_HOME", (dir / "cache").c_str(), 1);
        setenv("XDG_RUNTIME_DIR", (dir / "run").c_str(), 1);
        setenv("PINSHUO_UI", "off", 1); // no UI helper process: preedit and candidate window are always drawn by the system UI
        unsetenv("PINSHUO_VOICE_KEY");
    }
    ~Sandbox() {
        std::error_code ignored;
        fs::remove_all(dir, ignored);
    }
    fs::path dir;
};

// fcitx5 writes its log to stderr. While running, fd 2 points to a file, which this process reads back to check.
class StderrCapture {
public:
    explicit StderrCapture(const fs::path &path) {
        std::fflush(stderr);
        saved_ = dup(STDERR_FILENO);
        const int fd = open(path.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0600);
        if (fd >= 0) {
            dup2(fd, STDERR_FILENO);
            close(fd);
        }
    }
    ~StderrCapture() {
        std::fflush(stderr);
        dup2(saved_, STDERR_FILENO);
        close(saved_);
    }

private:
    int saved_ = -1;
};

inline void setInputMethodGroup(fcitx::Instance &instance) {
    instance.inputMethodManager().reset([](fcitx::InputMethodManager &m) {
        fcitx::InputMethodGroup group("Default");
        group.inputMethodList().push_back(fcitx::InputMethodGroupItem("pinshuo"));
        group.inputMethodList().push_back(fcitx::InputMethodGroupItem("pinshuo-alt"));
        group.setDefaultInputMethod("pinshuo");
        m.addEmptyGroup("Default");
        m.setGroup(group);
        m.setGroupOrder({"Default"});
    });
    instance.inputMethodManager().setCurrentGroup("Default");
}

// Runs a set of steps in the in-process fcitx5. Returns fcitx5's log. When withIc is false, no input field is created (for load tests).
inline std::string runSteps(Ctx &ctx, const fs::path &sandbox, std::vector<Step> steps, std::function<void(Ctx &)> afterLoad = nullptr, bool withIc = true) {
    const fs::path logPath = sandbox / "fcitx.log";
    {
        StderrCapture capture(logPath);
        char program[] = "harness";
        char daemon[] = "-D";
        char *args[] = {program, daemon, nullptr};
        fcitx::Instance instance(2, args);
        ctx.instance = &instance;
        instance.addonManager().registerDefaultLoader(nullptr); // the host must register the default loader first, or the plugins are not loaded
        std::vector<std::unique_ptr<fcitx::EventSourceTime>> timers;
        std::function<void(size_t)> run = [&](size_t i) {
            if (i >= steps.size()) {
                ctx.ic.reset(); // destroy the input field: the session closes here (if still open)
                instance.exit();
                return;
            }
            auto go = [&, i] {
                steps[i].fn(ctx);
                run(i + 1);
            };
            if (steps[i].delayMs <= 0) return go();
            timers.push_back(instance.eventLoop().addTimeEvent(CLOCK_MONOTONIC, fcitx::now(CLOCK_MONOTONIC) + steps[i].delayMs * 1000ULL, 1,
                                                                [go](fcitx::EventSourceTime *, uint64_t) {
                                                                    go();
                                                                    return false;
                                                                }));
        };
        instance.eventDispatcher().schedule([&]() {
            setInputMethodGroup(instance);
            if (afterLoad) afterLoad(ctx);
            if (withIc) {
                ctx.ic = std::make_unique<Field>(instance.inputContextManager(), &ctx.rec);
                ctx.ic->focusIn();
            }
            run(0);
        });
        armWatchdog(60);
        instance.exec();
        alarm(0);
    }
    return slurp(logPath);
}

} // namespace pt
