// 测试用假 Gateway:一个 C++ gRPC ClientService 服务端,可脚本化每个 rpc 的应答。
//
// 脚本是 FIFO 队列:每次调用取队列头的一项作为应答,并记录请求(方法名、会话、虚拟键、页内下标、快照、翻页方向、
// 选择卡的 choice_id、动作和下标)。
// 队列为空时该 rpc 返回 UNIMPLEMENTED,于是测试里多余的调用会失败,而不是静默通过。
// GetCapabilities 没有队列:固定应答(拼音 AVAILABLE、语音 DEGRADED),插件加载测试据此确认前端真的解码了回答。
//
// 等待有上限:Scripted::delay 只用于测试超时,测试里不超过 2 秒;析构时的关闭有截止时间。
#pragma once

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include <grpcpp/server.h>

#include "client/client.grpc.pb.h"

namespace pinshuo {
namespace test {

// 一次脚本化的应答。status 非 OK 时返回传输层错误(例如 UNAVAILABLE);delay 让服务端先睡一会儿再答。
template <typename Resp>
struct Scripted {
    grpc::Status status;
    Resp response;
    std::chrono::milliseconds delay{0};
};

template <typename Resp>
class Script {
public:
    void push(Scripted<Resp> item) {
        std::lock_guard<std::mutex> lock(mu_);
        queue_.push_back(std::move(item));
    }
    bool pop(Scripted<Resp> *out) {
        std::lock_guard<std::mutex> lock(mu_);
        if (queue_.empty()) return false;
        *out = std::move(queue_.front());
        queue_.pop_front();
        return true;
    }
    size_t size() {
        std::lock_guard<std::mutex> lock(mu_);
        return queue_.size();
    }

private:
    std::mutex mu_;
    std::deque<Scripted<Resp>> queue_;
};

// 服务端收到的一次请求(只记录测试需要的字段)。
struct Call {
    std::string method;
    std::string sessionId;
    uint32_t virtualKey = 0;
    uint32_t indexInPage = 0;
    uint64_t snapshot = 0;
    bool previous = false;
    uint64_t choiceId = 0; // SpeechChoose
    int action = 0;        // SpeechChoose:client::v1::ChooseAction
    uint32_t index = 0;    // SpeechChoose 的 index
    std::vector<std::string> speechEngines; // SpeechPress 带来的引擎偏好(空表示没有)
    uint64_t seq = 0; // 到达序号,从 1 起,跨所有方法;由 record() 填写,用于断言先后顺序
};

class FakeGateway final : public client::v1::ClientService::Service {
public:
    ~FakeGateway() override;

    // 监听 Unix socket(socketPath 为绝对路径)。失败返回 nullptr。
    static std::unique_ptr<FakeGateway> StartUnix(const std::string &socketPath);
    // 监听 127.0.0.1 的一个临时端口。失败返回 nullptr。
    static std::unique_ptr<FakeGateway> StartLoopback();

    // 前端应当使用的地址,和 PINSHUO_GATEWAY_ADDR 同形:"unix:/path" 或 "127.0.0.1:port"。
    const std::string &target() const { return target_; }
    int capabilityRequests() const { return capabilityRequests_.load(); }

    // 收到的请求的副本,按到达顺序。
    std::vector<Call> calls();
    // 某个方法收到的次数。
    int count(const std::string &method);

    Script<client::v1::OpenSessionResponse> openSession;
    Script<client::v1::CloseSessionResponse> closeSession;
    Script<client::v1::PinyinKeyResponse> pinyinKey;
    Script<client::v1::PinyinPageResponse> pinyinPage;
    Script<client::v1::PinyinSelectResponse> pinyinSelect;
    Script<client::v1::PinyinResetResponse> pinyinReset;
    Script<client::v1::SpeechPressResponse> speechPress;
    Script<client::v1::SpeechReleaseResponse> speechRelease;
    Script<client::v1::SpeechCancelResponse> speechCancel;
    Script<client::v1::SpeechChooseResponse> speechChoose;

    void pushEvent(client::v1::SessionEvent event);
    void closeEvents();
    // 拼音事件流(PinyinEvents):与 SessionEvents 分开的另一条队列。开流时不推初始事件(与真的 Gateway 一样)。
    void pushPinyinEvent(client::v1::PinyinEvent event);
    void closePinyinEvents();

    // 状态监视(WatchStatus):每条流先收到最近一次推送的状态(没有就等),之后每次 pushStatus 都收到最新的一条
    // (快速连推时可能合并,和真的 Gateway 一样只保证最终状态)。closeStatus 关掉当前所有流(模拟 Gateway 退出),
    // 之后的新流照常工作。watchUnimplemented 为真时 WatchStatus 返回 UNIMPLEMENTED(模拟老的 Gateway)。
    void pushStatus(client::v1::StatusOverview status);
    void closeStatus();
    int watchStreams() const { return watchStreams_.load(); }
    std::atomic<bool> watchUnimplemented{false};

    grpc::Status GetCapabilities(grpc::ServerContext *context, const client::v1::GetCapabilitiesRequest *request,
                                 client::v1::GetCapabilitiesResponse *response) override;
    grpc::Status OpenSession(grpc::ServerContext *context, const client::v1::OpenSessionRequest *request,
                             client::v1::OpenSessionResponse *response) override;
    grpc::Status CloseSession(grpc::ServerContext *context, const client::v1::CloseSessionRequest *request,
                              client::v1::CloseSessionResponse *response) override;
    grpc::Status PinyinKey(grpc::ServerContext *context, const client::v1::PinyinKeyRequest *request,
                           client::v1::PinyinKeyResponse *response) override;
    grpc::Status PinyinPage(grpc::ServerContext *context, const client::v1::PinyinPageRequest *request,
                            client::v1::PinyinPageResponse *response) override;
    grpc::Status PinyinSelect(grpc::ServerContext *context, const client::v1::PinyinSelectRequest *request,
                              client::v1::PinyinSelectResponse *response) override;
    grpc::Status PinyinReset(grpc::ServerContext *context, const client::v1::PinyinResetRequest *request,
                             client::v1::PinyinResetResponse *response) override;
    grpc::Status SpeechPress(grpc::ServerContext *context, const client::v1::SpeechPressRequest *request,
                             client::v1::SpeechPressResponse *response) override;
    grpc::Status SpeechRelease(grpc::ServerContext *context, const client::v1::SpeechReleaseRequest *request,
                               client::v1::SpeechReleaseResponse *response) override;
    grpc::Status SpeechCancel(grpc::ServerContext *context, const client::v1::SpeechCancelRequest *request,
                              client::v1::SpeechCancelResponse *response) override;
    grpc::Status SpeechChoose(grpc::ServerContext *context, const client::v1::SpeechChooseRequest *request,
                              client::v1::SpeechChooseResponse *response) override;
    grpc::Status SessionEvents(grpc::ServerContext *context, const client::v1::SessionEventsRequest *request,
                               grpc::ServerWriter<client::v1::SessionEvent> *writer) override;
    grpc::Status PinyinEvents(grpc::ServerContext *context, const client::v1::PinyinEventsRequest *request,
                              grpc::ServerWriter<client::v1::PinyinEvent> *writer) override;
    grpc::Status WatchStatus(grpc::ServerContext *context, const client::v1::WatchStatusRequest *request,
                             grpc::ServerWriter<client::v1::StatusOverview> *writer) override;

private:
    FakeGateway() = default;
    void record(Call call);
    // 从队列取下一项应答。队列为空时返回 UNIMPLEMENTED。
    template <typename Resp>
    grpc::Status answer(const std::string &method, Script<Resp> &script, Resp *response);

    std::unique_ptr<grpc::Server> server_;
    std::string target_;
    std::atomic<int> capabilityRequests_{0};
    std::mutex mu_;
    std::vector<Call> calls_;

    std::mutex eventsMu_;
    std::condition_variable eventsCv_;
    std::deque<client::v1::SessionEvent> eventsQueue_;
    bool eventsClosed_ = false;
    uint64_t nextEventSeq_ = 1;

    std::mutex pinyinEventsMu_;
    std::condition_variable pinyinEventsCv_;
    std::deque<client::v1::PinyinEvent> pinyinEventsQueue_;
    bool pinyinEventsClosed_ = false;
    uint64_t nextPinyinEventSeq_ = 1;

    std::mutex statusMu_;
    std::condition_variable statusCv_;
    bool haveStatus_ = false;
    client::v1::StatusOverview latestStatus_;
    uint64_t statusVersion_ = 0;
    uint64_t statusCloseEpoch_ = 0;
    std::atomic<int> watchStreams_{0};
};

} // namespace test
} // namespace pinshuo
