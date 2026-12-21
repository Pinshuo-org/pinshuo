# Research: offline scores of the built-in pinyin fusion strategies

Date: 2026-12-21. Status: measurement note, not a decision. It is step 4 of ADR 0072. The numbers are for the four strategies as they are in `gateway/src/frontend/pinyin_merge.rs`, on public text, **offline and without context**; they are not online data.

## Setup

| Item | Value |
| --- | --- |
| Corpus | `Pinshuo.Docs/experiments/fusion-eval/corpus/corpus.jsonl`: 35000 inputs, seven scenarios, 5000 each (chat, news, wiki, poetry, qa, word, name), public datasets, fixed seed `20261213` |
| Answers | The raw answers of eleven backends collected on 2026-12-13 (`data/raw_20261213.jsonl.xz`), the same file for every strategy, so the comparison is paired (same input, same answers) |
| Code | The production source `pinyin_merge.rs`, pulled into `gateway/examples/pinyin_eval.rs` by `#[path]`; `fuse --strategy <id>` picks the strategy |
| Score | Rank of the whole-sentence reference answer in the fused list: top 1 is rank 1, top 5 the first page, top 15 three pages. Differences are paired, normal-approximation 95% interval |
| Engine sets | The four engine profiles of ADR 0039 (`balanced`, `quality`, `page`, `fast`) in the order the profile lists them, and the ten engines of the fusion-eval README. `single` is left out: with one lane every strategy gives that engine's own order (`F6`). `weighted` (step 5 of ADR 0072) is left out too: its result is whatever weights the user writes, and with the offline tool's weights all 1 it is rank fusion with the best score first |

Reproduce (in `repos/pinshuo`):

```text
xz -dc <fusion-eval>/data/raw_20261213.jsonl.xz > raw.jsonl
for s in coverage-majority rrf anchor majority; do
  cargo run --release -p pinshuo-gateway --example pinyin_eval -- fuse \
    --corpus <fusion-eval>/corpus/corpus.jsonl --raw raw.jsonl --subsets subsets.txt --out fused-$s.json --strategy $s
done
python3 -I tools/pinyin-eval/strategy_scores.py coverage-majority=fused-coverage-majority.json rrf=fused-rrf.json anchor=fused-anchor.json majority=fused-majority.json
```

## Results

#### rime-frost, libime, qqpinyin

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 54.2% | — | 57.4% | — | 58.7% |
| `rrf` | 54.2% | +0.00 ± 0.00 | 57.4% | +0.00 ± 0.00 | 58.7% |
| `anchor` | 50.7% | -3.48 ± 0.25 | 54.2% | -3.23 ± 0.25 | 54.7% |
| `majority` | 40.9% | -13.24 ± 0.36 | 51.5% | -5.96 ± 0.25 | 52.6% |

#### wanxiang, rime-frost, libime, qqpinyin

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 55.6% | — | 59.1% | — | 59.9% |
| `rrf` | 55.6% | +0.00 ± 0.00 | 59.1% | +0.00 ± 0.00 | 59.9% |
| `anchor` | 54.1% | -1.51 ± 0.20 | 58.1% | -1.02 ± 0.19 | 58.5% |
| `majority` | 38.6% | -17.02 ± 0.40 | 50.5% | -8.55 ± 0.29 | 51.9% |

#### rime-frost, rime-ice, qingjian, libime, qqpinyin

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 52.2% | — | 55.1% | — | 56.2% |
| `rrf` | 52.2% | +0.00 ± 0.00 | 55.1% | +0.00 ± 0.00 | 56.2% |
| `anchor` | 50.7% | -1.53 ± 0.20 | 54.2% | -0.90 ± 0.20 | 54.7% |
| `majority` | 29.5% | -22.71 ± 0.45 | 44.1% | -10.93 ± 0.33 | 49.1% |

#### doubao, rime-frost, rime-ice, libime

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 48.6% | — | 53.3% | — | 54.8% |
| `rrf` | 48.6% | +0.00 ± 0.01 | 53.3% | +0.00 ± 0.01 | 54.8% |
| `anchor` | 43.8% | -4.86 ± 0.25 | 53.2% | -0.11 ± 0.25 | 53.8% |
| `majority` | 45.6% | -3.05 ± 0.26 | 49.6% | -3.67 ± 0.20 | 51.8% |

#### doubao, wanxiang, rime-frost, rime-ice, qingjian, libime, sogou, xunfei, qqpinyin, baidu

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 48.5% | — | 52.7% | — | 58.2% |
| `rrf` | 48.5% | +0.00 ± 0.01 | 52.7% | +0.03 ± 0.02 | 58.2% |
| `anchor` | 43.8% | -4.72 ± 0.24 | 53.2% | +0.48 ± 0.25 | 53.8% |
| `majority` | 32.5% | -15.95 ± 0.40 | 50.2% | -2.55 ± 0.19 | 55.9% |

#### Top 1 per scenario, doubao, wanxiang, rime-frost, rime-ice, qingjian, libime, sogou, xunfei, qqpinyin, baidu

| strategy | chat | name | news | poetry | qa | wiki | word |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 80.7% | 33.5% | 53.1% | 0.9% | 59.0% | 35.4% | 76.7% |
| `rrf` | 80.7% | 33.5% | 53.1% | 0.9% | 59.0% | 35.4% | 76.7% |
| `anchor` | 74.3% | 31.6% | 45.8% | 0.9% | 53.0% | 28.7% | 72.1% |
| `majority` | 50.5% | 20.5% | 29.3% | 0.2% | 34.5% | 18.1% | 74.7% |

## What can and cannot be read from this

- **Only one of the eleven engines reports how many letters each candidate consumes** (`doubao`, 34997 of 35000 records; the other ten have an empty `consumed`, which is the open point D3 of the pinyin requirements). The coverage tiers of `coverage-majority` only matter when candidates consume different numbers of letters, so on this data they are almost inert. **`rrf` and `coverage-majority` give the same top 1 and top 5 within ±0.01 points on four of five sets and +0.03 on the ten-engine set; this experiment cannot tell them apart.** It says nothing for or against the coverage-first rule of ADR 0018, which needs engines that report consumption, or online data.
- With no per-candidate consumption, a short candidate (a single character, a two-character word) is read as consuming all the letters and is counted for every engine that lists it. That is what the Gateway would see from these engines today, so the numbers are faithful to the engines as they are, and it is what hurts `majority` most: it puts what most engines list first, and short common words are listed by many.
- **`anchor` follows the first lane of the set, and the order here is the profile's order** (for the `fast` set that is `doubao`, which is not the strongest engine). The loss of `anchor` against the default depends on which engine is the main one; with `wanxiang` first in `quality` it loses 1.5 points, with `doubao` first it loses 4.9.
- The ten-engine and four-engine sets include engines that are not reachable in the same way online (the commercial ones through bridges, ADR 0039 item 4), and the latency of a profile is not part of this score. Poetry is near zero for every strategy (0.9% top 1): the corpus is outside what pinyin engines are built for.
- `strategy_scores.py` prints counts and rates only, never corpus text.

## What a coverage-first evaluation needs

The question this note cannot answer is whether the coverage tiers of `coverage-majority` (ADR 0018) beat plain rank fusion. It needs candidates that say how many letters they consumed, so that "this candidate covers the whole input" is something the data knows. Today that is missing at the source: the `wanxiang` backend sends an empty `consumed_lens` (`backends/wanxiang/src/engine.rs`, two places), as do the other engines but `doubao`; the contract allows it (`protocol/engine`, "either the same length as `texts` or empty"). Two ways to get it, in the order of cost:

1. **Collect again with engines that report it.** An engine that can report consumption (for librime, probably from the segment end of the composition; not checked; the `D3` requirement) is changed first, the 35000 inputs are collected again for it, and the four strategies are scored on sets that include it. The raw file of 2026-12-13 stays as the baseline. Needs the owner's engines running and nobody typing (`pinyin_eval collect` holds the single-instance backends).
2. **Online data.** The decision log (ADR 0049) records which candidate was chosen and from which lane; a strategy cannot be replayed on it without the candidate lists of every lane, which are not recorded. A recording mode would be a separate decision about privacy (ADR 0049 item on text).

Until one of these exists, `coverage-majority` stays the default because it is the unchanged rule, not because this note shows it wins over `rrf`. Tracked as `F11` in `docs/testing/pinyin-input-requirements.md`.

## Reading for the settings page

- `coverage-majority` (default) is the best or tied for best top 1 and top 5 on all five sets, except top 5 of the ten-engine set, where `anchor` is 0.5 points higher (+0.48 ± 0.25) and loses 4.7 points at top 1.
- `rrf` is the default's equal on this data (see the first point above): choosing it is no loss and no gain here.
- `anchor` costs 1.5 to 4.9 points of top 1 and 0.1 to 3.2 points of top 5 on the four-to-five-engine sets. It is for someone who trusts one engine and wants the others only to fill in.
- `majority` is clearly the worst here: 3.1 to 22.7 points lower top 1 than the default on every set.
- These are offline numbers on public text without context and without the personal lexicon; they are not a promise for what a person will see.
