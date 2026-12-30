# Plan for decision 0074: macOS frontend

Decision: [0074](../decisions/0074-macos-frontend.md). Updated 2026-12-22. A plan changes as work goes on; the decision does not.

## Status

| Item | State |
| --- | --- |
| Shared crates build for macOS | **Type-checked, not linked or run.** `cargo check --target aarch64-apple-darwin` passes for `pinshuo-frontend-core`, `pinshuo-config`, `pinshuo-cli`, `pinshuo-symbols`, `pinshuo-chain`. One fix was needed: `close_range` in `frontends/core/src/ui_client.rs` is Linux-only. `cargo test -p pinshuo-frontend-core` still passes on Linux |
| CI for the macOS target | **Written, not yet seen green.** `frontends.yml` has a `macos` job on `macos-15`: `cargo test`, clippy, `bundle.sh` (universal), `build-pkg.sh`, and the package as an artifact. It also builds core on macOS, which replaces the separate `cargo check` step. `rust.yml` runs the logic tests on Linux |
| `frontends/macos/` workspace | **Done.** Own Cargo workspace with `logic/` (platform-independent) and `app/` (IMK glue, `pinshuo-macos`). See `frontends/macos/README.md` |
| Key and composition logic, tested on Linux | **Done.** Key codes and flags to keysyms and routing, marked text with a UTF-16 caret, candidate list, the engine over `PinyinController`, main-thread timers. 21 unit tests, and 6 engine tests against the fake Gateway from `frontends/core` (type and commit, pick by digit and by click, app keys pass through, a dead Gateway does not block keys, commit on focus loss, release on deactivate) |
| IMK app (`Info.plist`, controller, registration) | **Written, type-checked for both Mac architectures, not run.** `PinshuoInputController` (`define_class!`, objc2 0.6), keys via `inputText:key:modifiers:client:`, `--register`/`--disable` through Text Input Sources, panic guard at every Objective-C entry, file log in `~/Library/Logs/Pinshuo/` |
| `IMKCandidates` candidate window | **Written, not run.** Single-column scrolling panel, server sees keys first, selection follows the highlighted row, click selects by text |
| Gateway address file and loopback TCP connection | **Done.** `PINSHUO_GATEWAY_ADDR`, then `gateway-addr` in the config directory (`$XDG_CONFIG_HOME/pinshuo` or `~/.config/pinshuo`, item 8), then `127.0.0.1:50151` |
| `linux/arm64` Gateway and Wanxiang images | **Written, not yet run in CI.** `containers.yml` builds both natively on `ubuntu-24.04-arm` and `ubuntu-24.04`, pushes by digest and joins a manifest list (main branch). `release.yml` adds `images-arm64` and `images-manifest` after `images`. No QEMU. The other images stay `linux/amd64` |
| Setup script for macOS | **Written, tested on Linux only.** `deploy/macos/pinshuo-install.sh` (bash 3.2; Docker Desktop, OrbStack or Podman machine; publishes `127.0.0.1:50151` only; data in `~/Library/Application Support/pinshuo`; does not set the runtime to start at sign-in). `deploy/tests/install-macos-dry-run.sh` runs it with a fake `uname`, `docker` and `podman`. Released as `pinshuo-install-macos.sh` with the version stamped in |
| `.pkg` build, signing, notarization | **Written, signing not configured.** `bundle.sh` and `build-pkg.sh`; `release.yml` has a `macos` job that attaches `pinshuo-<version>-macos-universal.pkg`. Without the signing secrets the app is signed ad hoc and the package is unsigned. A real release needs an Apple Developer ID (secrets listed in the job) |
| Acceptance on a real Mac (item 9) | **Partly done (2026-12-29).** Apple silicon, macOS 27.3, developer install, Colima, release 0.19.0 arm64 images: pinyin typed in TextEdit. Found and fixed: the controller class was registered after `IMKServer` was created, so no key reached Pinshuo; the pinned Wanxiang grammar model digest was out of date (upstream re-uploaded it on 2026-12-22). Not run: the other keys and applications of item 9, secure input, the `.pkg` |
| Qt helper on macOS | **Written (2026-12-29).** `bundle.sh --ui` ships it with its own Qt inside `Pinshuo.app`; universal build checked with Qt 6.9.3 on a Mac, and the installed app starts the bundled helper. Not yet run in CI, signed or notarized, or checked inside real applications |
| Voice on macOS | Decision 0085 (Proposed): the input method records and uploads the audio; hold-to-talk is written and checked with synthesized audio, not yet tried with a real microphone |
| `Pinshuo.Docs` page | Not done |

## Order

1. CI type-check for the macOS target (keeps the shared crates portable from now on).
2. `frontends/macos/` workspace: logic crate (keys, composition, candidate paging) with Linux tests against the fake Gateway in `frontends/core`.
3. IMK app crate: bundle layout, input source registration, controller that feeds keys to the logic crate, marked text, `IMKCandidates`. Build script that assembles `Pinshuo.app` and an install script for `~/Library/Input Methods/`.
4. `linux/arm64` images for Gateway and Wanxiang.
5. Setup script, then the `.pkg`.
6. Acceptance run on a clean Mac (decision item 9).
7. Qt helper, then voice, each after its own checks or decision. Both are written (2026-12-29) and await acceptance inside real applications; the helper is not yet in the `.pkg`.

Items 1 to 5 are written (2026-12-22). What is left before 6: a green `macos` job in `frontends.yml`, and the first release run that builds the arm64 images and attaches the `.pkg`.

## Open risks, to measure on a real Mac first

1. **No Mac in the loop yet (owner, 2026-12-22: no test machine for now).** What each environment can stand in for:
   - **ARM64 Linux** runs the same `linux/arm64` Gateway and Wanxiang images that Docker Desktop, Podman machine and OrbStack run inside their VM on Apple Silicon, so it can check those images (build, start, `nihao` candidates, per-key latency of the engine itself) and run the shared Rust logic tests on aarch64. It cannot check anything macOS does: IMK, AppKit, input source registration, marked text and candidate window behaviour, secure input, the `.pkg`, signing, the VM's port publishing and bind mounts.
   - **GitHub macOS runners** (the repository is public, so standard runners cost nothing) can build and link the IMK app, run its unit tests, assemble `Pinshuo.app` and the `.pkg`, and probably register the input source. To our knowledge the Apple Silicon runners have no nested virtualisation, so no container runtime: end-to-end tests there would use the fake Gateway from `frontends/core`, or a Gateway built natively for macOS for the test only. Not tried.
   - **A real Mac** (owned, borrowed or rented by the hour) is still needed once for the acceptance run (decision item 9) and for the VM measurements below. A macOS VM on this Linux machine is not an option: Apple's licence allows macOS only on Apple hardware.
2. **Latency through the VM's port publishing** on Docker Desktop, Podman machine and OrbStack. Windows measured 0.56 ms median round trip (ADR 0055); macOS is not measured.
3. **Wanxiang data as a bind mount from macOS** into the VM (433 MB, many files): first-deployment time and user dictionary writes over virtiofs are not measured.
4. **Input source registration** without the user adding it by hand (`TISRegisterInputSource`, `TISEnableInputSource`) and the need to log out after the first install.
5. **Secure input** (password fields) disables third-party input methods; check that the frontend does not hold a half-finished composition when it happens.
6. **Emulated amd64 images** on Apple Silicon, if the arm64 images are late: whether librime under Rosetta or QEMU is fast enough per key.
