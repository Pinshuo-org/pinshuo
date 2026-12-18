# pinshuo-latency

Latency measurement program. Connects to the Gateway over the client protocol ([`protocol/client/`](../../protocol/client/README.md)), measures three things, repeats each for several rounds, and prints p50, p95 and the maximum (milliseconds):

| Item | What it measures |
| --- | --- |
| `rtt(GetCapabilities)` | Round trip of an empty request; covers only transport and the Gateway's minimal processing, so it is the lower bound |
| `key <pinyin>` | In synchronous composition, each letter key from sending `PinyinKey` to receiving the reply. Reported in three rows: each key, first key, last key |
| `resolve <pinyin>` | In segmented streaming input, from sending `PinyinResolve` until `PinyinEvents` delivers the first result and the last result (`done`) |

It also lists the participation rate of each pinyin backend in the per-key replies (`ACTIVE/appearances`). With several backends, each key waits for the participating ones, so the slowest lane sets the number for that row;
when latency is high, check here first to see which lane is holding it up. Candidate text is never printed, only timings, counts and engine ids.

```sh
cargo run --release -p pinshuo-latency -- unix:/run/user/1000/pinshuo/gateway.sock
cargo run --release -p pinshuo-latency -- tcp:127.0.0.1:50151 --rounds 50 --pinyin nihao --json
# Windows build (cross-compiled on Linux; Windows is not needed):
cargo xwin build --release --target x86_64-pc-windows-msvc -p pinshuo-latency
```

Options: `--rounds` (rounds per pinyin string, default 30), `--warmup` (warm-up rounds, default 5, not counted), `--pinyin` (repeatable; default `nihao`, `zhongwenshuru`, `jintiantianqihenhao`),
`--timeout-ms`, `--json`. The address syntax matches the Gateway; `unix:` only works on Unix; TCP connections set `TCP_NODELAY` (as the frontend does).
It opens an input session and types key by key, so do not run it while someone is using the input method.

## Direct to a backend engine (`--engine`)

With several backends, per-key latency mixes transport, fusion and the other backends, so it is impossible to tell which lane is slow. Add `--engine` and give the backend's own socket as the address (bypasses the Gateway and uses `protocol/engine`); this measures only that lane:

```sh
cargo run --release -p pinshuo-latency -- unix:/run/user/1000/pinshuo/wanxiang.sock --engine --rounds 30
```

| Item | What it measures |
| --- | --- |
| `rtt(GetHealth)` | Round trip of an empty request; does not go through the input method, so it is the lower bound |
| `key <pinyin>` | Each letter key from sending `PinyinKey` to receiving the reply; reported as each key, first key, last key |

The output ends with the health status and the average number of candidates in the per-key replies. Segmented parsing (`resolve`) is not measured. It occupies one backend session, `latency-engine`, which is reset at the end of each round and at exit; only letter keys are sent: no word selection, no commit, and the user lexicon is not written. If the backend is not ready, it exits with an error right away.

The numbers measured this way belong to "this lane itself": for the same backend, the per-key figure in the Gateway is set by the slowest participating lane; a direct figure lower than that means the slowness is in another lane or in fusion.

A lesson from 2026-12-13: after the `pinshuo-wanxiang` container had run for two days, the direct per-key p50 was 260 to 380 ms (inside the process, `wanxiang-lts-zh-hans.gram` stayed resident at about 400 MB and one worker thread was busy); a new container started from the same data and image gave 6 to 9 ms, and restarting the live container also returned it to 7 to 9 ms. So Wanxiang latency should be measured after the container has run for a while, not only from the numbers right after deployment. The cause has not been identified.

## One measurement (2026-12-09)

The same 8 containers and the same Gateway configuration, all real pinyin backends.
Linux: the Gateway runs in Podman, and the program uses a unix socket. Windows (win01): Docker Desktop, and the program runs on the host and uses `127.0.0.1:50151` (forwarded into the container).
The two machines have different hardware and the numbers are not normalized; the table below only gives orders of magnitude.

| Item (`zhongwenshuru`, p50 ms) | Linux | Windows |
| --- | --- | --- |
| rtt | 0.08 | 0.4 to 0.5 |
| Per key (all 4 lanes participating) | 51 | 136 to 145 |
| Per key (slowest lane dropped, 3 lanes) | | 27 |
| resolve first result | 114 to 118 | 193 to 275 |
| resolve done | 354 | 360 to 389 |

- Transport is not the bottleneck: the Windows round trip is 0.5 ms, less than 0.5 ms more than Linux.
- Per-key latency is set by the slowest participating backend. On Windows, when the slowest lane participates it is around 140 ms; once the Gateway drops it, it falls to 27 ms, lower than Linux's 51 ms;
  this lane comes and goes on Windows (participation 169/260 to 252/260), so the per-key latency of two measurements can differ several-fold. When you see this, compare participation rates first.
- `done` on both sides is set by the slow backend's time limit (about 350 ms; the 600 ms maximum is the limit), so it does not reflect transport.
