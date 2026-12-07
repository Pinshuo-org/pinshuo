#include "gateway-address.h"

#include <cstddef>

namespace pinshuo {
namespace {

constexpr char kUnixPrefix[] = "unix:";
constexpr char kLoopbackPrefix[] = "127.0.0.1:";
// sockaddr_un.sun_path 为 108 字节,含结尾的 NUL。
constexpr std::size_t kMaxUnixPathLength = 107;

bool parsePort(const std::string &text, int *port) {
    if (text.empty() || text.size() > 5) return false;
    int value = 0;
    for (char c : text) {
        if (c < '0' || c > '9') return false;
        value = value * 10 + (c - '0');
    }
    if (value < 1 || value > 65535) return false;
    *port = value;
    return true;
}

} // namespace

bool parseGatewayAddress(const char *raw, GatewayAddress *out, std::string *error) {
    const std::string expected = "expected unix:/absolute/socket/path or 127.0.0.1:port";
    if (raw == nullptr || *raw == '\0') {
        *error = std::string(kGatewayAddrEnv) + " is not set or empty; " + expected;
        return false;
    }
    const std::string value(raw);
    const std::string invalid = std::string(kGatewayAddrEnv) + "='" + value + "' is invalid; " + expected;

    if (value.rfind(kUnixPrefix, 0) == 0) {
        const std::string path = value.substr(sizeof(kUnixPrefix) - 1);
        if (path.empty() || path[0] != '/' || path.size() > kMaxUnixPathLength) {
            *error = invalid;
            return false;
        }
        out->target = value;
        return true;
    }
    if (value.rfind(kLoopbackPrefix, 0) == 0) {
        int port = 0;
        if (!parsePort(value.substr(sizeof(kLoopbackPrefix) - 1), &port)) {
            *error = invalid;
            return false;
        }
        out->target = value;
        return true;
    }
    *error = invalid;
    return false;
}

} // namespace pinshuo
