// 一个输入上下文在 Gateway 上的会话:会话 id 的打开、遗忘和关闭。
//
// 这一层不依赖任何输入法框架(fcitx5、IBus 都用它)。拼音和语音共用同一个 GatewaySession:Gateway 的拼音与语音互斥
// 发生在同一个会话内部(决策 0004),所以同一输入上下文里的两个能力不能各开一个会话。
#pragma once

#include <functional>
#include <memory>
#include <string>

#include "pinyin-client.h"

namespace pinshuo {

class GatewaySession {
public:
    // warn 收到的是只含方法名与状态码的短说明(不含识别文字和拼音),由适配层写进框架自己的日志。
    GatewaySession(std::shared_ptr<PinyinClient> client, std::function<void(const std::string &)> warn);

    PinyinClient &client() { return *client_; }
    const std::string &id() const { return id_; }
    bool isOpen() const { return !id_.empty(); }

    // 还没有会话就打开一个。失败返回 false(已通过 warn 记录)。
    bool ensureOpen();
    // Gateway 不再认得这个会话(UNKNOWN_SESSION):只忘掉 id,不发请求。下一次 ensureOpen 会重新打开。
    void forget() { id_.clear(); }
    // 关闭会话。resetPinyinFirst 为真时先 PinyinReset(组合还在),再 CloseSession;Gateway 会一并释放语音。
    // 没有会话时什么也不做。
    void close(bool resetPinyinFirst);

private:
    std::shared_ptr<PinyinClient> client_;
    std::function<void(const std::string &)> warn_;
    std::string id_; // 空表示没有打开的会话
};

} // namespace pinshuo
