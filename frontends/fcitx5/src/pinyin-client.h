// 拼音的 gRPC 调用:在 GatewayConnection 的 ClientService stub 上做同步调用,覆盖 client.proto 的
// OpenSession、CloseSession、PinyinKey、PinyinSelect、PinyinReset。翻页不调用 PinyinPage:PgUp、PgDn 按 Gateway
// 的键路径作为 PinyinKey(0x21、0x22)发送(见 pinyin-engine.cpp 的 keyEvent)。
//
// 每次调用都有截止时间(超时即返回 Transport 失败)。这是主线程不会卡死的保证:fcitx5 的事件循环最多等一个超时长度。
// 选择同步加短超时而不是异步,理由见 frontends/fcitx5/README.md 的"设计决定"。
//
// 这一层不依赖 fcitx5。输入逻辑在 pinyin-engine.*。
#pragma once

#include <chrono>
#include <cstdint>
#include <string>
#include <vector>

#include "client.grpc.pb.h"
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
};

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

class PinyinClient {
public:
    PinyinClient(GatewayConnection connection, std::chrono::milliseconds timeout);

    // 成功时写入 *sessionId;失败时 *sessionId 不变。
    CallResult openSession(std::string *sessionId);
    CallResult closeSession(const std::string &sessionId);
    CallResult pinyinKey(const std::string &sessionId, uint32_t virtualKey, PinyinReply *reply);
    // 数字键选词:indexInPage 是页内下标,snapshot 为 0 时 Gateway 不校验快照。
    CallResult pinyinSelect(const std::string &sessionId, uint32_t indexInPage, uint64_t snapshot, PinyinReply *reply);
    CallResult pinyinReset(const std::string &sessionId);

    GatewayConnection &connection() { return connection_; }

private:
    std::chrono::system_clock::time_point deadline() const;

    GatewayConnection connection_;
    std::chrono::milliseconds timeout_;
};

} // namespace pinshuo
