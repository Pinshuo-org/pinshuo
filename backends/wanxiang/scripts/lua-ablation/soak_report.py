#!/usr/bin/env python3
"""Soak experiment summary: for each variant, buckets by cumulative key count and checks whether p50 rises with the amount processed. Usage: soak_report.py <soak dir> [keys per window]"""
import glob, json, os, statistics as st, sys

d = sys.argv[1]
win = int(sys.argv[2]) if len(sys.argv) > 2 else 4000
data = {}
for fn in sorted(glob.glob(os.path.join(d, "soak-*.jsonl"))):
    v = os.path.basename(fn)[5:-6]
    data[v] = [json.loads(l)["ms"] for l in open(fn, encoding="utf-8") if json.loads(l)["ok"]]
n = max(len(x) for x in data.values())
print("%d keys per window; each cell is the window's p50 (ms); the figure in brackets is the variant's cumulative keys processed (thousands)" % win)
print("| variant | " + " | ".join("%dk–%dk" % (i // 1000, (i + win) // 1000) for i in range(0, n, win)) + " | last/first window |")
print("| --- |" + " --- |" * (len(range(0, n, win)) + 1))
for v, xs in sorted(data.items(), key=lambda kv: -st.median(kv[1])):
    cells, meds = [], []
    for i in range(0, n, win):
        seg = xs[i:i + win]
        if len(seg) >= win // 2:
            m = st.median(seg); meds.append(m); cells.append("%.2f" % m)
        else:
            cells.append("")
    print("| %s | %s | %s |" % (v, " | ".join(cells), "%.2f×" % (meds[-1] / meds[0]) if len(meds) > 1 else ""))
