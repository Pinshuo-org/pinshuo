# 0016 Windows Frontend Switched to Rust; Its C++ Implementation Retired

Status: Accepted (2026-12-08). The scope is only the Windows frontend (`frontends/tsf/`); the rest of the C++ in the repository was not touched; see "Scope" for the assessment.

## Context

ADR 0003 set "the Gateway and backends in Rust, the frontend in C++." On that basis, ADR 0015 built the Windows thin TSF DLL plus proxy process, using Visual Studio and gRPC from vcpkg on Windows (installing gRPC from scratch took 45 minutes).

After that, an experiment was run: the two components were fully rewritten in Rust, cross-compiled on Linux, and verified on a Windows desktop with the same end-to-end tests. The result was feasible, and the C++ and Rust DLLs and proxies can be swapped freely (the protocol bytes are identical). The maintainer's view: if C++ can be fully retired, rewrite everything in Rust and replace it.

## Decision

1. **The Windows frontend uses Rust, and the C++ implementation is deleted.** `frontends/tsf/` is now a separate Cargo workspace (like `frontends/ui`, it is not part of the root workspace: these crates only make sense on Windows, and the root `cargo build --workspace` must pass on Linux). The C++ version remains in git history.
2. **The architecture of ADR 0015 is unchanged.** Two processes, the named-pipe protocol, synchronous replies, key translation in the DLL, the candidate window in the DLL, and "registration is not activation" all stay the same. What changes is the implementation language and the build method:
   - The protocol is defined by the `ipc` crate. Its bytes match the old `ipc.h`, guaranteed by golden bytes compiled from the C++ version.
   - Item 10 of ADR 0015 (`pinshuo_core` is a static library on Windows) no longer applies: the pinyin state machine in the proxy is Rust.
   - The build uses `cargo-xwin` to cross-compile x86_64, i686, and ARM64 on Linux, so Visual Studio and vcpkg are no longer needed.
3. **The test programs are also Rust.** The end-to-end desktop tests and the fake Gateway are rewritten in Rust; the pipe-level tests (the original `pipe-harness`) become the proxy's integration tests and run on Linux.
4. **The DLL discipline is unchanged and more explicit**: only system libraries are depended on, the C runtime is statically linked, no threads are started, and panics do not cross the COM boundary (each entry point is wrapped in `catch_unwind`, and release keeps `panic = "unwind"`).

## Scope: the rest of the C++ is untouched

The repository has about 12,000 lines of C and C++ in total. The table below is an assessment, **not verified**, and is not a decision.

| Location | Lines | Why it is still C/C++ | Assessment |
| --- | --- | --- | --- |
| `frontends/common` | about 7100 | Framework-independent core shared by fcitx5 and IBus (pinyin, voice, UI helper client), linking gRPC C++ | Can logically be rewritten in Rust (the Windows proxy already has a Rust pinyin state machine and tonic client; the voice part does not). But its users are the C++ adapter layers of fcitx5 and IBus, so those must be decided first |
| `frontends/fcitx5` | about 2900 | Links the fcitx5 C++ plugin API | No mature Rust plugin binding has been found; the approach others take with Rust libraries is to keep a C++ plugin layer. The feasible direction is to shrink the plugin to a thin shell with logic in a Rust process, but that still leaves C++ |
| `frontends/ibus` | about 1300 | Uses libibus (C/GLib) | There are a few experimental Rust IBus implementations (`librush`, pure Rust over D-Bus, and `ibus-dl`, which hand-writes bindings to libibus); their maturity and license (`librush` is LGPL/GPL) have not been assessed |
| `frontends/ui/cpp` | about 320 | cxx-qt bridge, Qt's C++ classes and Wayland | Qt itself is C++, and the bridge code must have a little C++ in cxx-qt's model; it can be removed only by changing the UI framework, which is outside this decision |
| `backends/wanxiang/csrc` | 132 | `pw_rime.c`, a wrapper of librime's C API | Already changed to direct Rust calls in ADR 0017; `csrc/` deleted |
| The adapter layer of `backends/sogou` | 55 | A small C++ adapter layer for the Sogou backend locally (details moved out of version control) | Already changed to Rust in ADR 0019; the C++ files deleted |

To "fully retire C++," the biggest problems are fcitx5 and the UI helper process: the hosts they depend on (fcitx5, Qt) are themselves C++. The likely upper bound is "each host keeps one very thin C++ shell, with all the logic in Rust," rather than zero C++. That point needs its own decision, and this decision does not make it.

## Consequences

- The pinyin logic on Windows now exists in two copies: one in the Windows Rust proxy, and one in `frontends/core` (Rust, shared by fcitx5 and IBus, replacing the deleted C++ `frontends/common`, ADR 0020). They must behave consistently; merging the proxy into core is an optional follow-up and has not been done. (The original text: the C++ `frontends/common` copy existed until `common` was also migrated.) The approach so far has been to port the proxy tests one by one from the C++ pipe scenarios (35 assertions, plus one additional assertion for the order "Reset before CloseSession").
- "The frontend is C++" in ADR 0003 no longer holds for Windows; other platforms still follow it.
- Known differences of the Rust version from the C++ version: it accepts only Gateway addresses of the form `127.0.0.1:port`; `frontend_id` is `tsf`; voice, the interface card, timers, and `Caret` are not ported (the C++ Windows frontend did not have voice either).
- The porting code for Windows that was added to `frontends/common` so the C++ proxy would compile on Windows (`config-files.cpp`, `ui-client.cpp`, and the Windows branches in `CMakeLists.txt`) now has no users and is dead code. **It was removed along with `frontends/common` (2026-12-08, ADR 0020).**
- The verification record and the parts not verified are in `frontends/tsf/README.md`.
