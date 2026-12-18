# Gateway image for Windows: adds a loopback forwarder on top of the Linux Gateway image, so Docker Desktop can publish the port to the host.
# Gateway may only listen on a loopback address (tcp:127.0.0.1:50151), and loopback inside a container cannot be published. The forwarder turns container 0.0.0.0:50152 into that address.
# This keeps the number of containers on Windows the same as on Linux (no extra relay container).
ARG BASE=pinshuo-gateway:context-clean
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
COPY --chmod=0755 gateway-win-entrypoint.sh /usr/local/bin/gateway-win-entrypoint
ENTRYPOINT ["/usr/local/bin/gateway-win-entrypoint"]
CMD ["--config", "/etc/pinshuo/gateway.toml"]
