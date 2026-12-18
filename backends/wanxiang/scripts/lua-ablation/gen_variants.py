#!/usr/bin/env python3
"""Wanxiang latency ablation experiment: generates variant data directories.

Reads wanxiang.schema.yaml and wanxiang.custom.yaml from the Wanxiang user directory (default: the production one) and gets the three currently effective lists:
engine/processors, engine/translators and engine/filters; rewrites them per the variant table and makes one reflink copy per variant
(a matter of seconds on btrfs, no extra space), changing only wanxiang.custom.yaml in the copy. The production data is not touched at all.

Usage: gen_variants.py <base data dir> <output dir> [variant name ...]    (generates all when no variant names are given)
       gen_variants.py --list                                    list variants
"""
import os, re, shutil, subprocess, sys

BEGIN = "  # >>> pinshuo"          # marker block written by disable-auto-phrase.sh
END = "  # <<< pinshuo"

LIST_KEYS = ("processors", "translators", "filters")


def read_lines(path):
    with open(path, encoding="utf-8") as f:
        return f.read().split("\n")


def list_after(lines, header_re, start=0):
    """Finds the line matching header_re, collects the `- item` lines after it (including inline comments), and returns (start line, end line exclusive, item list)."""
    for i in range(start, len(lines)):
        if re.match(header_re, lines[i]):
            j = i + 1
            items = []
            while j < len(lines):
                s = lines[j].strip()
                if s.startswith("- "):
                    items.append(re.sub(r"\s+#.*$", "", s[2:]).strip())
                elif s == "" or s.startswith("#"):
                    pass
                else:
                    break
                j += 1
            # Back up over trailing blank or comment lines; they are not list content
            while j > i + 1 and (lines[j - 1].strip() == "" or lines[j - 1].strip().startswith("#")):
                j -= 1
            return i, j, items
    return None


def effective_lists(base):
    schema = read_lines(os.path.join(base, "wanxiang.schema.yaml"))
    custom_path = os.path.join(base, "wanxiang.custom.yaml")
    custom = read_lines(custom_path) if os.path.exists(custom_path) else []
    eng = next(i for i, l in enumerate(schema) if l.startswith("engine:"))
    out, original = {}, {}
    for k in LIST_KEYS:
        _, _, items = list_after(schema, r"^  %s:\s*$" % k, eng)
        original[k] = items
        got = list_after(custom, r"^  engine/%s:\s*$" % k)
        out[k] = got[2] if got else list(items)
    return out, original, custom


def strip_engine_overrides(custom):
    """Removes existing engine/* overrides and pinshuo marker blocks from the custom file; returns the remaining lines."""
    lines = list(custom)
    if BEGIN in lines:
        s = lines.index(BEGIN)
        e = lines.index(END, s)
        del lines[s:e + 1]
    for k in LIST_KEYS:
        while True:
            got = list_after(lines, r"^  engine/%s:\s*$" % k)
            if not got:
                break
            del lines[got[0]:got[1]]
    while lines and lines[-1].strip() == "":
        lines.pop()
    return lines


def mod(item):
    m = re.search(r"@\*wanxiang\.(\w+)", item)
    return m.group(1) if m else None


def is_lua(item):
    return item.startswith("lua_")


def render(lists, extra):
    out = ["", BEGIN]
    for k in LIST_KEYS:
        out.append("  engine/%s:" % k)
        out += ["    - " + x for x in lists[k]]
    out += extra
    out.append(END)
    return out


NOOP = """-- No-op filter: a control. Passes each candidate through unchanged; measures the fixed cost of the Lua VM and the C++/Lua boundary.
local M = {}
function M.init(env) end
function M.func(input, env)
  for cand in input:iter() do yield(cand) end
end
function M.fini(env) end
return M
"""
NOOP_T = """-- No-op translator: returns at once and produces no candidates. A control; measures the fixed per-key call cost of each Lua translator.
local M = {}
function M.init(env) end
function M.func(input, seg, env) end
function M.fini(env) end
return M
"""
NOOP_TOUCH = NOOP.replace("yield(cand)", "local _ = cand.text; _ = cand.comment; _ = cand.quality; yield(cand)")


def build_variants(cur, orig):
    P, T, F = cur["processors"], cur["translators"], cur["filters"]
    V = {}  # name -> dict(lists=..., extra=[], noop=[...], max_candidates=None, desc=...)

    def add(name, desc, p=None, t=None, f=None, extra=None, noop=None, mc=None):
        V[name] = dict(lists=dict(processors=P if p is None else p, translators=T if t is None else t,
                                  filters=F if f is None else f),
                       extra=extra or [], noop=noop or [], mc=mc, desc=desc)

    nl = lambda xs: [x for x in xs if not is_lua(x)]
    add("v0", "production as-is (silent phrase creation already off)")
    add("auto", "restore the silent phrase filter (Wanxiang's original engine/filters)", f=orig["filters"])
    add("nolua", "remove all lua_processor/translator/filter", p=nl(P), t=nl(T), f=nl(F))
    add("nolua-p", "remove only lua_processor", p=nl(P))
    add("nolua-t", "remove only lua_translator", t=nl(T))
    add("nolua-f", "remove only lua_filter", f=nl(F))
    add("nogram", "turn off the octagram grammar model (Lua unchanged)", extra=["  grammar/language: pinshuo-none"])
    add("nosimp", "remove the four simplifier (OpenCC, C++) items: s2t s2hk s2tw emoji",
        f=[x for x in F if not x.startswith("simplifier@")])
    add("mc5", "take only 5 candidates per key (--max-candidates 5)", mc=5)
    add("mc30", "take 30 candidates per key", mc=30)
    add("nolua-mc5", "no Lua and only 5 candidates (the floor for this scheme)", p=nl(P), t=nl(T), f=nl(F), mc=5)
    def noop_f(n, suffix=""):
        # uniquifier must be last; no-op filters go before it.
        base = [x for x in nl(F) if x != "uniquifier"]
        return base + ["lua_filter@*pinshuo_noop%d%s" % (i + 1, suffix) for i in range(n)] + ["uniquifier"]

    add("noop1", "no Lua + 1 no-op Lua filter (passes each candidate through)", p=nl(P), t=nl(T), f=noop_f(1), noop=["noop1"])
    add("noop5", "no Lua + 5 no-op Lua filters", p=nl(P), t=nl(T), f=noop_f(5),
        noop=["noop1", "noop2", "noop3", "noop4", "noop5"])
    add("noop5t", "no Lua + 5 no-op filters, each candidate reads text/comment/quality",
        p=nl(P), t=nl(T), f=noop_f(5, "t"), noop=["noop1t", "noop2t", "noop3t", "noop4t", "noop5t"])
    # Remove one lua_filter at a time (leave-one-out)
    seen = []
    for x in F:
        m = mod(x)
        if is_lua(x) and m and m not in seen:
            seen.append(m)
    for m in seen:
        add("lf-" + m, "remove only lua_filter %s" % m, f=[x for x in F if mod(x) != m])
    # Remove one lua_translator at a time (leave-one-out)
    for x in T:
        m = mod(x)
        if is_lua(x) and m:
            add("lt-" + m, "remove only lua_translator %s" % m, t=[y for y in T if y != x])
    # Add-one: starting from nolua, add back a single Lua component and measure its cost and its effect on candidates
    base_f = [x for x in nl(F) if x != "uniquifier"]
    for x in F:
        m = mod(x)
        if is_lua(x) and m and ("of-" + m) not in V:
            add("of-" + m, "no Lua, only add back filter %s" % m, p=nl(P), t=nl(T), f=base_f + [x, "uniquifier"])
    for x in T:
        m = mod(x)
        if is_lua(x) and m:
            add("ot-" + m, "no Lua, only add back translator %s" % m, p=nl(P), t=nl(T) + [x], f=nl(F))
    add("noopt1", "no Lua + 1 no-op translator (returns at once)", p=nl(P), t=nl(T) + ["lua_translator@*pinshuo_noopt1"],
        f=nl(F), noop=["noopt1"])
    add("noopt10", "no Lua + 10 no-op translators", p=nl(P),
        t=nl(T) + ["lua_translator@*pinshuo_noopt%d" % (i + 1) for i in range(10)], f=nl(F),
        noop=["noopt%d" % (i + 1) for i in range(10)])
    return V


def main():
    if sys.argv[1:2] == ["--list"]:
        pass
    base = sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] != "--list" else None
    if sys.argv[1:2] == ["--list"]:
        base = os.path.expanduser("~/.local/share/pinshuo/wanxiang")
    cur, orig, custom = effective_lists(base)
    V = build_variants(cur, orig)
    if sys.argv[1:2] == ["--list"]:
        for k, v in V.items():
            print("%-26s %s" % (k, v["desc"]))
        return
    outdir = sys.argv[2]
    names = sys.argv[3:] or list(V)
    rest = strip_engine_overrides(custom)
    os.makedirs(outdir, exist_ok=True)
    for n in names:
        v = V[n]
        d = os.path.join(outdir, n)
        if os.path.exists(d):
            shutil.rmtree(d)
        subprocess.check_call(["cp", "-a", "--reflink=always", base, d])
        bf = os.path.join(d, "build", "wanxiang.schema.yaml")
        if os.path.exists(bf):
            os.remove(bf)
        for noop in v["noop"]:
            body = NOOP_T if noop.startswith("noopt") else (NOOP_TOUCH if noop.endswith("t") else NOOP)
            with open(os.path.join(d, "lua", "pinshuo_%s.lua" % noop), "w", encoding="utf-8") as f:
                f.write(body)
        with open(os.path.join(d, "wanxiang.custom.yaml"), "w", encoding="utf-8") as f:
            f.write("\n".join(rest + render(v["lists"], v["extra"])) + "\n")
        mc = v["mc"] or ""
        with open(os.path.join(d, ".variant"), "w") as f:
            f.write("max_candidates=%s\n" % mc)
        print(n, "generated", {k: len(x) for k, x in v["lists"].items()})


main()
