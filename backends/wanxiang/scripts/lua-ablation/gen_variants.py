#!/usr/bin/env python3
"""万象延迟消融实验:生成变体数据目录。

读万象用户目录(默认线上那份)里的 wanxiang.schema.yaml 与 wanxiang.custom.yaml,得到当前生效的
engine/processors、engine/translators、engine/filters 三张列表,按变体表改写,每个变体一份 reflink 副本
(btrfs 上秒级、不占额外空间),只改副本里的 wanxiang.custom.yaml。线上数据一个字节都不动。

用法:gen_variants.py <基础数据目录> <输出目录> [变体名 ...]    (不写变体名就生成全部)
       gen_variants.py --list                                    列出变体
"""
import os, re, shutil, subprocess, sys

BEGIN = "  # >>> pinshuo"          # disable-auto-phrase.sh 写的标记块
END = "  # <<< pinshuo"

LIST_KEYS = ("processors", "translators", "filters")


def read_lines(path):
    with open(path, encoding="utf-8") as f:
        return f.read().split("\n")


def list_after(lines, header_re, start=0):
    """找到 header_re 所在行,收集其后的 `- 项` 行(含行内注释),返回 (起始行号, 结束行号(不含), 项列表)。"""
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
            # 回退结尾的空行/注释行,不算列表内容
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
    """去掉自定义文件里已有的 engine/* 覆盖和 pinshuo 标记块,返回剩余行。"""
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


NOOP = """-- 空操作过滤器:对照用。逐个候选原样放行,测 Lua 虚拟机与 C++/Lua 边界的固定开销。
local M = {}
function M.init(env) end
function M.func(input, env)
  for cand in input:iter() do yield(cand) end
end
function M.fini(env) end
return M
"""
NOOP_T = """-- 空翻译器:调用即返回,不产生候选。对照用,测每个 Lua 翻译器每个键的固定调用成本。
local M = {}
function M.init(env) end
function M.func(input, seg, env) end
function M.fini(env) end
return M
"""
NOOP_TOUCH = NOOP.replace("yield(cand)", "local _ = cand.text; _ = cand.comment; _ = cand.quality; yield(cand)")


def build_variants(cur, orig):
    P, T, F = cur["processors"], cur["translators"], cur["filters"]
    V = {}  # 名字 -> dict(lists=..., extra=[], noop=[...], max_candidates=None, desc=...)

    def add(name, desc, p=None, t=None, f=None, extra=None, noop=None, mc=None):
        V[name] = dict(lists=dict(processors=P if p is None else p, translators=T if t is None else t,
                                  filters=F if f is None else f),
                       extra=extra or [], noop=noop or [], mc=mc, desc=desc)

    nl = lambda xs: [x for x in xs if not is_lua(x)]
    add("v0", "线上现状(无感造词已关)")
    add("auto", "还原无感造词过滤器(万象原版 engine/filters)", f=orig["filters"])
    add("nolua", "去掉全部 lua_processor/translator/filter", p=nl(P), t=nl(T), f=nl(F))
    add("nolua-p", "只去掉 lua_processor", p=nl(P))
    add("nolua-t", "只去掉 lua_translator", t=nl(T))
    add("nolua-f", "只去掉 lua_filter", f=nl(F))
    add("nogram", "关掉 octagram 语法模型(不改 Lua)", extra=["  grammar/language: pinshuo-none"])
    add("nosimp", "去掉 simplifier(OpenCC,C++)四项:s2t s2hk s2tw emoji",
        f=[x for x in F if not x.startswith("simplifier@")])
    add("mc5", "每键只取 5 个候选(--max-candidates 5)", mc=5)
    add("mc30", "每键取 30 个候选", mc=30)
    add("nolua-mc5", "无 Lua 且只取 5 个候选(本方案的下限)", p=nl(P), t=nl(T), f=nl(F), mc=5)
    def noop_f(n, suffix=""):
        # uniquifier 必须在最后,空操作过滤器插在它前面。
        base = [x for x in nl(F) if x != "uniquifier"]
        return base + ["lua_filter@*pinshuo_noop%d%s" % (i + 1, suffix) for i in range(n)] + ["uniquifier"]

    add("noop1", "无 Lua + 1 个空操作 Lua 过滤器(逐候选放行)", p=nl(P), t=nl(T), f=noop_f(1), noop=["noop1"])
    add("noop5", "无 Lua + 5 个空操作 Lua 过滤器", p=nl(P), t=nl(T), f=noop_f(5),
        noop=["noop1", "noop2", "noop3", "noop4", "noop5"])
    add("noop5t", "无 Lua + 5 个空操作过滤器,每候选读 text/comment/quality",
        p=nl(P), t=nl(T), f=noop_f(5, "t"), noop=["noop1t", "noop2t", "noop3t", "noop4t", "noop5t"])
    # 逐个去掉 lua_filter(留一法)
    seen = []
    for x in F:
        m = mod(x)
        if is_lua(x) and m and m not in seen:
            seen.append(m)
    for m in seen:
        add("lf-" + m, "只去掉 lua_filter %s" % m, f=[x for x in F if mod(x) != m])
    # 逐个去掉 lua_translator(留一法)
    for x in T:
        m = mod(x)
        if is_lua(x) and m:
            add("lt-" + m, "只去掉 lua_translator %s" % m, t=[y for y in T if y != x])
    # 加一法:从 nolua 出发只加回一个 Lua 组件,单独量它的成本和对候选的影响
    base_f = [x for x in nl(F) if x != "uniquifier"]
    for x in F:
        m = mod(x)
        if is_lua(x) and m and ("of-" + m) not in V:
            add("of-" + m, "无 Lua,只加回过滤器 %s" % m, p=nl(P), t=nl(T), f=base_f + [x, "uniquifier"])
    for x in T:
        m = mod(x)
        if is_lua(x) and m:
            add("ot-" + m, "无 Lua,只加回翻译器 %s" % m, p=nl(P), t=nl(T) + [x], f=nl(F))
    add("noopt1", "无 Lua + 1 个空翻译器(调用即返回)", p=nl(P), t=nl(T) + ["lua_translator@*pinshuo_noopt1"],
        f=nl(F), noop=["noopt1"])
    add("noopt10", "无 Lua + 10 个空翻译器", p=nl(P),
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
        print(n, "生成", {k: len(x) for k, x in v["lists"].items()})


main()
