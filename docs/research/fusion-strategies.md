# Research: offline scores of the built-in pinyin fusion strategies

Date: 2026-12-21. Status: measurement note, not a decision. It is step 4 of ADR 0072, scored twice: first on the raw answers of 2026-12-13, then, once `wanxiang`, `rime-ice` and `rime-frost` report `consumed_lens`, on a new collection of those three (the coverage-first question, `F11`). The numbers are for the four strategies as they are in `gateway/src/frontend/pinyin_merge.rs`, on public text, **offline and without context**; they are not online data.

## Setup

| Item | Value |
| --- | --- |
| Corpus | `Pinshuo.Docs/experiments/fusion-eval/corpus/corpus.jsonl`: 35000 inputs, seven scenarios, 5000 each (chat, news, wiki, poetry, qa, word, name), public datasets, fixed seed `20261213` |
| Answers | Eleven backends, one record per input each. Eight of them are the raw answers of 2026-12-13 (`data/raw_20261213.jsonl.xz`). `wanxiang`, `rime-ice` and `rime-frost` were collected again on 2026-12-21 (35000 records each, no failures) with the `consumed_lens` inference of ADR 0010 (addendum). The same file for every strategy, so the comparison is paired (same input, same answers) |
| How the three were collected | Private copies of the three backends (own sockets, own copy of the scheme data), not the running ones. `wanxiang` ran as six instances, each on a share of the corpus; the instances start from the same data copy. The collection is not tied to the 2026-12-13 session, so the three engines may differ from their old records in more than `consumed` |
| Code | The production source `pinyin_merge.rs`, pulled into `gateway/examples/pinyin_eval.rs` by `#[path]`; `fuse --strategy <id>` picks the strategy |
| Score | Rank of the whole-sentence reference answer in the fused list: top 1 is rank 1, top 5 the first page, top 15 three pages. Differences are paired, normal-approximation 95% interval |
| Engine sets | The four engine profiles of ADR 0039 (`balanced`, `quality`, `page`, `fast`) in the order the profile lists them, and the ten engines of the fusion-eval README. `single` is left out: with one lane every strategy gives that engine's own order (`F6`). `weighted` (step 5 of ADR 0072) is left out too: its result is whatever weights the user writes, and with the offline tool's weights all 1 it is rank fusion with the best score first |

Reproduce (in `repos/pinshuo`): collect the three engines with `pinyin_eval collect`, replace their records in the 2026-12-13 raw file, then

```text
xz -dc <fusion-eval>/data/raw_20261213.jsonl.xz > raw.jsonl     # then swap in the new wanxiang, rime-ice, rime-frost records
for s in coverage-majority rrf anchor majority; do
  cargo run --release -p pinshuo-gateway --example pinyin_eval -- fuse \
    --corpus <fusion-eval>/corpus/corpus.jsonl --raw raw.jsonl --subsets subsets.txt --out fused-$s.json --strategy $s
done
python3 -I tools/pinyin-eval/strategy_scores.py coverage-majority=fused-coverage-majority.json rrf=fused-rrf.json anchor=fused-anchor.json majority=fused-majority.json
```

## Results

35000 inputs per engine set. Differences are strategy minus `coverage-majority`, paired, 95% interval.

#### rime-frost, libime, qqpinyin

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 54.3% | — | 65.0% | — | 68.4% |
| `rrf` | 54.3% | +0.00 ± 0.00 | 64.9% | -0.13 ± 0.04 | 68.4% |
| `anchor` | 50.7% | -3.52 ± 0.26 | 54.2% | -10.77 ± 0.33 | 54.7% |
| `majority` | 52.6% | -1.64 ± 0.16 | 58.6% | -6.37 ± 0.26 | 59.1% |

#### wanxiang, rime-frost, libime, qqpinyin

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 55.6% | — | 67.2% | — | 71.4% |
| `rrf` | 55.6% | +0.00 ± 0.00 | 62.4% | -4.77 ± 0.22 | 62.9% |
| `anchor` | 54.1% | -1.53 ± 0.20 | 58.0% | -9.18 ± 0.31 | 58.5% |
| `majority` | 53.6% | -1.99 ± 0.17 | 57.2% | -9.99 ± 0.31 | 57.7% |

#### rime-frost, rime-ice, qingjian, libime, qqpinyin

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 52.3% | — | 60.2% | — | 63.6% |
| `rrf` | 52.3% | +0.00 ± 0.00 | 60.2% | -0.04 ± 0.02 | 60.7% |
| `anchor` | 50.7% | -1.56 ± 0.20 | 54.2% | -6.01 ± 0.27 | 54.7% |
| `majority` | 49.4% | -2.93 ± 0.21 | 55.5% | -4.74 ± 0.22 | 56.2% |

#### doubao, rime-frost, rime-ice, libime

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 48.6% | — | 65.0% | — | 65.6% |
| `rrf` | 48.6% | +0.00 ± 0.00 | 53.3% | -11.64 ± 0.34 | 54.7% |
| `anchor` | 43.8% | -4.81 ± 0.25 | 53.2% | -11.77 ± 0.34 | 53.8% |
| `majority` | 43.2% | -5.33 ± 0.30 | 47.1% | -17.89 ± 0.40 | 48.9% |

#### doubao, wanxiang, rime-frost, rime-ice, qingjian, libime, sogou, xunfei, qqpinyin, baidu

| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |
| --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 48.4% | — | 59.6% | — | 66.2% |
| `rrf` | 48.4% | +0.00 ± 0.00 | 57.7% | -1.91 ± 0.14 | 58.8% |
| `anchor` | 43.8% | -4.67 ± 0.24 | 53.2% | -6.37 ± 0.30 | 53.8% |
| `majority` | 46.8% | -1.61 ± 0.23 | 54.9% | -4.69 ± 0.22 | 56.0% |

#### Top 1 per scenario, doubao, wanxiang, rime-frost, rime-ice, qingjian, libime, sogou, xunfei, qqpinyin, baidu

| strategy | chat | name | news | poetry | qa | wiki | word |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `coverage-majority` | 80.6% | 33.5% | 53.0% | 0.9% | 59.0% | 35.4% | 76.7% |
| `rrf` | 80.6% | 33.5% | 53.0% | 0.9% | 59.0% | 35.4% | 76.7% |
| `anchor` | 74.3% | 31.6% | 45.8% | 0.9% | 53.0% | 28.7% | 72.1% |
| `majority` | 78.5% | 31.4% | 50.5% | 0.7% | 56.2% | 34.7% | 75.7% |

Against the 2026-12-13 data (where only `doubao` reported consumption), the same five sets gave:

| Set | `coverage-majority` top 5 then → now | `rrf` top 5 − ref, then → now | `majority` top 1, then → now |
| --- | --- | --- | --- |
| rime-frost, libime, qqpinyin | 57.4% → 65.0% | +0.00 → -0.13 | 40.9% → 52.6% |
| wanxiang, rime-frost, libime, qqpinyin | 59.1% → 67.2% | +0.00 → -4.77 | 38.6% → 53.6% |
| rime-frost, rime-ice, qingjian, libime, qqpinyin | 55.1% → 60.2% | +0.00 → -0.04 | 29.5% → 49.4% |
| doubao, rime-frost, rime-ice, libime | 53.3% → 65.0% | +0.00 → -11.64 | 45.6% → 43.2% |
| ten engines | 52.7% → 59.6% | +0.03 → -1.91 | 32.5% → 46.8% |

## What can and cannot be read from this

- **The coverage tiers do something, and only on the first page.** `rrf` and `coverage-majority` still give the same top 1 on all five sets (the differences are 0.00). At top 5 `coverage-majority` is ahead by 0.04 to 11.6 points, at top 15 by 0 to 10.9 points. So the tiers decide what fills the first page behind the first candidate, not the first candidate.
- **This metric favours coverage-first by construction.** The reference is a whole sentence; a rule that puts candidates covering the whole input first will rank it better than one that does not, whatever else it costs. The result says the tiers do what ADR 0018 designed them to do; it does not say that a person is better served by them on a first page. That needs online data.
- **The inference is not exact.** Against real librime on the real `wanxiang` scheme, 96.3% of the lengths the backend gave were right and 3.7% were wrong (ADR 0010 addendum); `rime-ice` and `rime-frost` were not measured that way. `libime`, `qqpinyin`, `sogou` and the others still send no consumption, so a short candidate from them is read as consuming all the letters.
- **`majority` improves a lot where consumption is known**: top 1 is 11.7 to 19.9 points higher than on the old data on four of the five sets (the `doubao` set is 2.4 points lower), because a single character that one engine lists as partial no longer counts as a vote for the whole input. It is still 1.6 to 5.3 points behind the default at top 1 on all five sets; against `anchor` it is ahead on two sets (the first and the ten-engine set) and behind on three.
- **`anchor` follows the first lane of the set**, and the order here is the profile's order (for the `fast` set that is `doubao`, which is not the strongest engine). Its numbers are unchanged from 2026-12-13 except where the first lane's own answers changed: it loses 1.5 to 4.8 points of top 1 against the default.
- The ten-engine and four-engine sets include engines that are not reachable in the same way online (the commercial ones through bridges, ADR 0039 item 4), and the latency of a profile is not part of this score. Poetry is near zero for every strategy (0.9% top 1): the corpus is outside what pinyin engines are built for.
- `strategy_scores.py` prints counts and rates only, never corpus text.

## What is still open

- Online data: the decision log (ADR 0049) records which candidate was chosen and from which lane; a strategy cannot be replayed on it without the candidate lists of every lane, which are not recorded. A recording mode would be a separate decision about privacy (ADR 0049 item on text).
- Consumption from the engines that send none (`libime`, `qqpinyin`, the commercial ones). Until they report it, the tiers act on the three librime engines and `doubao` only.
- `weighted` has no offline score on purpose; see Setup.

## Reading for the settings page

- `coverage-majority` (default) is the best at top 1 on all five sets (tied with `rrf`) and the best at top 5 and top 15 on all five.
- `rrf` has the same first candidate as the default; its first page is worse by 0.04 to 11.6 points, most where an engine lists many partial candidates (the `doubao` set).
- `anchor` costs 1.5 to 4.8 points of top 1 and 6 to 11.8 points of top 5. It is for someone who trusts one engine and wants the others only to fill in.
- `majority` has 1.6 to 5.3 points lower top 1 than the default on all five sets, and 4.7 to 17.9 points lower top 5.
- These are offline numbers on public text without context and without the personal lexicon; they are not a promise for what a person will see.
