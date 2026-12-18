#!/usr/bin/env python3
"""Summarizes the ablation experiment.

  analyze.py latency <raw dir>                    per-variant per-key latency percentiles, spread of per-round p50, difference vs v0 and nolua
  analyze.py quality <collect output jsonl> <baseline variant> [variant ...]
                                                    per-variant item-by-item candidate comparison against the baseline (preedit, first, top 5, top 30)
"""
import collections, glob, json, os, re, sys
import statistics


class np:  # standard library only, so the script runs under python3 -I
    @staticmethod
    def array(x):
        return Arr(x)

    @staticmethod
    def median(x):
        return statistics.median(x)

    @staticmethod
    def percentile(x, q):
        x = sorted(x)
        k = (len(x) - 1) * q / 100
        lo, hi = int(k), min(int(k) + 1, len(x) - 1)
        return x[lo] + (x[hi] - x[lo]) * (k - lo)

    @staticmethod
    def mean(x):
        return sum(x) / len(x)


class Arr(list):
    def mean(self):
        return sum(self) / len(self)

    def max(self):
        return max(self)


def load_latency(d):
    runs = collections.defaultdict(lambda: collections.defaultdict(list))  # variant -> round -> [ms]
    first = collections.defaultdict(list)
    for fn in sorted(glob.glob(os.path.join(d, "lat-*-r*.jsonl"))):
        m = re.match(r"lat-(.+)-r(\d+)\.jsonl", os.path.basename(fn))
        v, r = m.group(1), int(m.group(2))
        for line in open(fn, encoding="utf-8"):
            x = json.loads(line)
            if x["ok"]:
                runs[v][r].append(x["ms"])
                if x["pos"] == 1:
                    first[v].append(x["ms"])
    return runs, first


def latency(d):
    runs, first = load_latency(d)
    rows = {}
    for v, rr in runs.items():
        allms = np.array([m for r in rr.values() for m in r])
        p50s = [np.median(r) for r in rr.values()]
        rows[v] = dict(n=len(allms), p50=np.median(allms), mean=allms.mean(), p90=np.percentile(allms, 90),
                       p99=np.percentile(allms, 99), mx=allms.max(), r_lo=min(p50s), r_hi=max(p50s), rounds=len(rr),
                       first=np.median(first[v]) if first[v] else float("nan"))
    v0 = rows.get("v0", {}).get("p50")
    nl = rows.get("nolua", {}).get("p50")
    print("| variant | keys | rounds | p50 | per-round p50 range | mean | p90 | p99 | max | first-key p50 | p50 − nolua | p50 − v0 |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for v, r in sorted(rows.items(), key=lambda kv: kv[1]["p50"]):
        dn = "" if nl is None else "%+.2f" % (r["p50"] - nl)
        d0 = "" if v0 is None else "%+.2f" % (r["p50"] - v0)
        print("| %s | %d | %d | %.2f | %.2f–%.2f | %.2f | %.2f | %.2f | %.0f | %.2f | %s | %s |" % (
            v, r["n"], r["rounds"], r["p50"], r["r_lo"], r["r_hi"], r["mean"], r["p90"], r["p99"], r["mx"], r["first"], dn, d0))


def quality(path, base, others):
    by = collections.defaultdict(dict)
    for line in open(path, encoding="utf-8"):
        x = json.loads(line)
        if x["ok"]:
            by[x["e"]][x["id"]] = x
    names = others or [v for v in by if v != base]
    b = by[base]
    print("baseline %s, %d inputs" % (base, len(b)))
    print("| variant | inputs | preedit match | top match | top 5 match (order included) | top 5 same set | top 30 identical | top 30 set overlap (Jaccard) | first differing rank (median) |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- | --- |")
    for v in names:
        c = by.get(v, {})
        ids = [i for i in b if i in c]
        if not ids:
            continue
        pre = top1 = t5 = t5s = t30 = 0
        jac, firstdiff = [], []
        for i in ids:
            x, y = b[i], c[i]
            pre += x["preedit"] == y["preedit"]
            top1 += x["texts"][:1] == y["texts"][:1]
            t5 += x["texts"][:5] == y["texts"][:5]
            t5s += set(x["texts"][:5]) == set(y["texts"][:5])
            t30 += x["texts"] == y["texts"]
            a, bb = set(x["texts"]), set(y["texts"])
            jac.append(len(a & bb) / max(1, len(a | bb)))
            if x["texts"] != y["texts"]:
                k = next((k for k, (p, q) in enumerate(zip(x["texts"], y["texts"])) if p != q), min(len(x["texts"]), len(y["texts"])))
                firstdiff.append(k + 1)
        n = len(ids)
        print("| %s | %d | %.1f%% | %.1f%% | %.1f%% | %.1f%% | %.1f%% | %.3f | %s |" % (
            v, n, 100 * pre / n, 100 * top1 / n, 100 * t5 / n, 100 * t5s / n, 100 * t30 / n, np.mean(jac),
            "-" if not firstdiff else "%g" % np.median(firstdiff)))


if __name__ == "__main__":
    if sys.argv[1] == "latency":
        latency(sys.argv[2])
    else:
        quality(sys.argv[2], sys.argv[3], sys.argv[4:])
