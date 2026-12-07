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

} // namespace pinshuo
