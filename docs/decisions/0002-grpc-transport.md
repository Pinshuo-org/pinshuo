# 0002 Transport: gRPC

Status: Proposed (2026-12-06). Change to "Accepted" after a minimal prototype has validated the frontend-to-Gateway latency and how the Windows frontend integrates.

## Context

`protocol/client/` and `protocol/engine/` need a transport. Both contracts carry streaming data: keystroke streams, audio streams, and intermediate results, all bidirectional. The Gateway and the backends are containers, which may be local, on the LAN, or remote.

## Decision

`protocol/client/` and `protocol/engine/` use gRPC, with the contracts described in Protocol Buffers (`.proto`) and placed in their respective directories. `protocol/ingest/` is not decided yet and will be chosen when the Reducer is built.

## Rationale

- Bidirectional streaming is a native gRPC capability, a good fit for keystrokes and audio.
- `.proto` is a language-neutral contract. It can generate C++ (fcitx5, TSF), Swift (macOS), and code in the languages used by the Gateway and the backends. This matches "contract before implementation."
- A persistent HTTP/2 connection avoids a new handshake on every keystroke.
- There is a precedent: `rime-winime` uses gRPC to connect a native frontend to a backend.

## Consequences and items to verify

- **Keystroke latency.** Every pinyin keystroke makes a round trip to the Gateway. The prototype needs to measure the round-trip time over a local Unix socket or loopback TCP and confirm it is acceptable.
- **Windows TSF.** The TSF frontend is loaded into every application's process, so it should not carry a heavy dependency such as gRPC directly. A safer approach keeps the TSF part thin: it connects over local inter-process communication to a separate native proxy process, and the proxy uses gRPC to connect to the Gateway. This needs prototype validation, and will be recorded separately once validated.
- **fcitx5 and macOS.** The fcitx5 plugin runs inside the fcitx5 process, and the macOS input method is a separate process. Both can use a gRPC client directly, and no problem is expected here.
- **Local connection.** On Linux and macOS, the frontend can reach the local Gateway over a Unix socket. On Windows it is expected to use loopback TCP; whether that works must be verified.
- **Backward compatibility.** `.proto` files must follow protobuf's evolution rules (do not reuse field numbers; new fields are optional). This rule must be written into `AGENTS.md`.
- **Existing engine wrapper.** The current `doubao-input-service` exposes a custom Unix socket interface. Wrapping it as an engine protocol requires an adapter layer.
