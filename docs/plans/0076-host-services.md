# Plan for decision 0076: host services

Decision: [0076](../decisions/0076-host-services-minimal-edition.md). Updated 2026-12-22. A plan changes as work goes on; the decision does not.

## Status

| Item | State |
| --- | --- |
| Decision record | Accepted 2026-12-22 |
| `pinshuo-resources` reads its cgroup from `/proc/self/cgroup` (item 8) | Done 2026-12-22, with tests for a container (`0::/`), a user unit, cgroup v1 and host paths seen from a container. On this machine the old code read `/sys/fs/cgroup` of the whole machine: CPU of every process, and memory and pids 0 because the root has no `memory.current` or `pids.current` |
| User units `pinshuo-gateway.service`, `pinshuo-wanxiang.service` (item 3) | Written 2026-12-22 in `packaging/systemd/`; pass `systemd-analyze --user verify` on Fedora 45 and Debian 13. Not yet started by a real user manager |
| Sub-package `pinshuo-services` in `pinshuo.spec`, `debian/control` and an AUR PKGBUILD (item 4) | Spec and `debian/` done 2026-12-22, checked by `build-rpm.sh` and `build-deb.sh` (see "Trial packaging" below); AUR not started |
| `release.yml` `linux` matrix entry, `.release/assets.expect` lines (item 4) | Done 2026-12-22: matrix entry `services` (`packages: pinshuo-services`, built with `build-rpm.sh` and `build-deb.sh` in containers, only the exact package copied to the release), two `assets.expect` lines; the package goes to COPR, APT and the PPA with the rest (`test-ppa.sh` expects eight debs and checks the services package). AUR not started |
| `pinshuo-install.sh --mode host|container` (item 7) | Done 2026-12-22, default `container`. `install --mode host` installs the frontend and `pinshuo-services` in one package manager run, downloads the data, writes `~/.config/pinshuo-install/gateway-host.toml` and runs `systemctl --user enable --now`; `up` only starts. Every command has a host branch; switching stops and removes the other mode's containers or disables its units (a container without the installer label is refused, as before). Paths are fixed in host mode (`--wanxiang-dir`, `--schema`, `--gateway-config`, `PINSHUO_RUN_DIR` refused); Arch refused until the AUR package exists. Tested only by `deploy/tests/install-dry-run.sh` with stub `systemctl`, `journalctl`, `rpm`; not run against a real user manager |
| Acceptance on clean Fedora and Debian 13 (item 9) | Not started |
| Registration of the two units in `fedora-service` | Not started; needed when they are first installed on this machine |

## Trial packaging (2026-12-22)

From a clean worktree of the commit, with `packaging/rpm/build-rpm.sh` and `packaging/deb/build-deb.sh`, both building eight packages:

- **Contents.** `/usr/libexec/pinshuo/{pinshuo-gateway,pinshuo-backend-wanxiang,pinshuo-init,pinshuo-healthcheck}` and the two units in `/usr/lib/systemd/user/`. The four programs are built with `cargo build --release --locked` in `%build` and `debian/rules`, not by CMake: this is the one package that does not come from CPack (noted in `packaging/README.md`).
- **Dependencies.** RPM: `librime`, `librime-lua`, `librime-octagram` written out, `librime.so.1` from the ELF. DEB: `librime1t64 (>= 1.13.1)` from shlibs, plus `librime-plugin-lua` and `librime-plugin-octagram` written out (Debian 13 and Ubuntu 26.04 both have them, so the DEB does not need to carry the plugins). No dependency on a frontend, Qt, fcitx5 or IBus.
- **Nothing is enabled at install time.** `debian/rules` turns `dh_installsystemduser` off; the spec has only `%systemd_user_preun`.
- **Real typing on Debian's librime.** The packaged backend under `pinshuo-init`, in a Debian 13 container (librime 1.13.1, librime-lua snapshot 20241221) with a copy of the `v18.3.0` data (without the user dictionaries): Ready after about 20 s of first deployment, and `backends/wanxiang/tests/smoke_live.rs` passed (你好 first of 100 candidates, slowest key 315 ms with a 500 ms budget). The log has `custom_phrase.lua:206: attempt to call a nil value (method 'disconnect')` when the filter is destroyed: Debian's librime-lua is older than Fedora's (the Fedora container has no such line). Typing works; whether custom phrases behave the same is not checked.
- **Build image.** `packaging/rpm/Containerfile` gains `librime-devel`, the two plugins, `systemd` and `systemd-rpm-macros`, and turns zchunk off (the NAS mirror answered 502 for the `.zck` metadata during the trial); `build-rpm.sh` tags the image with a hash of the Containerfile so a changed list builds a new image.

## Order

1. **Resource usage.** Change `crates/pinshuo-resources` to resolve `/proc/self/cgroup` (cgroup v2 line `0::<path>`) under `/sys/fs/cgroup`, falling back to the current behaviour. Tests with a fake cgroup tree for both the container case (`0::/`) and a user unit (`0::/user.slice/.../pinshuo-wanxiang.service`). Small, independent, can go first.
2. **Units** (done, `packaging/systemd/`). `Type=exec`, `Restart=on-failure`, `KillSignal=SIGINT` as the containers, `MemoryMax=` 256M and 1536M as the container defaults, no `RuntimeDirectory=` (both units `mkdir -p %t/pinshuo` in `ExecStartPre=`, so stopping one does not remove the other's socket). The Gateway unit removes `gateway.sock` in `ExecStopPost=`. No dependency between them; the Wanxiang unit is only ordered `Before=` the Gateway, and the Gateway's discovery picks the socket up when it appears (ADR 0035). Each unit is skipped by `ConditionPathExists=` until the install script has done its part: the Gateway reads `%E/pinshuo-install/gateway-host.toml` (next to the container mode's `gateway.toml`), the Wanxiang unit needs `~/.local/share/pinshuo/wanxiang/wanxiang.schema.yaml`. The schema is fixed to `wanxiang`; `--schema` for another scheme would need a drop-in.
3. **Package** (done for RPM and DEB). Build the four binaries in `%build` with `cargo build --release --locked -p pinshuo-gateway -p pinshuo-backend-wanxiang -p pinshuo-init -p pinshuo-healthcheck` (the root workspace is already in `vendor/`), add `BuildRequires: librime-devel` (Debian: `librime-dev`), install the units to `%{_userunitdir}` (Debian: `/usr/lib/systemd/user`). Check with `packaging/rpm/build-rpm.sh` and `packaging/deb/build-deb.sh` that the package installs, removes, and that its binaries resolve their libraries. Package names follow CPack elsewhere, but these binaries are not built by CMake: decide whether to add a CMake component for them or to document the exception in `packaging/README.md`.
4. **Release.** Add `host` to the `linux` matrix with `packages: pinshuo-services`, extend `.github/scripts/package-linux.sh`, add the RPM and DEB lines to `.release/assets.expect`, add `packaging/arch/PKGBUILD-services` and its `aur` step.
5. **Install script.** `--mode host|container`, saved with `--save` and by `install`; `host` checks for a supported package manager, installs the packages, writes the configuration (`listen = "unix:<run dir>/gateway.sock"`, `discover = "<run dir>"`, `discover_hosting = "process"`), downloads the data as today, enables the units. `status`, `logs`, `doctor`, `down`, `up`, `update`, `uninstall` gain a host branch (`systemctl --user`, `journalctl --user`). Switching stops and disables the other mode first. Dry-run test cases in `deploy/tests/install-dry-run.sh`.
6. **Acceptance** as in item 9 of the decision, then decide on the default mode.

## Open risks, to measure first

- **Debian's `librime` plugins.** Answered: Debian 13 and Ubuntu 26.04 ship both plugins, and Debian 13's librime 1.13.1 types the pinned Wanxiang data (`v18.3.0`). Left: the `disconnect` error from `custom_phrase.lua` with Debian's older librime-lua, and whether a later Wanxiang release starts to need librime 1.16.
- **Microphone in a user unit.** `parec` under a user unit started at login, before and after PipeWire is up; whether the Gateway needs `After=pipewire-pulse.service`.
- **Socket directory at boot.** `%t` exists for a user unit, but the frontend may start before the Gateway has created `gateway.sock`; check that the frontend's reconnect covers it, as it does for the containers.
- **Sandboxing.** Which of `ProtectSystem=strict`, `ProtectHome=read-only` plus `ReadWritePaths=`, `PrivateTmp=`, `NoNewPrivileges=` work for user units on Fedora 45 and Debian 13 without breaking `parec` or `librime`'s user data writes.
- **Resource numbers.** That a user unit's cgroup has the `memory` and `pids` controllers delegated; if not, those fields stay 0 ("unknown") and the tray must not read that as a fault.
