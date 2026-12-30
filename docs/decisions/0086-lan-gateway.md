# 0086 A Gateway on another machine of the home network, over plain TCP

Status: Proposed (2026-12-29). Changes the loopback-only rule of ADR 0002 and ADR 0015 for the client connection.

## Context

The owner wants a Mac to run no Pinshuo containers: the Gateway and every backend run on a Linux machine on the same home network. An SSH tunnel would work without code changes; the owner chose a direct TCP connection.

## Decision

1. The frontend and the command line accept `ip:port` where `ip` is `127.0.0.1` or a private IPv4 address. Host names and public addresses stay invalid. The Windows TSF proxy is not changed.
2. The Gateway listens with `listen_any_interface = true` (ADR 0055) and the container port is published on the machine's LAN address only.
3. The Gateway still has no authentication. The host firewall must allow the port only from the client's fixed address and reject all others. The records center port follows the same rule.
4. Backends keep Unix sockets next to the Gateway; nothing changes between them.

## Consequences

- Typed pinyin and voice audio cross the home network unencrypted. Anyone who can capture traffic there can read them.
- A firewall that filters by source address does not stop a device that takes over that address.
- When the Linux machine is off or unreachable there is no pinyin and no voice.
