# 0063 Double pinyin as its own input path and provider kind

Status: Proposed. Note (2026-12-20): the frontend segment engine and `keys.rs` that the frontend half of this plan was to build on were deleted with ADR 0046; `crates/pinshuo-scheme` was deleted too (nothing used it; it is in git history), so that half needs a new design. (2026-12-19; P0 measured the same day, and the partial-selection fix measured the same day, see Evidence). Of the decisions here, only the backend's partial-selection replay and readiness check are implemented (`backends/wanxiang`); the engine feature, contract and routing are not. Research: `docs/research/double-pinyin.md`; measurements: `docs/research/double-pinyin-eval.md`. It is the umbrella record; the contract, routing and UI decisions it names are written as separate records when they are taken.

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
- Decided 2026-12-19 by the owner: **小鹤 (flypy) ships first**; the other six schemes come later. Still open: the Wanxiang schemas need `custom_phrase_double.txt` and manual algebra patches for `melt_eng` and `radical_pinyin`; `qingjian` and `libime` expose full pinyin only.
- Doc drift to fix alongside: ADR 0033 item 5 (stale), the "20 settings" count in `AGENTS.md` against 22 in code, the `features.md` minor-bump rule against practice, `engine.proto` "currently 0".
  - Checked 2026-12-19: ADR 0033 item 5 is stale. The Gateway sets `more_keys` at `gateway/src/frontend/pinyin_multi.rs:1445`. The `engine.proto` value is a comment only; the constant is `ENGINE_PROTOCOL_MINOR = 4` (`crates/pinshuo-proto/src/lib.rs:9`). Each feature so far (resource-usage, key-batch, self-learning, audio-input) raised the constant by one, which is what `engine.proto` and `features.md:24` say; `features.md:111` is narrower (it mentions only rpcs and messages). The "20 settings" count was not re-checked in this record.

## Evidence (P0, 2026-12-19)

Measured with real librime 1.16.1 in two `--network=none` containers: flypy (`double_pinyin_flypy`) and full pinyin (`rime_ice`), on the same 45 synthetic sentences and 78 words (`tools/double-pinyin-eval/`). Full numbers and method: `docs/research/double-pinyin-eval.md`.

- **Preedit is expanded pinyin, not keystrokes**, with apostrophes between syllables (`nihc` → `ni'hao`). Literal `ang` and `eng` are split (`an'g`, `en'g`) and not single syllables.
- **`consumed_lens` is always empty** for both schemes. Nothing in the protocol tells the frontend how many keystrokes a candidate used.
- **Partial selection was broken for double pinyin, and is fixed in the backend.** Before the fix, after selecting a first chunk the remainder pre-edit was wrong in 45 of 45 sentences (full pinyin: correct in 45 of 45). The old code (HEAD `6e6a1a8`, the partial-selection branch in `backends/wanxiang/src/engine.rs`) replayed the remainder's expanded letters as keystrokes, so the letters were read as double-pinyin keys. This was a blocker for this ADR, independent of accuracy.
  - **Replay mechanism (now).** The backend picks the replay by scheme name (`ReplayMode::for_schema`): full pinyin keeps the letter replay unchanged; `double_pinyin_*` uses keystrokes. librime keeps the raw input after a partial selection (`get_input` returns `nihcma` while the pre-edit is `你好ma`), so the chosen text's keys are found by matching the raw input's prefixes against the letters the selection consumed (the letters before the selection minus the remainder). Each matching prefix is tried in order: the keys after it are typed into a clean composition, and the first one whose pre-edit shows exactly the remainder is kept. If none does, the remainder is dropped, the chosen text stays committed, and a fixed message is logged. No protocol field is needed for this, so `consumed_lens` (item 2 below) is still empty.
  - **Why more than one cut.** One syllable can be typed in more than one way: flypy `aa` and `a` both show `a`. The first cut (`a`) matches the letters but leaves `ayi…` rather than `yi…`, so the first match alone was wrong for case `s043` (one of 45 in the first run, see the table below).
- **Keystroke table**: 417 of 419 dictionary syllables display as the schema says (`hng`, `hm` differ). Ten syllables have two spellings.
- **Zero-initial**: flypy's codes (`aa`, `oo`, `ee`, `ad`, `aj`, `ah`, `ac`, `ew`, `ef`, `eg`, `er`, `oz`) rank the same as full pinyin for all 12 syllables tested. Literal `e` ranks 17 (full: 8); literal `ang` and `eng` fail.
- **Apostrophe** is accepted as a separator and makes no difference to the results on this corpus. The panel path drops `'`; the classic path passes it to the backend.
- **Half-typed** (odd key counts): the top-1 starts with the complete prefix in 290 of 376 cases (full: 276).
- **Accuracy**: sentence prefixes top-1 285/421 (double) against 280/421 (full); whole sentences 33/45 against 32/45; words 72/78 against 71/78. The five double-only top-1 wins are all `西安`/`xian` (full pinyin reads the same letters as `先` without a delimiter). Double is not less accurate than full on this corpus. Its risk is the engine contract, not ranking.
- **Literal full spellings** in double mode give garbage: typed `nihao`, the top candidate is `你哈哦` (exploratory run).
- **Latency** per key on this machine: p50 about 2.5 to 2.7 ms, p95 about 8.4 to 8.7 ms for double, with outliers up to 220 ms; full was similar (two runs).
- **Data**: the owner's Wanxiang-family `default.yaml` has no `punctuator`, so `double_pinyin_flypy` does not compile against it. The eval used upstream rime-ice data. The seven double-pinyin schema files are present in the owner's directory (names only), and the flypy header confirms the `custom_phrase_double.txt` and `melt_eng`/`radical_pinyin` patches are still needed.
- **Readiness (corrected).** The earlier note said a backend whose schema failed still logs ready, with the Chinese line `万象引擎就绪`, and that the keys then returned `UNHANDLED`. Re-checked on 2026-12-19: `deploy_schema` and `select_schema` return success (1) even when a schema logs `error building config` for a missing `punctuator`, and the scheme still composes and commits. So the failure appears only in librime's log, and a backend that trusts those calls reports ready. The `UNHANDLED` result was not reproduced in the probe, and the current code logs `Wanxiang engine ready` (English), not `万象引擎就绪`. The eval's readiness grep (`就绪`) was therefore stale. The fix: the backend now runs a canary (types `nihc` for flypy and requires `你好` on the first candidate page) before it reports ready, with a real-librime test that a dictionary-less scheme fails it (`backends/wanxiang/tests/real_rime_canary.rs`). Schemas without a canary are logged as not verified.

### Before and after (D4, real librime, 45 synthetic sentences, `tools/double-pinyin-eval/run_eval.py`)

Same corpus, same upstream rime-ice data (commit `a324536f`), same `run_eval.py`. "Before" is the image built from `6e6a1a8` (the committed code); "after" is the worktree at this round, with the keystroke replay and the canary. Full pinyin uses the same letter replay in both builds.

| Partial selection (45 sentences) | Before: flypy | After, first run: flypy | After, final: flypy | Full pinyin, before and after |
| --- | ---: | ---: | ---: | ---: |
| Commit ok | 45/45 | 45/45 | 45/45 | 45/45 |
| Remainder pre-edit ok | 0/45 | 44/45 | **45/45** | 45/45 |
| Remainder top-1 ok | 0/45 | 20/45 | **20/45** | 20/45 |
| Remainder top-5 ok | 0/45 | 20/45 | **20/45** | 20/45 |

The first run failed one case (`s043`, seven syllables, first syllable `a`): the first cut was picked, which left `ayi…` instead of `yi…`. The final run tries every matching cut, as described above. The other measurements did not change between the builds: half-typed prefix starts (flypy 290/376, full 276/376), apostrophe (same top-5 on 45/45 for flypy and 44/45 for full), and the zero-initial ranks. Full-pinyin partial selection is unchanged (45/45 pre-edit, 20/45 top-1, as before).

The eval's readiness check was also stale: it looked for `就绪`, which the current code does not print. `run-backend.sh` now looks for `engine ready`. The containers were named `pinshuo-wt-wxreplay-{before,after,fix}-{flypy,full}`, run with `--network=none` and fresh data copies, and removed afterwards.

Tests added for the replay: unit tests in `backends/wanxiang/src/engine.rs` (letter and keystroke modes give the same result for letter keys; a fake whose `aa` shows as `a` picks the cut that rebuilds the remainder; a remainder that no cut rebuilds is dropped), and `backends/wanxiang/tests/real_rime_double.rs` (real librime, the flypy-shaped fixture `tests/data-double/`).

## Recommendation

Keep this ADR **Proposed**. Do not move it to Accepted yet. The measurements support the direction (double pinyin is a real choice, and its accuracy is not the problem) but leave three things open:

1. ~~**Partial-selection replay must be keystroke-based and path-aware**~~ Done in `backends/wanxiang` (see Evidence): keystroke replay for `double_pinyin_*`, letter replay for the rest. Eval D4 (real librime) now passes for flypy: 45 of 45 remainder pre-edits, 20 of 45 remainder top-1, the same as full pinyin. Still open: the owner's own data has not been run (no access to the live directory), and the engine change for D3 is item 2.
2. **The keystroke count must be reported or derived** (D2, D3). Either the engine returns `consumed_lens` for double input (an optional additive field, minor 5 per item 2) or the frontend derives it from the scheme table. Decide which, since it sets the contract.
3. **Owner decisions**: (a) ~~the first scheme to ship~~ decided: flypy (2026-12-19); (b) whether double mode rejects or passes through full-spelling input (`nihao`, `ang`, `eng`), since both currently give garbage; (c) how the owner's Wanxiang data directory gets a `punctuator`-compatible `default.yaml` for flypy, without touching live data until the owner agrees.

P1 (the `pinshuo-scheme` crate and the keystroke-to-syllable parser in the frontend core, behind a path flag) does not depend on the engine change and can start once the owner has picked the first scheme. It does not change any contract. Do not start P2 (engine feature and routing) until items 1 and 2 are decided.

Also before the backend ships double mode, the readiness check must confirm the configured scheme compiled, not only that the daemon is up. Done: the canary in Evidence. It covers the schemes in its table only (`wanxiang`, `rime_ice`, `double_pinyin_flypy`); the other five double-pinyin schemes will need entries before they ship.

## Implementation notes (P1, 2026-12-19)

Step P1 is done in the crate only: `crates/pinshuo-scheme` (flypy table, keystroke parser, display). No contract, Gateway or frontend code changed. Step P2 (engine feature) and the frontend part are not started.

- **Source of the table.** The table is generated by `tools/double-pinyin-eval/gen_scheme_fixture.py` from rime-ice commit `a324536f` (the commit the eval measured), using `rime_schema.py` and the four `cn_dicts` files (419 syllables). The owner's Wanxiang copy was not read. The generator reproduces the checked-in `testdata/flypy.tsv` and `src/flypy.rs` byte for byte.
- **Flat table, not initial and final keys.** The table maps key sequence to the pinyin the engine shows. Initial keys are one key each (checked). Final keys are not one to one: `u` uses `u` after most initials and `v` after j, q, x, y; `ing` and `uai` both use `k`. So a final-key table would need exceptions, and the crate does not have one. The zero-initial codes are the 12 in `docs/testing/pinyin-input-requirements.md` D5.
- **Codes are not all two keys.** `m` and `n` are one key each (syllables `m`, `n`), and `hng` is three keys. The parser takes the longest code. At the end of a segment a code is complete only if no longer code starts with it, so a trailing `n` is still being typed (it may become `ng`).
- **Two syllables cannot be typed as themselves.** `ng` is shown as `neng` and `lo` as `luo` by their own keys. `hm` and `hng` show as typed on the engine (measured); the schema model shows `hian` and `hneng`, so the generator takes the measured value from `ENGINE_SHOWN`.
- **Strict codes, no full spellings.** `ang` is not read as one syllable. The parser gives an invalid `a` and then `neng`; the engine gives `an'g`. Whether the frontend should accept full spellings is owner decision (b), still open.
- **Display.** Complete syllables joined by apostrophes; a half-typed or invalid part shown as typed; an explicit apostrophe shown once. The engine's display of an invalid pair was not measured, so that part is an assumption.
- **Still open.** The `consumed` count (D3), the partial-selection replay (D4, the blocker above), and owner decision (b). The schema line numbers in `docs/research/double-pinyin.md` section 4 describe the Wanxiang copy; in the upstream file the algebra starts at line 340.
- **Step P1 step 2: frontend chunker (2026-12-19).** `frontends/core/src/keys.rs` adds `KeyScheme` (`Full` by default, or `Double(Scheme)`). Its `split`, `align` and `spaced` replace the full-pinyin calls in the segmented chunker; `SegmentedComposition::with_keys` and `SegmentedInput::with_keys` take the scheme. Nothing calls `with_keys` outside the tests, so the product still runs full pinyin. No user setting was added; that is P3. Every place the chunker reads letters as pinyin (two splits, two alignments, the spaced display) now goes through the scheme; the other `syllables::` uses check Han text or name the `Chunk` type. The double path is tested in `segments.rs` and `keys.rs` (see `docs/testing/pinyin-input-requirements.md` D12–D15). The pre-edit still shows letters as typed, and the candidate reply is still keyed by letters: the engine has to accept keystrokes before a double-pinyin candidate can appear (P2).
