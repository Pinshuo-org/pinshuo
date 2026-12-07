#include "gateway-session.h"

#include <utility>

namespace pinshuo {

GatewaySession::GatewaySession(std::shared_ptr<PinyinClient> client, std::function<void(const std::string &)> warn)
    : client_(std::move(client)), warn_(std::move(warn)) {}

bool GatewaySession::ensureOpen() {
    if (isOpen()) return true;
    const CallResult result = client_->openSession(&id_);
    if (!result.ok()) {
        warn_("pinshuo: " + result.detail);
        return false;
    }
    return true;
}

void GatewaySession::close(bool resetPinyinFirst) {
    if (!isOpen()) return;
    if (resetPinyinFirst) {
        const CallResult reset = client_->pinyinReset(id_);
        if (!reset.ok()) warn_("pinshuo: " + reset.detail);
    }
    const CallResult closed = client_->closeSession(id_);
    if (!closed.ok()) warn_("pinshuo: " + closed.detail);
    id_.clear();
}

void GatewaySession::release() {
    if (users_ <= 0) return;
    if (--users_ == 0) close(false);
}

SessionTable &SessionTable::instance() {
    static SessionTable table;
    return table;
}

std::shared_ptr<GatewaySession> SessionTable::acquire(const void *key, const std::shared_ptr<PinyinClient> &client,
                                                      const std::function<void(const std::string &)> &warn) {
    std::lock_guard<std::mutex> lock(mu_);
    // 顺手清掉已经失效的项,表不会无限增长;key 被新的输入上下文复用时也不会拿到旧会话。
    for (auto it = sessions_.begin(); it != sessions_.end();) {
        it = it->second.expired() ? sessions_.erase(it) : std::next(it);
    }
    auto found = sessions_.find(key);
    if (found != sessions_.end()) {
        if (auto existing = found->second.lock()) return existing;
    }
    auto created = std::make_shared<GatewaySession>(client, warn);
    sessions_[key] = created;
    return created;
}

} // namespace pinshuo
