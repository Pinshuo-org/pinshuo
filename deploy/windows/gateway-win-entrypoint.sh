#!/bin/sh
# 先起转发,再把 Gateway 作为主进程(收 SIGINT 释放会话)。
# nodelay(TCP_NODELAY):不关的话,socat 把一个 gRPC 应答的几段小数据分开写,后一段等前一段的 ACK,
# 碰上对端延迟确认,每个请求多出约 40 毫秒。在 Linux 上经 podman 端口发布实测:transport 往返从 41 毫秒降到 0.1 毫秒
# (deploy/latency-test/README.md)。Docker Desktop 的端口转发没有在 Windows 上实测。
socat TCP-LISTEN:50152,fork,reuseaddr,nodelay TCP:127.0.0.1:50151,nodelay &
exec /usr/local/bin/pinshuo-gateway "$@"
