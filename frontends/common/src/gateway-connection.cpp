#include "gateway-connection.h"

#include <grpcpp/client_context.h>
#include <grpcpp/create_channel.h>
#include <grpcpp/security/credentials.h>

namespace pinshuo {

GatewayConnection::GatewayConnection(const GatewayAddress &address)
    : channel_(grpc::CreateChannel(address.target, grpc::InsecureChannelCredentials())),
      stub_(client::v1::ClientService::NewStub(channel_)) {}

bool GatewayConnection::getCapabilities(std::chrono::milliseconds timeout, client::v1::GetCapabilitiesResponse *response,
                                        std::string *error) {
    grpc::ClientContext context;
    context.set_deadline(std::chrono::system_clock::now() + timeout);
    const client::v1::GetCapabilitiesRequest request;
    const grpc::Status status = stub_->GetCapabilities(&context, request, response);
    if (!status.ok()) {
        *error = "GetCapabilities failed with gRPC status " + std::to_string(static_cast<int>(status.error_code())) + ": " +
                 status.error_message();
        return false;
    }
    return true;
}

} // namespace pinshuo
