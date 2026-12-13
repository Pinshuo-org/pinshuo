#!/usr/bin/env bash
# 对已起好的变体容器做逐键延迟(多轮、变体交错)和候选质量采集。先 run.sh up。
#
#   measure.sh latency <输出目录> <轮数> <输入数> <变体 ...>   每轮按变体顺序各测一遍(交错抵消机器负载漂移)
#   measure.sh collect <输出文件> <输入数> <变体 ...>          采每个输入的预编辑和前 30 个候选,比质量
#
# 逐键延迟用 gateway 的评测程序 pinyin_eval latency(直连后端套接字,每个输入逐字母发 PinyinKey);
# 语料是 Pinshuo.Docs 的 fusion-eval 语料(各场景交错排列,前 n 条在各场景里是均衡的)。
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
        [ "$v" = auto ] && lim=$((limit / 8 > 4 ? limit / 8 : 4))   # auto 每键 300+ 毫秒,少测几条
        "$EVAL" latency --corpus "$CORPUS" --out "$out/lat-$v-r$r.jsonl" --run-dir "$RUN" --backends "$v" --limit "$lim" 2>/dev/null
        echo "轮 $r $v 完成 load=$(cut -d' ' -f1 /proc/loadavg)"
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
      echo "采集 $v 完成"
    done
    ;;
  *) sed -n 2,9p "$0"; exit 2 ;;
esac
