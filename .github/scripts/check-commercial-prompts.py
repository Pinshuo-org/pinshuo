#!/usr/bin/env python3
"""检查"把商业输入法接成本机后端"的提示词:四份之间是否同步,是否与已提交的代码一致,是否混进了具体接法。

提示词在:
  docs/commercial-backend-prompt.md          通用版(其他输入法用)
  backends/{sogou,xunfei,doubao}/PROMPT.md   各后端预填版

每份文件含一段中文提示词和一段英文提示词(都在 ````text 围栏里)。检查:
  1. 结构:每份文件两段都在;中英文的小节数量一致,每节的要点条数一致。
  2. 同步:不随后端变化的小节,四份里逐字相同;随后端变化的小节("位置"和"放在哪里")只检查存在。
     "后端必须做到的"一节去掉语音小节后四份相同;语音小节只出现在声明了语音的后端(和通用版)里。
  3. 事实:提示词里写死的数字和路径要和已提交的代码对得上(默认值在 gateway/src/config.rs,登记在 deploy/gateway.toml,
     引用的文件和决策、测试名都存在)。
  4. 边界:不得出现具体输入法的内部做法(见 FORBIDDEN)。提示词文件之外,整个版本库里已提交的文件也不得写具体接法
     (见 REPO_FORBIDDEN;`frontends/` 是我们自己的前端,不查)。

只用标准库;需要 Python 3.11+(tomllib)。从仓库根运行:python3 .github/scripts/check-commercial-prompts.py
有问题时逐条打印并以退出码 1 结束;全部通过退出码 0。
"""

from __future__ import annotations

import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

GENERIC = "docs/commercial-backend-prompt.md"
# 后端 id -> (是否声明语音)。声明与 deploy/gateway.toml 里的登记要对得上。
BACKENDS = {"sogou": True, "xunfei": True, "doubao": True}
FILES = [GENERIC] + [f"backends/{b}/PROMPT.md" for b in BACKENDS]

# 随后端变化的小节:只检查存在,不比较内容。
VARIES_ZH = ("这个后端在仓库里的位置", "放在哪里、怎么跑")
VARIES_EN = ("Where this backend sits in the repository", "Where it goes and how it runs")
MUST_ZH = "后端必须做到的"
MUST_EN = "What the backend must do"
SPEECH_ZH = "语音(如果声明)"
SPEECH_EN = "Voice (if declared)"
PRIVACY_ZH = "隐私"
PRIVACY_EN = "Privacy"

# 具体接法的特征词。提示词只写 Pinshuo 一侧的行为,出现这些词说明有人把接法写进了会被提交的文件。
FORBIDDEN = [
    r"LD_PRELOAD", r"kimpanel", r"fcitx4", r"xdotool", r"Xvfb", r"bridge\.exe", r"ImeService",
    r"drawText", r"QPainter", r"dlsym", r"ptrace", r"frida", r"mitmproxy", r"逆向", r"反编译", r"脱壳",
    r"拦截", r"垫片", r"注入", r"hook", r"decompil", r"reverse[- ]engineer", r"\bshim\b", r"inject",
]

# 整个版本库(已提交的文件)里不得出现的具体接法特征词。比 FORBIDDEN 窄:这里还有万象后端的 C 垫片、前端测试用的 xdotool 等
# 与商业输入法无关的正常用法,所以只列只会出现在商业输入法接法里的词。第二项是允许出现的文件(前缀匹配,写死的功能代码里的残留,见注释)。
REPO_FORBIDDEN = [
    (r"LD_PRELOAD", ()),
    (r"kimpanel|impanel", ()),
    (r"fcitx4", ()),
    (r"QPainter|drawText|QString|QRect", ()),
    (r"iflyime|com\.iflytek", ()),
    # doubao-input-service 是代码来源(上游项目)的名字,不是接法,不查;xunfei_service.py 只是入口脚本启动的本机文件名。
    (r"SogouKeyboardUIWnd|container_bridge|xunfei-install", ()),
    (r"Wine 豆包|Wine 引擎|Wine 桥接|在 Wine 里|容器里的 Wine", ()),
    (r"搜狗(拦截库|垫片|绘制)|绘制垫片|绘制日志", ()),
    # deploy/pinshuo.sh 里豆包容器的启动代码是写死的功能代码,还带着这两样的路径;要清掉得把豆包的启动挪进被忽略的本机脚本,另行处理。
    (r"bridge\.exe|ImeService", ("deploy/pinshuo.sh",)),
]
REPO_SKIP_PREFIXES = ("frontends/", ".github/scripts/check-commercial-prompts.py")
REPO_SKIP_SUFFIXES = (".png", ".jpg", ".ico", ".lock", ".pdf")

# 提示词里写死的默认值 -> (gateway/src/config.rs 里的默认值函数, 提示词里的写法)
DEFAULTS = {
    "pinyin_lane_wait_ms": ("default_pinyin_lane_wait_ms", "150"),
    "pinyin_segment_deadline_ms": ("default_pinyin_segment_deadline_ms", "600"),
    "pinyin_evict_after_misses": ("default_pinyin_evict_after_misses", "3"),
}

errors: list[str] = []


def err(msg: str) -> None:
    errors.append(msg)


def read(rel: str) -> str:
    p = ROOT / rel
    if not p.is_file():
        err(f"{rel}: 文件不存在")
        return ""
    return p.read_text(encoding="utf-8")


def prompt_blocks(rel: str, text: str) -> tuple[str, str] | None:
    """取出文件里的两段提示词(````text 围栏),顺序:中文、英文。"""
    blocks = re.findall(r"^````text\n(.*?)^````$", text, re.S | re.M)
    if len(blocks) != 2:
        err(f"{rel}: 应有 2 段 ````text 围栏的提示词(中文、英文),实际 {len(blocks)} 段")
        return None
    return blocks[0], blocks[1]


def sections(block: str) -> dict[str, str]:
    """按 `## ` 标题切小节;第一个标题之前的开场白用空字符串作键。"""
    parts = re.split(r"^## (.+)$", block, flags=re.M)
    out = {"": parts[0]}
    for i in range(1, len(parts), 2):
        out[parts[i].strip()] = parts[i + 1]
    return out


def is_one_of(title: str, heads: tuple[str, ...]) -> bool:
    """小节标题可以带括号里的补充说明,按前缀匹配。"""
    return any(title.startswith(h) for h in heads)


def is_one_of_title(secs: dict[str, str], head: str) -> bool:
    return any(k.startswith(head) for k in secs)


def bullets(body: str) -> int:
    return len(re.findall(r"^- ", body, re.M))


def split_speech(must: str, speech_head: str, privacy_head: str) -> tuple[str, str]:
    """把"后端必须做到的"一节拆成(不含语音小节的部分, 语音小节)。语音小节是以 speech_head 开头、到 privacy_head 之前的那段。"""
    m = re.search(rf"^{re.escape(speech_head)}\n.*?(?=^{re.escape(privacy_head)}\n)", must, re.S | re.M)
    if not m:
        return must, ""
    return must[: m.start()] + must[m.end():], m.group(0)


def normalize(s: str) -> str:
    return "\n".join(line.rstrip() for line in s.strip().splitlines())


# ----------------------------------------------------------------------------- 1、2:结构与同步
parsed: dict[str, dict[str, tuple[dict[str, str], str]]] = {}  # 文件 -> 语言 -> (小节, 原文)
for rel in FILES:
    text = read(rel)
    if not text:
        continue
    blocks = prompt_blocks(rel, text)
    if not blocks:
        continue
    parsed[rel] = {"zh": (sections(blocks[0]), blocks[0]), "en": (sections(blocks[1]), blocks[1])}

    # 4. 边界:整份文件都查(含说明文字)。
    for pat in FORBIDDEN:
        for m in re.finditer(pat, text, re.I):
            line = text.count("\n", 0, m.start()) + 1
            err(f"{rel}:{line}: 出现具体接法的特征词 {m.group(0)!r}(提示词只写 Pinshuo 一侧的行为,见 FORBIDDEN)")

    zh, en = parsed[rel]["zh"][0], parsed[rel]["en"][0]
    if len(zh) != len(en):
        err(f"{rel}: 中英文小节数不同(中文 {len(zh)},英文 {len(en)})")
    for (zk, zb), (ek, eb) in zip(list(zh.items())[1:], list(en.items())[1:]):
        if bullets(zb) != bullets(eb):
            err(f"{rel}: 小节「{zk}」与「{ek}」的要点条数不同(中文 {bullets(zb)},英文 {bullets(eb)})")
    for lang, secs, varies in (("中文", zh, VARIES_ZH), ("英文", en, VARIES_EN)):
        for v in varies:
            if not is_one_of_title(secs, v):
                err(f"{rel}: {lang}缺少小节「{v}」")

if GENERIC in parsed:
    for lang, varies, must_head, speech_head, privacy_head in (
        ("zh", VARIES_ZH, MUST_ZH, SPEECH_ZH, PRIVACY_ZH),
        ("en", VARIES_EN, MUST_EN, SPEECH_EN, PRIVACY_EN),
    ):
        ref_secs = parsed[GENERIC][lang][0]
        # 通用版没有预填的后端名和位置,开场白(第一个标题前)只比较第二句起之外的结构,所以不比较。
        shared = [k for k in ref_secs if k and not is_one_of(k, varies) and not k.startswith(must_head)]
        for rel in FILES[1:]:
            if rel not in parsed:
                continue
            secs = parsed[rel][lang][0]
            if list(secs) != list(ref_secs):
                err(f"{rel}: {lang} 小节标题或顺序与 {GENERIC} 不同")
                continue
            for k in shared:
                if normalize(secs[k]) != normalize(ref_secs[k]):
                    err(f"{rel}: {lang} 小节「{k}」与 {GENERIC} 不同步(这一节在四份里必须逐字相同)")
        # "后端必须做到的"去掉语音小节后相同;语音小节是否出现要和该后端是否声明语音一致。
        must_key = next((k for k in ref_secs if k.startswith(must_head)), None)
        if must_key is None:
            err(f"{GENERIC}: {lang} 缺少小节「{must_head}」")
            continue
        ref_core, ref_speech = split_speech(ref_secs[must_key], speech_head, privacy_head)
        if not ref_speech:
            err(f"{GENERIC}: {lang} 的通用版应含语音小节「{speech_head}」")
        for bid, has_speech in BACKENDS.items():
            rel = f"backends/{bid}/PROMPT.md"
            if rel not in parsed:
                continue
            secs = parsed[rel][lang][0]
            if must_key not in secs:
                continue
            core, speech = split_speech(secs[must_key], speech_head, privacy_head)
            if normalize(core) != normalize(ref_core):
                err(f"{rel}: {lang} 小节「{must_head}」(去掉语音小节后)与 {GENERIC} 不同步")
            if has_speech and normalize(speech) != normalize(ref_speech):
                err(f"{rel}: {lang} 的语音小节与 {GENERIC} 不同步")
            if not has_speech and speech:
                err(f"{rel}: {bid} 在 deploy/gateway.toml 里不声明语音,{lang} 提示词里不该有语音小节")

# ----------------------------------------------------------------------------- 3:事实
all_text = "\n".join(read(f) for f in FILES)

# 3a. 默认值
config_rs = read("gateway/src/config.rs")
for key, (fn, shown) in DEFAULTS.items():
    m = re.search(rf"fn {fn}\(\)\s*->\s*\w+\s*\{{\s*([\d_]+)\s*\}}", config_rs)
    if not m:
        err(f"gateway/src/config.rs: 找不到默认值函数 {fn}")
        continue
    actual = m.group(1).replace("_", "")
    if actual != shown:
        err(f"提示词写的 {key} 默认值是 {shown},gateway/src/config.rs 里是 {actual}:更新四份提示词")
    if not re.search(rf"(?<![\d.]){shown}(?![\d.])", all_text):
        err(f"提示词里没有写出 {key} 的默认值 {shown},这条检查失去意义:更新 DEFAULTS")

# 3b. 登记:各后端预填版里写的地址、超时、所在列表要和 deploy/gateway.toml 一致。
try:
    gw = tomllib.loads(read("deploy/gateway.toml"))
except tomllib.TOMLDecodeError as e:
    gw = {}
    err(f"deploy/gateway.toml: 解析失败 {e}")
backend_table = {b.get("id"): b for b in gw.get("backend", [])}
pinyin_engines = gw.get("gateway", {}).get("pinyin_engines", [])
speech_engines = gw.get("gateway", {}).get("speech_engines", [])
# 写了 gateway.discover(决策 0029)时两个列表由 Gateway 按后端声明自动生成,配置里不写;此时不检查列表成员。
auto_lists = bool(gw.get("gateway", {}).get("discover")) and not pinyin_engines and not speech_engines
for bid, has_speech in BACKENDS.items():
    rel = f"backends/{bid}/PROMPT.md"
    b = backend_table.get(bid)
    if b is None:
        err(f"deploy/gateway.toml: 没有登记后端 {bid},但 {rel} 说它已登记")
        continue
    if not auto_lists:
        if bid not in pinyin_engines:
            err(f"deploy/gateway.toml: {bid} 不在 pinyin_engines 里,但 {rel} 说它在")
        if (bid in speech_engines) != has_speech:
            err(f"deploy/gateway.toml: {bid} 在 speech_engines 里={bid in speech_engines},与 {rel} 的语音声明({has_speech})不符")
    text = read(rel)
    addr = b.get("address", "")
    if addr not in text:
        err(f"{rel}: 没有写出 deploy/gateway.toml 里的地址 {addr}")
    timeout = b.get("request_timeout_ms")
    if f"request_timeout_ms = {timeout}" not in text:
        err(f"{rel}: 没有写出 deploy/gateway.toml 里的 request_timeout_ms = {timeout}")
    if len(addr.removeprefix("unix:")) >= 90:
        err(f"deploy/gateway.toml: {bid} 的 socket 路径过长(提示词要求短于 90 字节)")

# 3c. 引用的路径、决策和测试。
for rel in sorted(set(re.findall(r"(?<![\w/.-])((?:backends|protocol|deploy|gateway|docs|crates)/[\w./-]*[\w/])", all_text))):
    if "<" in rel or ">" in rel:
        continue
    rel = rel.rstrip(".,;:)")
    # 本机才有的路径(被 .gitignore 忽略),不要求在新克隆里存在。
    if rel.startswith(("backends/sogou", "backends/xunfei", "backends/doubao", "backends/asr/services/xunfei", "backends/Cargo.toml")):
        continue
    if rel in ("deploy/compose.override.yaml",):
        continue
    if not (ROOT / rel).exists() and not list(ROOT.glob(rel + "*")):
        err(f"提示词引用了不存在的路径 {rel}")

for num in sorted(set(re.findall(r"(?<![\d.])(00\d\d)(?!\d)", all_text))):
    if not list((ROOT / "docs/decisions").glob(f"{num}-*.md")):
        err(f"提示词引用了不存在的决策 {num}")
# 提示词里用"0003、0009 和 0018"这种写法引用决策:再查一遍不带 00 前缀之外的情况不需要,上面已覆盖。

for t in sorted(set(re.findall(r"--test (\w+)", all_text))):
    if not (ROOT / "gateway/tests" / f"{t}.rs").is_file():
        err(f"提示词里的 `cargo test --test {t}` 在 gateway/tests/ 里没有对应文件")
for pkg_dir in ("backends/fake", "backends/wanxiang", "backends/asr"):
    if not (ROOT / pkg_dir / "Cargo.toml").is_file():
        err(f"{pkg_dir}/Cargo.toml 不存在,但提示词把它当参考实现")

# 3d. .gitignore:三个后端目录只放行 PROMPT.md。
gi = read(".gitignore")
for bid in BACKENDS:
    for needle in (f"/backends/{bid}/*", f"!/backends/{bid}/PROMPT.md"):
        if needle not in gi.splitlines():
            err(f".gitignore: 缺少 {needle}(只放行 PROMPT.md,其余留在本机)")

# 3e. 整个版本库已提交的文件:不得写商业输入法的具体接法。
def tracked_files() -> list[str]:
    import subprocess

    try:
        out = subprocess.run(["git", "ls-files", "-z"], cwd=ROOT, capture_output=True, check=True).stdout
        return [f for f in out.decode("utf-8").split("\0") if f]
    except (OSError, subprocess.CalledProcessError):
        skip = {".git", "target", "node_modules"}
        return [str(p.relative_to(ROOT)) for p in ROOT.rglob("*") if p.is_file() and not skip.intersection(p.relative_to(ROOT).parts)]


for rel in tracked_files():
    if rel.startswith(REPO_SKIP_PREFIXES) or rel.endswith(REPO_SKIP_SUFFIXES):
        continue
    path = ROOT / rel
    if not path.is_file():
        continue
    try:
        body = path.read_text(encoding="utf-8")
    except (UnicodeDecodeError, OSError):
        continue
    for pat, allowed in REPO_FORBIDDEN:
        if rel.startswith(allowed) and allowed:
            continue
        for m in re.finditer(pat, body):
            line = body.count("\n", 0, m.start()) + 1
            err(f"{rel}:{line}: 已提交的文件里出现商业输入法的具体接法特征词 {m.group(0)!r}(接法不能进版本库,见 REPO_FORBIDDEN)")

# ----------------------------------------------------------------------------- 结果
if errors:
    print(f"提示词检查失败,{len(errors)} 处:", file=sys.stderr)
    for e in errors:
        print(f"  - {e}", file=sys.stderr)
    sys.exit(1)
print(f"提示词检查通过({len(FILES)} 份文件,中英文各一段)。")
