// 假界面辅助进程的可执行文件:`fake-helper-server --listen <socket>`,用来测前端"拉起辅助进程"这一步。
// 启动后在 <socket>.pid 里写自己的进程号(测试据此收拾),收到 SIGTERM 退出。
#include <csignal>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <string>
#include <unistd.h>

#include "fake-helper.h"

int main(int argc, char **argv) {
    std::string socket;
    for (int i = 1; i + 1 < argc; ++i) {
        if (std::strcmp(argv[i], "--listen") == 0) socket = argv[i + 1];
    }
    if (socket.empty()) return 2;
    auto helper = pinshuo::test::FakeHelper::Start(socket);
    if (!helper) return 1;
    std::ofstream(socket + ".pid") << getpid() << "\n";
    sigset_t set;
    sigemptyset(&set);
    sigaddset(&set, SIGTERM);
    sigprocmask(SIG_BLOCK, &set, nullptr);
    int sig = 0;
    sigwait(&set, &sig);
    return 0;
}
