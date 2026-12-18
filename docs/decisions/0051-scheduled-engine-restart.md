# 0051 Scheduled engine restart: a supervisor in the container runs as PID 1, and the Gateway sends restart commands at fixed times set by the user

Status: Accepted (2026-12-18). Supplements ADR 0041 (the first batch of additions to `AdminService`'s "engine start/stop will be added later": restart) and ADR 0043 (the settings panel only reads and writes files, and does not connect to the Gateway). Does not overturn them.

## Context

Long-running upstream engines (input-method backends and recognition services) gradually degrade: memory grows, handles leak, and the state of the Wine input method accumulates. The user wants to set fixed times in the settings panel, at which the system restarts the engines, to keep them healthy.

Today it is not possible to restart only the engine:

- The Rust backends (`wanxiang`, `qingjian`, `libime`) use `FROM scratch` images, and the engine binary itself is the `ENTRYPOINT`; no other process can kill it and start it again.
- The recognition services (`backends/asr/services/entrypoint.sh`) use bash to run two child processes; if either exits, the whole container exits.
- `deploy/pinshuo.sh` already uses `--init`, but that only forwards signals and reaps zombie processes; it does not restart child processes.
- Relying on "the engine exits, the container exits, and `--restart on-failure` starts it again" does not work either: `on-failure` does not restart on exit code 0, and a scheduled restart must not be treated as a failure.
- The Gateway runs in a container with no podman privileges, and should not have them.

## Decision

1. **New supervisor `tools/pinshuo-init` (a small static binary). Every upstream engine image uses it as its `ENTRYPOINT` (PID 1).**
   `pinshuo-init [--control <path>|auto] [--grace-ms N] [--signal INT|TERM] -- <command> [args…]`: it starts the command that follows as a "unit", supervises it, forwards INT/TERM, and reaps zombie processes.
   - The unit is the original entry point: for Rust backends it is the engine binary; for recognition services it is the existing `entrypoint.sh` (which already stops its two child processes cleanly on TERM, so it is not rewritten).
   - **Unplanned exits are unchanged:** if the unit exits by itself, the supervisor exits with the same exit code, the container exits, and `--restart on-failure` and the health checks handle it. This does not change; the existing failure-recovery behaviour is unchanged.
   - Receiving INT/TERM (from `podman stop`) is a normal stop, with exit code 0.
   - **Planned restart:** on a `restart` command, the supervisor first sends INT to the unit's process group (matching the `--stop-signal SIGINT` used by the orchestration; the backends rely on it to clean up their sockets; `--signal TERM` can change this), waits `--grace-ms` (default 10000), and sends KILL if it has still not exited, then starts the unit again. The container is not stopped and not rebuilt.
2. **Control channel: `<run dir>/<id>.ctl`** (`--control auto` derives it from `--listen unix:/…/<id>.sock` in the command: one image can run several engines, such as the wanxiang image running rime-ice and rime-frost as well, and identity is decided only by the `--listen` given by the orchestration). It is a Unix socket with permission 0600, taking one line of text per command.
   - `restart`: replies `ok restarted pid=<N> count=<K>`, or `err <reason>`. The reply comes after the new unit has been started; it does not wait for the unit to become ready (readiness is handled by health checks and the Gateway's reconnection, ADR 0009 and ADR 0035).
   - `status`: replies `ok running pid=<N> restarts=<K> uptime_s=<S>`.
   - Not gRPC: the supervisor needs to be very small and must not depend on an async runtime, and the only caller is the Gateway.
   - The suffix is `.ctl`, not `.sock`, so ADR 0029's automatic registration (which accepts only `<id>.sock`) does not treat it as a backend.
   - The run directory and the backend sockets are the same shared directory (the Gateway already mounts it), so no new mount is needed.
3. **The Gateway owns the timing.** A new module, `gateway/src/restart.rs`:
   - It reads two files from the settings: `engine-restart-times` (comma-separated `HH:MM`; empty or missing file = off; at most 4) and `engine-restart-engines` (a list of engine ids; empty = all engines that have a `.ctl`). They are hot-reloaded by modification time, so the Gateway does not need restarting when they change.
   - **Fixed times, in the user's time zone.** The Gateway image has no time zone database, so the orchestration passes `--tz=local` to the Gateway (podman puts the host's `/etc/localtime` into the container), and the Gateway uses libc's `localtime_r` to get local time; daylight saving is handled by the system.
   - When the time comes, engines are restarted **one at a time**, never at once: after one restart, the Gateway waits for that engine's health check to recover (at most 60 seconds) before restarting the next, so pinyin or speech engines do not all become unavailable together. If a backend is restarting, its lane in a composition exits and the others continue (ADR 0009 item 8).
   - The same time triggers only once per day. If the Gateway is not running at that time, it does not make up for it later.
   - An engine with no `.ctl` (an old image, or an adapter backend not yet integrated) is skipped, and this is recorded in the log and in the management service as "not hooked up to supervision".
4. **Two RPCs are added to the management service (`protocol/admin/admin.proto`):** `EngineList` (for each engine: id, whether registered, whether healthy, whether it is hooked up to the supervisor, the number of scheduled restarts, and the seconds the current process has been running) and `EngineRestart` (restart by id immediately; manual and scheduled restarts go through the same code, `restart::restart_engine`). Business errors go in the response's `error` branch, with new error codes `ENGINE_NOT_FOUND`, `ENGINE_UNSUPERVISED`, and `RESTART_FAILED`. The frozen-list test `crates/pinshuo-proto/tests/admin_contract.rs` is updated to match.
5. **The settings panel only writes files (ADR 0043).** Two new settings, `engine-restart-times` and `engine-restart-engines`, are defined in the settings table of `crates/pinshuo-config`, and `pinshuo config` on the command line picks them up automatically. The settings panel's table of values is updated to match, and `panel_choices_and_defaults_agree_with_the_shared_settings_table` compares the two.
   The Gateway container mounts the configuration directory read-only at `/settings`, and `gateway.toml` uses `settings_dir = "/settings"` to point to it. Without that mount there are no scheduled restarts (manual RPCs still work).
6. **Order of rollout.** This repository first hooks up `wanxiang` and the recognition services (`asr`), then `qingjian` and `libime`. The private repository `pinshuo-ime-adapters`'s sogou, baidu, qqpinyin, wetype, doubao, and xunfei are each hooked up separately. Engines that are not hooked up are not affected; they simply do not take part in scheduled restarts.

## Implementation status (2026-12-18)

Done and tested:
- `tools/pinshuo-init`: the supervisor, with 13 behavioural tests (exit-code pass-through; `restart` changes the pid while the container does not exit; KILL escalation when a signal is ignored; signal forwarding; 0600 permissions; cleanup of grandchild processes; `--sweep`). `--sweep` clears leftover processes outside the process group in the container during a restart (Wine's wineserver), and it acts only when the supervisor is PID 1 or its parent is PID 1 (`podman run --init`); otherwise it ignores the option and prints a warning. Verified in a real container.
- The Containerfiles of `wanxiang`, the recognition services (`asr`), `qingjian`, and `libime` now use it as the entry point. All four images are built and were verified on real hardware (`restart` changes the pid; the container's StartedAt and RestartCount do not change; `podman stop` takes under 1 second; exit code 0).
- Settings panel page "Engine maintenance" (`maintenance`, in `settings_panel.rs`; the UI label is 「引擎维护」): two text items write the same pair of files, and leaving one empty clears it. 329 in-container UI tests pass.
- Private repository `pinshuo-ime-adapters`: `backends/init` is a copy of the same source; the ENTRYPOINTs of six adapter backends (the two Sogou Containerfiles, Doubao, QQ pinyin, Baidu, WeChat, and Xunfei) are hooked up; the Wine-based ones use `--sweep`. The build stage of the Baidu image has been verified to produce `pinshuo-init`; the others have not been built.
- Gateway: `gateway/src/restart.rs` (parsing the time table, once a day, restarting one at a time and waiting for recovery, skipping engines not hooked up), the configuration item `settings_dir`, the two `AdminService` RPCs, and the frozen list.
- Settings `engine-restart-times` and `engine-restart-engines` (`crates/pinshuo-config`; can be set with `pinshuo config`; there is an alignment test for the Gateway's read/write rules).
- The command line `pinshuo engine list|restart` (`tools/pinshuo-cli/src/engine.rs`): it goes only through the Gateway, with no file fallback. Tests with a fake management service cover listing, successful restart, rejection for not hooked up and not found, connection failure, and `--offline`.
- Orchestration: `deploy/pinshuo.sh`, `compose.yaml`, and `gateway.toml` mount the settings directory and give the Gateway the local time zone.

Real-hardware verification (2026-12-18, isolated containers and run directory, image tag `init-test`; the live containers were not touched): the Gateway, `wanxiang`, `qingjian`, and `libime` started together. With `engine-restart-times` set two minutes ahead, at the time the Gateway logged "定时重启:到点,开始一轮" (scheduled restart: time reached, starting a round); the three engines were restarted one at a time (each +1), and the containers were not rebuilt. `pinshuo engine list|restart` worked against them. The recognition-service image (azure) was also verified for its control socket and `status`.

Not done:
- Switching the live deployment to the new images (requires `deploy/pinshuo.sh build` and then recreating the containers, which briefly interrupts input).
- Full builds and real-hardware verification of the Wine images in the adapter repository, except the Baidu build stage (they need their own build contexts such as `bridge.exe`).

## Consequences

- **Each engine image must be rebuilt** before it has a supervisor. Old images keep working; they just have no `.ctl` and are skipped.
- During a restart the engine is unavailable (Wine-based startup takes tens of seconds). The first version **does not check whether the user is typing**, so it is recommended to set the times at night. To avoid a time when someone is using it, the Gateway could check whether a session is idle before `restart`; the protocol would not need to change.
- The supervisor is the new PID 1, and if it fails itself it takes the container down with it. So it does only starting, stopping, forwarding, reaping, and one control socket; nothing else.
- **Rejected:** a host-side scheduled `podman restart` (the simplest, but it rebuilds the whole container, the Gateway does not know, and it cannot restart only the engine process); mounting the podman socket into the Gateway (too much privilege); and writing the supervision logic into every backend (different languages, and Wine-based and Python-based services would each need a copy).
- The control socket has no authentication; it relies on 0600 and on the same user. If cross-host deployment is supported later, authentication must be added first.
- Logs do not record user input; restarts record only the engine id, the time, and the result.

## Verification

- `tools/pinshuo-init/tests`: unit start and exit-code pass-through, the pid changes after `restart`, KILL when TERM is ignored, exit code 0 for INT/TERM, control socket permissions 0600, and a bad command replies `err`.
- Gateway: the scheduling logic (time table parsing, crossing midnight, once a day, hot reload) is unit-tested with a fake clock; restarting one at a time and skipping engines not hooked up are tested with a fake supervisor socket.
- Images: after `wanxiang` and one recognition engine are built, `restart` is run inside them with `podman exec`; confirm that the container did not restart, the engine's pid changed, and the health check recovered.
