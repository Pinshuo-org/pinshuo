# Container orchestration and deployment (`deploy/`)

Following decisions 0001 and 0003, apart from the native frontends (Fcitx5 plugins), Gateway and the language backends are all deployed as containers.

## Contents

- `gateway.toml`: the Gateway config used by the container orchestration. The frontend listens on `unix:/run/pinshuo/gateway.sock`. Backends are registered automatically from the shared directory (`gateway.discover`, decisions 0029 and 0035): it scans `/run/pinshuo/*.sock` at startup and again every `discover_interval_ms` (default 5000 ms; write `0` to turn it off), and orders the speech and pinyin engine lists by each backend's declared priority. Backends whose timeout is longer than the default still use `[[backend]]`. A newly started backend does not need a Gateway restart; the next scan registers it and adds it to the list.
- `gateway.example.toml`: a complete reference of config fields with default values (includes test assertions). Refer to it when using `tcp:` addresses across container networks.
- `pinshuo.sh`: a rootless `podman` orchestration script (no need to enable `podman.socket` or install `docker-compose`) that handles building, starting, stopping, and checking status and logs.
- `compose.yaml`: a standard Compose file for environments with `podman.socket` enabled (`systemctl --user enable --now podman.socket`) or Docker Compose.
- `limits.env`: the single source of container memory limits (`role=value`). Both `pinshuo.sh` and `compose.yaml` use it. The commercial backends' limits are in the private repo `pinshuo-ime-adapters/deploy/limits.env`.
- `tests/check-limits.sh`: checks that `limits.env`, the compose defaults and the `pinshuo.sh` resolved values agree (does not need podman).

## Communication design

1. **Frontend to Gateway**: the host and the Gateway container share `$PINSHUO_RUN_DIR` (default `$XDG_RUNTIME_DIR/pinshuo`), mounted at `/run/pinshuo` inside the container, with `--userns=keep-id:uid=1000,gid=1000`. Gateway creates `gateway.sock` with mode `0600`. Host Fcitx5 setting:
   ```bash
   export PINSHUO_GATEWAY_ADDR="unix:$XDG_RUNTIME_DIR/pinshuo/gateway.sock"
   ```
   Container port mapping on `127.0.0.1` is not used, because rootless container port mapping cannot deliver host traffic to the container's loopback address.
2. **Gateway to backends**: Gateway and each backend container both mount `$PINSHUO_RUN_DIR` at `/run/pinshuo`. Gateway connects to a backend at `unix:/run/pinshuo/<backend id>.sock`, which avoids exposing container ports.
3. **Prefix isolation**: orchestration points by default to the Pinshuo-only directory `$XDG_DATA_HOME/pinshuo/prefix`, and does not share a prefix with an old service or `taijie-ime`.
- **Selection records**: Gateway writes multi-engine selection records (the data behind the "selection rate (last 90 days)" bar; counts only, no recognized text) to `/var/lib/pinshuo/history/speech-history.jsonl` inside the container. The host directory is set by `PINSHUO_HISTORY_DIR` (default `$XDG_DATA_HOME/pinshuo/history`). `pinshuo.sh up` creates and mounts it. `compose.yaml` uses the same variable, but the directory must already exist. Without a mount, the history is lost when the container is rebuilt.

## Usage (`pinshuo.sh`)

```bash
cd repos/pinshuo

# 1. Build the images (or build only gateway: bash deploy/pinshuo.sh build gateway)
bash deploy/pinshuo.sh build

# 2. Start the full stack (the runtime data and audio socket of each backend must be ready first)
bash deploy/pinshuo.sh up

# If backends are not ready yet, start only Gateway to verify the connection path (backend features report unavailable until the backends come up)
bash deploy/pinshuo.sh up --gateway-only

# 3. Check status / logs / stop and clean up
bash deploy/pinshuo.sh status
bash deploy/pinshuo.sh logs gateway
bash deploy/pinshuo.sh down
```

- One-shot update of everything on this machine: `bash deploy/update-all.sh` pulls the sources (`--ff-only`, this repository and `pinshuo-ime-adapters`), rebuilds the container images, installs the `pinshuo` command line, restarts the container stack (`pinshuo-stack.service`), and installs the fcitx5 plugins and the UI helper `pinshuo-ui`. It plays a sound before it starts and another one when it ends (a different one on failure; `--no-sound` or `PINSHUO_UPDATE_SOUND=off` turns it off, `--no-pull` skips the pull). Images are built before anything running is touched, so a failed build leaves the current stack alone. The commercial backends (sogou, qqpinyin, baidu, wetype) are not rebuilt. Typing and speech stop for a moment while it restarts the Gateway and fcitx5. The log is in `$XDG_STATE_HOME/pinshuo/update-all-<time>.log`.
- If a backend's image is missing (Doubao, speech engines, Wanxiang, Qingjian, libime), `up` prints a notice and skips it, and starts the rest as usual. Only a missing Gateway image aborts. If images were cleaned up or retagged, rebuild with `build`, or point `PINSHUO_DOUBAO_IMAGE` or `PINSHUO_ASR_<engine>_IMAGE` at an existing image. A standalone `restart-asr <engine>` still fails strictly.
- Decision event collection (decision 0049) is optional. `up` starts the `pinshuo-collector` container after Gateway only if `gateway.toml` sets `export_listen = "unix:/run/pinshuo/export.sock"` (export on, treated as the user consenting to collecting everything in the events) and the image has been built (`bash deploy/pinshuo.sh build collector`). Events are written to `$XDG_DATA_HOME/pinshuo/collector` (mode 0700; change with `PINSHUO_COLLECTOR_DIR`). Without the image it prints a notice and skips. The collector and Gateway must be on the same machine. The collector waits for Gateway itself and reconnects with backoff, so restarting only Gateway needs no action for it. Use `logs collector` for its log; `down` stops it before Gateway.
- `gateway` and every backend container set `STOPSIGNAL SIGINT`, so `down` triggers a graceful exit and removes each one's `.sock` file.

## Usage (`compose.yaml`)

If the user-level Podman socket is enabled on this machine (`systemctl --user enable --now podman.socket`):

```bash
cd repos/pinshuo
PINSHUO_PREFIX="$HOME/.local/share/pinshuo/prefix" \
PINSHUO_BRIDGE="<local path>" \
podman compose -f deploy/compose.yaml up -d
```

## OpenTelemetry metrics (Gateway)

Off by default (ADR 0087). Set the destination on the settings page (引擎维护, 运行指标) or on the command line; a Gateway that mounts the settings directory picks it up within about ten seconds:

```
pinshuo config set otel-endpoint http://<openobserve-host>:<port>/api/<organization>
pinshuo config set otel-headers -      # reads Authorization=Basic%20<token> from standard input
pinshuo config set otel-enabled off    # to stop
```

Environment variables work too. For `pinshuo.sh`, create `~/.config/pinshuo-otel.env` with mode 0600 (`PINSHUO_OTEL_ENV_FILE` picks another path), then recreate the Gateway container. For OpenObserve:

```
OTEL_EXPORTER_OTLP_ENDPOINT=http://<openobserve-host>:<port>/api/<organization>
OTEL_EXPORTER_OTLP_HEADERS=Authorization=Basic%20<base64 of user:ingestion-token>
OTEL_RESOURCE_ATTRIBUTES=host.name=<this machine>
```

The endpoint must be plain HTTP. Metrics are sent every 60 seconds (`OTEL_METRIC_EXPORT_INTERVAL`, in milliseconds); in OpenObserve their names start with `pinshuo_`. Failed exports are not logged, so check there that data arrives.

`compose.yaml` and `pinshuo-install.sh` do not pass these variables.

## Memory limits and health checks

### Memory limits

- Change values only in `limits.env`. `pinshuo.sh` reads it. Each service in `compose.yaml` uses `${PINSHUO_MEM_<role>:-<default>}`, and the defaults must match. After changing them, run `bash deploy/tests/check-limits.sh`.
- One-off override: environment variable `PINSHUO_MEM_<role in uppercase, - replaced by _>`, for example `PINSHUO_MEM_RIME_ICE=2g bash deploy/pinshuo.sh up`.
- Memory and swap are equal, with no swap fallback. If a backend leaks, only that one container is killed and restarted, and Gateway reconnects by itself.
- The values come from the cgroup `memory.peak` (including page cache) and the `anon` figure from `memory.stat`. Measurements on this machine on 2026-12-13 (open-source parts):

| Role | Peak | anon | Limit (old → new) |
| --- | --- | --- | --- |
| gateway | 27 MB | 14 MB | 512m → 256m |
| sensevoice | 706 MB | 677 MB | 1g (unchanged) |
| rime-ice | 1.00 GB | 862 MB | 1g → 1536m (the old limit was already at 92%) |
| rime-frost | 1.07 GB | 974 MB | 1g → 1536m (the old limit was already at 92%) |
| qingjian | 274 MB | 228 MB | 512m (unchanged) |
| libime | 177 MB | 134 MB | 512m (unchanged) |
| collector | 7 MB | 1 MB | 128m (unchanged; measured 2026-12-22) |
| records | 73 MB | 55 MB | 128m (unchanged; measured 2026-12-21 to 12-22, anon did not grow over repeated queries; it holds the decisions in memory, so it grows with the amount of events) |

- The observation window only covers since the container last started (a few minutes to two days). Growth over long runs needs re-measuring after a while:
  `for n in $(podman ps --format '{{.Names}}'); do echo $n $(podman exec $n cat /sys/fs/cgroup/memory.peak); done`.
- rime-ice and rime-frost reach about 0.9 GB anon after two days, while Wanxiang had only 50 MB right after a restart. librime loading the dictionary and grammar model is large by nature, but whether it grows with running time has not been established. Re-measure the same container a day later.

### Health checks

- `tools/pinshuo-healthcheck` is a small binary placed at `/usr/local/bin/` in every image. It connects to the backend's Unix socket and makes one `GetHealth` call (Gateway uses `--connect-only`, which only checks that the socket can be connected). Exit code 0 is healthy, 1 unhealthy, 2 invalid arguments. It prints one status line, with no recognized text or input content.
- A container that speaks the completion protocol (`protocol/postprocess/`) instead of the engine protocol is checked with `pinshuo-healthcheck --postprocess <socket>` (the same `GetHealth` messages and the same verdict, another service path). No such container exists at present: voice translation calls an online service from the Gateway (decision 0068).
- "Healthy" answers "will a restart help": ready and degraded are healthy. A missing dependency (no prefix mounted, no scheme data) also counts as healthy, to avoid pointless repeated restarts. Starting, unavailable, unreachable and timed out are unhealthy.
- The command is written in the orchestration, not in the `Containerfile`: `podman build` defaults to OCI format, which drops the `HEALTHCHECK` instruction. The command uses exec form (`["CMD", "/usr/local/bin/pinshuo-healthcheck", "/run/pinshuo/<backend>.sock"]`), because the Wanxiang and Gateway images are `FROM scratch` and have no shell.
- Interval 30 seconds, timeout 5 seconds. A container is only marked unhealthy after 3 consecutive failures (about 90 seconds). Failures inside `start-period` do not count: 20 seconds for Gateway, 30 seconds for Qingjian and libime, 60 seconds for Wanxiang, rime-ice, rime-frost, azure and azurelive, and 120 seconds for the rest.
- `pinshuo.sh` adds `--health-on-failure restart` by default: when a container is unhealthy, podman restarts it. Change this with `PINSHUO_HEALTH_ON_FAILURE=none` (only mark), `kill` or `stop`. `compose.yaml` only marks the status and does not restart automatically. Gateway's `depends_on` was not changed to wait for healthy, because Gateway is already designed to carry on when one path is missing.
- Network-dependent containers (Doubao, azure, azurelive, Xunfei) have one more condition: the container must have an IPv4 default route (`/proc/net/route`), checked with `sh -c "pinshuo-healthcheck <socket> && grep ..."`. Reason: pasta copies the host routes once, when the container is created. After a reboot the stack can start before DHCP finishes; the containers then have no route for good, and Doubao refuses to record ("network precheck connected=0") while its own health still looks fine. With this check the restart policy recreates the network after about 90 seconds. `pinshuo.sh up` also waits for the host's default route before starting the backends (`PINSHUO_NETWORK_WAIT` seconds, default 90, `0` = do not wait; on timeout it only prints a note, so offline use still works).
- Checking status: the status column of `podman ps` shows `(healthy)` or `(unhealthy)`, and so does `bash deploy/pinshuo.sh status`. For the reason, use `podman healthcheck run <container>` or `podman inspect <container> --format '{{json .State.Health}}'`.
- Old images do not have this program. `pinshuo.sh up` prints a notice and skips the health check. It appears after rebuilding the image.

## One-step install (`pinshuo-install.sh`)

For people who just want it installed and working: no repo clone and no local build. `pinshuo-install.sh` ships with every release (asset name `pinshuo-install.sh`, checksum in the same release's `SHA256SUMS`). It pulls images from GHCR, starts Gateway and the Wanxiang backend, then installs the input method frontend with the distribution's package manager. Linux only. Uses rootless podman or docker, and needs neither `podman.socket`, `podman compose` nor `docker compose`.

```bash
# One command to install
curl -fsSL https://github.com/Pinshuo-org/pinshuo/releases/latest/download/pinshuo-install.sh | bash -s -- install
# Or download first, verify the checksum, then run
bash pinshuo-install.sh install --frontend fcitx5 --with-ui
```

After installing, the command is at `~/.local/bin/pinshuo-install`: `status`, `doctor`, `logs wanxiang -f`, `down`, `update`, `autostart on`, `uninstall [--purge]`. `--help` lists all commands and options. `--dry-run` only prints the changing commands it would run.

**What it does**

1. Downloads the Wanxiang data to `~/.local/share/pinshuo/wanxiang` (the `rime_wanxiang` release and the LTS grammar model, about 400 MB, verified by SHA-256; the attribution notice is written to `PINSHUO-DATA-NOTICE.txt` in the directory). **The Pinshuo Wanxiang image does not include the data** (unlike pinshuo-mini: `backends/wanxiang/Containerfile` has no data stage), so the script downloads it. If the directory already has `wanxiang.schema.yaml`, it is used as is and not overwritten. To use your own data, pass `--wanxiang-dir <directory>` (writable; do not point it at a Rime directory in use; see `backends/wanxiang/README.md`). Upstream LTS releases update in place, so when the checksum in the script is out of date the script reports `SHA-256 mismatch` instead of silently swapping the data. Either get a newer script, or verify the digest on the upstream release page yourself and specify it with `PINSHUO_WANXIANG_GRAM_SHA256`.
2. Pulls `ghcr.io/pinshuo-org/pinshuo-gateway` and `pinshuo-backend-wanxiang` (tags are the release version; `--version latest` takes the newest), and starts two containers. The containers have no shell or command-line client, so their state is judged by the `pinshuo-healthcheck` in the image. The Gateway config is generated by the script (`~/.config/pinshuo-install/gateway.toml`, which auto-registers the backends in `/run/pinshuo`). For your own config, use `--gateway-config`.
3. Installs the frontend: on Fedora, enables the COPR and runs `dnf install`; on Debian/Ubuntu, adds the APT source and runs `apt-get install`; on Arch, only prints the AUR package name. By default it installs the pinyin package (`pinshuo-fcitx5-pinyin` or `pinshuo-ibus-pinyin`, with the shared `-common` pulled in as a dependency). `--with-voice` adds the speech package, and `--with-ui` adds the UI helper process `pinshuo-ui`.
4. The frontend does not fall back to a default address. It refuses to load without the `PINSHUO_GATEWAY_ADDR` plugin. The script writes `~/.config/environment.d/60-pinshuo.conf` and sets it in the current systemd user environment. **An already running fcitx5 or IBus cannot see it. Log out and back in.**

**Without containers (`--mode host`, decision 0076).** `bash pinshuo-install.sh install --mode host` runs the same Gateway and Wanxiang backend as systemd user services instead of containers. Linux and pinyin only, on Fedora (COPR) and Debian/Ubuntu (APT), x86_64; not on Arch until the AUR has the package. Step 2 changes: the script installs the package `pinshuo-services` together with the frontend (programs in `/usr/libexec/pinshuo/`, units `pinshuo-gateway.service` and `pinshuo-wanxiang.service` in `/usr/lib/systemd/user/`). It writes `~/.config/pinshuo-install/gateway-host.toml` and runs `systemctl --user enable --now` on the two units, so they start at login. Steps 1, 3 and 4 are the same. The mode is saved, and the other commands follow it: `status` and `doctor` read the units, `logs` is `journalctl --user`, `down` stops the units and leaves them enabled, `up` starts them without enabling, and `autostart on|off` enables or disables them. The paths are fixed by the units: data in `~/.local/share/pinshuo/wanxiang`, sockets in `$XDG_RUNTIME_DIR/pinshuo`, the `wanxiang` schema. So `--wanxiang-dir`, `--schema`, `--gateway-config` and `PINSHUO_RUN_DIR` are refused in this mode. Memory limits are `MemoryMax=` in the units; change them with `systemctl --user edit`. To switch back, run `install --mode container`. The settings panel (`pinshuo-ui`, page 引擎维护, group 部署方式) shows the saved mode and has a button that opens a terminal running the same `install --mode <other> --with-ui`. Switching either way stops the other mode first (it disables the units, or removes the installer's containers). The data and the lexicon stay where they are. The default is still `container`.

**Windows** has its own script, `pinshuo-install.ps1` (release asset, also carried inside the Windows installer; source `deploy/windows/pinshuo-install.ps1`, decision 0055). It does the same for the Gateway and the Wanxiang backend on Docker Desktop (or Podman), with data in `%LOCALAPPDATA%\pinshuo\wanxiang` and the Gateway on `127.0.0.1:50151` (written to `%APPDATA%\pinshuo\gateway-addr`). Commands: `install`, `data`, `up`, `down`, `restart`, `status`, `logs`, `doctor`, `update`, `uninstall [-Purge]`; `-DryRun` shows what would change. Run it as the user, not elevated. `-Voice` (with `install`, `data` or `update`) also downloads the SenseVoice model and the speech backend image, and `up` then starts `pinshuo-asr-sensevoice`; without it, only pinyin runs. See the voice acceptance record in the [Windows frontend README](../frontends/tsf/README.md) for what was tried (decision 0094).

**Windows 开发用编排（`deploy/windows/compose.yaml`，Docker Desktop，九个容器）的卷**：Gateway 有两个卷在容器重建后保留。`pinshuo-history` 存多引擎选择计数（`speech-history.jsonl`，只有计数，没有文字，没有音频）。`pinshuo-lexicon` 存个人拼音词库 `lexicon.jsonl`（决策 0037），挂在 `/var/lib/pinshuo/lexicon`，只放词库文件和它的锁、临时文件。在这之前词库写在容器的可写层里，`docker compose up` 换了镜像或 `down` 后再 `up` 就丢了。`docker compose down` 保留两个卷；`docker compose down -v` 会删掉它们。只想清空词库，先 `docker compose down`（保留卷），再 `docker volume rm pinshuo-lexicon`，然后 `docker compose up -d`。卷在用的时候删不掉。

`pinshuo-install.ps1` 不挂这两个卷。它的 Gateway 只登记了一个拼音后端（万象），个人词库不学习（决策 0042），所以没有可丢的词库。脚本说明里的"用户词库（user lexicon）"指万象的 `*.userdb`，放在 `%LOCALAPPDATA%\pinshuo\wanxiang`，不是 `lexicon.jsonl`。如果安装脚本以后加入第二个拼音后端，也要给它加上同样的卷。

**Relation to `pinshuo.sh`**: the two scripts manage the same set of services. Container names (`pinshuo-gateway`, `pinshuo-wanxiang`), the socket directory (`$XDG_RUNTIME_DIR/pinshuo`) and the Wanxiang data directory are all the same. So they cannot run at the same time, but the data and the lexicon are shared. Containers started by `pinshuo-install.sh` carry the label `io.pinshuo.installer=1`. When it meets a same-named container without that label (for example one started by `pinshuo.sh up`), it leaves it alone and asks you to run `bash deploy/pinshuo.sh down` first. In reverse, `pinshuo.sh up` also refuses when a same-named container is already running. Develop in the repo with `pinshuo.sh`, and install for personal use with `pinshuo-install.sh`. Images built locally (`pinshuo.sh build` or `pinshuo-install.sh build`, tag `:local`) can be started with `pinshuo-install.sh up --local`.

**Speech backends are not in the one-step script.** Speech engines need model files or cloud keys (see `backends/asr/services/README.md`), which do not suit a one-command install. To add speech, there are two options:

- Use `pinshuo-install.sh down` to stop the two containers, then in the repo run `bash deploy/pinshuo.sh build asr-<engine>` and `up`. This starts pinyin and speech together (same data directory).
- Leave the two one-step containers running and start a speech container yourself, mounting the same socket directory. Gateway scans every 5 seconds, so a new backend is registered without restarting Gateway. For example, a local sensevoice (prepare the model directory per `backends/asr/services/README.md`; the image is `ghcr.io/pinshuo-org/pinshuo-backend-asr-sensevoice`):

  ```bash
  podman run -d --name pinshuo-asr-sensevoice --init --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$XDG_RUNTIME_DIR/pinshuo:/run/pinshuo" -v <model directory>:/models:ro \
    ghcr.io/pinshuo-org/pinshuo-backend-asr-sensevoice:latest \
    --listen unix:/run/pinshuo/sensevoice.sock --engine-id sensevoice --speech-priority 50
  ```

**Tests**

- `bash deploy/tests/install-dry-run.sh`: uses fake podman, docker, sudo and curl. No network, no container runtime needed. Checks the commands printed on each distribution, the differences between docker and podman arguments, the Wanxiang data verification and non-overwrite, the refusal when coexisting with same-named `pinshuo.sh` containers, and the format of the version marker.
- `bash deploy/tests/install-smoke.sh [Wanxiang data directory]`: starts real containers. The script starts two containers, `pinshuo-probe` connects to the backend directly, `pinshuo-latency` goes through Gateway for segmented pinyin, then stops the backend and restores it. Without a data directory it uses the test scheme in `backends/wanxiang/tests/data`. If a `pinshuo-gateway` or `pinshuo-wanxiang` container is already running, it exits immediately and leaves them alone.

**Release**: the `DEFAULT_VERSION="latest" # release-stamp: ...` line is rewritten to the release version by the release pipeline's `release stamp-version`, so a script fetched with `curl` pulls images of the same version rather than `latest`.

## Not covered by this directory

This directory only handles container orchestration for Gateway and the backends. The following steps still need to be done separately:

- Installing the Fcitx5 plugin on the host and the F2 voice input implementation.
