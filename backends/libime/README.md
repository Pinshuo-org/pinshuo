# libime backend (backends/libime, prototype)

The libime backend for Pinshuo. It drives whole-sentence pinyin with [`libime`](https://github.com/fcitx/libime) (the engine library of the fcitx5 pinyin input method, C++). It declares only the pinyin capability (`feature.pinshuo.dev/pinyin`), not exclusivity. Speech and vocabulary RPCs always return `UNIMPLEMENTED`.

This is a **prototype**: it shows that a different C++ engine with a completely different data source can work through Pinshuo's engine protocol. Known gaps are listed below.

## How it is wired

- The protocol layer (gRPC service, sessions, candidate snapshots, result codes) reuses the library in `backends/wanxiang`. This backend implements only its `Ime` interface (`src/ime.rs`).
- libime only has a C++ interface, so there is a very thin C++ shim, `cpp/shim.cpp`. It wraps "load the dictionary and language model, create a context, type letters, backspace, get the preedit and candidates, select a candidate" as C functions, and none of them lets an exception cross the boundary. `build.rs` compiles it with `cc`, and the Rust side (`src/ffi.rs`) is a safe wrapper.
- One `PinyinIME` per process (the system dictionary `sc.dict`, the language model `zh_CN.lm`, and the in-memory input history), and one `PinyinContext` per Pinshuo session. libime is not thread-safe, so all access is under one lock.
- Partial selection: libime keeps the selected text at the start of the preedit (as librime does), so `sel_start` reports the byte length of the selected text, and the protocol layer commits the selected text on the spot, clears, and replays the remaining pinyin. When the whole text is selected, this layer calls `learn()`, clears, and commits the sentence.
- The preedit uses the pinyin-segmented form (`ni hao`); the protocol layer turns the spaces into apostrophes. Enter commits the raw pinyin; Esc clears without committing.
- Up to 100 candidates are taken; the page size is reported as 5. Pinyin, candidates and committed text are not written to logs.
- Engine identifier `libime`, pinyin priority 28 (decision 0031): ranked after Wanxiang 20, Bai Shuang 22, Wu Song 24 and Qingjian 26, and before Sogou 30.

## License

libime is LGPL-2.1-or-later. This backend **dynamically links** the distribution's `libime` package. It does not modify it or link it statically, so the adapter code (`src/`, `cpp/`, `tests/`) remains Apache-2.0, and the image carries the license text shipped with the distribution package.

- It is an **independent Cargo workspace** (its `Cargo.toml` has its own `[workspace]`, and the root `Cargo.toml`'s `exclude` lists it). The reason is the build, not the license: the C++ shim needs `libime-devel` and `fcitx5-devel`, which the host may not have. Without these development packages it builds as "no engine" and health reports the missing dependency.
- The runtime image starts from `scratch`: `dnf --installroot` installs only `libime` and `libime-data` (license texts stay with the packages), with no full Fedora base layer and no shell. The binary is built with `--profile container` (symbols stripped, LTO; this directory is an independent workspace, so the profile is written in this directory's `Cargo.toml`). The image is about 92 MB (previously about 281 MB).
- The data in the image (`sc.dict`, `zh_CN.lm`) comes from Fedora's `libime-data` package and is not kept in this repository. Its license follows the package metadata; check it before release against `docs/compliance/open-source-pinyin-samples.md`.
- If it is later changed to static linking, or libime itself is modified, a way to relink and the corresponding source must be provided.

## Build and test

The host only needs podman:

```bash
# build the image
podman build -f backends/libime/Containerfile -t pinshuo-backend-libime:local .

# adapter tests: run in the toolchain stage (uses Fedora's real dictionary and language model)
podman build --target toolchain -t pinshuo-libime-toolchain:local -f backends/libime/Containerfile .
podman run --rm -v "$PWD":/src:Z -v pinshuo-libime-cargo:/usr/local/cargo-home -v pinshuo-libime-target:/target \
  -e CARGO_HOME=/usr/local/cargo-home -e CARGO_TARGET_DIR=/target \
  -w /src/backends/libime pinshuo-libime-toolchain:local cargo test
```

Without the libime development package or data, the adapter tests print "skipped" and pass (`cargo test` on the host should not fail). To confirm that they really ran, add `-- --nocapture` in the toolchain container; the output should not contain "skipped".

Verify the engine protocol with the probe (in an environment that can run `cargo`):

```bash
podman run -d --name pinshuo-libime -v /run/user/1000/pinshuo:/run/pinshuo pinshuo-backend-libime:local
cargo run -p pinshuo-probe -- unix:/run/pinshuo/libime.sock --profile pinyin --strict
```

## Run and options

| Option | Default | Description |
| --- | --- | --- |
| `--listen` | required (image default `unix:/run/pinshuo/libime.sock`) | `unix:/absolute/path` or `tcp:127.0.0.1:port` |
| `--engine-id` | `libime` | Engine identifier written into the capability declaration |
| `--pinyin-priority` | `28` | Pinyin priority; lower is preferred, `0..=10000` (decisions 0029, 0031) |
| `--dict` | `/usr/share/libime/sc.dict` | libime's binary system dictionary |
| `--lm` | `/usr/lib64/libime/zh_CN.lm` | libime's language model |

A socket placed in Gateway's `discover` directory is registered automatically (decision 0029). When using compose, add `--profile libime`.

## Verified and known gaps

Verified (Fedora 45, libime 1.1.17):

- 6 adapter tests (typing gives candidates, whole-text selection commits, partial selection keeps the selected text, Enter commits the pinyin, backspace and Esc, sessions are independent).
- The runtime image (about 277 MB) starts, and `pinshuo-probe --profile pinyin --strict` passes all 22 checks. Container memory is on the order of 13 MB when idle (a reading after startup; it grows after the dictionary is loaded, and it has not been observed over time).
- Without the libime development package, it builds as "no engine".

Gaps:

- **Learning is not persisted**: `learn()` only updates the in-memory input history in the process, so it is lost on restart, and there is no user dictionary file. libime's `UserLanguageModel` has `load`/`save`, which are not wired up yet.
- **Learning is shared across the whole process**: all sessions share one history; a multi-user setup would need one instance per user.
- **Only lowercase letters, apostrophes, backspace, Esc and Enter are handled**: double pinyin, fuzzy pinyin, error correction, auxiliary codes, prediction (`PinyinPrediction`), English mode and punctuation are not exposed to the Pinshuo protocol.
- **No `consumed_lens`**: candidates do not report how many pinyin letters they consume; when coexisting with other backends, alignment relies on Gateway's reset and replay (decision 0009).
- **No latency or quality data**, only behavior tests and the probe.
- **The C++ shim is a small piece of code to maintain**: when libime is upgraded and its interface changes, the shim must follow (the shim uses about ten methods of `PinyinContext`).
