#!/usr/bin/env bash
# Turns off Wanxiang's "silent phrase creation" filter (lua_filter@*wanxiang.auto_phrase).
#
# Why: evaluation and daily typing do not need it, and it makes each key take about 350 ms (about 12 ms without it; candidates are essentially unchanged).
# Data: see experiments/fusion-eval/results/latency.md in Pinshuo.Docs.
#
# How: Rime's patch cannot remove one item from a list, only overwrite the whole list. So this script reads wanxiang.schema.yaml in the user directory,
# takes engine/filters, removes auto_phrase, and writes the result as a patch into wanxiang.custom.yaml in the same directory (marked; safe to run again, and can be restored).
# After upgrading Wanxiang, run it again: the list follows the new version, with no manual comparison.
#
# Usage:
#   backends/wanxiang/scripts/disable-auto-phrase.sh [--restore] [Wanxiang user dir]
# The Wanxiang user directory defaults to ${PINSHUO_WANXIANG_DIR:-$PINSHUO_DATA/wanxiang} (PINSHUO_DATA defaults to ~/.local/share/pinshuo).
# After changing it, restart the Wanxiang container (wanxiang in deploy/pinshuo.sh); librime redeploys the scheme automatically.
#
# Affects only Wanxiang's wanxiang scheme, not rime-ice or rime-frost.
set -euo pipefail

restore=0
if [ "${1:-}" = "--restore" ]; then restore=1; shift; fi
data_root=${PINSHUO_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/pinshuo}
dir=${1:-${PINSHUO_WANXIANG_DIR:-$data_root/wanxiang}}
schema=$dir/wanxiang.schema.yaml
custom=$dir/wanxiang.custom.yaml
[ -f "$schema" ] || { echo "$dir has no wanxiang.schema.yaml - not a Wanxiang user directory?" >&2; exit 1; }

python3 -I - "$schema" "$custom" "$restore" <<'PY'
import os, sys

schema_path, custom_path, restore = sys.argv[1], sys.argv[2], sys.argv[3] == "1"
BEGIN = "  # >>> pinshuo: 关闭万象无感造词(disable-auto-phrase.sh 生成,不要手改)"
END = "  # <<< pinshuo"

text = open(custom_path, encoding="utf-8").read() if os.path.exists(custom_path) else ""
lines = text.split("\n")

# Remove the old marker block (if any).
if BEGIN in lines:
    start = lines.index(BEGIN)
    stop = lines.index(END, start) if END in lines[start:] else None
    if stop is None:
        sys.exit("%s has a start marker but no end marker; check it by hand" % custom_path)
    del lines[start:stop + 1]
    while lines and lines[-1] == "":
        lines.pop()
    had_block = True
else:
    had_block = False

if restore:
    if had_block:
        open(custom_path, "w", encoding="utf-8").write("\n".join(lines) + "\n")
        print("restored: removed the engine/filters override in %s" % custom_path)
    else:
        print("nothing to restore: %s has no block written by this script" % custom_path)
    sys.exit(0)

if any(l.strip().startswith("engine/filters") for l in lines):
    sys.exit("%s already has a hand-written engine/filters; the script does not overwrite it; delete that section and run again" % custom_path)

schema_lines = open(schema_path, encoding="utf-8").read().split("\n")
try:
    i = next(k for k, l in enumerate(schema_lines) if l.rstrip() == "  filters:")
except StopIteration:
    sys.exit("%s has no engine/filters (filters: indented 2 spaces); has the Wanxiang scheme structure changed?" % schema_path)
items = []
for l in schema_lines[i + 1:]:
    if l.startswith("    - "):
        items.append(l)
    else:
        break
keep = [l for l in items if "wanxiang.auto_phrase" not in l]
if len(keep) == len(items):
    sys.exit("engine/filters has no wanxiang.auto_phrase; nothing to turn off (or Wanxiang renamed it)")
if not keep:
    sys.exit("the list would be empty after removing auto_phrase; not written")

if not any(l.rstrip() == "patch:" for l in lines):
    lines = [l for l in lines if l.strip()] + ["patch:"] if not text.strip() else lines + ["", "patch:"]
while lines and lines[-1] == "":
    lines.pop()
block = [BEGIN, "  engine/filters:"] + keep + [END]
open(custom_path, "w", encoding="utf-8").write("\n".join(lines + [""] + block) + "\n")
print("wrote %s: engine/filters has %d entries (wanxiang.auto_phrase removed)" % (custom_path, len(keep)))
print("restart the Wanxiang container so it redeploys the scheme.")
PY
