# 0031 Open-source pinyin input method samples: rime-ice (雾凇) and rime-frost (白霜) as Rime scheme variants, qingjian (青简, prototype), libime (prototype)

Status: Accepted (2026-12-11). Supplements ADR 0009 (multi-pinyin backends), ADR 0010 (wanxiang), ADR 0029 (automatic registration), and ADR 0003 (backend languages and sources); does not overturn them.

## Context

Pinshuo has only one open-source pinyin backend, wanxiang, and it is a different kind of thing from commercial backends such as Doubao. To prove the claim that "backends are replaceable", we need several **genuinely different engine families**, and also several **same-engine variants** that differ only in their data, to verify multi-instance configuration. The actively maintained GitHub projects suitable as samples (checked 2026-12-11) are:

- Rime scheme data: rime-ice (雾凇) `iDvel/rime-ice` (about 20k stars) and rime-frost (白霜) `gaboolic/rime-frost` (about 3900 stars), both on librime.
- qingjian (青简) `qingjian-team/qingjian` (about 8300 stars, Rust, GPL-3.0-or-later): its own engine, with a platform-independent `qingjian-core`, a local whole-sentence model, and already wired to Fcitx5 and IBus.
- `fcitx/libime` (C++, LGPL-2.1-or-later): the fcitx5 pinyin engine library.
- Not for now: `libpinyin` (GPL-3.0; it wraps in the same way as libime and is queued later), `Ismantic/Sime` (Apache-2.0, newer, few stars), `xushengfeng/lime` (a local large model, with a high privacy risk for keystroke data), and SunPinyin (essentially unmaintained).

## Decision

1. **rime-ice (雾凇) and rime-frost (白霜) become instances of the wanxiang backend; no new backend is created.** It is the same image, with a different data directory, `--schema`, `--engine-id`, and `--pinyin-priority`.
   - The wanxiang backend gains `--pinyin-priority` (default 20), written into the capability declaration as `param.pinshuo.dev/pinyin-priority` (ADR 0029).
   - Engine ids are `rime-ice` and `rime-frost`; sockets are `rime-ice.sock` and `rime-frost.sock`. `deploy/pinshuo.sh up` starts them when the matching scheme files are present in the data directory; `deploy/compose.yaml` uses `--profile rime-ice` and `--profile rime-frost`.
   - The data is shallow-cloned by `backends/wanxiang/scripts/prepare-rime-data.sh` into `~/.local/share/pinshuo/rime-ice` and `rime-frost`. It is a writable, dedicated copy and is not baked into the image.
   - The first deployment takes about 15 seconds for rime-ice and about 29 seconds for rime-frost. The memory limit is 1 GB (wanxiang's 512 MB was sized for its data; rime-frost's lexicon is larger).
2. **qingjian becomes a new backend, `backends/qingjian`, in a separate workspace (prototype).** It implements the `Ime` interface of the wanxiang backend library and reuses the protocol layer. The qingjian Core source is checked out by `QINGJIAN_REF` into `backends/qingjian-src` and is not in the repository.
   - **The licence determines the structure.** This repository is Apache-2.0, and qingjian Core is GPL-3.0-or-later. A binary that links it can only be distributed under GPL-3.0-or-later. So this backend is a separate Cargo workspace and a separate image, and its adapter code is also GPL-3.0-or-later. The root workspace does not depend on it, so the root build and tests never pull in qingjian. (The root `Cargo.toml` lists `backends/qingjian` and `backends/qingjian-src` under `exclude`; otherwise Cargo would treat those two directories as paths of the root workspace.)
   - The qingjian source must not be placed under `backends/qingjian/`: a path dependency inside the workspace directory is treated as a member of this workspace, and qingjian Core would not inherit its own workspace's `[workspace.package]`.
   - When selecting a candidate, qingjian's `hold_selections` is turned off, so that a partial selection is committed on the spot and the remaining pinyin stays in its buffer. This matches the Pinshuo protocol and avoids the wanxiang backend's path of taking out the selected text and replaying it.
3. **`libime` becomes `backends/libime` (prototype), after qingjian.** libime only has a C++ interface, so a very thin C++ shell (`cpp/shim.cpp`, about 150 lines, with every function keeping exceptions inside the boundary) is written, called from Rust through FFI, and then the `Ime` interface of the wanxiang backend library is implemented.
   - Licence: libime is LGPL-2.1-or-later and is **dynamically linked** against the distribution's package. The adapter code can therefore remain Apache-2.0, and it does not have to be distributed under GPL as qingjian does.
   - It is still a separate Cargo workspace (listed in the root `Cargo.toml`'s `exclude`), and the reason is the build, not the licence: the C++ shell needs `libime-devel` and `fcitx5-devel`, which the host may not have, and the root build and tests must not be affected. Without those two development packages it builds as an "engine-less" build, and its health status reports the missing dependency (as the wanxiang backend does when it cannot find librime).
   - The lexicon and language model come from Fedora's `libime-data` (`/usr/share/libime/sc.dict`, `/usr/lib64/libime/zh_CN.lm`). The image installs the distribution's package and does not bundle the data itself.
   - Like librime, libime keeps the already-selected text of a partial selection at the start of the preedit, so `sel_start` reports the byte count of the selected text. It then uses the existing protocol-layer path of "take out the selected text, clear, and replay the remaining pinyin".
4. **Positions (the table in ADR 0029) gain:** rime-frost 22, rime-ice 24, qingjian 26, libime 28. wanxiang stays at 20 and sogou at 30. Instances of the same engine family are ordered by data quality: wanxiang and rime-frost come before rime-ice (rime-frost claims a higher lexicon accuracy, which we have not evaluated).
5. **Licence check recorded in `docs/compliance/open-source-pinyin-samples.md`.** rime-ice and rime-frost (GPL-3.0) are used only on the user's own machine and are not in the image. The three Rime schemes have different licences (wanxiang is CC-BY-4.0), and their coexistence is explained separately.

## Consequences

- Given up: making rime-ice, rime-frost, and wanxiang into one backend with multi-scheme switching. They must take part in multi-pinyin fusion at the same time (ADR 0009), so each must be its own backend instance.
- Costs:
  - The three instances from the same librime family give highly similar candidates (each is a whole sentence from librime), so a "majority agreement" signal in fusion is amplified; these three lanes are not three independent opinions. The value of the samples lies in validating multi-instance configuration, not in fusion quality.
  - Each instance has its own writable data (rime-ice about 66 MB, rime-frost about 288 MB as shallow clones), and each maintains its own user lexicon.
  - The qingjian backend is a prototype: it has behaviour tests only on the sample lexicon, with no latency or quality data from a real lexicon, and no persistence of learning, no neural reranking, and no cloud association (see `backends/qingjian/README.md`).
  - The libime backend is a prototype: learning stays in process memory and is not persisted; it handles only lowercase letters, the apostrophe, backspace, Esc, and Enter; it has no `consumed_lens`; its latency has not been measured (see `backends/libime/README.md`).
  - The libime C++ shell is a small piece of C++ code that we must maintain; if libime's interface changes after an upgrade, the shell must change with it (the shell uses only about a dozen methods of `PinyinContext`).
- Verification status:
  - rime-ice and rime-frost pass with real data through `smoke-real-wanxiang.sh` (first deployment 15 s and 29 s; the slowest single keystroke 41 ms and 27 ms, against a budget of 500 ms).
  - The qingjian and libime prototype images both start, and `pinshuo-probe --profile pinyin --strict` passes all 22 items (qingjian with the sample lexicon, libime with Fedora's real lexicon and language model). libime's adapter tests pass (6 items), and qingjian's pass (6 items).
  - `pinyin_priority` added to the wanxiang backend has unit tests; the original 15 unit tests and 29 contract tests still pass.
  - Not run with a real Gateway end to end: wanxiang, rime-ice, and rime-frost coexisting in aggregated multi-engine input.
