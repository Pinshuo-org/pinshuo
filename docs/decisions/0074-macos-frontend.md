# 0074 macOS frontend: one InputMethodKit process in Rust, pinyin first, Gateway and Wanxiang in containers as on Windows

Status: Proposed (2026-12-22). The owner confirmed items 4 (system candidate window first), 5 (Gateway and Wanxiang in containers) and 8 (configuration path) on 2026-12-22. Extends ADR 0001, 0005, 0006 and 0055. Does not overturn them. Work list and open risks: `docs/plans/0074-macos-frontend.md`.

## Context

`frontends/macos/` has been "planned" since ADR 0001, which names InputMethodKit (IMK) as the native mechanism. There is no macOS code, package or deploy path yet (`docs/research/mainstream-ime-gap.md` lists macOS as a P2 gap). The owner asked for Mac support on 2026-12-22.

What already exists and carries over:

- `pinshuo-frontend-core` (sessions, pinyin state machine, Gateway client, UI helper client) is shared by fcitx5, IBus and the Windows proxy. It type-checks for `aarch64-apple-darwin` after one fix: the Linux-only `close_range` syscall in `ui_client.rs` is now behind `cfg(target_os = "linux")`, and other Unix systems use the per-descriptor fallback that was already there. `pinshuo-config`, `pinshuo-cli`, `pinshuo-symbols` and `pinshuo-chain` type-check for the same target without changes. Only `cargo check` was run; nothing was linked or run on a Mac.
- ADR 0055 runs the release Linux Gateway and Wanxiang images on Docker Desktop, with the Gateway published on `127.0.0.1:50151` and `listen_any_interface`. Docker Desktop, Podman machine and OrbStack on macOS also run Linux containers in a VM, so the same path applies.
- The release images are built for `linux/amd64` only (`.github/workflows/containers.yml`). Apple Silicon Macs would run them under emulation.

## Decision

1. **One IMK process, in Rust.** The input method is an app bundle (`Pinshuo.app`, installed under `~/Library/Input Methods/` for development and `/Library/Input Methods/` from the package) whose process is the IMK server. IMK already runs the input method in its own process, so the TSF split into a thin DLL and a proxy (ADR 0015) is not needed: the IMK controller links `pinshuo-frontend-core` directly, as the fcitx5 cdylib and the IBus engine do. Bindings are `objc2` and `objc2-input-method-kit`. No Swift, no Objective-C sources.
2. **A standalone Cargo workspace in `frontends/macos/`**, like `frontends/tsf/` and `frontends/ui/`, so the root workspace keeps building on Linux. Key handling and composition logic stay in plain Rust modules that are tested on Linux; only the IMK and AppKit glue is macOS-only.
3. **Pinyin first.** The first version has pinyin only, as the first Windows version did. Voice needs microphone capture on the Mac host, which the container Gateway cannot reach (`parec` in ADR 0045 is Linux-only); it gets its own decision later.
4. **Candidates are drawn by the system first, the Qt helper later.** The first version shows candidates in the IMK candidate window (`IMKCandidates`) and the composition as marked text, which needs no Qt. The Qt helper (ADR 0005, 0006) is added after its macOS checks are done: non-activating, always on top, click-through, placement from the caret rectangle IMK reports, bundle size and startup time. The helper client in `frontends/core` already speaks a Unix socket, which macOS has.
5. **Gateway and Wanxiang in containers, as on Windows (ADR 0055).** A setup script `deploy/macos/pinshuo-install.sh` (or a macOS branch in `deploy/pinshuo-install.sh`; decided when it is written) starts the same two containers on a runtime the user already has, publishes `127.0.0.1:50151` only, and writes the address the frontend reads. The frontend connects over loopback TCP. Unix sockets bind-mounted from the VM are not relied on, because whether they cross the VM boundary differs between runtimes and is not verified.
6. **Images for `linux/arm64` as well.** The Gateway and Wanxiang images are built for both `linux/amd64` and `linux/arm64`, so Apple Silicon does not depend on emulation. Other backends stay amd64 until there is a reason.
7. **Release as a signed and notarized `.pkg`** built with `pkgbuild` and `productbuild` on a macOS runner. Without signing credentials the build is ad-hoc signed and only for testing. Qt, once added, is placed so the LGPL replacement rule and the signature can both hold (open item in `docs/compliance/qt-lgpl.md`). No Mac App Store.
8. **Configuration stays where `pinshuo-config` already puts it on non-Windows systems**, `$XDG_CONFIG_HOME/pinshuo` or `~/.config/pinshuo`, so the command-line tool, the frontend and the settings panel agree without a new path rule. Moving to `~/Library/Application Support/pinshuo` would need its own decision and a migration.
9. **Acceptance for the first version:** on a clean Mac (Apple Silicon, current macOS) with a container runtime running, the package and the setup script lead to `你好` among the candidates for `nihao` in TextEdit and in a browser; selecting by number and by space, Backspace, Enter (commit the letters) and Escape work; switching away from Pinshuo and back does not lose the Gateway connection; with the Gateway stopped, keys go to the application and nothing hangs.

## Consequences

- The Mac edition has the same runtime dependency as the Windows one: a container runtime with about 1.8 GB of memory at the default limits.
- Building and testing the IMK part needs a Mac or a macOS CI runner. The Linux machine can type-check (`cargo check --target aarch64-apple-darwin`) and run the shared logic tests, not the input method itself.
- Signing and notarization need an Apple Developer account, which the project does not have yet.
- One more image architecture to build and test, which roughly doubles the build time of the two images.
- Given up for now: voice on macOS, the Qt candidate card and toolbar in the first version, Intel-only builds before Apple Silicon works, a native Gateway on macOS, and the Mac App Store.
- Code from qingjian's macOS shell (`backends/qingjian-src/apps/macos`) is not copied: it is GPL-3.0-or-later and this repository is Apache-2.0. It may be read for how IMK behaves, as `docs/research/bambooime.md` does for BambooIME.
