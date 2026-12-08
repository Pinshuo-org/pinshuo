// fcitx5 壳集成测试的共用部分:进程内的 fcitx5(真插件、真 Rust 核心)、一个会记录的假输入框、假 Gateway 子进程、
// 沙盒目录和环境、断言。每个场景一个进程(每个进程一个 fcitx5 实例)。
//
// 对端是 Rust 写的独立可执行文件 pinshuo-fcitx5-fake-gateway(见 ../fake-gateway):调用日志每行 `<方法> <会话> [细节]`。
// 这里的断言只看两样东西:输入框里用户看到的状态(预编辑、候选窗、上屏、按键有没有被吃掉),和假 Gateway 的调用日志。
// 退出码 0:断言全过;1:有断言失败(或看门狗超时);2:用法错误。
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

// 看门狗:事件循环卡住时报 FAIL 并退出(场景自己的时间上限)。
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

// word 是否作为一个完整的字母串出现在 text 里(前后都不是 ASCII 字母)。fcitx5 自己的日志里偶然含有的 "ni"(如 "unicode")不算泄漏。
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

// 假 Gateway 子进程。析构时终止它。
class Gateway {
public:
    // tcp 为真时监听 127.0.0.1:<端口>,否则监听目录里的 unix socket。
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
    // PINSHUO_GATEWAY_ADDR 的值。
    const std::string &target() const { return target_; }
    std::string log() const { return slurp(log_); }

private:
    pid_t pid_ = -1;
    bool ready_ = false;
    fs::path log_;
    std::string target_;
};

// 记录的东西:上屏、转发,以及调用输入框回调的线程(核心的渲染和上屏必须在 fcitx5 主线程上)。
struct Rec {
    std::vector<std::string> commits;
    std::set<std::thread::id> threads;
    std::set<std::string> shownPreedits, shownCandidates; // 日志隐私检查用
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

// 一个场景的运行环境:输入框、假 Gateway、用户看到的状态。
struct Ctx {
    fcitx::Instance *instance = nullptr;
    std::unique_ptr<Field> ic;
    Rec rec;
    Gateway *gw = nullptr;
    std::thread::id mainThread = std::this_thread::get_id();

    // 返回按键有没有被输入法吃掉(没吃掉的键交还应用)。
    bool key(const char *name, bool release = false) {
        fcitx::KeyEvent event(ic.get(), fcitx::Key(name), release);
        ic->keyEvent(event);
        return event.filtered();
    }
    // 任意的键(键符号加修饰键),语音热键用。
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
    int highlight() { // 候选窗里的高亮行;没有候选窗为 -1
        auto list = ic->inputPanel().candidateList();
        return list && list->size() > 0 ? list->cursorIndex() : -1;
    }
    std::string gwlog() { return gw ? gw->log() : std::string(); }
    void type(std::initializer_list<const char *> names) {
        for (const char *name : names) key(name);
    }
};

// 事件循环里的分步脚本:每步在上一步之后 delayMs 执行。等待期间事件循环在跑,所以定时器和 Rust 后台线程 → 主线程的投递都被处理。
struct Step {
    int delayMs;
    std::function<void(Ctx &)> fn;
};

// 沙盒:临时目录、XDG 环境、只让 fcitx5 看到本次测试的插件和输入法条目。
class Sandbox {
public:
    Sandbox(const fs::path &buildDir, bool installed) {
        char tmpl[] = "/tmp/pinshuo-fcitx5-test.XXXXXX";
        if (mkdtemp(tmpl) == nullptr) std::abort();
        dir = tmpl;
        const fs::path data = dir / "data" / "fcitx5";
        for (const auto &d : {dir / "home", data / "addon", data / "inputmethod", dir / "config", dir / "cache", dir / "run"}) fs::create_directories(d);
        fs::permissions(dir / "run", fs::perms::owner_all);
        // installed:用安装好的文件(buildDir/install 里的 conf 按 fcitx5 自己的库目录找库);否则用构建树里的(库用绝对路径)。
        const fs::path conf = installed ? buildDir / "install" : buildDir;
        fs::copy_file(conf / "pinshuo.conf", data / "addon" / "pinshuo.conf");
        fs::copy_file(conf / "pinshuo-voice.conf", data / "addon" / "pinshuo-voice.conf");
        fs::copy_file(buildDir / "inputmethod" / "pinshuo.conf", data / "inputmethod" / "pinshuo.conf");
        // 测试专用的第二个输入法条目:同一个插件,名字不同,给"切换输入法"当"另一个输入法"。只写进临时目录,不进安装包。
        std::ofstream(data / "inputmethod" / "pinshuo-alt.conf") << "[InputMethod]\nName=PinshuoAlt\nLangCode=zh_CN\nAddon=pinshuo\nConfigurable=False\n";
        setenv("HOME", (dir / "home").c_str(), 1);
        setenv("XDG_CONFIG_HOME", (dir / "config").c_str(), 1);
        setenv("XDG_DATA_HOME", (dir / "data").c_str(), 1);
        setenv("XDG_CACHE_HOME", (dir / "cache").c_str(), 1);
        setenv("XDG_RUNTIME_DIR", (dir / "run").c_str(), 1);
        setenv("PINSHUO_UI", "off", 1); // 没有界面辅助进程:预编辑和候选窗一直画在系统界面里
        unsetenv("PINSHUO_VOICE_KEY");
    }
    ~Sandbox() {
        std::error_code ignored;
        fs::remove_all(dir, ignored);
    }
    fs::path dir;
};

// fcitx5 把日志写到 stderr。运行期间把 fd 2 指向文件,之后由本进程读取检查。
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

// 在进程内 fcitx5 里跑一组步骤。返回 fcitx5 的日志。withIc 为假时不创建输入框(加载类测试用)。
inline std::string runSteps(Ctx &ctx, const fs::path &sandbox, std::vector<Step> steps, std::function<void(Ctx &)> afterLoad = nullptr, bool withIc = true) {
    const fs::path logPath = sandbox / "fcitx.log";
    {
        StderrCapture capture(logPath);
        char program[] = "harness";
        char daemon[] = "-D";
        char *args[] = {program, daemon, nullptr};
        fcitx::Instance instance(2, args);
        ctx.instance = &instance;
        instance.addonManager().registerDefaultLoader(nullptr); // 宿主必须先注册默认加载器,插件才会被加载
        std::vector<std::unique_ptr<fcitx::EventSourceTime>> timers;
        std::function<void(size_t)> run = [&](size_t i) {
            if (i >= steps.size()) {
                ctx.ic.reset(); // 销毁输入框:会话在这里关闭(若还开着)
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
