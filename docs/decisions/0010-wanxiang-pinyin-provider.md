# 0010 Wanxiang Pinyin Backend: librime Driving the Wanxiang Scheme, Running in a Container

Status: Accepted (2026-12-08). Does not overturn earlier decisions; adds a pinyin backend container per ADRs 0001 and 0003, and connects it to the Gateway through `pinyin_engines` per ADR 0009.

## Context

Pinshuo's existing pinyin capability has only `backends/doubao` (the Doubao engine, mutually exclusive with voice). ADR 0009 already let the Gateway use several pinyin backends at once (`pinyin_engines`) and fuse their candidates. Users want to bring in the Wanxiang pinyin input method (`rime_wanxiang`, a pinyin scheme running on the Rime engine) as an independent pinyin provider, running in a container, so that it can be used alone or alongside Doubao for multi-engine fusion.

The Wanxiang scheme depends on three prerequisites:

1. It needs `librime` built with the Lua plugin and the octagram language-model plugin (`librime-lua`, `librime-octagram`) to load Wanxiang's Lua scripts and `.gram` language models.
2. The scheme files, dictionaries, and language models (`.gram`) are large and carry the user's own `.custom.yaml` patches; at run time, deployment output (`build/`) and the learned user dictionaries (`*.userdb`) are also written.
3. librime's default interaction differs from the Pinshuo engine protocol (`protocol/engine/engine.proto`) in two places: during a partial selection librime keeps the selected text at the start of the preedit instead of committing it at once, and it separates syllables with spaces rather than apostrophes.

## Decision

1. **A new backend, `backends/wanxiang` (Rust with a thin C shim calling `librime`).** (The C shim has been superseded by ADR 0017; the items below about `cc`, `csrc/pw_rime.c`, and "no hand-written layout" no longer hold, the rest still stands.)
   - `build.rs` looks for `rime_api.h` (the environment variable `PINSHUO_RIME_INCLUDE`, then `/usr/include` and `/usr/local/include`). If found, it compiles `csrc/pw_rime.c` with `cc`, links `librime`, and enables `cfg(pinshuo_rime)`; if not found, it passes the build as an "engine-less" placeholder, and after startup the health status reports `DependencyMissing`. This way, when the host does not have `librime-devel` installed, the build and tests of the root Cargo workspace are not blocked.
   - It does not use `bindgen`. A thin C layer in `csrc/pw_rime.c` wraps calls to `rime_get_api()`; the struct layouts are guaranteed directly by the system `rime_api.h`. librime's session interface does not guarantee concurrency safety, so on the Rust side one mutex serializes access, and the gRPC layer isolates the synchronous blocking calls with `tokio::task::spawn_blocking`.
   - The protocol layer (`src/engine.rs`) depends only on the `Ime` trait. The test double `MockIme` and the real `RimeIme` share the same session state, snapshot, and result-code conversion.

2. **Containerized on Fedora 45; Wanxiang data is not baked into the image.**
   - `backends/wanxiang/Containerfile` uses `registry.fedoraproject.org/fedora:45` and installs `librime`, `librime-lua`, and `librime-octagram` directly from the distribution repositories (the build stage adds `rust`, `cargo`, `gcc`, `librime-devel`); no separate `rime-data` is needed.
   - The image contains only the binary and the runtime libraries, and runs as the non-root user `pinshuo` (uid 1000). The Wanxiang data directory (`wanxiang.schema.yaml`, `lua/`, `wanxiang-lts-zh-hans.gram`, `*.custom.yaml`) is mounted read-write at `/var/lib/pinshuo/wanxiang` at run time via `PINSHUO_WANXIANG_DIR` (default `~/.local/share/pinshuo/wanxiang`); the deployment output `build/` and `*.userdb` persist in the host volume. The container does not point at the desktop `fcitx5/rime` directory in use, to avoid dictionary locks and state contaminating each other.
   - It first starts the gRPC service and reports `HealthReason::Starting` ("the Wanxiang scheme is being deployed"), then deploys the scheme in a background blocking thread and attaches the engine. If `wanxiang.schema.yaml` is missing, it reports `DependencyMissing`, without affecting Gateway startup or other backends.

3. **Capability declaration and session model.**
   - It declares only `CAPABILITY_PINYIN`, with `engine_exclusive = false` (each `session_id` maps to an independent librime session, up to 32; when exceeded, idle sessions are evicted), `speech_level = false`, and `supports_vocabulary = false`. The voice and `SetVocabulary` RPCs return `UNIMPLEMENTED`.
   - Each keystroke fetches at most `max_candidates` candidates (default 100; CLI range `1..=1000`), matching the protocol's "return the full table" and the Gateway's paging model.

4. **Preedit normalization and simulation of partial-selection commits.**
   - **Preedit syllable separator:** librime inserts spaces between syllables; the backend replaces them with apostrophes on output (`ctx.preedit.replace(' ', "'")`). The length is unchanged, and the byte cursor `cursor` is unchanged, aligning with `backends/doubao` and with the Gateway's multi-pinyin replay (`call_realign` accepts only letters and apostrophes).
   - **Partial selection:** after librime selects a word-group prefix, it stays in the composition by default (`sel_start > 0`; the preedit becomes "selected text + remaining pinyin"). When the backend detects an empty `commit` with `sel_start > 0`, it splits the selected text out at `sel_start` on a character boundary as `commit_text`, takes the remaining pinyin letters and apostrophes, clears librime's current composition and replays the remaining pinyin, then returns `PinyinCode::Committed` together with the new preedit and candidates.
   - **`consumed_lens` left empty:** it does not infer the per-candidate prefix consumption; empty means "each candidate consumes the whole preedit" (in line with the convention in `engine.proto`). When a partial candidate is selected, the Wanxiang backend itself splits out the commit and replays the remaining pinyin; the Gateway then aligns the other pinyin lanes by replaying.

5. **Orchestration and privacy.**
   - `deploy/compose.yaml` adds a `wanxiang` service (placed under `profiles: [wanxiang]`, not started by default); `deploy/pinshuo.sh` supports `build wanxiang` and `logs wanxiang`, and on `up` it checks whether `wanxiang.schema.yaml` exists in `PINSHUO_WANXIANG_DIR`; the Wanxiang container starts only if it exists, otherwise it is skipped.
   - `deploy/gateway.toml` and `deploy/gateway.example.toml` provide commented-out Wanxiang backend registration examples. Because registering the backend without setting `pinyin_engines` triggers a pinyin capability conflict, enabling Wanxiang requires uncommenting both the backend registration and `pinyin_engines`.
   - Pinyin, preedit, candidates, and committed text are not written to backend logs; librime's minimum log level defaults to `2` (errors only), and `log_dir` is passed as an empty string (nothing is written to the user's directory).

## Consequences

- **Given up:**
  - Sentence-level context prediction after a partial selection, and undoing a selection with backspace. After the remaining pinyin is cleared and replayed, librime sees only the remaining pinyin and no longer keeps the first half of the sentence just committed as context; backspace also edits only the remaining pinyin. Keeping these two would require changing `protocol/engine` so the frontend and the Gateway understand "a selected prefix inside the preedit," which violates the principles of backend replaceability and a stable single-backend path.
  - Baking the Wanxiang scheme and language models into the container image. This keeps the image small and avoids distributing the lexicon's copyright and the user's personal `.custom.yaml` patches; the cost is that before first use the user must prepare a dedicated copy of the Wanxiang data on the host, and the first start takes about ten seconds to deploy the scheme.
  - Computing `consumed_lens` per candidate. When used together with multi-pinyin aggregation (ADR 0009), if Wanxiang gives a short prefix word and Doubao gives a short word with the same characters, the `(text, consumed length)` keys do not merge; this does not affect the correctness of alignment after a selection.
- **Costs:**
  - One more workspace crate (`backends/wanxiang`) and one optional container (`pinshuo-backend-wanxiang:local`); at run time it depends on a writable Wanxiang data directory the user mounts.
  - If it runs alongside Doubao, `pinyin_engines` must be set in `gateway.toml`.
- **Verification:**
  - `cargo test -p pinshuo-backend-wanxiang --locked` (including unit tests and the gRPC contract test with `MockIme`).
  - Inside a Fedora 45 toolchain container (`backends/wanxiang/tests/run-in-container.sh test` and `build`): compile the C shim and link the real `librime`, and run the unit tests, the contract tests, and the real librime integration tests (`tests/real_rime.rs`, `tests/real_rime_cap.rs`, using the minimal test scheme `mini`).
  - `cargo test -p pinshuo-gateway --locked` and `cargo check --workspace --locked`.
  - Smoke test in a real container using the local Wanxiang data (a `18.1.11` copy, with the user dictionary and `build/` cleaned) via `backends/wanxiang/tests/smoke-real-wanxiang.sh`: deployment, Chinese typing, committing whole sentences, partial selection committed on the spot with only letters and apostrophes left in the preedit, Enter committing raw pinyin, and keystroke latency.
  - **Not verified:** the Wanxiang container, the Gateway, and `backends/doubao` composed under real orchestration (`deploy/pinshuo.sh up`) as the end-to-end multi-pinyin input `pinyin_engines = ["doubao", "wanxiang"]`.

## Addendum (2026-12-21): `consumed_lens` is inferred

The first version left `consumed_lens` empty. librime's C API does not report how far a candidate reaches into the input, so the backend now infers it where it is sure, by the rule of the Doubao backend (ADR 0009 addendum): the preedit is ASCII and split into syllables, the candidate is all Chinese characters and has fewer characters than there are syllables, and each character then consumes one syllable. Everything else is 0, and when no candidate can be inferred the field stays empty. It is in `consumed_lens` of `backends/wanxiang/src/engine.rs`, on both the first page and the deep read, with unit tests and a check in `tests/real_rime.rs` against real librime.

This is what the coverage-first evaluation needs (decision 0072 step 4, requirement `F11`): the 2026-12-13 raw answers have no `consumed` for Wanxiang, so they stay the baseline and a new collection is needed. It also means that a short prefix word from Wanxiang and the same word from Doubao now merge under one `(text, consumed length)` key. The inference is not verified on the real Wanxiang scheme (abbreviations, mixed input); a wrong value affects merging and order only, as after a selection the Gateway checks each lane's remaining preedit.
