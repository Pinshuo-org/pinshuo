#!/bin/sh
# 先起转发,再把 Gateway 作为主进程(收 SIGINT 释放会话)。
# nodelay:不关的话,socat 把一个 gRPC 应答的几段小数据分开写,后一段等前一段的 ACK,碰上对端延迟确认,
# 每个请求多出约 40 毫秒(实测:本机经 podman 端口转发,transport 往返从 0.1 毫秒变成 41 毫秒)。
socat TCP-LISTEN:50152,fork,reuseaddr,nodelay TCP:127.0.0.1:50151,nodelay &
exec /usr/local/bin/pinshuo-gateway "$@"
