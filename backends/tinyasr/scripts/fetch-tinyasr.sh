#!/usr/bin/env bash
# Checks out tinyasr to backends/tinyasr-src, pinned at TINYASR_REF, and applies patches/ (ignored, not committed).
# The Containerfile does the same in its build stage. With --models [dir], also unpacks the Chinese model and the
# voice detector for the container to mount (default $XDG_DATA_HOME/pinshuo/tinyasr-models).
# TINYASR_GIT_URL can point to a mirror or a local clone (default GitHub).
set -euo pipefail
url=${TINYASR_GIT_URL:-https://github.com/dkaraush/tinyasr.git}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
ref=$(tr -d '[:space:]' < "$here/TINYASR_REF")
dest="$here/../tinyasr-src"
if [ ! -d "$dest/.git" ]; then
  mkdir -p "$dest"
  git -C "$dest" init -q
  git -C "$dest" remote add origin "$url"
fi
# Skip the network when the commit is already there (e.g. fetched locally, then copied into the build context).
if ! git -C "$dest" cat-file -e "$ref^{commit}" 2>/dev/null; then
  git -C "$dest" remote set-url origin "$url"
  git -C "$dest" fetch --depth 1 origin "$ref"
fi
# Start from the pinned files every time, so that a changed patch applies cleanly.
git -C "$dest" checkout -q -f "$ref"
git -C "$dest" apply "$here"/patches/*.patch
echo "tinyasr $ref (patched) -> $dest" >&2

if [ "${1:-}" = "--models" ]; then
  models=${2:-${XDG_DATA_HOME:-$HOME/.local/share}/pinshuo/tinyasr-models}
  mkdir -p "$models"
  for name in zh.tzf silero_vad.onnx; do
    gzip -dc "$dest/models/$name.gz" > "$models/$name.tmp"
    mv "$models/$name.tmp" "$models/$name"
  done
  echo "tinyasr models -> $models" >&2
fi
