// 测试侧的时间上限。fcitx5 的 instance.exec() 只在场景调用 exit() 后才返回,这个等待本身没有上限。
// 这里用 SIGALRM 给每个测试进程定一个上限:到时间还没有结束,就写一行 FAIL 并以 1 退出,不等外层脚本的超时。
// 处理函数只调用异步信号安全的 write 和 _exit。
#pragma once

#include <csignal>
#include <unistd.h>

namespace pinshuo {
namespace test {

// 超时时的处理函数。
inline void onWatchdogTimeout(int) {
    static const char message[] = "FAIL watchdog: the test did not finish within its time limit\n";
    const ssize_t ignored = write(STDOUT_FILENO, message, sizeof message - 1);
    (void)ignored;
    _exit(1);
}

// 在进入事件循环之前调用。seconds 秒后仍未调用 disarmWatchdog 则超时退出。
inline void armWatchdog(unsigned seconds) {
    std::signal(SIGALRM, onWatchdogTimeout);
    alarm(seconds);
}

// 事件循环正常返回后调用,取消上限。
inline void disarmWatchdog() { alarm(0); }

} // namespace test
} // namespace pinshuo
