# 0026 Backends self-report resource usage, shown in the tray panel

Status: Accepted (2026-12-10). Supplements ADR 0011 (tray status panel) and ADR 0023 (engine declarations and features); does not overturn them.

## Context

The tray panel (ADR 0011) only shows "online, degraded, unavailable". The user wants to see in the same panel how much CPU and memory each backend uses and how large its data is. There are three possible sources for the data:

1. The helper process asks podman on the host (`podman stats`, `podman ps --size`). This gives image size and writable-layer size, but only for local containers; it needs container names in the configuration, and the helper process depends on podman.
2. The Gateway mounts the podman socket and asks. Too much privilege; do not do this.
3. The backend reads its own cgroup and reports through the engine contract. This works for local and remote backends, does not depend on a container runtime, but cannot measure image size or the writable layer.

We choose 3.

## Decision

1. **Feature `resource-usage` (revision 1).** A backend that declares it reports readings in the optional field `resources` (field 4, `ResourceUsage`) that is added to `GetHealthResponse`. No new rpc: the Gateway already calls `GetHealth` once a second, so reusing it costs no extra round trip, and implementers do not need an extra mandatory method. The engine protocol `minor` goes up to 1. When the feature is not declared, the Gateway ignores `resources` (the declaration-reading rule of ADR 0023).
2. **Readings are raw values, converted by the Gateway.** The backend reports: the time of the reading, cumulative CPU time (`usage_usec` from `cpu.stat`), memory (`memory.current`), memory limit (`memory.max`, with `max` reported as 0), process count (`pids.current`), and the size of its data directory. The Gateway converts cumulative counters into a percentage from the difference between two readings, so the backend does not have to remember the previous value. An item that cannot be read is reported as 0, meaning "unknown".
3. **The Gateway rate-limits and rounds.** Status is pushed to the frontend via `WatchStatus` whenever it changes; if every second's reading went into the status, the tray would receive a message every second. So each connection has one `ResourceSampler` (`gateway/src/resources.rs`): it publishes once every 5 seconds, CPU is computed from the difference over those 5 seconds, and memory and disk are rounded to 1 MiB. When a connection is rebuilt or a reading is missing, it starts over; old readings are not carried over to a new connection.
4. **Client protocol: `BackendStatus.resources` (field 10, `BackendResources`).** Added, optional. Each item carries a `has_*` flag, which distinguishes "not read" from "really 0". The UI protocol `ServiceOverview` carries `BackendStatus` directly, unchanged.
5. **Shared reading code: `crates/pinshuo-resources`.** It reads the container's own cgroup v2 (inside a container, `/sys/fs/cgroup` is its own level, so no extra privilege is needed). The size of the data directory is measured every 60 seconds by a background thread; health checks read only the cached value. The directories to measure are given by the environment variable `PINSHUO_RESOURCE_DISK_DIRS` (colon-separated); if it is not set, nothing is measured. The wanxiang and asr backends use it; commercial backends have their own local implementations, which are not in this repository, so they must wire it up themselves if they want to show it.
6. **Panel: `Row.usage`.** The helper process formats `BackendResources` into one line of text (a sample: `CPU 12% · 内存 180 MiB / 512 MiB · 数据 8 MiB · 4 个进程`, i.e. CPU 12%, memory 180 MiB of 512 MiB, data 8 MiB, 4 processes), writing only the items that were read. The panel draws one line per backend under the backend's capsule; a backend that reports nothing takes no space. The full line `Row.text` also ends with it, so the tray tooltip reads it too.
7. **Validator: H3 (SHOULD).** A backend that declares `resource-usage` must, when `GetHealth` carries readings, include the time of the reading and the memory.

## Consequences

- Image size and the container's writable-layer size are not visible: they cannot be measured from inside the container. "Data" means only the data directories a backend declares (wanxiang's scheme and user-lexicon directories, and so on). To see those two numbers, a helper on the host would have to ask podman; that is a separate decision.
- CPU is a percentage in which one core is 100, so two fully loaded cores show 200%. Readings update only every 5 seconds, so right after connecting, CPU appears only after one window.
- Memory is read from the cgroup `memory.current`, which includes the page cache, so it will be larger than the process's own resident memory.
- The values are self-reported and the Gateway does not verify them. When a backend is not in a container (process mode), what it reads is the cgroup it runs in (usually the user session), which is large and meaningless; such backends must not declare the feature.
- No container name needs to be configured and nothing depends on `hosting` or `location`: a remote backend that declares the feature also shows its usage.
- Verification: the unit tests in `gateway/src/resources.rs` (conversion, rate limiting, restart, missing readings), `gateway/tests/backends.rs` (declared or not), the unit tests of `crates/pinshuo-resources` (fake cgroup directory), the unit tests of `overview.rs` in the UI, and `pinshuo-probe`'s H3. The values have not been checked against `podman stats` in a real container.
