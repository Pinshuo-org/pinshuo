# 0055 Windows one-click install: Gateway and the Wanxiang backend stay in containers, and a setup script plus the installer bring them up

Status: Proposed (2026-12-19). Extends ADR 0001, 0015 and 0024. Does not overturn them. Background: `docs/research/mainstream-ime-gap.md`. Work list and open risks: `docs/plans/0055-windows-one-click-install.md`.

## Context

On Windows the installer registers the text service and nothing else. Without a running Gateway and a pinyin backend there are no candidates, and the user must deploy containers by hand. On Linux `deploy/pinshuo-install.sh` does the whole job. The owner's direction (2026-12-19): the main edition keeps Gateway and the Wanxiang backend as containers on every platform; they are neither built into the installer nor ported to run natively on Windows.

## Decision

1. **Two containers, Gateway and Wanxiang, on a container runtime the user already has.** Neither is in the installer. Voice and commercial backends are not part of this edition (`deploy/windows/compose.yaml` stays the owner's development path).
2. **The installer does not install a container runtime.** If there is none, the setup step stops with the next action and leaves nothing half done. Docker Desktop is the first supported runtime, Podman follows.
3. **`deploy/windows/pinshuo-install.ps1` is the Windows counterpart of `pinshuo-install.sh`:** same commands, container names, labels, memory limits and Wanxiang data pinning. It runs as the user, never elevated.
4. **There is no Windows Gateway image.** Docker Desktop runs Linux containers, so the release Gateway image is used as it is. It cannot publish a port bound to the container's own loopback, so the Gateway gets an opt-in, `[gateway] listen_any_interface = true`, which allows `listen = "tcp:0.0.0.0:50151"` inside the container. The setup script publishes the port as `127.0.0.1:50151:50151` only, so nothing outside the machine can reach it. Without the opt-in a non-loopback address is still refused. The socat variant `deploy/windows/gateway-win.Containerfile` is not used by the installer.
5. **The installer carries the setup script and its finish page offers to run it** (default on, never in silent mode `/S`), as the user and not elevated; a Start menu entry runs it again later. Two parts are not done: when the frontend cannot reach the Gateway it should say "background service not running" instead of showing nothing (needs a visible message from the proxy or the UI helper), and the installer does not enable the input method for the user (ADR 0015 registers without enabling on purpose; the user adds it in Settings). Both are follow-ups.
6. **Acceptance:** on a clean Windows 11 machine with Docker Desktop running, the installer's defaults lead to `你好` among the candidates for `nihao`; without a runtime, the setup stops with a clear message and re-running it later reaches the same result; uninstall leaves no process, registry entry or Program Files file, and keeps the containers and data unless asked.

## Consequences

- The user needs Docker Desktop or Podman: virtualisation on, about 1.8 GB of memory at the default limits, and Docker Desktop's licence terms for some organisations. The installer removes the manual deployment, not the runtime.
- Loopback TCP has no authentication and is reachable by every user on the machine. ADR 0015 already accepted it; a per-launch token is a follow-up, not solved here.
- One release artefact is added: the script. The Gateway image is the existing one; the Gateway gains the `listen_any_interface` option.
- Measured on one Windows 11 machine with Docker Desktop (2026-12-19, see the plan): the Gateway answers through the publish path with a median round trip of 0.56 ms and a median of 7 to 8 ms per pinyin key, and the Windows bind mount for the data directory works. Not yet measured: first-deployment time on a clean machine, and the clean-VM acceptance run.
- Given up: a Windows edition with no runtime dependency. A native Windows build and a bundled WSL2 distribution were considered and rejected by the owner.
