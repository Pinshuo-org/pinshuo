# 0050 Records centre: reads the collector's event files, counts input and output by day, and serves an API and a statistics page

Status: Accepted (2026-12-17). Supplements the statements in ADR 0049 that "the Reducer, the page, and the downstream records centre are in another container, not in this repository" and that "`reducer/` is not created in this phase". Now that the collector is stable, the minimal page and statistics go into this repository as a reference implementation of the downstream for the ADR 0049 collector. The body of ADR 0049 is not changed.

> Update 2026-12-22: The LAN domain moved to `*.n.hagicode.com`, and `*.n.pro` was removed. The records centre is now `https://pinshuo.n.hagicode.com`, served with localcool's Let's Encrypt wildcard certificate, so devices no longer need to trust the mkcert root certificate. The text below names `pinshuo.n.pro` and the mkcert certificate as they were at the time; the decisions remain in force.

## Context

ADR 0049 finished the first half of the collection chain: the Gateway records decision events, and the collector writes `events-YYYY-MM-DD.jsonl` by day. The data exists, but nobody can see it.
What is needed now is a basic page and a few basic statistics, to answer first "how much was typed in each day, and how much came out".

## Decision

1. **Add `records/`, a separate container.** Rust (axum) provides a read-only HTTP API and serves the page; the page is in `records/web/`, built with React, Vite, and TypeScript.
   Neither the Gateway nor the collector changes at all. The records centre only reads the collector's data directory (mounted `:ro` in compose), does not connect to the Gateway, and writes no files.
   It is not called `reducer/`: there is no "reduce into downstream storage" step; it reads the files and computes on the fly, so it is named after what it does: a records centre.
2. **Compute from files on the fly; no separate database.** At the scale of personal use (a few thousand decisions a day), holding everything in memory is small. The files in the directory are re-read only when a file's name, size, or modification time changes (checks are at least 2 seconds apart), so refreshing the page does not scan the disk each time.
   If the data grows too large later, switch to an incremental import into a database; the API stays the same.
3. **Definitions.** An event contains only "one decision", with no per-keystroke events and no speech durations, so:
   - **Input**: for pinyin, the number of letters consumed by the chosen word (`input_letters`); for speech, the number of speech segments committed (`speech_segments`). The two are not added together, because their units differ.
   - **Output**: the number of characters in the committed text (`output_chars`, pinyin plus speech, counted in Unicode scalar values; Chinese characters, letters, and punctuation each count as one).
   - **Merging corrections** (ADR 0049 item 4: a correction is recorded separately, and the downstream merges it): a pinyin decision undone by backspace is not counted as input or output, and is recorded separately as `pinyin.undone`; a speech re-choice (`rechosen`) is counted by the text and engines after re-choosing. A correction can be in a file after the target's date, so all files are read first and then merged.
   - **De-duplication:** by `(boot_id, seq)`, so a batch repeated after a collector crash is counted once.
   - Also provided: the pinyin first-choice hit rate (`first_choice / decisions`), how often lexicon-injected words were chosen, the counts of each speech selection method, the average time people spent on confirmed choices, and the distribution of pinyin candidate source backends and speech engines.
4. **The day boundary uses the UTC offset supplied with the request.** The collector splits files by UTC date, but "today" should be today in the user's time zone. The API accepts `tz_offset_minutes` (the page uses the browser's time zone); the default is 0.
5. **The API gives only counts, never the user's input text.** `GET /api/stats/daily`, `/api/stats/summary`, `/api/status`, `/api/health`; the parameters and fields are documented at the top of `records/src/api.rs`.
   There is no authentication, so the listener defaults to loopback only (`127.0.0.1:8787`). In the container it listens on `0.0.0.0`, but compose publishes only to the host's loopback. To let other machines see it, put an authenticated reverse proxy in front; authentication is not added here.
   Responses carry no paths and no raw system error text. Static files are served only from `--web-dir`, and the server rejects `..`, backslashes, percent-encoding, and null bytes.
6. **Gaps in the data must be visible.** The `gap` and `boot_changed` markers that the collector writes are aggregated into `/api/status`, and the page shows a notice when the data is incomplete: these periods' statistics are low. Lines that cannot be read (bad JSON, unknown types) are skipped and counted, so one bad line cannot break the statistics.
7. **Deployment.** `records/Containerfile` (three stages: node builds the page, rust builds the binary, and the same minimal rootfs as the collector). The memory limit is in `records` in `deploy/limits.env`.
   - On this machine: `deploy/pinshuo.sh` manages its lifecycle the same way as the collector (it starts when export is on and the image exists): `build records`, `up` (started together with the collector), `restart-records` (restarts only it), `down`, `status`, and `logs records`.
     The port is published in two places: `127.0.0.1:8787`, and docker0's address (`PINSHUO_RECORDS_PROXY_BIND`; default `auto`: used if docker0 has an address, otherwise not published). The second is for the local reverse proxy: Traefik runs inside a docker container and cannot reach the host's loopback, using the same approach as plasma-plugin-host (`host.docker.internal`).
   - compose: `--profile records`, publishing loopback only.
8. **Proxied through the local Traefik as `pinshuo.n.pro`, and installable as a PWA.** The route file is `deploy/traefik/pinshuo-records.yaml`, installed into `/data/coolify/proxy/dynamic/`. The certificate is localcool's `*.n.pro` mkcert wildcard certificate (HTTPS is a prerequisite for a PWA; devices must trust the mkcert root certificate).
   The page includes a `manifest.webmanifest` (standalone; `start_url` and `scope` are both `/`; 192 and 512 icons plus a maskable icon) and `sw.js`:
   - `/api/` is never cached and always goes to the network: the statistics are computed on the fly, and stale numbers are worse than an error.
   - Page navigation is network-first: on success it updates the cached shell; when offline it uses the cached shell (and the page says that no data can be read). `/assets/` (file names contain content hashes) is cache-first.
   - `sw.js` and the manifest are not under `/assets/`; the server sends them with `no-cache` so updates get through. To change the caching strategy, bump the version number in `CACHE` in `sw.js`.
   - All page paths are absolute, so the page must sit at the root of the domain, not under a sub-path.
   - **There is no authentication behind the proxy**: `*.n.pro` is open to the whole LAN, so any device on the LAN can see the statistics (counts only). To restrict access, add Traefik's basicAuth or ipAllowList to the route.

## Not done

- **No text statistics** (frequent words, common phrases): they would make the API return the user's input text, which needs a separate decision (whether to do it, the local scope, and whether the page needs login).
- **No breakdown by hour or by application.** The events carry no application identifier (ADR 0049 item 5 explicitly does not collect one). Breakdown by hour could be done, but was not in this phase.
- **Segmented pinyin selection in panel input has no data** (ADR 0049's "not done"): this part of the input is not in the statistics, so the statistics are low.
- **CI runs only the Rust part** (`cargo test -p pinshuo-records`); the page's `pnpm test` needs node and is not in `rust.yml`.
- **A window is at most 366 days**; longer ranges must be fetched in pieces.

## Verification

- `cargo test -p pinshuo-records`: `model` (line parsing, unknown enum values do not fail), `dataset` (de-duplication, merging corrections, gap counting, a missing directory), `stats` (the day boundary moves with the offset, leap days, zero-padding, the counting rules for undo and re-choice, clamping the window), and `tests/api.rs` (the real routes with a real directory: counting rules, offset, 400 for bad parameters, no input text in responses, path safety of static files, API only when there is no page directory).
- `records/web`: `pnpm test` (formatting, rounding of the vertical axis, the page: today's numbers and hit rate, the no-data notice, the gap notice, the API-unavailable notice), and `pnpm build` (including `tsc`).
- Manual: 40 days of synthetic data, the real binary plus the built page, checked with a screenshot in a headless Chrome browser.
