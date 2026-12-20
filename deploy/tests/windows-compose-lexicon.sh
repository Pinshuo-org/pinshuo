#!/usr/bin/env bash
#
# Checks that the Windows Gateway keeps the personal pinyin lexicon in a volume of its own (decisions 0037 and 0061 item 8).
# Usage: bash deploy/tests/windows-compose-lexicon.sh     (needs the docker compose plugin and python3; prints "skipped" and exits 0 without them)
#
# It renders deploy/windows/compose.yaml with `docker compose config --format json` and checks that:
#   - the gateway service mounts the named volume `lexicon` (name pinshuo-lexicon, not external) at /var/lib/pinshuo/lexicon;
#   - deploy/windows/gateway.toml sets lexicon_path to a file inside that mount point;
#   - the gateway's mount targets are exactly the expected set, so the lexicon volume is the only addition
#     (the history volume, which holds selection counts, and the run volume are unchanged).
# DOCKER_HOST points at a socket that does not exist, so the render cannot reach a daemon and no container or volume is touched.
#
# This does NOT test that the data survives a real container recreation on Docker Desktop; that is a manual check (see deploy/README.md).

set -euo pipefail

command -v python3 >/dev/null 2>&1 || { echo "skipped: python3 is not installed"; exit 0; }
docker compose version >/dev/null 2>&1 || { echo "skipped: the docker compose plugin is not installed"; exit 0; }

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
WIN_DIR="$HERE/../windows"
COMPOSE="$WIN_DIR/compose.yaml"
GATEWAY_TOML="$WIN_DIR/gateway.toml"

PASS=0
FAIL=0
ok() { PASS=$((PASS + 1)); echo "  ok    $1"; }
bad() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }

RENDERED=$(DOCKER_HOST=unix:///nonexistent/pinshuo-test.sock docker compose -f "$COMPOSE" config --format json 2>/dev/null) || RENDERED=""
if [ -z "$RENDERED" ]; then
  bad "docker compose config could not render $COMPOSE"
else
  ok "compose renders without a daemon"
  # The python program reads the rendered JSON on stdin and the gateway.toml path as its argument; it prints "ok <label>" or "FAIL <label>" per check.
  CHECKS=$(printf '%s' "$RENDERED" | python3 -c '
import json, re, sys

data = json.load(sys.stdin)
toml = open(sys.argv[1], encoding="utf-8").read()
results = []

def check(label, cond):
    results.append(("ok" if cond else "FAIL") + " " + label)

vols = data.get("volumes", {})
mounts = data["services"]["gateway"].get("volumes", [])
by_target = {m["target"]: m for m in mounts}
lex_decl = vols.get("lexicon") or {}
lex_mount = by_target.get("/var/lib/pinshuo/lexicon") or {}
hist_mount = by_target.get("/var/lib/pinshuo/history") or {}

check("top-level volume lexicon is declared", "lexicon" in vols)
check("volume lexicon is named pinshuo-lexicon", lex_decl.get("name") == "pinshuo-lexicon")
check("volume lexicon is not external (compose creates it on up)", "lexicon" in vols and not lex_decl.get("external", False))
check("gateway mounts volume lexicon at /var/lib/pinshuo/lexicon", lex_mount.get("type") == "volume" and lex_mount.get("source") == "lexicon")

m = re.search(r"^lexicon_path\s*=\s*\"([^\"]+)\"", toml, re.M)
path = m.group(1) if m else ""
check("gateway.toml sets lexicon_path", bool(path))
check("lexicon_path is a lexicon.jsonl inside the lexicon mount point", path.startswith("/var/lib/pinshuo/lexicon/") and path.endswith("/lexicon.jsonl"))

expected = {"/run/pinshuo", "/var/lib/pinshuo/history", "/var/lib/pinshuo/lexicon", "/vocabulary", "/etc/pinshuo/gateway.toml"}
check("gateway mounts exactly the expected targets (lexicon is the only addition)", set(by_target) == expected)
check("history volume is unchanged and is not the lexicon volume", hist_mount.get("source") == "history")

print("\n".join(results))
' "$GATEWAY_TOML" 2>/dev/null) || CHECKS="FAIL python check crashed"
  while IFS= read -r line; do
    case "$line" in
      "ok "*) ok "${line#ok }" ;;
      "FAIL "*) bad "${line#FAIL }" ;;
    esac
  done <<<"$CHECKS"
fi

echo ""
echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
