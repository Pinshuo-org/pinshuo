#!/bin/sh
# 先起转发,再把 Gateway 作为主进程(收 SIGINT 释放会话)。
socat TCP-LISTEN:50152,fork,reuseaddr TCP:127.0.0.1:50151 &
exec /usr/local/bin/pinshuo-gateway "$@"
