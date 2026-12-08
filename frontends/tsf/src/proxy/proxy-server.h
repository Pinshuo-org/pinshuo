// 代理进程的服务端:监听命名管道,每个 DLL 连接一个 Connection,在 MainLoop 的线程上驱动 PinyinController。
// 可执行文件 pinshuo-proxy.exe 和管道级测试共用它。
#pragma once

#ifndef _WIN32
#error "proxy-server.h is Windows-only"
#endif

#include <atomic>
#include <memory>
#include <string>
#include <thread>

#include "main-loop.h"
#include "pinyin-client.h"

namespace pinshuo::tsf {

class ProxyServer {
public:
    // pipeName 为空时用当前用户的默认管道名。
    ProxyServer(MainLoop &loop, std::shared_ptr<pinshuo::PinyinClient> client, std::wstring pipeName = std::wstring());
    ~ProxyServer();

    // 创建第一个管道实例并开始接受连接。管道名已被别的进程占用时返回 false(*error 给原因)。
    bool start(std::string *error);
    void stop();

private:
    void acceptLoop();

    MainLoop &loop_;
    std::shared_ptr<pinshuo::PinyinClient> client_;
    std::wstring pipeName_;
    void *firstPipe_ = nullptr; // HANDLE,start() 里创建,交给 acceptLoop 的第一轮
    void *stopEvent_ = nullptr; // HANDLE
    std::atomic<bool> stopping_{false};
    std::thread acceptor_;
};

} // namespace pinshuo::tsf
