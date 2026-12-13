# Windows 上的 Gateway 镜像:在 Linux 版 Gateway 镜像上加一个回环转发,让 Docker Desktop 能把端口发布到宿主机。
# Gateway 只允许监听回环地址(tcp:127.0.0.1:50151),容器里的回环发布不出去;转发把容器内 0.0.0.0:50152 转到它。
# 这样 Windows 上的容器数量和 Linux 一样(不额外起 relay 容器)。
ARG BASE=pinshuo-gateway:context-clean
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
COPY --chmod=0755 gateway-win-entrypoint.sh /usr/local/bin/gateway-win-entrypoint
ENTRYPOINT ["/usr/local/bin/gateway-win-entrypoint"]
CMD ["--config", "/etc/pinshuo/gateway.toml"]
