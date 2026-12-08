// 插件加载测试:两个插件(pinshuo 和 pinshuo-voice)在进程内 fcitx5 里加载,共用 Rust 核心里的一个实例。
// 地址解析本身(unix:/绝对路径、127.0.0.1:端口、拒绝别的写法)在核心的 Rust 测试里(frontends/core,GatewayAddress),这里测壳和核心接起来之后的行为。
//
// 用法:load-harness <模式> <构建目录> [--installed]
//   unix     PINSHUO_GATEWAY_ADDR=unix:<假 Gateway 的 socket>:两个插件都加载,拼音插件的一次能力查询到达假 Gateway,进程里只有一份核心
//   tcp      同上,地址是 127.0.0.1:<端口>
//   missing  PINSHUO_GATEWAY_ADDR 未设置:两个插件都拒绝加载,错误写进日志,假 Gateway 不收到任何请求
//   invalid  PINSHUO_GATEWAY_ADDR=localhost:50051(不是可接受的写法):同 missing
//   voice-only / pinyin-only  只装了一个插件的包(安装检查用):该加载的加载,另一个不在;语音单装不查能力,拼音单装查一次
//   down     地址合法但没有 Gateway 在听:插件照常加载(能力未知只是警告),加载在期限内完成
#include "harness.h"

#include <arpa/inet.h>
#include <dlfcn.h>
#include <netinet/in.h>
#include <sys/socket.h>

namespace {
using namespace pt;

int freePort() {
    const int fd = socket(AF_INET, SOCK_STREAM, 0);
    sockaddr_in a{};
    a.sin_family = AF_INET;
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    socklen_t len = sizeof a;
    bind(fd, reinterpret_cast<sockaddr *>(&a), sizeof a);
    getsockname(fd, reinterpret_cast<sockaddr *>(&a), &len);
    close(fd);
    return ntohs(a.sin_port);
}

// 进程里映射了几份核心库(按路径去重)。
std::set<std::string> mappedCores() {
    std::set<std::string> paths;
    std::istringstream maps(slurp("/proc/self/maps"));
    for (std::string line; std::getline(maps, line);) {
        const size_t slash = line.find('/');
        if (slash != std::string::npos && has(line, "libpinshuo_fcitx5_core.so")) paths.insert(line.substr(slash));
    }
    return paths;
}

// 两个插件拿到的是不是同一个核心:库只映射一份,再从已加载的那份里取两次,编号相同。
void checkOneCore() {
    const auto paths = mappedCores();
    check(paths.size() == 1, "exactly one copy of the Rust core is mapped in the process (both addons link the same file)");
    if (paths.empty()) return;
    void *lib = dlopen(paths.begin()->c_str(), RTLD_NOLOAD | RTLD_LAZY);
    check(lib != nullptr, "the mapped core is the one the addons loaded");
    if (!lib) return;
    using Acquire = void *(*)(char *, size_t);
    using Release = void (*)(void *);
    using Id = uint64_t (*)(const void *);
    auto acquire = reinterpret_cast<Acquire>(dlsym(lib, "pinshuo_core_acquire"));
    auto release = reinterpret_cast<Release>(dlsym(lib, "pinshuo_core_release"));
    auto id = reinterpret_cast<Id>(dlsym(lib, "pinshuo_core_instance_id"));
    if (!acquire || !release || !id) return check(false, "the core exports its ABI");
    char err[128] = {};
    void *a = acquire(err, sizeof err), *b = acquire(err, sizeof err);
    check(a != nullptr && a == b && id(a) == id(b) && id(a) != 0, "a further acquire returns the same core instance the addons use");
    release(a);
    release(b);
    dlclose(lib);
}
} // namespace

int main(int argc, char **argv) {
    if (argc < 3) {
        std::cerr << "usage: load-harness <unix|tcp|missing|invalid|down|voice-only|pinyin-only> <build-dir> [--installed]\n";
        return 2;
    }
    const std::string mode = argv[1];
    if (mode != "unix" && mode != "tcp" && mode != "missing" && mode != "invalid" && mode != "down" && mode != "voice-only" && mode != "pinyin-only") {
        std::cerr << "unknown mode: " << mode << "\n";
        return 2;
    }
    Sandbox box(argv[2], argc > 3 && std::string(argv[3]) == "--installed");
    std::unique_ptr<Gateway> gateway;
    const bool serving = mode != "down";
    if (serving) {
        gateway = std::make_unique<Gateway>(box.dir, mode == "tcp", mode == "tcp" ? freePort() : 0);
        if (!gateway->ready()) {
            std::cout << "FAIL the fake Gateway did not start\n";
            return 1;
        }
    }
    if (mode == "unix" || mode == "tcp" || mode == "voice-only" || mode == "pinyin-only") setenv("PINSHUO_GATEWAY_ADDR", gateway->target().c_str(), 1);
    else if (mode == "invalid") setenv("PINSHUO_GATEWAY_ADDR", "localhost:50051", 1);
    else if (mode == "down") setenv("PINSHUO_GATEWAY_ADDR", ("unix:" + (box.dir / "nobody-listens.sock").string()).c_str(), 1);
    else unsetenv("PINSHUO_GATEWAY_ADDR");

    Ctx ctx;
    ctx.gw = gateway.get();
    bool pinyin = false, voice = false;
    const long long start = nowMs();
    const std::string fcitxLog = runSteps(
        ctx, box.dir,
        {{0, [&](Ctx &c) {
              pinyin = c.instance->addonManager().addon("pinshuo", false) != nullptr;
              voice = c.instance->addonManager().addon("pinshuo-voice", false) != nullptr;
              if (pinyin && voice) checkOneCore();
          }}},
        nullptr, false);
    const long long took = nowMs() - start;
    const std::string gw = ctx.gwlog();

    if (mode == "unix" || mode == "tcp") {
        check(pinyin && voice, "both addons (pinshuo, pinshuo-voice) were loaded");
        check(has(fcitxLog, "pinshuo: loaded") && has(fcitxLog, "pinshuo-voice: loaded"), "both addons logged that they loaded");
        check(count(gw, "GetCapabilities") == 1, "the pinyin addon's one capability query reached the fake Gateway (and only one)");
        check(has(fcitxLog, "gateway capabilities CAPABILITY_PINYIN=SERVICE_STATE_AVAILABLE"), "the log shows the Gateway's answer for pinyin");
        check(has(fcitxLog, "voiceKey="), "the voice addon logged its hotkey name");
        check(!has(fcitxLog, "internal error"), "no panic was caught in the core");
    } else if (mode == "voice-only") {
        check(voice && !pinyin, "only the voice addon is on the system and it loads on its own");
        check(has(fcitxLog, "pinshuo-voice: loaded"), "the voice addon logged that it loaded");
        check(count(gw, "GetCapabilities") == 0, "voice alone sends no capability query (only the pinyin addon asks)");
        check(!has(fcitxLog, "internal error"), "no panic was caught in the core");
    } else if (mode == "pinyin-only") {
        check(pinyin && !voice, "only the pinyin addon is on the system and it loads on its own");
        check(has(fcitxLog, "pinshuo: loaded") && count(gw, "GetCapabilities") == 1, "the pinyin addon loaded and asked the Gateway once");
        check(!has(fcitxLog, "internal error"), "no panic was caught in the core");
    } else if (mode == "down") {
        check(pinyin && voice, "both addons were loaded although no Gateway answers");
        check(has(fcitxLog, "pinshuo: gateway capabilities unknown"), "the unknown capability state is logged as a warning, not a failure");
        check(took < 8000, "loading returned within the bounded wait (took " + std::to_string(took) + " ms)");
    } else {
        check(!pinyin && !voice, "both addons refused to load");
        check(has(fcitxLog, "pinshuo: not loaded:") && has(fcitxLog, "pinshuo-voice: not loaded:"), "each refusal is logged with a reason");
        check(has(fcitxLog, "PINSHUO_GATEWAY_ADDR"), "the reason names the environment variable");
        check(gw.empty(), "the fake Gateway received no request");
    }
    if (failures > 0) std::cout << "--- fcitx5 log ---\n" << fcitxLog << "--- gateway log ---\n" << gw << "--- end ---\n";
    std::cout << "load " << mode << (failures == 0 ? ": passed" : ": " + std::to_string(failures) + " failure(s)") << "\n";
    return failures == 0 ? 0 : 1;
}
