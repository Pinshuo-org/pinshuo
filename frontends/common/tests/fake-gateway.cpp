#include "fake-gateway.h"

#include <algorithm>
#include <thread>

#include <grpcpp/server_builder.h>
#include <grpcpp/security/server_credentials.h>

namespace pinshuo {
namespace test {
namespace {

// 关闭服务器时等待在途调用的上限。测试的延迟最多 2 秒,所以 3 秒足够,又不会挂死。
constexpr std::chrono::seconds kShutdownGrace{3};

} // namespace

FakeGateway::~FakeGateway() {
    closeEvents();
    if (server_) server_->Shutdown(std::chrono::system_clock::now() + kShutdownGrace);
}

std::unique_ptr<FakeGateway> FakeGateway::StartUnix(const std::string &socketPath) {
    std::unique_ptr<FakeGateway> gateway(new FakeGateway());
    grpc::ServerBuilder builder;
    builder.AddListeningPort("unix:" + socketPath, grpc::InsecureServerCredentials());
    builder.RegisterService(gateway.get());
    gateway->server_ = builder.BuildAndStart();
    if (!gateway->server_) return nullptr;
    gateway->target_ = "unix:" + socketPath;
    return gateway;
}

std::unique_ptr<FakeGateway> FakeGateway::StartLoopback() {
    std::unique_ptr<FakeGateway> gateway(new FakeGateway());
    int port = 0;
    grpc::ServerBuilder builder;
    builder.AddListeningPort("127.0.0.1:0", grpc::InsecureServerCredentials(), &port);
    builder.RegisterService(gateway.get());
    gateway->server_ = builder.BuildAndStart();
    if (!gateway->server_ || port == 0) return nullptr;
    gateway->target_ = "127.0.0.1:" + std::to_string(port);
    return gateway;
}

std::vector<Call> FakeGateway::calls() {
    std::lock_guard<std::mutex> lock(mu_);
    return calls_;
}

int FakeGateway::count(const std::string &method) {
    std::lock_guard<std::mutex> lock(mu_);
    int n = 0;
    for (const Call &call : calls_) n += call.method == method ? 1 : 0;
    return n;
}

void FakeGateway::record(Call call) {
    std::lock_guard<std::mutex> lock(mu_);
    call.seq = calls_.size() + 1;
    calls_.push_back(std::move(call));
}

template <typename Resp>
grpc::Status FakeGateway::answer(const std::string &method, Script<Resp> &script, Resp *response) {
    Scripted<Resp> item;
    if (!script.pop(&item)) {
        return grpc::Status(grpc::StatusCode::UNIMPLEMENTED, "no scripted answer for " + method);
    }
    // 延迟有上限:假服务端不能让测试等待无限久(见 fake-gateway.h)。
    constexpr std::chrono::milliseconds kMaxDelay{2000};
    const std::chrono::milliseconds delay = std::min(item.delay, kMaxDelay);
    if (delay.count() > 0) std::this_thread::sleep_for(delay);
    if (!item.status.ok()) return item.status;
    *response = std::move(item.response);
    return grpc::Status::OK;
}

grpc::Status FakeGateway::GetCapabilities(grpc::ServerContext *, const client::v1::GetCapabilitiesRequest *,
                                          client::v1::GetCapabilitiesResponse *response) {
    capabilityRequests_++;
    response->set_protocol_version(1);

    auto *pinyin = response->add_capabilities();
    pinyin->set_capability(client::v1::CAPABILITY_PINYIN);
    pinyin->set_state(client::v1::SERVICE_STATE_AVAILABLE);
    pinyin->set_reason(client::v1::STATUS_REASON_NONE);
    pinyin->set_usable(true);

    auto *speech = response->add_capabilities();
    speech->set_capability(client::v1::CAPABILITY_SPEECH);
    speech->set_state(client::v1::SERVICE_STATE_DEGRADED);
    speech->set_reason(client::v1::STATUS_REASON_SLOW_RESPONSE);
    speech->set_detail("fake gateway");
    speech->set_usable(true);
    return grpc::Status::OK;
}

grpc::Status FakeGateway::OpenSession(grpc::ServerContext *, const client::v1::OpenSessionRequest *,
                                      client::v1::OpenSessionResponse *response) {
    record(Call{"OpenSession"});
    return answer("OpenSession", openSession, response);
}

grpc::Status FakeGateway::CloseSession(grpc::ServerContext *, const client::v1::CloseSessionRequest *request,
                                       client::v1::CloseSessionResponse *response) {
    record(Call{"CloseSession", request->session_id()});
    return answer("CloseSession", closeSession, response);
}

grpc::Status FakeGateway::PinyinKey(grpc::ServerContext *, const client::v1::PinyinKeyRequest *request,
                                    client::v1::PinyinKeyResponse *response) {
    record(Call{"PinyinKey", request->session_id(), request->key().virtual_key()});
    return answer("PinyinKey", pinyinKey, response);
}

grpc::Status FakeGateway::PinyinPage(grpc::ServerContext *, const client::v1::PinyinPageRequest *request,
                                     client::v1::PinyinPageResponse *response) {
    Call call{"PinyinPage", request->session_id()};
    call.previous = request->direction() == client::v1::PAGE_DIRECTION_PREVIOUS;
    record(call);
    return answer("PinyinPage", pinyinPage, response);
}

grpc::Status FakeGateway::PinyinSelect(grpc::ServerContext *, const client::v1::PinyinSelectRequest *request,
                                       client::v1::PinyinSelectResponse *response) {
    Call call{"PinyinSelect", request->session_id()};
    call.indexInPage = request->index_in_page();
    call.snapshot = request->snapshot();
    record(call);
    return answer("PinyinSelect", pinyinSelect, response);
}

grpc::Status FakeGateway::PinyinReset(grpc::ServerContext *, const client::v1::PinyinResetRequest *request,
                                      client::v1::PinyinResetResponse *response) {
    record(Call{"PinyinReset", request->session_id()});
    return answer("PinyinReset", pinyinReset, response);
}

void FakeGateway::pushEvent(client::v1::SessionEvent event) {
    std::lock_guard<std::mutex> lock(eventsMu_);
    if (event.seq() == 0) event.set_seq(nextEventSeq_++);
    eventsQueue_.push_back(std::move(event));
    eventsCv_.notify_all();
}

void FakeGateway::closeEvents() {
    std::lock_guard<std::mutex> lock(eventsMu_);
    eventsClosed_ = true;
    eventsCv_.notify_all();
}

grpc::Status FakeGateway::SpeechPress(grpc::ServerContext *, const client::v1::SpeechPressRequest *request,
                                      client::v1::SpeechPressResponse *response) {
    Call call{"SpeechPress", request->session_id()};
    call.speechEngines.assign(request->speech_engines().begin(), request->speech_engines().end());
    record(std::move(call));
    return answer("SpeechPress", speechPress, response);
}

grpc::Status FakeGateway::SpeechRelease(grpc::ServerContext *, const client::v1::SpeechReleaseRequest *request,
                                        client::v1::SpeechReleaseResponse *response) {
    record(Call{"SpeechRelease", request->session_id()});
    return answer("SpeechRelease", speechRelease, response);
}

grpc::Status FakeGateway::SpeechCancel(grpc::ServerContext *, const client::v1::SpeechCancelRequest *request,
                                       client::v1::SpeechCancelResponse *response) {
    record(Call{"SpeechCancel", request->session_id()});
    return answer("SpeechCancel", speechCancel, response);
}

grpc::Status FakeGateway::SpeechChoose(grpc::ServerContext *, const client::v1::SpeechChooseRequest *request,
                                       client::v1::SpeechChooseResponse *response) {
    Call call{"SpeechChoose", request->session_id()};
    call.choiceId = request->choice_id();
    call.action = static_cast<int>(request->action());
    call.index = request->index();
    record(call);
    return answer("SpeechChoose", speechChoose, response);
}

grpc::Status FakeGateway::SessionEvents(grpc::ServerContext *context, const client::v1::SessionEventsRequest *request,
                                        grpc::ServerWriter<client::v1::SessionEvent> *writer) {
    record(Call{"SessionEvents", request->session_id()});
    client::v1::SessionEvent initial;
    {
        std::lock_guard<std::mutex> lock(eventsMu_);
        initial.set_seq(nextEventSeq_++);
    }
    initial.mutable_status()->set_capability(client::v1::CAPABILITY_PINYIN);
    initial.mutable_status()->set_state(client::v1::SERVICE_STATE_AVAILABLE);
    initial.mutable_status()->set_reason(client::v1::STATUS_REASON_NONE);
    initial.mutable_status()->set_usable(true);
    if (!writer->Write(initial)) return grpc::Status::OK;

    while (!context->IsCancelled()) {
        client::v1::SessionEvent next;
        bool hasEvent = false;
        {
            std::unique_lock<std::mutex> lock(eventsMu_);
            eventsCv_.wait_for(lock, std::chrono::milliseconds(20),
                               [this]() { return eventsClosed_ || !eventsQueue_.empty(); });
            if (!eventsQueue_.empty()) {
                next = std::move(eventsQueue_.front());
                eventsQueue_.pop_front();
                hasEvent = true;
            } else if (eventsClosed_) {
                break;
            }
        }
        if (hasEvent && !writer->Write(next)) break;
    }
    return grpc::Status::OK;
}

void FakeGateway::pushPinyinEvent(client::v1::PinyinEvent event) {
    std::lock_guard<std::mutex> lock(pinyinEventsMu_);
    if (event.seq() == 0) event.set_seq(nextPinyinEventSeq_++);
    pinyinEventsQueue_.push_back(std::move(event));
    pinyinEventsCv_.notify_all();
}

void FakeGateway::closePinyinEvents() {
    std::lock_guard<std::mutex> lock(pinyinEventsMu_);
    pinyinEventsClosed_ = true;
    pinyinEventsCv_.notify_all();
}

grpc::Status FakeGateway::PinyinEvents(grpc::ServerContext *context, const client::v1::PinyinEventsRequest *request,
                                       grpc::ServerWriter<client::v1::PinyinEvent> *writer) {
    record(Call{"PinyinEvents", request->session_id()});
    while (!context->IsCancelled()) {
        client::v1::PinyinEvent next;
        bool hasEvent = false;
        {
            std::unique_lock<std::mutex> lock(pinyinEventsMu_);
            pinyinEventsCv_.wait_for(lock, std::chrono::milliseconds(20),
                                     [this]() { return pinyinEventsClosed_ || !pinyinEventsQueue_.empty(); });
            if (!pinyinEventsQueue_.empty()) {
                next = std::move(pinyinEventsQueue_.front());
                pinyinEventsQueue_.pop_front();
                hasEvent = true;
            } else if (pinyinEventsClosed_) {
                break;
            }
        }
        if (hasEvent && !writer->Write(next)) break;
    }
    return grpc::Status::OK;
}

void FakeGateway::pushStatus(client::v1::StatusOverview status) {
    {
        std::lock_guard<std::mutex> lock(statusMu_);
        latestStatus_ = std::move(status);
        haveStatus_ = true;
        ++statusVersion_;
    }
    statusCv_.notify_all();
}

void FakeGateway::closeStatus() {
    {
        std::lock_guard<std::mutex> lock(statusMu_);
        ++statusCloseEpoch_;
    }
    statusCv_.notify_all();
}

grpc::Status FakeGateway::WatchStatus(grpc::ServerContext *context, const client::v1::WatchStatusRequest *,
                                      grpc::ServerWriter<client::v1::StatusOverview> *writer) {
    record(Call{"WatchStatus", ""});
    if (watchUnimplemented.load()) return grpc::Status(grpc::StatusCode::UNIMPLEMENTED, "fake: old gateway");
    ++watchStreams_;
    uint64_t seen = 0;
    uint64_t epoch;
    {
        std::lock_guard<std::mutex> lock(statusMu_);
        epoch = statusCloseEpoch_;
    }
    while (!context->IsCancelled()) {
        client::v1::StatusOverview next;
        bool send = false;
        {
            std::unique_lock<std::mutex> lock(statusMu_);
            statusCv_.wait_for(lock, std::chrono::milliseconds(20),
                               [&] { return statusCloseEpoch_ != epoch || (haveStatus_ && statusVersion_ != seen); });
            if (statusCloseEpoch_ != epoch) break;
            if (haveStatus_ && statusVersion_ != seen) {
                next = latestStatus_;
                seen = statusVersion_;
                send = true;
            }
        }
        if (send && !writer->Write(next)) break;
    }
    --watchStreams_;
    return grpc::Status::OK;
}

} // namespace test
} // namespace pinshuo
