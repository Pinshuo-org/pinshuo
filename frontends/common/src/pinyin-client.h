// 拼音的 gRPC 调用:在 GatewayConnection 的 ClientService stub 上做同步调用,覆盖 client.proto 的
// OpenSession、CloseSession、PinyinKey、PinyinSelect、PinyinReset。翻页不调用 PinyinPage:PgUp、PgDn 按 Gateway
// 的键路径作为 PinyinKey(0x21、0x22)发送(见 pinyin-engine.cpp 的 keyEvent)。
//
// 每次调用都有截止时间(超时即返回 Transport 失败)。这是主线程不会卡死的保证:fcitx5 的事件循环最多等一个超时长度。
// 选择同步加短超时而不是异步,理由见 frontends/fcitx5/README.md 的"设计决定"。
//
// 这一层不依赖 fcitx5。输入逻辑在 pinyin-engine.*。
#pragma once

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <functional>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include <grpcpp/client_context.h>

#include "client/client.grpc.pb.h"
#include "gateway-connection.h"

namespace pinshuo {

// CandidatePage 的前端副本。texts 只有当前页(Gateway 决定每页多少个,page_size 回显)。
struct CandidatePageView {
    uint64_t snapshot = 0;
    uint32_t pageIndex = 0;
    uint32_t pageCount = 0;
    uint32_t pageSize = 0;
    uint32_t total = 0;
    std::vector<std::string> texts;
    uint32_t highlightInPage = 0;
    // 多拼音后端(决策 0014)的来源信息;单后端时为空。sources 与 texts 等长才有效,长度不符当作没有。
    std::vector<std::vector<std::string>> sources;
    struct Lane {
        std::string engineId;
        bool active = false; // 这一段组合里仍在参与
    };
    std::vector<Lane> lanes;
    client::v1::PreferredReason preferred = client::v1::PREFERRED_REASON_UNSPECIFIED;
};

// 把协议里的 CandidatePage 转成前端副本(拼音结果和 PinyinEvents 的更新共用)。
CandidatePageView candidatePageView(const client::v1::CandidatePage &page);

// PinyinResult 的前端副本。
struct PinyinReply {
    client::v1::PinyinOutcome outcome = client::v1::PINYIN_OUTCOME_UNHANDLED;
    std::string commitText;
    std::string preedit;
    uint32_t cursor = 0;
    bool hasPage = false;
    CandidatePageView page;
    bool compositionLost = false;
};

// 一次调用的结果。
//   Ok         拿到了业务结果(包括 UNHANDLED、COMPOSING 等拼音结果)。
//   Transport  gRPC 层失败:连不上、超时、后端断开等。
//   Business   Gateway 返回了 ClientError(例如 CAPABILITY_UNAVAILABLE、UNKNOWN_SESSION)。
struct CallResult {
    enum class Kind { Ok, Transport, Business };
    Kind kind = Kind::Ok;
    client::v1::ClientErrorCode errorCode = client::v1::CLIENT_ERROR_CODE_UNSPECIFIED;
    // 只含方法名与状态码或错误码,不含识别文字、拼音和 Gateway 的错误说明(日志用)。
    std::string detail;

    bool ok() const { return kind == Kind::Ok; }
};

// 会话事件服务端流(SessionEvents):在后台线程持续读取事件并回调。
// 销毁或 stop() 时通过 ClientContext::TryCancel() 中断阻塞读并汇合线程。
class SessionEventStream {
public:
    using EventCallback = std::function<void(const client::v1::SessionEvent &)>;
    using EndCallback = std::function<void(bool ok)>;

    SessionEventStream(GatewayConnection &connection, const std::string &sessionId, EventCallback onEvent, EndCallback onEnd);
    ~SessionEventStream();

    SessionEventStream(const SessionEventStream &) = delete;
    SessionEventStream &operator=(const SessionEventStream &) = delete;

    // 等待流完成初始响应头/事件到达,确保 Gateway 已登记事件流后再发 SpeechPress。
    bool waitReady(std::chrono::milliseconds timeout);
    void stop();

private:
    void run(GatewayConnection &connection, std::string sessionId);

    EventCallback onEvent_;
    EndCallback onEnd_;
    std::unique_ptr<grpc::ClientContext> context_;
    std::atomic<bool> stopped_{false};
    std::mutex mu_;
    std::condition_variable cv_;
    bool ready_ = false;
    bool openOk_ = false;
    std::thread thread_;
};

// 拼音事件服务端流(PinyinEvents):与语音的 SessionEvents 分开,只推拼音自己的事件(候选在后台整合后的更新、
// 组合丢弃)。在后台线程持续读取并回调;销毁或 stop() 时 TryCancel 中断阻塞读并汇合线程。
// Gateway 开流时不推初始事件,所以没有 waitReady:流登记得晚一点也不丢事件(组合丢弃在登记前发生时,
// 会留到下一次按键或选词的结果里告知)。Gateway 不认识这个 RPC(老版本)时流直接结束,onEnd(false),
// 此时组合丢弃仍走语音的 SessionEvents。
class PinyinEventStream {
public:
    using EventCallback = std::function<void(const client::v1::PinyinEvent &)>;
    using EndCallback = std::function<void(bool ok)>;

    PinyinEventStream(GatewayConnection &connection, const std::string &sessionId, EventCallback onEvent, EndCallback onEnd);
    ~PinyinEventStream();

    PinyinEventStream(const PinyinEventStream &) = delete;
    PinyinEventStream &operator=(const PinyinEventStream &) = delete;

    void stop();

private:
    void run(GatewayConnection &connection, std::string sessionId);

    EventCallback onEvent_;
    EndCallback onEnd_;
    std::unique_ptr<grpc::ClientContext> context_;
    std::atomic<bool> stopped_{false};
    std::thread thread_;
};

class PinyinClient {
public:
    PinyinClient(GatewayConnection connection, std::chrono::milliseconds timeout,
                 std::chrono::milliseconds speechTimeout = std::chrono::milliseconds{1500});

    // 成功时写入 *sessionId;失败时 *sessionId 不变。
    CallResult openSession(std::string *sessionId);
    CallResult closeSession(const std::string &sessionId);
    CallResult pinyinKey(const std::string &sessionId, uint32_t virtualKey, PinyinReply *reply);
    // 数字键选词:indexInPage 是页内下标,snapshot 为 0 时 Gateway 不校验快照。
    CallResult pinyinSelect(const std::string &sessionId, uint32_t indexInPage, uint64_t snapshot, PinyinReply *reply);
    CallResult pinyinReset(const std::string &sessionId);

    // engines 是这次按下的引擎偏好(见 speech-engines.h),空表示没有偏好。
    CallResult speechPress(const std::string &sessionId, const std::vector<std::string> &engines = {});
    CallResult speechRelease(const std::string &sessionId);
    CallResult speechCancel(const std::string &sessionId);
    // 多引擎选择卡:MOVE 移动高亮到 index(停止倒计时),CONFIRM 确认 index。choiceId 必须是 SpeechChoice 给的那个。
    CallResult speechChoose(const std::string &sessionId, uint64_t choiceId, client::v1::ChooseAction action, uint32_t index);

    GatewayConnection &connection() { return connection_; }

private:
    std::chrono::system_clock::time_point deadline() const;
    std::chrono::system_clock::time_point speechDeadline() const;

    GatewayConnection connection_;
    std::chrono::milliseconds timeout_;
    std::chrono::milliseconds speechTimeout_;
};

} // namespace pinshuo
