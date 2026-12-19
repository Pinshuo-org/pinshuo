# Plan for decision 0055: Windows one-click install

Decision: [0055](../decisions/0055-windows-one-click-install.md). Updated 2026-12-19. A plan changes as work goes on; the decision does not.

## What the setup script does

`deploy/windows/pinshuo-install.ps1`, run by the user (not elevated), PowerShell 5.1 compatible (the one built into Windows).

| Step | Behaviour |
| --- | --- |
| Runtime | Finds `docker` (Docker Desktop first) or `podman`; `-Runtime` forces one. Checks that the daemon answers. No runtime or not running: stop with the next action, change nothing |
| Data | Downloads the pinned Wanxiang schema package and grammar model to `%LOCALAPPDATA%\pinshuo\wanxiang`, checks SHA-256, writes `PINSHUO-DATA-NOTICE.txt`. The version and both digests must equal those in `deploy/pinshuo-install.sh` (checked by `deploy/tests/install-ps1-dry-run.sh`) |
| Containers | Named volume `pinshuo-run` for the sockets, a generated Gateway config (`listen = "tcp:0.0.0.0:50151"` with `listen_any_interface = true`, backend discovery in `/run/pinshuo`), `pinshuo-backend-wanxiang` and `pinshuo-gateway` (the same Linux images as `pinshuo-install.sh`), label `io.pinshuo.installer=1`, restart `unless-stopped`, memory limits as on Linux, port published on `127.0.0.1:50151` only |
| Address | Writes `%APPDATA%\pinshuo\gateway-addr` (`127.0.0.1:50151`), which the TSF proxy reads |
| Commands | `install`, `data`, `up`, `down`, `restart`, `status`, `logs`, `doctor`, `update`, `uninstall [-Purge]`, `version`; `-DryRun` prints what would change |

## Status

| Item | State |
| --- | --- |
| Script with all commands above | Written. Checked on Linux with PowerShell 7 and a fake `docker` (`deploy/tests/install-ps1-dry-run.sh`), and **run on Windows 11 with Windows PowerShell 5.1 and Docker Desktop 29** (`install -DryRun`, `doctor`, `data`, `up`, `status`, `down`; 2026-12-19). `up` reached ready in 2 s with the data already present; `doctor` reported all good |
| Windows Gateway image | **Not needed (decided).** The Linux Gateway image is used; `listen_any_interface` (`gateway/src/config.rs`) lets it listen on `0.0.0.0` inside the container while the script publishes `127.0.0.1` only. `deploy/windows/gateway-win*` stay as the owner's development path and are not used by the installer |
| Script as a release asset, `DEFAULT_VERSION` stamped | **Not done.** Needs a `pinshuo-install.ps1` line in `.release/assets.expect`, the `deploy-script` job in `release.yml`, and `SHA256SUMS` |
| Installer finish page, "service not running" hint, enabling the profile | **Not done** (`frontends/tsf/installer/pinshuo.nsi`, `frontends/tsf/proxy`) |
| Clean-VM acceptance run | **Not done.** The test machine already had Docker Desktop, the images and the owner's own Pinshuo volumes, which were left alone (the run used test directories and the volume name `pinshuo-test-run`, since removed) |

Found on Windows and fixed in the script: PowerShell 5.1 drops double quotes embedded in arguments to native programs (label check now uses `{{json .Config.Labels}}`); Docker Desktop 29 rejects `--log-opt max-file=1` (the script uses 2; **`deploy/pinshuo-install.sh`'s docker branch still passes `max-file=1` and probably fails the same way, not checked**); a crash-looping container made the readiness wait run its full 240 s (now detected as a failure at once).

## Open risks, to measure on a real Windows machine first

1. **Latency through the runtime's port publishing. Measured, acceptable.** `pinshuo-latency.exe` (cross-built with `cargo xwin`) on the Windows host against `tcp:127.0.0.1:50151`, 30 rounds, Docker Desktop 29 (WSL2), one machine: `GetCapabilities` round trip p50 0.56 ms (p95 1.01); per key p50 6.8 to 8.1 ms (p95 8.2 to 11.7), which is no slower than the engine alone on the Linux machine (10 to 13 ms per key for the same strings, direct to the backend socket, `deploy/latency-test/results/2026-12-13`; different hardware, so this shows the publish path adds no visible cost, not how much it adds); `resolve` p50 34 ms for `nihao`, 102 ms for `zhongwenshuru`, 125 ms for `jintiantianqihenhao`. Not compared with a native Linux run on the same hardware.
2. **Data directory as a Windows bind mount. Works.** The backend deployed the scheme from `%LOCALAPPDATA%\pinshuo\wanxiang` (433 MB, 92 files) and answered; the per-key figures above were measured on it. Whether the user dictionary survives many writes on the mount is not tested.
3. **Containers run as root (`--user 0:0`).** It avoids setting permissions on the named volume, as the Linux script does for rootless docker. In Docker Desktop that is root inside the VM, not on Windows. Revisit once measured.
4. **First-deployment time** of the Wanxiang scheme: not measured separately (the backend was ready within the wait). Idle memory after the measurement run: Gateway 3.6 MiB, Wanxiang 24.9 MiB (`docker stats`). Data download and verification took about 75 s.
5. **Podman on Windows** is not verified for port publishing (pinshuo-mini notes the same). The script accepts `-Runtime podman` but only Docker Desktop is a target of the acceptance run.
6. **Docker Desktop start at login** cannot be set by the script; it tells the user to turn it on, because the containers are gone after a reboot otherwise.
