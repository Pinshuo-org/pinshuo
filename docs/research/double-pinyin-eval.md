# Research: offline evaluation of double pinyin (flypy) on librime

Date: 2026-12-19. Status: measurement note, not a decision. It is the P0 result for ADR 0063 (Proposed).
The method is reproducible with `tools/double-pinyin-eval/`; see its `README.md`.

**Scope.** Synthetic text only: 45 hand-written sentences and 78 words (`tools/double-pinyin-eval/corpus.tsv`). One double-pinyin scheme (flypy, 小鹤) against full pinyin on the same text. No real typing, no frontend, no Gateway, no probe. Nothing here is a claim about how real users type.

## Setup

| Item | Value |
| --- | --- |
| Engine | `backends/wanxiang` image `localhost/pinshuo-backend-wanxiang:local`, librime 1.16.1 (reported in the software annotations) |
| Double backend | schema `double_pinyin_flypy`, engine id `wanxiang-flypy`, data version reported `1 / 2026-01-26` |
| Full backend | schema `rime_ice`, engine id `wanxiang-full`, data version reported `2026-03-08 / 2026-01-26` |
| Data | upstream rime-ice, commit `a324536f` (2026-12-14), copied by `prepare_data.py` (37 files, about 50 MB). Only files reached from the two schemas are copied |
| Containers | two, `pinshuo-wt-doublepy-flypy` and `pinshuo-wt-doublepy-full`, `--network=none`, a fresh user directory, 1.5 GB memory cap. Removed after the run |
| Client | `engine_client.py` over the unix socket, the engine contract as-is |

**Why upstream data and not the owner's Wanxiang directory.** The owner's `default.yaml` is Wanxiang's and has no `punctuator` entry. The flypy schema depends on `default:/punctuator/full_shape`, so librime fails to build the schema with that file. The upstream rime-ice `default.yaml` has it. The owner's `double_pinyin_flypy` and `rime_ice` schema files were compared by checksum against upstream and are identical; nothing else in the owner's directory was read (see the README for the privacy rules).

**Known problem with the readiness check.** While the flypy schema was failing to build, the backend still logged `万象引擎就绪` (ready). The eval's readiness check looks for that line, so it does not prove the schema loaded. The keys returned `UNHANDLED` until the schema-list fix was made. This is a health-reporting finding for the backend, not part of the double-pinyin design.

## 1. Preedit and what `consumed` counts

- **The preedit is the expanded pinyin, not the keystrokes.** Syllables are separated by apostrophes. Examples (keys → preedit): `nihc` → `ni'hao`; `ad` → `ai`; `ah` → `ang`; `eg` → `eng`; `ef` → `en`; `oz` → `ou`; `ew` → `ei`; `ac` → `ao`; `hc` → `hao`; `xm` → `xian`; `ul` → `shuang`.
- **A literal full spelling is not read as one syllable for these finals.** Typing `ang` (not `ah`) gives preedit `an'g`, so librime splits it into `an` + `g` and the expected character is not in the list. Typing `eng` gives `en'g`, with the expected character at rank 20.
- **`consumed_lens` is always empty** for both schemes. The backend sends no per-candidate consumed counts (`backends/wanxiang/src/engine.rs:350` and `:489`). The Gateway and frontend therefore cannot tell how many keystrokes a candidate used. Full pinyin is the same.
- **Round trip (keystroke table).** For the 419 dictionary syllables, the engine's preedit for the derived key sequence equals the schema's displayed pinyin for **417**. The two mismatches are `hng` (engine `hng`, schema display `hneng`, 0 candidates) and `hm` (engine `hm`, schema display `hian`, 3 candidates). 10 syllables have more than one spelling.

## 2. How zero-initial syllables are typed

Rank is the position of the expected character in the candidate list (1 = first). `None` = not in the list.

| Syllable | Flypy code form (rank) | Literal form (rank) | Full pinyin, same syllable (rank, code = literal) |
| --- | --- | --- | --- |
| a (啊) | `aa` (1) | `a` (1) | 1 |
| o (哦) | `oo` (1) | `o` (1) | 1 |
| e (鹅) | `ee` (8) | `e` (17) | 8 (literal 8) |
| ai (爱) | `ad` (1) | `ai` (1) | 1 |
| an (安) | `aj` (2) | `an` (2) | 2 |
| ang (昂) | `ah` (1) | `ang`: preedit `an'g`, None | 1 (literal 1) |
| ao (奥) | `ac` (2) | `ao` (2) | 2 |
| ei (欸) | `ew` (1) | `ei` (1) | 1 |
| en (恩) | `ef` (2) | `en` (2) | 2 |
| eng (嗯) | `eg` (1) | `eng`: preedit `en'g`, rank 20 | 1 (literal 1) |
| er (二) | `er` (3) | `er` (3) | 3 |
| ou (欧) | `oz` (1) | `ou` (1) | 1 |

- For these 12 syllables, flypy's **code forms** rank the same as full pinyin's syllables. The literal forms of `ang` and `eng` are the problem: they do not work as single syllables in the double scheme, while full pinyin reads them fine (rank 1).
- The literal `e` gives rank 17 in the double scheme and 8 in full pinyin. The code `ee` gives 8 in both. The double scheme's literal path is the one that differs here.

## 3. Apostrophe

- The double scheme accepts an explicit apostrophe as a separator. Typing with and without it gave the same top-1 and top-5 on all 45 sentences (plain top-1 33/45; with apostrophe 33/45).
- The full-pinyin backend: plain top-1 32/45, with apostrophe 33/45; the two variants agree on 44 of 45 sentences.
- In this corpus the apostrophe made no difference to the double scheme. The sentences were typed without it.
- The frontend's panel path drops `'` (`frontends/core/src/segments.rs:2137`). The classic path passes it through to the backend as VK `0xDE` (`frontends/core/src/pinyin.rs:123`). So "classic-only" is accurate for the current frontends.

## 4. Half-typed syllables

For sentence prefixes that end in the first key of the next syllable (odd key counts, 376 cases per scheme), the top-1 text starts with the complete prefix:

- double: **290/376** (77.1%)
- full: **276/376** (73.4%)

The preedit shows the complete syllables followed by the half-typed letter (for example `ni'h`, with `你好` ranked first).

## 5. Accuracy: top-1 and top-5

| Set | n | Double top-1 | Double top-5 | Full top-1 | Full top-5 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Sentence prefixes (all) | 421 | 285 (67.7%) | 304 (72.2%) | 280 (66.5%) | 300 (71.3%) |
| Whole sentences | 45 | 33 (73.3%) | 33 (73.3%) | 32 (71.1%) | 32 (71.1%) |
| Words (all in the dictionary) | 78 | 72 (92.3%) | 78 (100%) | 71 (91.0%) | 78 (100%) |

**By prefix length** (syllables; top-1 / top-5, double then full):

| Length | n | Double | Full |
| --- | ---: | --- | --- |
| 1 | 45 | 27 / 44 | 27 / 44 |
| 2 | 45 | 40 / 42 | 39 / 42 |
| 3 | 45 | 29 / 29 | 28 / 28 |
| 4 | 45 | 35 / 35 | 35 / 35 |
| 5 | 45 | 29 / 29 | 28 / 28 |
| 6 and more | 196 | 125 / 125 | 123 / 123 |

- **Top-5 equals top-1 for prefixes of 3 syllables or more.** This is not a broken metric. The misses are final-character homophones (`我们明天去图` gives `突`, `这个软件可以离` gives `里`, `…离线使` gives `式`), and the correct full string is not in the top five. The top five are shorter prefixes instead.

**Per-case comparison** (sentence prefixes, double vs full):

| | Both right | Neither | Double only | Full only |
| --- | ---: | ---: | ---: | ---: |
| Top-1 | 280 | 136 | 5 | 0 |
| Top-5 | 300 | 117 | 4 | 0 |

- All double-only top-1 wins (5 sentence prefixes and 1 word, six in total) are `西安` (`xian`). Without an apostrophe, full pinyin reads the same letters as `先`; flypy's keys for `xian` (`xm`) are unambiguous. The double-only wins come from the full-pinyin path's segmentation ambiguity, not from better ranking. The full-pinyin rows were not re-checked one by one for this note.
- Words: double-only 1, full-only 0.

**Noise.** `ascii_noise_cases_in_top5` (counted by `run_eval.py`): double 4, full 10.

## 6. Partial selection (blocker)

Selecting the first chunk of a composition (one character, then the rest of the composition stays in the pre-edit), over 45 sentences:

| | Commit ok | Remainder preedit ok | Remainder top-1 ok | Remainder top-5 ok |
| --- | ---: | ---: | ---: | ---: |
| Double (flypy) | 45/45 | **0/45** | **0/45** | **0/45** |
| Full | 45/45 | 45/45 | 20/45 | 20/45 |

The full-pinyin remainder top-1 check is a weak check: 20/45 is not a claim about how good full pinyin is after a partial selection. The point is the double column.

**Mechanism.** The backend's partial-selection path (`backends/wanxiang/src/engine.rs:284-299`) takes the remainder from the **expanded** preedit (`split_confirmed`, `:496`) and replays each character with `process_key`. The replayed letters are read as double-pinyin keys, not as syllables. Example, case `s001` (corpus sentence `我们明天去图书馆学习`, 10 syllables, after the first character `我` is selected):

- expected remainder preedit: `men'ming'tian'qu'tu'shu'guan'xue'xi`
- actual remainder preedit: `me'nianingtianqutushuguanxuexi`

So the composition continues with garbage after the first selection, in the double path only. This blocks partial selection for double pinyin: ADR 0063 cannot move to Accepted until the replay is keystroke-based and path-aware (see the ADR).

## 7. Latency per key

Client-side round trip over the unix socket, per key request, from two runs of the same eval (the counts are identical; the timings are not):

| Run | Double n | p50 | p95 | max | Full n | p50 | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| A (first run) | 12490 | 2.70 ms | 8.73 ms | 219.7 ms | 16366 | 2.84 ms | 7.50 ms | 98.4 ms |
| B (re-run) | 12490 | 2.54 ms | 8.41 ms | 74.2 ms | 16366 | 2.75 ms | 7.15 ms | 75.3 ms |

The maximums are single outliers (the first call and the container's startup were not separated out). Reported only, not tuned. Both schemes are within the same range on this machine.

## 8. Other observations

- **Literal full spellings in the double scheme.** Typing the full spelling `nihao` gives preedit `ni'ha'o` and top candidate `你哈哦`. This was seen in an exploratory probe, not in `summary.json`. The double scheme's keys are the only input it is designed for.
- **Derived keys match the preedit with two exceptions** (section 1). Nothing else in the keystroke table disagreed.
- **Partial selection with the full-pinyin path** works at the commit level and keeps the remainder preedit.

## Limits

- Synthetic sentences and words, written for this test. Accuracy on real text and real typing will differ.
- One scheme. The other six Wanxiang double-pinyin schemes were not measured.
- Upstream rime-ice data at one commit, not the owner's Wanxiang directory. Dictionary and schema versions can change the numbers.
- Latency on one machine, two runs.
- No frontend, Gateway or probe was run. The probe's P3 check (preedit equals typed letters) was not run against this backend; the eval shows the preedit is expanded, so it would fail for double input.
- The `consumed` finding is from the backend's code (`consumed_lens` is never filled) and from the empty field in every response measured.

## Reproduce

See `tools/double-pinyin-eval/README.md`. Results (`summary.json`, `key_table.tsv`, `details.jsonl`) were written to a scratch directory outside the repository and are not committed. `details.jsonl` holds the synthetic text and backend output.
