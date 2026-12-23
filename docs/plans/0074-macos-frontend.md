# Plan for decision 0074: macOS frontend

Decision: [0074](../decisions/0074-macos-frontend.md). Updated 2026-12-22. A plan changes as work goes on; the decision does not.

## Status

| Item | State |
| --- | --- |
| Shared crates build for macOS | **Type-checked, not linked or run.** `cargo check --target aarch64-apple-darwin` passes for `pinshuo-frontend-core`, `pinshuo-config`, `pinshuo-cli`, `pinshuo-symbols`, `pinshuo-chain`. One fix was needed: `close_range` in `frontends/core/src/ui_client.rs` is Linux-only. `cargo test -p pinshuo-frontend-core` still passes on Linux |
| CI check for the macOS target | Not done. Add a `cargo check --target aarch64-apple-darwin` step for the crates above to `rust.yml` so they stay portable |
| `frontends/macos/` workspace | Not started |
| IMK app bundle (`Info.plist`, input source registration, controller) | Not started |
| Key and composition logic, tested on Linux | Not started |
| `IMKCandidates` candidate window | Not started |
| Gateway address file and loopback TCP connection | Not started. `PINSHUO_GATEWAY_ADDR` already accepts loopback TCP (`127.0.0.1:port`) (`frontends/core/src/address.rs`); the macOS frontend needs a default location for the address, as Windows has `%APPDATA%\pinshuo\gateway-addr` |
| `linux/arm64` Gateway and Wanxiang images | Not done. `containers.yml` builds `linux/amd64` only. librime and the Wanxiang plugins must be available for aarch64 in the `dnf --installroot` stage |
| Setup script for macOS | Not done. Start from `deploy/pinshuo-install.sh` (docker branch) and the ADR 0055 choices |
| `.pkg` build, signing, notarization | Not done. Needs an Apple Developer ID for a real release |
| Qt helper on macOS | Not done. Checks from ADR 0005 and 0006 first |
| Voice on macOS | Out of scope for the first version; needs a decision on host-side microphone capture |
| `Pinshuo.Docs` page | Not done |

## Order

1. CI type-check for the macOS target (keeps the shared crates portable from now on).
2. `frontends/macos/` workspace: logic crate (keys, composition, candidate paging) with Linux tests against the fake Gateway in `frontends/core`.
3. IMK app crate: bundle layout, input source registration, controller that feeds keys to the logic crate, marked text, `IMKCandidates`. Build script that assembles `Pinshuo.app` and an install script for `~/Library/Input Methods/`.
4. `linux/arm64` images for Gateway and Wanxiang.
5. Setup script, then the `.pkg`.
6. Acceptance run on a clean Mac (decision item 9).
7. Qt helper, then voice, each after its own checks or decision.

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
