# 0003 Language, Backend Layout, and Source of Code

Status: Accepted (2026-12-06)

The scope of the system tray is updated by [ADR 0011](0011-system-tray-status.md).

The implementation language of the Windows frontend is changed to Rust by [ADR 0016](0016-windows-frontend-in-rust.md); "the frontend is C++" below no longer holds for Windows.

## Context

ADR 0001 set the native frontend, the Gateway, and container backends, and stated that "the implementation language has not been chosen; a separate decision record will be written when the first code is in place." ADR 0002 chose gRPC as the transport, with contracts described in `.proto`. Now code is about to be written, and four things need to be settled: the implementation language, how the backend directories are laid out, where pinyin and voice sit in the Doubao backend, and where the code comes from.

This phase delivers the smallest Linux end-to-end slice: the fcitx5 frontend connects to the Gateway over gRPC, and the Gateway connects to backend containers over the engine protocol. The code is not moved over wholesale; selected files are copied from Taijie IME (`newbe-mono/repos/taijie-ime`) and the Doubao input service (`newbe-mono/repos/doubao-input-service`) and then evolved.

## Decision

### 1. Implementation language: Rust; the frontend is C++

- The Gateway, the fake backend, the Doubao backend, and the probe tool are all Rust, in one Cargo workspace at the root of `repos/pinshuo`. RPC uses tonic and prost.
- The workspace uses `protoc-bin-vendored` to supply protoc, so neither the host nor the container needs protoc installed separately.
- `frontends/fcitx5/` is a native fcitx5 plugin built with C++ and CMake, linking gRPC C++. It is a separate directory and is not part of the Cargo workspace. Builds and tests run inside a podman container.

### 2. Backend directory layout: one directory per engine; capabilities follow the declaration

Directories under `repos/pinshuo`:

| Directory | Contents |
| --- | --- |
| `crates/pinshuo-proto` | Rust code generated from `protocol/` |
| `gateway/` | Gateway: backend registration, capability discovery, health checks, degradation, the frontend gRPC service |
| `backends/fake/` | Fake backend (pinyin and voice, with injectable latency and failures), used by all automated tests |
| `backends/doubao/` | Doubao backend: one container that declares both pinyin and voice capabilities |
| `tools/probe/` | Latency probe tool |
| `deploy/` | Container images for the Gateway and the fake backend, orchestration examples, Gateway configuration examples |
| `tests/e2e/` | Container-level end-to-end scripts |
| `frontends/fcitx5/` | fcitx5 plugin (C++, separate CMake project) |

Rules:

- **One directory per engine.** One engine, one directory, one container.
- **Capabilities follow the declaration.** A backend states which capabilities it provides (pinyin, voice) in its capability declaration in the engine protocol. The Gateway routes only by that declaration; it does not infer capabilities from directory or container names.
- **Doubao is one container with two capabilities.** `backends/doubao/` declares both pinyin and voice. The two capabilities share one Doubao engine, and the engine is mutually exclusive: only one session occupies it at a time (pinyin and voice cannot run at the same time). The Gateway is not split into two containers because of this.
- **In this phase each capability routes to only one backend.** Aggregation, preference, and ranking across multiple backends are not part of this phase.

### 3. Source of code and the curated list

Source repositories (read-only; not modified or deleted):

- `newbe-mono/repos/taijie-ime`, commit `c748d01`. Source 1: the fcitx5 plugin of the Linux Taijie input method.
- `newbe-mono/repos/doubao-input-service`, commit `86b8fb1`. Source 2: the Rust implementation of the Doubao input service.

Files copied into this repository (selected):

From source 2 (`rust/src/`, into `backends/doubao/`):

- `engine.rs`: the adapter layer for the Doubao engine and key helpers.
- `service/mod.rs`: the pinyin composition and voice session state machine. Changed to be exposed through the engine protocol instead of the original Unix socket interface.
- `pinyin.rs`: pinyin codes and candidate handling.
- `lines.rs`, `error.rs`, `paths.rs`: the line protocol, error types, and runtime paths of the adapter layer.

From source 1 (`src/fcitx5/`, into `frontends/fcitx5/`):

- `candidate-paging.h`, `candidate-rules.h`: the candidate window's 5 candidates per page, paging, and selection rules.
- `speech-sessions.h`, `voice-hotkey.h`: voice sessions and the hold-right-Alt hotkey.
- Test scaffolding is adapted from `tests/run-in-container.sh`, `tests/plugin-entry-harness.cpp`, `tests/plugin_entry_fixture.py` (the real plugin runs inside an in-process fcitx5, tested against a fake input field), `tests/candidate-paging-harness.cpp`, and `tests/candidate-rules-harness.cpp`.

These files were copied and then rewritten; they are not kept as-is. Each file's changes are described in the commit messages.

Not migrated (out of scope for this phase):

- From source 2: `server.rs` (the old Unix socket server, replaced by gRPC), `cli.rs`, `usage.rs`, `events/`, `vocab/` (vocabulary, input events, statistics, and the command line).
- From source 1: `doubao-service-client.h` and `doubao-pinyin-transport.h` (the old socket clients, replaced by gRPC), `rime-pinyin-backend.h` (the Rime backend), `english-*` (English practice), `stats-events.h`, `doubao-stats-adapter.h`, `homophones.h`, `speech-correction.h`, `speech-metrics.h`, `speech-replay-backend.h`, `toolbar-visibility.h` (toolbar), and `fake-input-service.py` (replaced by `backends/fake/`).
- Candidate cards, the voice floating window, the settings panel, the KDE tray, and the Xunfei, Azure, local, Qwen, and Fun-ASR engines.

Conventions:

- Copied code must build and test independently in this repository, without depending on paths in the source repositories.
- Logs do not record recognized text.
- The Doubao installer package, runtime prefix, login state, `target/`, and `build/` do not go into the repository.
- Later (2026-12-08) the whole `backends/doubao/` was also removed from version control and kept only on the local machine; see the "Conventions" section of `AGENTS.md` and the "Scope" of ADR 0012. The file list about it in this record describes only the original source at that time and no longer corresponds to the contents of the repository.

### 4. Relationship to ADR 0001 and ADR 0002

- **The "implementation language not yet chosen" in ADR 0001 is filled in by this record.** The other decisions of ADR 0001 stand: native frontends, one Gateway in the middle, all backends as containers, three contracts, an independent outbound exit, and no Reducer in this phase. This record only fills in the language and layout, and does not change the text of ADR 0001.
- **The gRPC transport of ADR 0002 is a precondition of this record.** The tonic/prost on the Rust side and the gRPC on the C++ side both come from gRPC as chosen in ADR 0002. The status of ADR 0002 is changed to Accepted by DOC2 after the latency prototype passes; this record does not change it.
- **The contract directories are unchanged.** `protocol/client/` and `protocol/engine/` are still governed by ADR 0002, and `.proto` files follow the rules of not reusing field numbers and keeping new fields optional.

## Consequences

- The language is unified as Rust. The backends and the Gateway share one workspace and one `Cargo.lock`. The cost is that the C++ frontend's build (CMake and the container) must be maintained separately.
- One Doubao container serves both pinyin and voice. The cost is that the two capabilities are mutually exclusive, so pinyin and voice cannot run in parallel. The benefit is that there is only one engine and one set of adapter code.
- Capabilities follow the declaration. Adding a new engine needs only a directory and one declaration; the Gateway does not change.
- Selective copying means the two copies of the source will diverge. The source commit hashes are recorded in this record so that they can be compared later.
- Given up: moving the source repositories wholesale, supporting Rime and other voice engines in this phase, and the Windows and macOS frontends.
