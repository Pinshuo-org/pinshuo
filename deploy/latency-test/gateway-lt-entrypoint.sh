#!/bin/sh
# Start the forwarder first, then run Gateway as the main process (so it receives SIGINT and releases sessions).
# nodelay: without it, socat writes the several small pieces of a gRPC reply separately, and the later piece waits for the ACK of the earlier one.
# If the peer delays its ACK, each request gains about 40 ms (measured: through podman port forwarding on this machine, transport round trip dropped from 41 ms to 0.1 ms).
socat TCP-LISTEN:50152,fork,reuseaddr,nodelay TCP:127.0.0.1:50151,nodelay &
exec /usr/local/bin/pinshuo-gateway "$@"
