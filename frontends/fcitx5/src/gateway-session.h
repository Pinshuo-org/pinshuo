// 一个输入上下文在 Gateway 上的会话:会话 id 的打开、遗忘和关闭,以及拼音和语音之间要互相知道的几个标志。
//
// 这一层不依赖任何输入法框架(fcitx5、IBus 都用它)。拼音和语音共用同一个 GatewaySession:Gateway 的拼音与语音互斥
// 发生在同一个会话内部(决策 0004),所以同一输入上下文里的两个能力不能各开一个会话。
//
// 拼音插件和语音插件是两个独立加载的插件(fcitx5),它们之间没有别的通道,所以"拼音有没有组合"、"语音是否进行中"
// 这两个互斥所需的事实也放在这里。两个插件通过 SessionTable 按输入上下文拿到同一个对象(它们链接同一个 libpinshuo_core.so)。
//
// 线程:所有方法都在框架的主线程上调用。
#pragma once

#include <cstdint>
#include <functional>
#include <memory>
#include <mutex>
#include <string>
#include <unordered_map>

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
    // 没有会话时什么也不做。只有一个使用者时直接用它;有多个使用者时用 SessionLease,由最后一个放手的关闭。
    void close(bool resetPinyinFirst);

    // 使用者计数。SessionLease 是它的 RAII 包装:最后一个使用者放手时关闭会话(不带 PinyinReset,
    // 拼音一侧在放手前自己重置组合)。
    void retain() { ++users_; }
    void release();
    int users() const { return users_; }

    // 拼音有组合。拼音一侧写,语音一侧读:组合中语音键交还应用(Gateway 也会拒绝:PINYIN_COMPOSING)。
    bool pinyinComposing() const { return pinyinComposing_; }
    void setPinyinComposing(bool composing) { pinyinComposing_ = composing; }
    // 语音段进行中。语音一侧写,拼音一侧读:语音中拼音键不处理(Gateway 也会拒绝:SPEECH_IN_PROGRESS)。
    bool voiceActive() const { return voiceActive_; }
    void setVoiceActive(bool active) { voiceActive_ = active; }
    // Gateway 通过语音事件流告知拼音组合丢失了:语音一侧调用 notifyCompositionLost,拼音一侧注册的处理函数
    // 清空自己的组合和候选窗。拼音插件没加载(没人注册)时什么也不发生。处理函数要在拼音一侧销毁前清除。
    void setCompositionLostHandler(std::function<void()> handler) { compositionLostHandler_ = std::move(handler); }
    void notifyCompositionLost() {
        if (compositionLostHandler_) compositionLostHandler_();
    }

    // 输入面板的"版本":拼音每次重画面板都加一。语音记下自己画短提示时的版本,版本变了说明面板已被拼音重画,
    // 提示不再有效(两个插件之间没有别的通道)。
    uint64_t panelEpoch() const { return panelEpoch_; }
    void bumpPanelEpoch() { ++panelEpoch_; }

private:
    std::shared_ptr<PinyinClient> client_;
    std::function<void(const std::string &)> warn_;
    std::string id_; // 空表示没有打开的会话
    int users_ = 0;
    bool pinyinComposing_ = false;
    bool voiceActive_ = false;
    uint64_t panelEpoch_ = 0;
    std::function<void()> compositionLostHandler_;
};

// 一个使用者对会话的占用。acquire() 幂等;reset() 或析构时放手,最后一个放手的关闭会话。
class SessionLease {
public:
    explicit SessionLease(GatewaySession &session) : session_(&session) {}
    ~SessionLease() { reset(); }

    SessionLease(const SessionLease &) = delete;
    SessionLease &operator=(const SessionLease &) = delete;

    void acquire() {
        if (held_) return;
        session_->retain();
        held_ = true;
    }
    void reset() {
        if (!held_) return;
        held_ = false;
        session_->release();
    }
    bool held() const { return held_; }

private:
    GatewaySession *session_;
    bool held_ = false;
};

// 按输入上下文共享会话。key 是框架给的、在输入上下文存活期间唯一的指针(fcitx5 用 InputContext 的地址)。
// 同一个 key 的所有使用者拿到同一个 GatewaySession;所有使用者都放手销毁后,表里的项自然失效。
// 表在 libpinshuo_core.so 里,进程内只有一份,所以同一个进程里的两个插件看到同一张表。
class SessionTable {
public:
    static SessionTable &instance();

    // 取这个 key 的会话;还没有就用 client 和 warn 新建一个(不打开)。已有会话时 client 和 warn 被忽略。
    std::shared_ptr<GatewaySession> acquire(const void *key, const std::shared_ptr<PinyinClient> &client,
                                            const std::function<void(const std::string &)> &warn);

private:
    std::mutex mu_;
    std::unordered_map<const void *, std::weak_ptr<GatewaySession>> sessions_;
};

} // namespace pinshuo
