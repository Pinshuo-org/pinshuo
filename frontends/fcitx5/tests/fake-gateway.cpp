#include "fake-gateway.h"

#include <grpcpp/server_builder.h>
#include <grpcpp/security/server_credentials.h>

namespace pinshuo {
namespace test {

FakeGateway::~FakeGateway() {
    if (server_) server_->Shutdown();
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

} // namespace test
} // namespace pinshuo
