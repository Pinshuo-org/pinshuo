// PINSHUO_GATEWAY_ADDR:前端连接 Gateway 的唯一配置入口。
// 只接受两种写法:unix:/绝对路径(Unix socket)和 127.0.0.1:端口(回环 TCP)。其他写法一律报错,
// 不静默回退到别的地址或传输(决策 0002 的阻塞条件)。
#pragma once

#include <string>

namespace pinshuo {

inline constexpr char kGatewayAddrEnv[] = "PINSHUO_GATEWAY_ADDR";

struct GatewayAddress {
    std::string target; // gRPC 目标,和环境变量同形:"unix:/path" 或 "127.0.0.1:port"
};

// raw 是 PINSHUO_GATEWAY_ADDR 的值,未设置时为 nullptr。合法返回 true 并写入 *out;
// 否则返回 false,*error 给出一句说明(只含配置内容,不含识别文字)。
bool parseGatewayAddress(const char *raw, GatewayAddress *out, std::string *error);

} // namespace pinshuo
