#!/usr/bin/env bash
# Measures per-key latency (multi-round, variants interleaved) and collects candidate quality for variant containers that are already running. Run run.sh up first.
#
#   measure.sh latency <output dir> <rounds> <inputs> <variant ...>   each round runs every variant in order (interleaved to cancel machine load drift)
#   measure.sh collect <output file> <inputs> <variant ...>          collects the preedit and top 30 candidates for each input, for quality comparison
#
# Per-key latency uses the gateway's evaluation program pinyin_eval latency (connects directly to the backend socket and sends one PinyinKey per letter of each input);
# the corpus is the fusion-eval corpus from Pinshuo.Docs (scenes interleaved; the first n entries are balanced across scenes).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../../.." && pwd)
EVAL=${PLT_EVAL:-$repo/target/release/examples/pinyin_eval}
CORPUS=${PLT_CORPUS:-$repo/../Pinshuo.Docs/experiments/fusion-eval/corpus/corpus.jsonl}
RUN=${PLT_WORK:-$HOME/.cache/pinshuo-lua-ablation}/run
mode=$1; shift
case $mode in
  latency)
    out=$1 rounds=$2 limit=$3; shift 3
    mkdir -p "$out"
    for r in $(seq 1 "$rounds"); do
      for v in "$@"; do
        lim=$limit
        [ "$v" = auto ] && lim=$((limit / 8 > 4 ? limit / 8 : 4))   # auto takes 300+ ms per key, so fewer are measured
        "$EVAL" latency --corpus "$CORPUS" --out "$out/lat-$v-r$r.jsonl" --run-dir "$RUN" --backends "$v" --limit "$lim" 2>/dev/null
        echo "round $r $v done load=$(cut -d' ' -f1 /proc/loadavg)"
      done
    done
    ;;
  collect)
    out=$1 limit=$2; shift 2
    rm -f "$out"
    for v in "$@"; do
      lim=$limit
      [ "$v" = auto ] && lim=$((limit / 8 > 4 ? limit / 8 : 4))
      "$EVAL" collect --corpus "$CORPUS" --out "$out" --run-dir "$RUN" --backends "$v" --limit "$lim" 2>/dev/null
      echo "collected $v done"
    done
    ;;
  *) sed -n 2,9p "$0"; exit 2 ;;
esac
