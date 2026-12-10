# 延迟对比测试用的 Gateway 镜像:在 Gateway 镜像上加一个回环转发(Gateway 只监听回环,容器里的回环发布不出去)。
# 和 deploy/windows/gateway-win.Containerfile 的区别:转发两头都关 Nagle(TCP_NODELAY),见 gateway-lt-entrypoint.sh。
# 构建:podman build --build-arg BASE=localhost/pinshuo-gateway:local -f gateway-lt.Containerfile -t localhost/pinshuo-gateway:lt .
ARG BASE=localhost/pinshuo-gateway:local
FROM ${BASE}
USER root
RUN dnf -y --setopt=retries=10 install socat && dnf clean all && rm -rf /var/cache/dnf /var/cache/libdnf5
COPY gateway-lt-entrypoint.sh /usr/local/bin/gateway-lt-entrypoint
RUN chmod 0755 /usr/local/bin/gateway-lt-entrypoint
ENTRYPOINT ["/usr/local/bin/gateway-lt-entrypoint"]
CMD ["--config", "/etc/pinshuo/gateway.toml"]
