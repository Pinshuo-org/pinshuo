# Gateway image for the latency test: adds a loopback forwarder on top of the Gateway image (Gateway only listens on loopback, and loopback inside a container cannot be published).
# Difference from deploy/windows/gateway-win.Containerfile: the forwarder turns off Nagle (TCP_NODELAY) on both ends. See gateway-lt-entrypoint.sh.
# Build: podman build --build-arg BASE=localhost/pinshuo-gateway:local -f gateway-lt.Containerfile -t localhost/pinshuo-gateway:lt .
ARG BASE=localhost/pinshuo-gateway:local
ARG TOOLS_IMAGE=registry.fedoraproject.org/fedora:45

# The gateway image is built from scratch, with no dnf and no shell. socat and busybox (static, provides sh) for the entrypoint script are installed in this stage.
# Only socat, busybox and the libraries socat needs are copied over. glibc and libgcc come from the image itself, so versions do not mix, and users and config in /etc are left alone.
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
