#!/usr/bin/env python3
"""浸泡实验汇总:每个变体按累计键数分窗口,看 p50 是否随处理量上升。用法:soak_report.py <soak 目录> [窗口键数]"""
import glob, json, os, statistics as st, sys

d = sys.argv[1]
win = int(sys.argv[2]) if len(sys.argv) > 2 else 4000
data = {}
for fn in sorted(glob.glob(os.path.join(d, "soak-*.jsonl"))):
    v = os.path.basename(fn)[5:-6]
    data[v] = [json.loads(l)["ms"] for l in open(fn, encoding="utf-8") if json.loads(l)["ok"]]
n = max(len(x) for x in data.values())
print("每个窗口 %d 个键,单元格是窗口内 p50(ms);括号内是该变体已处理的累计键数(千)" % win)
print("| 变体 | " + " | ".join("%dk–%dk" % (i // 1000, (i + win) // 1000) for i in range(0, n, win)) + " | 末窗/首窗 |")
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
