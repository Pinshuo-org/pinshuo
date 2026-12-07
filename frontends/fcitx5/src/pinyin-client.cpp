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

CandidatePageView pageView(const client::v1::CandidatePage &page) {
    CandidatePageView view;
    view.snapshot = page.snapshot();
    view.pageIndex = page.page_index();
    view.pageCount = page.page_count();
    view.pageSize = page.page_size();
    view.total = page.total();
    view.highlightInPage = page.highlight_in_page();
    view.texts.assign(page.texts().begin(), page.texts().end());
    return view;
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
        reply.page = pageView(result.page());
    }
    return reply;
}

} // namespace

PinyinClient::PinyinClient(GatewayConnection connection, std::chrono::milliseconds timeout)
    : connection_(std::move(connection)), timeout_(timeout) {}

std::chrono::system_clock::time_point PinyinClient::deadline() const {
    return std::chrono::system_clock::now() + timeout_;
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

} // namespace pinshuo
