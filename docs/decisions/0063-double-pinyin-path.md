# 0063 Double pinyin as its own input path and provider kind

Status: Proposed (2026-12-19; P0 measured the same day, see Evidence). Nothing here is implemented. Research: `docs/research/double-pinyin.md`; measurements: `docs/research/double-pinyin-eval.md`. It is the umbrella record; the contract, routing and UI decisions it names are written as separate records when they are taken.

## Context

The owner's direction: double pinyin is a separate path and provider kind, like full pinyin and voice, not a setting hidden inside full pinyin. Today pinyin and voice are separate at the packaging, plugin and stream level, and nothing in the client protocol, engine protocol, lexicon or records has a path or scheme dimension. The Wanxiang data already ships seven double-pinyin schemas (自然码, 智能ABC, 小鹤, 拼音加加, 微软, 搜狗, 紫光), selected by librime's `--schema` process argument.

## Decision

1. **A separate path per frontend instance.** A double-pinyin input method is its own entry (fcitx5 addon or entry, IBus engine, TSF profile with a new GUID, disabled by default). A composition never mixes paths. A toolbar switch may exist as a secondary route but must not change path mid-composition.
2. **A separate engine feature, not new RPCs.** Backends declare `double-pinyin` with a `scheme` parameter (ADR 0023). A double-pinyin backend must not also declare `pinyin`, or full-pinyin routing would pick it up. The declaration validator accepts it as a serving kind. Engine protocol minor goes up (to 5 if nothing else lands first).
3. **A scheme table crate** (`pinshuo-scheme`) holds the per-scheme key maps and the double-key splitter, shared by the frontend core, the Gateway, the probe, and the offline evaluation.
4. **Everything stateful is keyed by (path, scheme):** candidate fusion and deduplication, the personal lexicon key `(letters, text)` (with a migration of existing files, aligned with `pinshuo-config`), context rerank groups, key-batch replay, and the records dimension (`path` and `scheme` enums, never text). Two double-pinyin providers of the same scheme fuse; different schemes never fuse.
5. **Preference per path:** a `pinyin-scheme` setting and a separate engine list (`double-pinyin-engines`, ADR 0025 pattern). Profiles (ADR 0039) need a per-path variant.
6. **The smallest first step is an evaluation, not code:** offline, in a container, with Wanxiang's flypy schema against synthetic sentences converted to double keys; measure top-1 and top-5 against full pinyin on the same text, and settle the open facts (preedit expansion, what `consumed` counts, zero-initial and apostrophe rules). Add a double-pinyin section to `docs/testing/pinyin-input-requirements.md` first.

## Pending records (to be numbered when written)

Engine feature and validator change; client contract (additive path/scheme field, new field numbers only); `pinshuo-scheme` crate; Gateway routing, fusion, lexicon and replay; records dimension; settings and UI entries.

## Consequences

- Costs: more install entries and packaging changes; one container per scheme (memory per container not measured; `EngineRestart` cannot change a scheme because it reuses the same arguments); a new syllable parser in the frontend core, since `syllables.rs` and the panel chunker assume full pinyin; the probe check that expects preedit to equal typed letters needs a path-aware profile.
- Given up: the cheaper single-entry design with a path toggle, because it mixes state.
- Open: which scheme ships first (flypy is the obvious candidate, the owner decides); the Wanxiang schemas need `custom_phrase_double.txt` and manual algebra patches for `melt_eng` and `radical_pinyin`; `qingjian` and `libime` expose full pinyin only.
- Doc drift to fix alongside: ADR 0033 item 5 (stale), the "20 settings" count in `AGENTS.md` against 22 in code, the `features.md` minor-bump rule against practice, `engine.proto` "currently 0".
  - Checked 2026-12-19: ADR 0033 item 5 is stale. The Gateway sets `more_keys` at `gateway/src/frontend/pinyin_multi.rs:1445`. The `engine.proto` value is a comment only; the constant is `ENGINE_PROTOCOL_MINOR = 4` (`crates/pinshuo-proto/src/lib.rs:9`). Each feature so far (resource-usage, key-batch, self-learning, audio-input) raised the constant by one, which is what `engine.proto` and `features.md:24` say; `features.md:111` is narrower (it mentions only rpcs and messages). The "20 settings" count was not re-checked in this record.

## Evidence (P0, 2026-12-19)

Measured with real librime 1.16.1 in two `--network=none` containers: flypy (`double_pinyin_flypy`) and full pinyin (`rime_ice`), on the same 45 synthetic sentences and 78 words (`tools/double-pinyin-eval/`). Full numbers and method: `docs/research/double-pinyin-eval.md`.

- **Preedit is expanded pinyin, not keystrokes**, with apostrophes between syllables (`nihc` → `ni'hao`). Literal `ang` and `eng` are split (`an'g`, `en'g`) and not single syllables.
- **`consumed_lens` is always empty** for both schemes. Nothing in the protocol tells the frontend how many keystrokes a candidate used.
- **Partial selection is broken for double pinyin.** After selecting a first chunk, the remainder pre-edit is wrong in 45 of 45 sentences (full pinyin: correct in 45 of 45). The backend replays the remainder's expanded letters as keystrokes (`backends/wanxiang/src/engine.rs:293-299`), so the letters are read as double-pinyin keys. This is a blocker for this ADR, independent of accuracy.
- **Keystroke table**: 417 of 419 dictionary syllables display as the schema says (`hng`, `hm` differ). Ten syllables have two spellings.
- **Zero-initial**: flypy's codes (`aa`, `oo`, `ee`, `ad`, `aj`, `ah`, `ac`, `ew`, `ef`, `eg`, `er`, `oz`) rank the same as full pinyin for all 12 syllables tested. Literal `e` ranks 17 (full: 8); literal `ang` and `eng` fail.
- **Apostrophe** is accepted as a separator and makes no difference to the results on this corpus. The panel path drops `'`; the classic path passes it to the backend.
- **Half-typed** (odd key counts): the top-1 starts with the complete prefix in 290 of 376 cases (full: 276).
- **Accuracy**: sentence prefixes top-1 285/421 (double) against 280/421 (full); whole sentences 33/45 against 32/45; words 72/78 against 71/78. The five double-only top-1 wins are all `西安`/`xian` (full pinyin reads the same letters as `先` without a delimiter). Double is not less accurate than full on this corpus. Its risk is the engine contract, not ranking.
- **Literal full spellings** in double mode give garbage: typed `nihao`, the top candidate is `你哈哦` (exploratory run).
- **Latency** per key on this machine: p50 about 2.5 to 2.7 ms, p95 about 8.4 to 8.7 ms for double, with outliers up to 220 ms; full was similar (two runs).
- **Data**: the owner's Wanxiang-family `default.yaml` has no `punctuator`, so `double_pinyin_flypy` does not compile against it. The eval used upstream rime-ice data. The seven double-pinyin schema files are present in the owner's directory (names only), and the flypy header confirms the `custom_phrase_double.txt` and `melt_eng`/`radical_pinyin` patches are still needed.
- **Health reporting**: a backend whose schema failed to compile still logs ready (`万象引擎就绪`). The readiness check does not prove the scheme loaded.

## Recommendation

Keep this ADR **Proposed**. Do not move it to Accepted yet. The measurements support the direction (double pinyin is a real choice, and its accuracy is not the problem) but leave three things open:

1. **Partial-selection replay must be keystroke-based and path-aware** (`docs/testing/pinyin-input-requirements.md` D4). The engine keeps the keystroke string and rebuilds the remainder from it. This is a backend change in `backends/wanxiang` and is needed before any double-pinyin frontend can ship. Fix it, then re-run the eval: D4 must pass with real librime.
2. **The keystroke count must be reported or derived** (D2, D3). Either the engine returns `consumed_lens` for double input (an optional additive field, minor 5 per item 2) or the frontend derives it from the scheme table. Decide which, since it sets the contract.
3. **Owner decisions**: (a) the first scheme to ship (flypy is measured; the other six are not); (b) whether double mode rejects or passes through full-spelling input (`nihao`, `ang`, `eng`), since both currently give garbage; (c) how the owner's Wanxiang data directory gets a `punctuator`-compatible `default.yaml` for flypy, without touching live data until the owner agrees.

P1 (the `pinshuo-scheme` crate and the keystroke-to-syllable parser in the frontend core, behind a path flag) does not depend on the engine change and can start once the owner has picked the first scheme. It does not change any contract. Do not start P2 (engine feature and routing) until items 1 and 2 are decided.

Also fix before the backend ships double mode: the readiness check should confirm the configured scheme compiled, not only that the daemon is up.
