// 测试用假 Gateway:一个 C++ gRPC ClientService 服务端,统计收到的请求。
// 能力快照是固定的(拼音 AVAILABLE、语音 DEGRADED),测试据此确认前端真的解码了回答。
// F1、F2 的测试可以在这里追加其他 rpc 的应答。
#pragma once

#include <atomic>
#include <memory>
#include <string>

#include <grpcpp/server.h>

#include "client.grpc.pb.h"

namespace pinshuo {
namespace test {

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

    grpc::Status GetCapabilities(grpc::ServerContext *context, const client::v1::GetCapabilitiesRequest *request,
                                 client::v1::GetCapabilitiesResponse *response) override;

private:
    FakeGateway() = default;

    std::unique_ptr<grpc::Server> server_;
    std::string target_;
    std::atomic<int> capabilityRequests_{0};
};

} // namespace test
} // namespace pinshuo
