# Latency comparison test: Gateway on this machine vs on the NAS

Compares the keystroke latency of "the local input method connecting to the local Gateway" and "the local input method connecting to the Gateway on the NAS". Both sides use the same containers: Gateway (with `socat` forwarding) plus the Wanxiang pinyin backend, the same `gateway.toml`, and the same Wanxiang data (without user lexicon).

## Files

| File | Purpose |
| --- | --- |
| `gateway.toml` | Minimal Gateway config, registering only `wanxiang` |
| `compose.yaml` | Local-machine version of the compose file, variables `PINSHUO_LT_DIR`, `PINSHUO_LT_PORT` |
| `compose.nas.yaml` | NAS version (Coolify service), path and port `30601` are fixed |
| `gateway-lt.Containerfile`, `gateway-lt-entrypoint.sh` | Gateway image plus `socat` forwarding, `nodelay` on both ends |
| `results/2026-12-09/` | JSON from this measurement |

The probe is `gateway/examples/latency_probe.rs`:

```text
cargo build --release -p pinshuo-gateway --example latency_probe
./target/release/examples/latency_probe --addr tcp:host:port --label name --rounds 60 --json out.json
./target/release/examples/latency_probe --addr tcp:host:port --status     # check why the backend is unavailable
```

## Results (2026-12-09, control machine on wired connection to the NAS, `ping` round trip average 0.35 ms)

60 rounds per word, `key_first` 300 samples, `key_next` 2340 samples, units in milliseconds, A and B alternated, each run twice:

| Item | Local p50 | NAS p50 | Local p95 | NAS p95 | Local p99 | NAS p99 |
| --- | --- | --- | --- | --- | --- | --- |
| `transport` (minimal RPC) | 0.1 | 0.8 to 0.9 | 0.2 | 1.0 to 1.1 | 0.2 to 0.3 | 1.1 to 1.3 |
| `key_first` | 13.5 to 15.2 | 17.0 to 18.1 | 23.3 to 26.4 | 21.2 to 22.1 | 37.3 to 57.2 | 23.0 to 23.9 |
| `key_next` | 16.0 to 17.6 | 17.2 to 18.9 | 25.2 to 30.2 | 25.4 to 26.2 | 39.6 to 63.4 | 28.5 to 29.5 |

How to read it:

- At the median the NAS is about 1 to 3 ms slower. Transport accounts for only about 0.7 ms of that. The rest is the NAS CPU (2014 i7-4712MQ) running `wanxiang` somewhat slower than the local machine.
- The tail is actually worse locally: during the test the control machine was running more than ten other containers, and their contention pushed the local p99 up. The NAS had only these two containers, so its tail was steadier.
- Only covers pinyin keystrokes and wired networking. Voice (where audio is read from the microphone by a local engine) and Wi-Fi were not measured.

## Pitfalls encountered

1. **`socat` forwarding needs `nodelay`.** Without it, TCP through container port publishing adds about 41 ms per request (Nagle plus delayed ACK), and the `transport` p50 goes from 0.1 to 41. The forwarding in `deploy/windows/gateway-win-entrypoint.sh` now sets `nodelay` on both ends. Docker Desktop's own port publishing may be affected the same way, but this was not verified.
2. **`podman save` put two images into the same docker-archive, and after `docker load` both tags pointed to the same image.** As a result, the `wanxiang` container on the NAS ran as Gateway this time. Save one image per file.
3. **When `pinshuo-gateway:win` and `pinshuo-backend-wanxiang:local` versions do not match, the backend returns `Internal`.** Rebuild with `gateway-lt.Containerfile` based on the current `pinshuo-gateway:local`.
4. **On first start, Wanxiang deploys its scheme, which takes a minute or two on the NAS.** Test only after Pinyin shows `usable=true` in `--status`.
5. **Coolify renames containers.** Container names are `<service name>-<service uuid>`, so filtering by name finds nothing.

## Cleanup on the NAS

Cleaned up after the 2026-12-09 test: the Coolify services `pinshuo-lt` and `pinshuo-lt-loader` were deleted, the directory `/mnt/default/downloads/pinshuo-lt/` was deleted, the two test images on the NAS were deleted, and port `30601` was closed. To test again, follow the "Pitfalls encountered" section in this file: `docker save` and `docker load` each image one at a time, then create the Coolify service with `compose.nas.yaml`.
