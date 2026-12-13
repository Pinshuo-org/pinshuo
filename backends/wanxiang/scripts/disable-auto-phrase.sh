#!/usr/bin/env bash
# 关闭万象的"无感造词"过滤器(lua_filter@*wanxiang.auto_phrase)。
#
# 为什么:评测和日常打字都用不到它,而它让每键要 350 毫秒左右(关掉后约 12 毫秒,候选基本不变)。
# 数据见 Pinshuo.Docs 的 experiments/fusion-eval/results/latency.md。
#
# 做法:Rime 的 patch 不能删列表里的一项,只能整体覆盖。所以本脚本读用户目录里的 wanxiang.schema.yaml,
# 取出 engine/filters,去掉 auto_phrase,写进同目录的 wanxiang.custom.yaml 的 patch 里(带标记,可重复运行,也可还原)。
# 升级万象之后重新运行一次,列表就跟着新版本走,不用手工对照。
#
# 用法:
#   backends/wanxiang/scripts/disable-auto-phrase.sh [--restore] [万象用户目录]
# 万象用户目录默认 ${PINSHUO_WANXIANG_DIR:-$PINSHUO_DATA/wanxiang}(PINSHUO_DATA 默认 ~/.local/share/pinshuo)。
# 改完要重启万象容器(deploy/pinshuo.sh 里的 wanxiang),librime 会自动重新部署方案。
#
# 只影响万象的 wanxiang 方案,不影响 rime-ice、rime-frost。
set -euo pipefail

restore=0
if [ "${1:-}" = "--restore" ]; then restore=1; shift; fi
data_root=${PINSHUO_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/pinshuo}
dir=${1:-${PINSHUO_WANXIANG_DIR:-$data_root/wanxiang}}
schema=$dir/wanxiang.schema.yaml
custom=$dir/wanxiang.custom.yaml
[ -f "$schema" ] || { echo "$dir 里没有 wanxiang.schema.yaml,不是万象用户目录?" >&2; exit 1; }

python3 -I - "$schema" "$custom" "$restore" <<'PY'
import os, sys

schema_path, custom_path, restore = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
BEGIN = "  # >>> pinshuo: 关闭万象无感造词(disable-auto-phrase.sh 生成,不要手改)"
END = "  # <<< pinshuo"

text = open(custom_path, encoding="utf-8").read() if os.path.exists(custom_path) else ""
lines = text.split("\n")

# 去掉旧的标记块(如果有)。
if BEGIN in lines:
    start = lines.index(BEGIN)
    stop = lines.index(END, start) if END in lines[start:] else None
    if stop is None:
        sys.exit("%s 里有开始标记没有结束标记,请手工检查" % custom_path)
    del lines[start:stop + 1]
    while lines and lines[-1] == "":
        lines.pop()
    had_block = True
else:
    had_block = False

if restore:
    if had_block:
        open(custom_path, "w", encoding="utf-8").write("\n".join(lines) + "\n")
        print("已还原:去掉了 %s 里的 engine/filters 覆盖" % custom_path)
    else:
        print("没有需要还原的:%s 里没有本脚本写的块" % custom_path)
    sys.exit(0)

if any(l.strip().startswith("engine/filters") for l in lines):
    sys.exit("%s 里已经有手写的 engine/filters,脚本不覆盖它;请删掉那一段再运行" % custom_path)

schema_lines = open(schema_path, encoding="utf-8").read().split("\n")
try:
    i = next(k for k, l in enumerate(schema_lines) if l.rstrip() == "  filters:")
except StopIteration:
    sys.exit("%s 里没有 engine/filters(缩进 2 格的 filters:),万象的方案结构变了?" % schema_path)
items = []
for l in schema_lines[i + 1:]:
    if l.startswith("    - "):
        items.append(l)
    else:
        break
keep = [l for l in items if "wanxiang.auto_phrase" not in l]
if len(keep) == len(items):
    sys.exit("engine/filters 里没有 wanxiang.auto_phrase,不需要关闭(或万象改了名字)")
if not keep:
    sys.exit("去掉 auto_phrase 之后列表是空的,不写")

if not any(l.rstrip() == "patch:" for l in lines):
    lines = [l for l in lines if l.strip()] + ["patch:"] if not text.strip() else lines + ["", "patch:"]
while lines and lines[-1] == "":
    lines.pop()
block = [BEGIN, "  engine/filters:"] + keep + [END]
open(custom_path, "w", encoding="utf-8").write("\n".join(lines + [""] + block) + "\n")
print("已写入 %s:engine/filters 共 %d 项(去掉了 wanxiang.auto_phrase)" % (custom_path, len(keep)))
print("重启万象容器让它重新部署方案。")
PY
