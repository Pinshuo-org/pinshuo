# 0001 Native Frontends, Gateway, and Container Backends

Status: Accepted (2026-12-06)

## Context

Pinshuo puts pinyin and voice in the same input session, and lets the engine behind it be replaced. The input-method frontend has to stay close to the system, while the backends must be able to be added and removed freely and deployed locally or remotely.

## Decision

1. **Native frontends.** The frontend runs on the user's machine. Wherever a native mechanism exists, use it (fcitx5 on Linux, TSF on Windows, InputMethodKit on macOS).
2. **One Gateway in the middle.** The frontend connects only to the Gateway. The Gateway is configured with several pinyin and voice backends, and is responsible for aggregation, preference, and ranking, then returns the results to the frontend.
3. **All backends are containers.** The Gateway and every backend engine are deployed as containers, located on the local machine, the LAN, or a remote host. Adding a backend = a new container + registering it in the Gateway configuration.
4. **Three contracts.** `protocol/client/` (frontend and Gateway), `protocol/engine/` (Gateway and backends), and `protocol/ingest/` (data the Gateway sends outward; reserved).
5. **The outbound exit is independent.** The Gateway sends data asynchronously and one-way to a future Reducer, without waiting for a reply. If downstream is slow or offline, candidate return is not affected.
6. **No Reducer or records center in this phase.** The Reducer will later receive the data the Gateway sends out, and then publish it to the records center for history summaries, AI learning, data statistics, and so on. In this phase only the exit on the Gateway is reserved; no `reducer/` directory is created.

## Consequences

- The frontend-to-Gateway link uses a network protocol, not just a local Unix socket. Every pinyin keystroke makes a round trip to the Gateway. With a local pinyin backend the latency is acceptable; with a remote one it becomes noticeably slower. The concrete protocol (gRPC, WebSocket, etc.) will be written up in a separate decision record.
- The frontend needs a separate native implementation for each platform. The payoff is an experience that is close to the system.
- The implementation language is not yet chosen. A separate decision record will be written when the first code is in place.
- The personal data layer (vocabulary, etc.) gets no separate directory in this phase; the Gateway reads local configuration files first.
