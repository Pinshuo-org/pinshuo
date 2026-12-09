# Windows 上的 Gateway 镜像:在 Linux 版 Gateway 镜像上加一个回环转发,让 Docker Desktop 能把端口发布到宿主机。
# Gateway 只允许监听回环地址(tcp:127.0.0.1:50151),容器里的回环发布不出去;转发把容器内 0.0.0.0:50152 转到它。
# 这样 Windows 上的容器数量和 Linux 一样(不额外起 relay 容器)。
ARG BASE=pinshuo-gateway:context-clean
FROM ${BASE}
USER root
RUN dnf -y --setopt=retries=10 install socat && dnf clean all && rm -rf /var/cache/dnf /var/cache/libdnf5
COPY gateway-win-entrypoint.sh /usr/local/bin/gateway-win-entrypoint
RUN chmod 0755 /usr/local/bin/gateway-win-entrypoint
ENTRYPOINT ["/usr/local/bin/gateway-win-entrypoint"]
CMD ["--config", "/etc/pinshuo/gateway.toml"]
