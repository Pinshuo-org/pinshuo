#!/usr/bin/env python3
"""Scores of the built-in pinyin fusion strategies (decision 0072) from `pinyin_eval fuse` output.

Run `pinyin_eval fuse --strategy <id>` once per strategy on the same corpus, raw answers and subset file, then:

    python3 -I tools/pinyin-eval/strategy_scores.py coverage-majority=fused-cm.json rrf=fused-rrf.json anchor=fused-anchor.json majority=fused-maj.json

The first file is the reference: every difference is "strategy minus the first", paired by input, with a normal-approximation 95% interval.
Prints Markdown: per engine set the top 1, top 5 (first page) and top 15 (three pages) hit rates and the difference of top 1 and top 5 to the reference,
then, for the last set in the file, the top 1 per scenario. Only counts and rates are printed, no corpus text.
"""
import json
import math
import sys


def load(path):
    with open(path) as f:
        return json.load(f)


def rate(flags):
    return 100.0 * sum(flags) / len(flags)


def diff(a, b):
    """Mean of a-b in percentage points and its 95% half-width, paired."""
    d = [x - y for x, y in zip(a, b)]
    n = len(d)
    mean = sum(d) / n
    var = sum((x - mean) ** 2 for x in d) / (n - 1)
    return 100.0 * mean, 100.0 * 1.96 * math.sqrt(var / n)


def main(args):
    if len(args) < 2:
        sys.exit(__doc__)
    runs = []
    for arg in args:
        name, _, path = arg.partition("=")
        runs.append((name, load(path)))
    ref_name, ref = runs[0]
    scenarios = ref["scenarios"]
    n = len(scenarios)
    print(f"{n} inputs per engine set. Differences are strategy minus `{ref_name}`, paired, 95% interval.\n")
    for si, result in enumerate(ref["results"]):
        subset = result["subset"]
        print(f"### {', '.join(subset)}\n")
        print("| strategy | top 1 | top 1 − ref | top 5 | top 5 − ref | top 15 |")
        print("| --- | --- | --- | --- | --- | --- |")
        ref_ranks = ref["results"][si]["rank"]
        flags = lambda ranks, k: [1 if 1 <= r <= k else 0 for r in ranks]
        for name, doc in runs:
            res = doc["results"][si]
            assert res["subset"] == subset, "the files must come from the same subset file"
            r = res["rank"]
            t1, t5, t15 = flags(r, 1), flags(r, 5), flags(r, 15)
            if name == ref_name:
                d1 = d5 = "—"
            else:
                m1, h1 = diff(t1, flags(ref_ranks, 1))
                m5, h5 = diff(t5, flags(ref_ranks, 5))
                d1, d5 = f"{m1:+.2f} ± {h1:.2f}", f"{m5:+.2f} ± {h5:.2f}"
            print(f"| `{name}` | {rate(t1):.1f}% | {d1} | {rate(t5):.1f}% | {d5} | {rate(t15):.1f}% |")
        print()
    last = len(ref["results"]) - 1
    names = sorted(set(scenarios))
    print(f"### Top 1 per scenario, {', '.join(ref['results'][last]['subset'])}\n")
    print("| strategy | " + " | ".join(names) + " |")
    print("| --- |" + " --- |" * len(names))
    for name, doc in runs:
        r = doc["results"][last]["rank"]
        cells = []
        for sc in names:
            idx = [i for i, s in enumerate(scenarios) if s == sc]
            cells.append(f"{rate([1 if r[i] == 1 else 0 for i in idx]):.1f}%")
        print(f"| `{name}` | " + " | ".join(cells) + " |")


if __name__ == "__main__":
    main(sys.argv[1:])
