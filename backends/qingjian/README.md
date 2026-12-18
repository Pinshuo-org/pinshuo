# Qingjian backend (backends/qingjian, prototype)

The Qingjian backend for Pinshuo. It uses [`qingjian-core`](https://github.com/qingjian-team/qingjian) (the platform-independent core of the Qingjian input method, in Rust) to drive whole-sentence input, abbreviated pinyin, error correction and learning. It declares only the pinyin capability (`feature.pinshuo.dev/pinyin`), not exclusivity. Speech and vocabulary RPCs always return `UNIMPLEMENTED`.

This is a **prototype**: it shows that "a completely different engine family" can work through Pinshuo's engine protocol. It is not a finished product. Known gaps are listed below.

## How it is wired

- The protocol layer (gRPC service, sessions, candidate snapshots, result codes) reuses the library in `backends/wanxiang` directly. This backend implements only its `Ime` interface (`src/ime.rs`):
  - One `Engine` per process (the dictionary and learning data exist only once). Each Pinshuo session is one `EngineSession`; every operation first swaps it in with `swap_session` and swaps it out again. `Engine` is `Send` but not `Sync`, so the whole thing sits behind one lock.
  - Selection turns off `hold_selections`: when the candidate is shorter than the input (`kaifazhe` selecting "开发"), Qingjian returns the selected text at once and the remaining pinyin stays in its buffer. That is exactly the "commit the selected text on the spot" behavior the Pinshuo protocol wants. So `sel_start` is always 0, and the Wanxiang backend's path of "take out the selected text, clear, and replay the remaining pinyin" is not needed.
  - Enter commits the raw pinyin (`take_raw`); Esc clears without committing; backspace is handled by Qingjian (without a composition it is handed back to the application).
  - Up to 100 candidates are taken; the page size is reported as 5. Pinyin, candidates and committed text are not written to logs.
- Engine identifier `qingjian`, pinyin priority 26 (decision 0031): ranked after Wanxiang 20, Bai Shuang 22 and Wu Song 24, and before Sogou 30.

## License

Qingjian Core is GPL-3.0-or-later. This backend links it, so **this binary and image are distributed under GPL-3.0-or-later**; the adapter code itself (`src/`, `tests/`) is also provided under GPL-3.0-or-later. Therefore:

- It is an **independent Cargo workspace** (its `Cargo.toml` has its own `[workspace]`) and is not part of the root workspace (Apache-2.0). Builds and tests of the root workspace do not pull in Qingjian (the root `Cargo.toml`'s `exclude` lists `backends/qingjian` and `backends/qingjian-src`).
- The Qingjian source is not kept in this repository: at build time it is checked out at `QINGJIAN_REF` into `backends/qingjian-src` (ignored).
- The runtime image starts from `scratch`: `dnf --installroot` installs only `glibc` and `libgcc`, with no full Fedora base layer and no shell. The binary is built with `--profile container` (symbols stripped, LTO; this directory is an independent workspace, so the profile is written in this directory's `Cargo.toml`). The image is about 14 MB (previously about 209 MB).
- Release images must include the license text (in the image at `/usr/share/licenses/pinshuo-backend-qingjian/`) and provide the corresponding source (the source is the commit `QINGJIAN_REF` points to, plus this directory). Confirm each item against `docs/compliance/open-source-pinyin-samples.md` before release.
- Qingjian says it removed its Wu Song data because the two are incompatible, so do not put Wu Song dictionaries into Qingjian.

## Build and test

The host only needs podman (Qingjian requires Rust 1.100, which Fedora 45 ships):

```bash
# fetch the Qingjian source (needs network access; QINGJIAN_GIT_URL can point to a mirror or a local clone)
backends/qingjian/scripts/fetch-qingjian.sh

# build the image (the Containerfile fetches the source again inside)
podman build -f backends/qingjian/Containerfile -t pinshuo-backend-qingjian:local .

# adapter tests: run in the toolchain stage (uses the sample dictionary shipped with Qingjian)
podman build --target toolchain -t pinshuo-qingjian-toolchain:local -f backends/qingjian/Containerfile .
podman run --rm -v "$PWD/backends":/src/backends -v "$PWD/crates":/src/crates:ro -v "$PWD/protocol":/src/protocol:ro \
  -v "$PWD/Cargo.toml":/src/Cargo.toml:ro -v "$PWD/Cargo.lock":/src/Cargo.lock:ro \
  -w /src/backends/qingjian pinshuo-qingjian-toolchain:local cargo test
```

## Running and dictionaries

The image carries only the **sample dictionary** from the Qingjian repository (very small, only enough for a demo and tests). For real use, fetch a real dictionary: Qingjian's `tools/release/dicts-fetch.py` downloads `.qj` files from its dictionary repository. Put them in a host directory and mount it read-only at `/data` in the container:

```bash
podman run --rm -v /run/user/1000/pinshuo:/run/pinshuo -v /path/to/dicts:/data:ro \
  pinshuo-backend-qingjian:local --listen unix:/run/pinshuo/qingjian.sock --dict /data/dict.qj
```

| Option | Default | Description |
| --- | --- | --- |
| `--listen` | required | `unix:/absolute/path` or `tcp:127.0.0.1:port` |
| `--engine-id` | `qingjian` | Engine identifier written into the capability declaration |
| `--pinyin-priority` | `26` | Pinyin priority; lower is preferred (decisions 0029, 0031) |
| `--dict` | `/usr/share/pinshuo/qingjian/dict.tsv` | Dictionary, `.qj` or `.tsv` |

A socket placed in Gateway's `discover` directory is registered automatically (decision 0029).

## Known gaps

- **Learning is not persisted**: user word frequencies and personal n-grams exist only in process memory and are lost on restart (Qingjian's `FrequencyLearner` can persist to disk, but this is not wired up).
- **No local neural re-ranking and no cloud association**: Qingjian's whole-sentence neural re-ranking (including the 章·通变 and 知意 models) and cloud association are not wired up; only the dictionary, whole sentences and error correction are used.
- **Only lowercase letters, backspace, Esc and Enter are handled**: English mode, punctuation, auxiliary codes, double pinyin and nine-key layouts are not exposed to the Pinshuo protocol.
- **No `consumed_lens`**: candidates do not report how many pinyin letters they consume; when coexisting with other backends, alignment relies on Gateway's reset and replay (decision 0009).
- **No latency or quality data for a real dictionary**, only behavior tests on the sample dictionary.
