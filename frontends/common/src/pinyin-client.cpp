#include "pinyin-client.h"

#include <grpcpp/client_context.h>

namespace pinshuo {
namespace {

using client::v1::ClientError;
using client::v1::ClientErrorCode;

CallResult transportFailure(const char *method, const grpc::Status &status) {
    CallResult result;
    result.kind = CallResult::Kind::Transport;
    result.detail = std::string(method) + " failed with gRPC status " + std::to_string(static_cast<int>(status.error_code()));
    return result;
}

CallResult businessFailure(const char *method, const ClientError &error) {
    CallResult result;
    result.kind = CallResult::Kind::Business;
    result.errorCode = error.code();
    result.detail = std::string(method) + " refused with ClientError code " + std::to_string(static_cast<int>(error.code()));
    return result;
}

PinyinReply replyOf(const client::v1::PinyinResult &result) {
    PinyinReply reply;
    reply.outcome = result.code();
    reply.commitText = result.commit_text();
    reply.preedit = result.preedit();
    reply.cursor = result.cursor();
    reply.compositionLost = result.composition_lost();
    if (result.has_page()) {
        reply.hasPage = true;
        reply.page = candidatePageView(result.page());
    }
    return reply;
}

template <typename Request, typename Response, typename RpcFn>
CallResult callSpeechRpc(const char *method, std::chrono::system_clock::time_point deadline, const std::string &sessionId,
                         RpcFn rpc) {
    grpc::ClientContext context;
    context.set_deadline(deadline);
    Request request;
    request.set_session_id(sessionId);
    Response response;
    const grpc::Status status = rpc(&context, request, &response);
    if (!status.ok()) return transportFailure(method, status);
    if (response.outcome_case() == Response::kError) {
        return businessFailure(method, response.error());
    }
    return CallResult{};
}

} // namespace

CandidatePageView candidatePageView(const client::v1::CandidatePage &page) {
    CandidatePageView view;
    view.snapshot = page.snapshot();
    view.pageIndex = page.page_index();
    view.pageCount = page.page_count();
    view.pageSize = page.page_size();
    view.total = page.total();
    view.highlightInPage = page.highlight_in_page();
    view.texts.assign(page.texts().begin(), page.texts().end());
    if (page.sources_size() == page.texts_size()) {
        for (const client::v1::CandidateSources &one : page.sources()) view.sources.emplace_back(one.engine_ids().begin(), one.engine_ids().end());
    }
    for (const client::v1::PinyinLane &lane : page.lanes()) view.lanes.push_back({lane.engine_id(), lane.state() == client::v1::PINYIN_LANE_STATE_ACTIVE});
    view.preferred = page.preferred();
    return view;
}

SessionEventStream::SessionEventStream(GatewayConnection &connection, const std::string &sessionId, EventCallback onEvent,
                                       EndCallback onEnd)
    : onEvent_(std::move(onEvent)),
      onEnd_(std::move(onEnd)),
      context_(std::make_unique<grpc::ClientContext>()),
      thread_(&SessionEventStream::run, this, std::ref(connection), sessionId) {}

SessionEventStream::~SessionEventStream() { stop(); }

void SessionEventStream::run(GatewayConnection &connection, std::string sessionId) {
    client::v1::SessionEventsRequest request;
    request.set_session_id(std::move(sessionId));
    auto reader = connection.stub().SessionEvents(context_.get(), request);

    client::v1::SessionEvent event;
    if (reader && reader->Read(&event)) {
        {
            std::lock_guard<std::mutex> lock(mu_);
            ready_ = true;
            openOk_ = true;
        }
        cv_.notify_all();
        if (!stopped_.load() && onEvent_) onEvent_(event);
        while (!stopped_.load() && reader->Read(&event)) {
            if (!stopped_.load() && onEvent_) onEvent_(event);
        }
    }

    const grpc::Status status = reader ? reader->Finish() : grpc::Status(grpc::StatusCode::INTERNAL, "null reader");
    {
        std::lock_guard<std::mutex> lock(mu_);
        if (!ready_) {
            ready_ = true;
            openOk_ = false;
        }
    }
    cv_.notify_all();
    if (!stopped_.load() && onEnd_) onEnd_(status.ok());
}

bool SessionEventStream::waitReady(std::chrono::milliseconds timeout) {
    std::unique_lock<std::mutex> lock(mu_);
    if (!cv_.wait_for(lock, timeout, [this]() { return ready_; })) {
        return false;
    }
    return openOk_;
}

void SessionEventStream::stop() {
    stopped_.store(true);
    if (context_) context_->TryCancel();
    if (thread_.joinable()) thread_.join();
}

PinyinEventStream::PinyinEventStream(GatewayConnection &connection, const std::string &sessionId, EventCallback onEvent,
                                     EndCallback onEnd)
    : onEvent_(std::move(onEvent)),
      onEnd_(std::move(onEnd)),
      context_(std::make_unique<grpc::ClientContext>()),
      thread_(&PinyinEventStream::run, this, std::ref(connection), sessionId) {}

PinyinEventStream::~PinyinEventStream() { stop(); }

void PinyinEventStream::run(GatewayConnection &connection, std::string sessionId) {
    client::v1::PinyinEventsRequest request;
    request.set_session_id(std::move(sessionId));
    auto reader = connection.stub().PinyinEvents(context_.get(), request);

    client::v1::PinyinEvent event;
    while (reader && !stopped_.load() && reader->Read(&event)) {
        if (!stopped_.load() && onEvent_) onEvent_(event);
    }
    const grpc::Status status = reader ? reader->Finish() : grpc::Status(grpc::StatusCode::INTERNAL, "null reader");
    if (!stopped_.load() && onEnd_) onEnd_(status.ok());
}

void PinyinEventStream::stop() {
    stopped_.store(true);
    if (context_) context_->TryCancel();
    if (thread_.joinable()) thread_.join();
}

PinyinClient::PinyinClient(GatewayConnection connection, std::chrono::milliseconds timeout,
                           std::chrono::milliseconds speechTimeout)
    : connection_(std::move(connection)), timeout_(timeout), speechTimeout_(speechTimeout) {}

std::chrono::system_clock::time_point PinyinClient::deadline() const {
    return std::chrono::system_clock::now() + timeout_;
}

std::chrono::system_clock::time_point PinyinClient::speechDeadline() const {
    return std::chrono::system_clock::now() + speechTimeout_;
}

CallResult PinyinClient::openSession(std::string *sessionId) {
    grpc::ClientContext context;
    context.set_deadline(deadline());
    client::v1::OpenSessionRequest request;
    request.set_frontend_id("fcitx5");
    client::v1::OpenSessionResponse response;
    const grpc::Status status = connection_.stub().OpenSession(&context, request, &response);
    if (!status.ok()) return transportFailure("OpenSession", status);
    if (response.outcome_case() == client::v1::OpenSessionResponse::kError) {
        return businessFailure("OpenSession", response.error());
    }
    if (response.outcome_case() != client::v1::OpenSessionResponse::kResult) {
        CallResult result;
        result.kind = CallResult::Kind::Transport;
        result.detail = "OpenSession returned no outcome";
        return result;
    }
    *sessionId = response.result().session_id();
    return CallResult{};
}

CallResult PinyinClient::closeSession(const std::string &sessionId) {
    grpc::ClientContext context;
    context.set_deadline(deadline());
    client::v1::CloseSessionRequest request;
    request.set_session_id(sessionId);
    client::v1::CloseSessionResponse response;
    const grpc::Status status = connection_.stub().CloseSession(&context, request, &response);
    if (!status.ok()) return transportFailure("CloseSession", status);
    if (response.outcome_case() == client::v1::CloseSessionResponse::kError) {
        return businessFailure("CloseSession", response.error());
    }
    return CallResult{};
}

CallResult PinyinClient::pinyinKey(const std::string &sessionId, uint32_t virtualKey, PinyinReply *reply) {
    grpc::ClientContext context;
    context.set_deadline(deadline());
    client::v1::PinyinKeyRequest request;
    request.set_session_id(sessionId);
    request.mutable_key()->set_virtual_key(virtualKey);
    client::v1::PinyinKeyResponse response;
    const grpc::Status status = connection_.stub().PinyinKey(&context, request, &response);
    if (!status.ok()) return transportFailure("PinyinKey", status);
    if (response.outcome_case() == client::v1::PinyinKeyResponse::kError) {
        return businessFailure("PinyinKey", response.error());
    }
    if (response.outcome_case() != client::v1::PinyinKeyResponse::kResult) {
        CallResult result;
        result.kind = CallResult::Kind::Transport;
        result.detail = "PinyinKey returned no outcome";
        return result;
    }
    *reply = replyOf(response.result());
    return CallResult{};
}

CallResult PinyinClient::pinyinSelect(const std::string &sessionId, uint32_t indexInPage, uint64_t snapshot, PinyinReply *reply) {
    grpc::ClientContext context;
    context.set_deadline(deadline());
    client::v1::PinyinSelectRequest request;
    request.set_session_id(sessionId);
    request.set_index_in_page(indexInPage);
    request.set_snapshot(snapshot);
    client::v1::PinyinSelectResponse response;
    const grpc::Status status = connection_.stub().PinyinSelect(&context, request, &response);
    if (!status.ok()) return transportFailure("PinyinSelect", status);
    if (response.outcome_case() == client::v1::PinyinSelectResponse::kError) {
        return businessFailure("PinyinSelect", response.error());
    }
    if (response.outcome_case() != client::v1::PinyinSelectResponse::kResult) {
        CallResult result;
        result.kind = CallResult::Kind::Transport;
        result.detail = "PinyinSelect returned no outcome";
        return result;
    }
    *reply = replyOf(response.result());
    return CallResult{};
}

CallResult PinyinClient::pinyinReset(const std::string &sessionId) {
    grpc::ClientContext context;
    context.set_deadline(deadline());
    client::v1::PinyinResetRequest request;
    request.set_session_id(sessionId);
    client::v1::PinyinResetResponse response;
    const grpc::Status status = connection_.stub().PinyinReset(&context, request, &response);
    if (!status.ok()) return transportFailure("PinyinReset", status);
    if (response.outcome_case() == client::v1::PinyinResetResponse::kError) {
        return businessFailure("PinyinReset", response.error());
    }
    return CallResult{};
}

CallResult PinyinClient::speechPress(const std::string &sessionId, const std::vector<std::string> &engines) {
    grpc::ClientContext context;
    context.set_deadline(speechDeadline());
    client::v1::SpeechPressRequest request;
    request.set_session_id(sessionId);
    for (const auto &engine : engines) request.add_speech_engines(engine);
    client::v1::SpeechPressResponse response;
    const grpc::Status status = connection_.stub().SpeechPress(&context, request, &response);
    if (!status.ok()) return transportFailure("SpeechPress", status);
    if (response.outcome_case() == client::v1::SpeechPressResponse::kError) {
        return businessFailure("SpeechPress", response.error());
    }
    return CallResult{};
}

CallResult PinyinClient::speechRelease(const std::string &sessionId) {
    return callSpeechRpc<client::v1::SpeechReleaseRequest, client::v1::SpeechReleaseResponse>(
        "SpeechRelease", speechDeadline(), sessionId,
        [this](grpc::ClientContext *ctx, const client::v1::SpeechReleaseRequest &req,
               client::v1::SpeechReleaseResponse *resp) { return connection_.stub().SpeechRelease(ctx, req, resp); });
}

CallResult PinyinClient::speechChoose(const std::string &sessionId, uint64_t choiceId, client::v1::ChooseAction action, uint32_t index) {
    grpc::ClientContext context;
    context.set_deadline(speechDeadline());
    client::v1::SpeechChooseRequest request;
    request.set_session_id(sessionId);
    request.set_choice_id(choiceId);
    request.set_action(action);
    request.set_index(index);
    client::v1::SpeechChooseResponse response;
    const grpc::Status status = connection_.stub().SpeechChoose(&context, request, &response);
    if (!status.ok()) return transportFailure("SpeechChoose", status);
    if (response.outcome_case() == client::v1::SpeechChooseResponse::kError) {
        return businessFailure("SpeechChoose", response.error());
    }
    return CallResult{};
}

CallResult PinyinClient::speechCancel(const std::string &sessionId) {
    return callSpeechRpc<client::v1::SpeechCancelRequest, client::v1::SpeechCancelResponse>(
        "SpeechCancel", speechDeadline(), sessionId,
        [this](grpc::ClientContext *ctx, const client::v1::SpeechCancelRequest &req,
               client::v1::SpeechCancelResponse *resp) { return connection_.stub().SpeechCancel(ctx, req, resp); });
}

} // namespace pinshuo
