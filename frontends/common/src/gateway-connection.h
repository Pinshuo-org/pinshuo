// 前端到 Gateway 的唯一连接:一个 gRPC channel 和其上的 ClientService stub。
// F1(拼音)和 F2(语音)在它之上加输入逻辑;这个类不依赖 fcitx5。
#pragma once

#include <chrono>
#include <memory>
#include <string>

#include <grpcpp/channel.h>

#include "client/client.grpc.pb.h"
#include "gateway-address.h"

namespace pinshuo {

class GatewayConnection {
public:
    // 创建 channel 和 stub。gRPC 的连接是惰性的,这里不会真的连上。
    explicit GatewayConnection(const GatewayAddress &address);

    // 发起一次 GetCapabilities,超时为 timeout。失败返回 false,*error 给出一句说明(不含识别文字)。
    bool getCapabilities(std::chrono::milliseconds timeout, client::v1::GetCapabilitiesResponse *response, std::string *error);

    client::v1::ClientService::Stub &stub() { return *stub_; }

private:
    std::shared_ptr<grpc::Channel> channel_;
    std::unique_ptr<client::v1::ClientService::Stub> stub_;
};

} // namespace pinshuo
