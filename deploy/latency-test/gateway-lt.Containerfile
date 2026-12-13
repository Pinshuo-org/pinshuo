# 延迟对比测试用的 Gateway 镜像:在 Gateway 镜像上加一个回环转发(Gateway 只监听回环,容器里的回环发布不出去)。
# 和 deploy/windows/gateway-win.Containerfile 的区别:转发两头都关 Nagle(TCP_NODELAY),见 gateway-lt-entrypoint.sh。
# 构建:podman build --build-arg BASE=localhost/pinshuo-gateway:local -f gateway-lt.Containerfile -t localhost/pinshuo-gateway:lt .
ARG BASE=localhost/pinshuo-gateway:local
ARG TOOLS_IMAGE=registry.fedoraproject.org/fedora:45

# gateway 镜像是从 scratch 起的,没有 dnf 和 shell。socat 和给入口脚本用的 busybox(静态,提供 sh)在这一阶段装好,
# 只把 socat、busybox 和 socat 额外依赖的库复制过去;glibc、libgcc 用镜像里自己的,不混版本,/etc 里的用户和配置也不动。
FROM ${TOOLS_IMAGE} AS tools
RUN dnf -y --setopt=retries=10 --setopt=install_weak_deps=False --setopt=tsflags=nodocs install socat busybox \
    && mkdir -p /out/usr/bin /out/usr/lib64 \
    && cp /usr/bin/socat /usr/bin/busybox /out/usr/bin/ \
    && ln -sf busybox /out/usr/bin/sh \
    && ldd /usr/bin/socat | awk '/=> \//{print $3}' | grep -vE '/(libc|libm|libdl|libpthread|librt|libresolv|libutil|libgcc_s)\.so' \
       | while read -r lib; do cp -L "$lib" /out/usr/lib64/; done

FROM ${BASE}
USER root
COPY --from=tools /out/usr/ /usr/
COPY --chmod=0755 gateway-lt-entrypoint.sh /usr/local/bin/gateway-lt-entrypoint
ENTRYPOINT ["/usr/local/bin/gateway-lt-entrypoint"]
CMD ["--config", "/etc/pinshuo/gateway.toml"]
