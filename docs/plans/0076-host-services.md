# Plan for decision 0076: host services

Decision: [0076](../decisions/0076-host-services-minimal-edition.md). Updated 2026-12-22. A plan changes as work goes on; the decision does not.

## Status

| Item | State |
| --- | --- |
| Decision record | Accepted 2026-12-22 |
| `pinshuo-resources` reads its cgroup from `/proc/self/cgroup` (item 8) | Done 2026-12-22, with tests for a container (`0::/`), a user unit, cgroup v1 and host paths seen from a container. On this machine the old code read `/sys/fs/cgroup` of the whole machine: CPU of every process, and memory and pids 0 because the root has no `memory.current` or `pids.current` |
| User units `pinshuo-gateway.service`, `pinshuo-wanxiang.service` (item 3) | Not started |
| Sub-package `pinshuo-services` in `pinshuo.spec`, `debian/control` and an AUR PKGBUILD (item 4) | Not started |
| `release.yml` `linux` matrix entry, `.release/assets.expect` lines (item 4) | Not started |
| `pinshuo-install.sh --mode host|container` (item 7) | Not started |
| Acceptance on clean Fedora and Debian 13 (item 9) | Not started |
| Registration of the two units in `fedora-service` | Not started; needed when they are first installed on this machine |

## Order

1. **Resource usage.** Change `crates/pinshuo-resources` to resolve `/proc/self/cgroup` (cgroup v2 line `0::<path>`) under `/sys/fs/cgroup`, falling back to the current behaviour. Tests with a fake cgroup tree for both the container case (`0::/`) and a user unit (`0::/user.slice/.../pinshuo-wanxiang.service`). Small, independent, can go first.
2. **Units.** Write the two units in the repository (directory to be chosen with the packaging, for example `packaging/systemd/`): `Type=simple`, `Restart=on-failure`, `MemoryMax=` from the same defaults as `PINSHUO_MEM_*` (256m, 1536m), `RuntimeDirectory=`-free (the socket directory is `%t/pinshuo`, created by the Gateway unit's `ExecStartPre=` or by the install script), the Wanxiang unit `After=`/`Wants=` nothing and the Gateway unit not ordered on it (the Gateway's discovery picks the socket up when it appears, ADR 0035). Configuration path `~/.config/pinshuo/gateway.toml`, written by the install script.
3. **Package.** Build the four binaries in `%build` with `cargo build --release --locked -p pinshuo-gateway -p pinshuo-backend-wanxiang -p pinshuo-init -p pinshuo-healthcheck` (the root workspace is already in `vendor/`), add `BuildRequires: librime-devel` (Debian: `librime-dev`), install the units to `%{_userunitdir}` (Debian: `/usr/lib/systemd/user`). Check with `packaging/rpm/build-rpm.sh` and `packaging/deb/build-deb.sh` that the package installs, removes, and that its binaries resolve their libraries. Package names follow CPack elsewhere, but these binaries are not built by CMake: decide whether to add a CMake component for them or to document the exception in `packaging/README.md`.
4. **Release.** Add `host` to the `linux` matrix with `packages: pinshuo-services`, extend `.github/scripts/package-linux.sh`, add the RPM and DEB lines to `.release/assets.expect`, add `packaging/arch/PKGBUILD-services` and its `aur` step.
5. **Install script.** `--mode host|container`, saved with `--save` and by `install`; `host` checks for a supported package manager, installs the packages, writes the configuration (`listen = "unix:<run dir>/gateway.sock"`, `discover = "<run dir>"`, `discover_hosting = "process"`), downloads the data as today, enables the units. `status`, `logs`, `doctor`, `down`, `up`, `update`, `uninstall` gain a host branch (`systemctl --user`, `journalctl --user`). Switching stops and disables the other mode first. Dry-run test cases in `deploy/tests/install-dry-run.sh`.
6. **Acceptance** as in item 9 of the decision, then decide on the default mode.

## Open risks, to measure first

- **Debian's `librime` plugins.** Whether Debian 13 and Ubuntu ship the lua and octagram plugins as packages, and whether their `librime` version runs the pinned Wanxiang data (`v18.3.0`). If not, the DEB must carry the plugins itself.
- **Microphone in a user unit.** `parec` under a user unit started at login, before and after PipeWire is up; whether the Gateway needs `After=pipewire-pulse.service`.
- **Socket directory at boot.** `%t` exists for a user unit, but the frontend may start before the Gateway has created `gateway.sock`; check that the frontend's reconnect covers it, as it does for the containers.
- **Sandboxing.** Which of `ProtectSystem=strict`, `ProtectHome=read-only` plus `ReadWritePaths=`, `PrivateTmp=`, `NoNewPrivileges=` work for user units on Fedora 45 and Debian 13 without breaking `parec` or `librime`'s user data writes.
- **Resource numbers.** That a user unit's cgroup has the `memory` and `pids` controllers delegated; if not, those fields stay 0 ("unknown") and the tray must not read that as a fault.
