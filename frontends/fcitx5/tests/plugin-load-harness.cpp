// 插件加载测试(F0)。改写自 newbe-mono/repos/taijie-ime 提交 c748d01 的 tests/plugin-entry-harness.cpp(原路径同名)。
// 改动:不再驱动按键和假输入框,只验证插件加载、地址解析和一次能力查询;日志经 stderr 重定向后由本进程检查,
// 不靠人工看输出;环境变量前缀用 PINSHUO_。
//
// 用法:plugin-load-harness <模式> <构建目录>
//   parse     只检查 parseGatewayAddress 的合法与非法写法,不启动 fcitx5
//   unix      PINSHUO_GATEWAY_ADDR=unix:<假 Gateway 的 socket>:插件必须被 fcitx5 加载,并且它的一次能力查询必须到达假 Gateway
//   tcp       同上,地址是 127.0.0.1:<端口>
//   missing   PINSHUO_GATEWAY_ADDR 未设置:插件必须拒绝加载,错误必须写入日志,假 Gateway 不得收到任何请求
//   invalid   PINSHUO_GATEWAY_ADDR=localhost:50051(不是可接受的写法):同 missing
// 构建目录里要有 pinshuo.conf(CMake 生成,库路径为绝对路径)和 inputmethod/pinshuo.conf。退出码 0 表示该模式全部断言通过,1 表示有断言失败。
#include <fcitx/addonmanager.h>
#include <fcitx/instance.h>

#include <fcntl.h>
#include <unistd.h>

#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <memory>
#include <sstream>
#include <string>

#include "fake-gateway.h"
#include "gateway-address.h"
#include "watchdog.h"

namespace {

using pinshuo::test::FakeGateway;

int failures = 0;

void check(bool ok, const std::string &what) {
    std::cout << (ok ? "PASS " : "FAIL ") << what << "\n";
    if (!ok) ++failures;
}

bool contains(const std::string &text, const std::string &needle) { return text.find(needle) != std::string::npos; }

std::string readFile(const std::string &path) {
    std::ifstream in(path);
    std::stringstream text;
    text << in.rdbuf();
    return text.str();
}

// fcitx5 写日志到 stderr。加载期间把 fd 2 指向文件,之后由本进程读取检查。
class StderrCapture {
public:
    explicit StderrCapture(const std::string &path) {
        std::fflush(stderr);
        saved_ = dup(STDERR_FILENO);
        const int fd = open(path.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0600);
        if (fd >= 0) {
            dup2(fd, STDERR_FILENO);
            close(fd);
        }
    }
    ~StderrCapture() { restore(); }
    void restore() {
        if (saved_ < 0) return;
        std::fflush(stderr);
        dup2(saved_, STDERR_FILENO);
        close(saved_);
        saved_ = -1;
    }

private:
    int saved_ = -1;
};

int runParseChecks() {
    struct Case {
        const char *label;
        const char *raw; // nullptr 表示未设置
        bool valid;
        const char *target;
    };
    const Case cases[] = {
        {"unix socket", "unix:/run/pinshuo/gateway.sock", true, "unix:/run/pinshuo/gateway.sock"},
        {"loopback port", "127.0.0.1:50051", true, "127.0.0.1:50051"},
        {"loopback lowest port", "127.0.0.1:1", true, "127.0.0.1:1"},
        {"loopback highest port", "127.0.0.1:65535", true, "127.0.0.1:65535"},
        {"unset", nullptr, false, ""},
        {"empty", "", false, ""},
        {"unix without path", "unix:", false, ""},
        {"unix relative path", "unix:relative.sock", false, ""},
        {"host name", "localhost:50051", false, ""},
        {"port zero", "127.0.0.1:0", false, ""},
        {"port too large", "127.0.0.1:65536", false, ""},
        {"no port", "127.0.0.1:", false, ""},
        {"port not digits", "127.0.0.1:5005a", false, ""},
        {"URL form", "http://127.0.0.1:50051", false, ""},
        {"leading space", " 127.0.0.1:50051", false, ""},
    };
    for (const Case &c : cases) {
        pinshuo::GatewayAddress address;
        std::string error;
        const bool ok = pinshuo::parseGatewayAddress(c.raw, &address, &error);
        const std::string what = std::string("parse ") + c.label;
        if (c.valid) {
            check(ok && address.target == c.target, what + " is accepted as " + c.target);
        } else {
            check(!ok && !error.empty(), what + " is rejected with a message");
        }
    }
    return failures == 0 ? 0 : 1;
}

int runLoad(const std::string &mode, const std::string &buildDir) {
    char tmpl[] = "/tmp/pinshuo-load.XXXXXX";
    if (mkdtemp(tmpl) == nullptr) {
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
    // 只让 fcitx5 看到本次测试的插件配置,不读用户自己的 fcitx5 设置。
    std::filesystem::copy_file(std::filesystem::path(buildDir) / "pinshuo.conf", data / "fcitx5" / "addon" / "pinshuo.conf");
    // 输入法条目(inputmethod/pinshuo.conf):fcitx5 据此把插件列为输入法。没有它,插件只是个普通附加组件。
    std::filesystem::copy_file(std::filesystem::path(buildDir) / "inputmethod" / "pinshuo.conf", data / "fcitx5" / "inputmethod" / "pinshuo.conf");
    setenv("HOME", home.c_str(), 1);
    setenv("XDG_CONFIG_HOME", config.c_str(), 1);
    setenv("XDG_DATA_HOME", data.c_str(), 1);
    setenv("XDG_CACHE_HOME", cache.c_str(), 1);
    setenv("XDG_RUNTIME_DIR", runtime.c_str(), 1);

    // 假 Gateway 在每个模式里都运行,这样"没有请求到达"的断言才有意义。
    std::unique_ptr<FakeGateway> gateway =
        mode == "tcp" ? FakeGateway::StartLoopback() : FakeGateway::StartUnix((scratch / "gateway.sock").string());
    if (!gateway) {
        std::cout << "FAIL fake Gateway did not start\n";
        return 1;
    }
    if (mode == "unix" || mode == "tcp") {
        setenv(pinshuo::kGatewayAddrEnv, gateway->target().c_str(), 1);
    } else if (mode == "invalid") {
        setenv(pinshuo::kGatewayAddrEnv, "localhost:50051", 1);
    } else {
        unsetenv(pinshuo::kGatewayAddrEnv);
    }

    const std::string logPath = (scratch / "fcitx.log").string();
    bool addonLoaded = false;
    {
        StderrCapture capture(logPath);
        char program[] = "plugin-load-harness";
        char daemon[] = "-D";
        char *args[] = {program, daemon, nullptr};
        fcitx::Instance instance(2, args);
        // 宿主必须先注册默认加载器,插件才会被加载(与 taijie-ime 的 harness 相同)。
        instance.addonManager().registerDefaultLoader(nullptr);
        instance.eventDispatcher().schedule([&]() {
            addonLoaded = instance.addonManager().addon("pinshuo", false) != nullptr;
            instance.exit();
        });
        pinshuo::test::armWatchdog(60); // 事件循环有上限,卡住时报 FAIL 并退出
        instance.exec();
        pinshuo::test::disarmWatchdog();
    }
    const std::string log = readFile(logPath);
    const int requests = gateway->capabilityRequests();

    if (mode == "unix" || mode == "tcp") {
        check(addonLoaded, "fcitx5 loaded the pinshuo addon");
        check(contains(log, "pinshuo: loaded"), "the addon's initialisation ran (log line)");
        check(requests == 1, "the fake Gateway received exactly one GetCapabilities request (got " + std::to_string(requests) + ")");
        check(contains(log, "CAPABILITY_PINYIN=SERVICE_STATE_AVAILABLE") && contains(log, "CAPABILITY_SPEECH=SERVICE_STATE_DEGRADED"),
              "the addon decoded the Gateway's capability answer");
    } else {
        check(!addonLoaded, "fcitx5 did not load the pinshuo addon");
        check(contains(log, "pinshuo: not loaded:") && contains(log, pinshuo::kGatewayAddrEnv),
              "the load error names PINSHUO_GATEWAY_ADDR");
        check(!contains(log, "pinshuo: loaded"), "the addon's initialisation did not run");
        check(requests == 0, "no request reached the fake Gateway (got " + std::to_string(requests) + ")");
    }

    if (failures > 0) {
        std::cout << "--- fcitx5 log ---\n" << log << "--- end of log ---\n";
    }
    gateway.reset();
    std::error_code ignored;
    std::filesystem::remove_all(scratch, ignored);
    return failures == 0 ? 0 : 1;
}

} // namespace

int main(int argc, char **argv) {
    if (argc != 3) {
        std::cerr << "usage: plugin-load-harness <parse|unix|tcp|missing|invalid> <build-dir>\n";
        return 2;
    }
    const std::string mode = argv[1];
    if (mode == "parse") return runParseChecks();
    if (mode == "unix" || mode == "tcp" || mode == "missing" || mode == "invalid") return runLoad(mode, argv[2]);
    std::cerr << "unknown mode: " << mode << "\n";
    return 2;
}
