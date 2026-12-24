# Wanxiang backend (backends/wanxiang)

The Pinshuo Wanxiang pinyin backend. It drives the Wanxiang pinyin scheme (`rime_wanxiang`) with `librime`, declares only pinyin capability (`feature.pinshuo.dev/pinyin`), and does not declare exclusivity (no `feature.pinshuo.dev/exclusive`): several sessions can compose at the same time. Voice and the `SetVocabulary` RPC always return `UNIMPLEMENTED`.

- External: serves the gRPC service `pinshuo.engine.v1.EngineService` defined in `protocol/engine/engine.proto`.
- Internal: calls the librime C API directly from Rust (the function table returned by `rime_get_api()`, `src/rime.rs`), with no C code (decision 0017). The protocol layer (`src/engine.rs`) turns a partial selection into "commit on the spot, then clear and replay the remaining pinyin", and replaces the syllable spaces in the preedit with apostrophes (`'`), matching the Gateway's multi-pinyin replay convention (decision 0010). How the remainder is replayed depends on the scheme; see "Partial selection and readiness" below.

## What the automatic tests cover and what they do not

**Covered** (host and the Fedora 45 toolchain container):

- Building and degrading without `librime-devel` on the host: when `build.rs` cannot find `rime_api.h`, it does not link librime, builds with a placeholder, and after startup health reports `DependencyMissing`.
- Protocol-layer unit tests (`src/engine.rs`, `src/keymap.rs`) and gRPC contract tests (`tests/contract.rs`, using the deterministic test double `MockIme`): capability declaration, health state transitions, key mapping, full-table candidates, snapshot increment and invalidation, partial selection committing on the spot, Enter committing raw pinyin, Esc/backspace cancellation, independent sessions, eviction of idle sessions (limit 32), business error codes, and `UNIMPLEMENTED` for voice and vocabulary.
- Real `librime` integration tests (`tests/real_rime.rs`, `tests/real_rime_cap.rs`, `tests/real_rime_replay.rs`, using the minimal scheme `tests/data/mini.schema.yaml` in the Fedora 45 container; `tests/real_rime_double.rs` uses the double-pinyin fixture `tests/data-double/`; `tests/real_rime_canary.rs` checks that a scheme that fails to build is not reported ready, using `tests/data-double-broken/`): deployment, typing, the full table and the `max_candidates` limit, partial selection splitting into a commit plus replay of the remaining pinyin, backspace, Enter, Esc, session independence and reset.
- Container build and orchestration entry points: `Containerfile` builds `pinshuo-backend-wanxiang:local`, and `deploy/pinshuo.sh` startup with the check that skips when data is missing.

**Not covered** (requires real Wanxiang data supplied by the user):

- The first-deployment time in the container, the Lua plugins, the `wanxiang-lts-zh-hans.gram` grammar model, personal `.custom.yaml` patches, candidate ordering and latency with the real Wanxiang scheme need the manual smoke script `tests/smoke-real-wanxiang.sh`, run with real Wanxiang data.
- End-to-end multi-engine aggregation: `pinyin_engines` with the Gateway in the real container orchestration, together with the other pinyin backends.

## Build and test

Run from the repository root `repos/pinshuo`:

```bash
# Host (no librime-devel needed; runs the unit tests and the MockIme gRPC contract tests)
cargo test -p pinshuo-backend-wanxiang --locked

# Fedora 45 toolchain container (includes the real librime integration tests)
backends/wanxiang/tests/run-in-container.sh test
backends/wanxiang/tests/run-in-container.sh build

# Build the runtime image directly (or via the orchestration script: bash deploy/pinshuo.sh build wanxiang)
podman build -f backends/wanxiang/Containerfile -t pinshuo-backend-wanxiang:local .
podman run --rm pinshuo-backend-wanxiang:local --help
```

- The build and package source is `registry.fedoraproject.org/fedora:45` (it ships `librime`, `librime-lua` and `librime-octagram`); override it with `--build-arg BASE_IMAGE=...`. The runtime image starts from `scratch`: `dnf --installroot` installs only `librime` and its two plugins, without the full Fedora base layer, and there is no shell (the entry point is the binary itself). The binary is built with `--profile container` (stripped symbols, LTO; see the root `Cargo.toml`).
- The image runs as the non-root user `pinshuo` (uid 1000). It contains only the binary and the `librime` runtime libraries, not Wanxiang scheme data or dictionaries.

### After upgrading librime: measure the layout again

The librime C structs and the `RimeApi` function table in `src/rime.rs` are hand-written (decision 0017). After changing the librime version or the base image, measure them with C's `offsetof` and `sizeof` against the new `rime_api.h`, and compare with the numbers in the `rime::real::layout` test. In the toolchain container (`run-in-container.sh shell`), write a temporary C file (do not commit it) with `#include <rime_api.h>` and `<stddef.h>`, print `sizeof` for `RimeTraits`, `RimeCommit`, `RimeContext` and `RimeCandidateListIterator`, print `offsetof(type, field)` for the fields listed in the test, and compile and run it with `gcc`. If the numbers differ, change the Rust declarations and the test, then run `run-in-container.sh test` again.

## Prepare the Wanxiang data

The Wanxiang scheme data, grammar model and user dictionary are mounted at runtime **writable** at the container's `/var/lib/pinshuo/wanxiang`. **Prepare a dedicated copy; do not point it directly at the desktop `~/.local/share/fcitx5/rime` that is in use**, so the two do not read and write `*.userdb` or `build/` at the same time, which would cause lock conflicts or dictionary cross-contamination.

The data directory (default `~/.local/share/pinshuo/wanxiang`; override with the `PINSHUO_WANXIANG_DIR` environment variable) must contain:

- `wanxiang.schema.yaml` and the dictionary/config files the scheme depends on
- the `lua/` directory (Wanxiang Lua plugins)
- `wanxiang-lts-zh-hans.gram` (octagram grammar model, if used)
- your own `*.custom.yaml` patches (if any)

It is recommended to copy an existing working Wanxiang directory and clear the old deployment and user dictionary (the container redeploys automatically on first start):

```bash
mkdir -p ~/.local/share/pinshuo/wanxiang
cp -a ~/.local/share/fcitx5/rime/* ~/.local/share/pinshuo/wanxiang/
rm -rf ~/.local/share/pinshuo/wanxiang/*.userdb ~/.local/share/pinshuo/wanxiang/build
```

## Turn off "silent phrase creation" (recommended)

The image defaults to `PINSHUO_WANXIANG_AUTO_PHRASE=false`: at startup it removes only
`lua_filter@*wanxiang.auto_phrase` from Wanxiang's `engine/filters`; other filters and configuration are kept. Rime Ice and Rime Frost are not affected.
Setting the container environment variable `PINSHUO_WANXIANG_AUTO_PHRASE=true` and rebuilding the container restores the override the image generated;
both `deploy/pinshuo.sh` and `deploy/compose.yaml` accept this variable. Running the binary directly keeps the filter by default,
and `--auto-phrase false|true` can override the environment variable explicitly. An invalid value is an argument error.

Turning it off writes `wanxiang.custom.yaml` atomically; YAML layout and comments are normalized. The full original file is saved in the same directory
as `.pinshuo-auto-phrase-backup.json`, and is restored unchanged when turned on. Do not edit custom directly while the override is in effect:
turn it on and rebuild the container first, then change the configuration. If an external edit is detected, startup fails and reports the conflict; it does not overwrite the change.
A user-defined complete `engine/filters` list keeps its other entries; add/remove or nested patches to the list must first be merged into a complete list.
Overrides generated by running the script below by hand before are not part of the image backup; restore them first with the script's `--restore` option.

Wanxiang's `engine/filters` contains `lua_filter@*wanxiang.auto_phrase`. It runs Lua on every candidate, even when phrase creation is not enabled (`add_user_dict/enable_auto_phrase` is off by default).
Measured on the same machine with the same data, over the first 20 inputs (447 keys in total): per-key latency p50 dropped from 353 ms to 12 ms, and p99 from 552 ms to 50 ms;
for the first 100 inputs, the 30-candidate lists were identical in 99 cases, and the first candidate matched 100% (see `experiments/fusion-eval/results/latency.md` in `Pinshuo.Docs`).

```bash
backends/wanxiang/scripts/disable-auto-phrase.sh            # writes wanxiang.custom.yaml, then restarts the Wanxiang container
backends/wanxiang/scripts/disable-auto-phrase.sh --restore  # restore
```

Rime patches cannot remove one item from a list, so the script reads `wanxiang.schema.yaml` in the user directory and writes the whole `engine/filters` without `auto_phrase` into `wanxiang.custom.yaml` (marked; can be run repeatedly). After upgrading Wanxiang, just run it again.
Cost: Wanxiang's built-in English phrase creation (input ending in `\` and committed is recorded in the English dictionary) no longer works; Chinese phrase creation was already off. It affects only the `wanxiang` scheme, not rime-ice or rime-frost.

## `super_symbols` is always removed

At startup the backend also takes `lua_translator@*wanxiang.super_symbols` out of Wanxiang's `engine/translators`. That translator only answers
`/sym` and `/emoji`, and a composition here can only start with a letter, so it could not be reached; it still loaded about 2600 symbol entries
into every IME session, and each key got slower as sessions accumulated.

The list is written as a marked block (`# >>> pinshuo: super_symbols` … `# <<< pinshuo: super_symbols`) under `patch:` in `wanxiang.custom.yaml`.
The rest of the file, comments included, is left as it is and can still be edited; the block is regenerated from the scheme at each start.
If your file already patches `engine/translators` (or `engine`), it is left alone.

## Sessions

The protocol has no call that closes a session, so the backend keeps at most 8 IME sessions. When a ninth is needed, the least recently used one
that is not composing is destroyed; its next key starts a new session, without the earlier context. The same applies to Rime Ice and Rime Frost.

## Running and parameters

The container's default entry point is `pinshuo-backend-wanxiang`; the main command-line arguments are:

| Argument | Default | Description |
| --- | --- | --- |
| `--listen` | `unix:/run/pinshuo/wanxiang.sock` | `unix:/absolute/path` or `tcp:127.0.0.1:port` (loopback addresses only) |
| `--engine-id` | `wanxiang` | Engine identifier written into the capability declaration |
| `--pinyin-priority` | `20` | Pinyin priority (`param.pinshuo.dev/pinyin-priority`); lower wins, `0..=10000` (decision 0029) |
| `--user-data-dir` | `/var/lib/pinshuo/wanxiang` | Read-write user data directory: scheme files, deployment output `build/` and the user dictionary all live here |
| `--shared-data-dir` | same as `--user-data-dir` | Optional read-only shared data directory |
| `--schema` | `wanxiang` | Rime scheme identifier to load |
| `--max-candidates` | `100` | Maximum number of candidates returned per key press (`1..=1000`) |
| `--depth-pages` | `0` | Maximum number of pages to read deep (`0..=20`, 5 per page). When greater than 0, a key press returns only page 1, and deeper candidates are read by the Gateway after a pause via `PinyinCandidates`. Off by default: librime runs in-process, so fetching the full table costs almost nothing, which lets the Gateway see the full table on its first merge and makes page 1 of multi-engine ranking more accurate |
| `--rime-log-level` | `2` | librime log level (`0` info, `1` warning, `2` error, `3` fatal); written to stderr only, no log file on disk |
| `--full-check` | false | Forces a full check at deployment and recompiles all schemes |
| `--auto-phrase` | image `false`, binary `true` | Whether to keep Wanxiang's silent phrase-creation filter; environment variable `PINSHUO_WANXIANG_AUTO_PHRASE`, command line takes precedence |

Exit codes: `0` normal exit; `1` startup or run failure; `2` invalid argument or value (not started).

## Partial selection and readiness

**Partial selection.** When a candidate covers only the start of the composition, the chosen text is committed and the rest is rebuilt. Two modes, chosen from the scheme name (`ReplayMode::for_schema` in `src/engine.rs`):

- **Letters** (full pinyin, every scheme whose name does not start with `double_pinyin`): the remainder is the expanded preedit with the apostrophes removed, and each letter is typed again. Full pinyin spells one syllable as its letters, so the letters are the keys.
- **Keystrokes** (`double_pinyin_*`): the expanded preedit is not the keys (`ni hao ma` is typed as `nihcma`; `aa` shows as `a`). librime keeps the raw input (`get_input`) after a partial selection, including the keys the chosen text used. The backend finds the prefix of the raw input whose expanded letters equal the letters the selection consumed (the letters before, minus the remainder), and tries each such prefix in order. For each, it clears the composition, types the keys after the prefix, and accepts the first whose preedit equals the remainder. If none does, the remainder is dropped, the chosen text stays committed, and the backend logs a fixed message (no user text).

**Readiness.** librime does not report a failed scheme build through the calls the backend makes: `deploy_schema` and `select_schema` return success, and the error appears only in librime's log (for example a missing `punctuator` dependency). The backend therefore runs a built-in check before it reports ready. A table in `src/main.rs` (`canary_for`) gives each known schema one composition to type and the text it must offer in its first candidate page:

| Schema | Keys | Must offer |
| --- | --- | --- |
| `wanxiang`, `rime_ice` | `nihao` | `你好` |
| `double_pinyin_flypy` | `nihc` | `你好` |

The check runs in a throwaway session. If it fails, startup returns an error (`RimeStartError::Canary`) and health is Failed. A schema without an entry in the table is not checked; its log line says "not verified". The success log line is `Wanxiang engine ready (scheme check passed)`.

## Connecting to the Gateway and orchestration

1. Build the image and prepare `PINSHUO_WANXIANG_DIR` as described above:
   ```bash
   bash deploy/pinshuo.sh build wanxiang
   ```
2. In `deploy/gateway.toml`, enable both places (registering the backend without `pinyin_engines` conflicts with the pinyin capability of other backends):
   - Under `[gateway]`, set `pinyin_engines = ["<other pinyin backend id>", "wanxiang"]` (if only Wanxiang is used, write `["wanxiang"]`).
   - Uncomment the `[[backend]] id = "wanxiang"` section at the end of the file.
3. Start the orchestration (`deploy/pinshuo.sh up` automatically starts `pinshuo-wanxiang` when `$PINSHUO_WANXIANG_DIR/wanxiang.schema.yaml` exists; with `deploy/compose.yaml`, add `--profile wanxiang`).

## Other Rime scheme examples: Rime Ice and Rime Frost (decision 0031)

The Wanxiang backend is really "librime plus one scheme's data". By changing the data directory, `--schema`, `--engine-id` and `--pinyin-priority`, the same image runs Rime Ice (`rime-ice`) and Rime Frost (`rime-frost`); each is one container and one socket, and they can join multi-pinyin fusion alongside Wanxiang (decision 0009).

```bash
# 1. Fetch the data (shallow clones into ~/.local/share/pinshuo/rime-ice and rime-frost; writable dedicated copies, not in the image)
backends/wanxiang/scripts/prepare-rime-data.sh all        # or ice, frost

# 2. Start them: deploy/pinshuo.sh up starts them automatically when rime_ice.schema.yaml and rime_frost.schema.yaml are in the data directories
bash deploy/pinshuo.sh build wanxiang
bash deploy/pinshuo.sh up
# with compose: podman compose --profile rime-ice --profile rime-frost up -d

# 3. Verify with real data (default wanxiang; pass the scheme identifier for other schemes)
backends/wanxiang/tests/smoke-real-wanxiang.sh ~/.local/share/pinshuo/rime-ice rime_ice
backends/wanxiang/tests/smoke-real-wanxiang.sh ~/.local/share/pinshuo/rime-frost rime_frost
```

| Instance | Engine id | Scheme | Data directory variable | Priority | First deployment |
| --- | --- | --- | --- | --- | --- |
| Wanxiang | `wanxiang` | `wanxiang` | `PINSHUO_WANXIANG_DIR` | 20 | about ten-plus seconds |
| Rime Frost | `rime-frost` | `rime_frost` | `PINSHUO_RIME_FROST_DIR` | 22 | about 29 s (measured) |
| Rime Ice | `rime-ice` | `rime_ice` | `PINSHUO_RIME_ICE_DIR` | 24 | about 15 s (measured) |

Note: all three instances are librime whole-sentence engines with highly similar candidates, so the "majority agrees" signal in fusion is amplified; their value lies in verifying a multi-instance setup, not in fusion quality. The licenses differ (Wanxiang CC-BY-4.0; Rime Ice and Rime Frost GPL-3.0); see `docs/compliance/open-source-pinyin-samples.md`.

## Manual smoke script

Runs the full gRPC typing smoke test with real Wanxiang data in a separate temporary container (ignored by default; not part of the automatic gate):

```bash
backends/wanxiang/tests/smoke-real-wanxiang.sh /path/to/wanxiang-data-copy
```

The script builds the runtime and toolchain images, mounts `<Wanxiang data dir>` into a temporary container, waits for the scheme to be deployed and ready, then runs `cargo test -p pinshuo-backend-wanxiang --locked --test smoke_live -- --ignored --nocapture`. It verifies Chinese typing, whole-sentence commit, partial selection committing on the spot, the preedit format, Enter committing raw pinyin, and single-key-press latency (< 500 ms).

## Privacy

- The backend code does not write pinyin, preedit, candidates or committed text to logs; it prints only startup state, counts and file paths.
- librime's minimum log level defaults to `2` (errors only), and the log directory is passed as an empty string, so no log file is written to the user directory.
