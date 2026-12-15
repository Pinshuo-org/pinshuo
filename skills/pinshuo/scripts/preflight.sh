#!/usr/bin/env bash
# Read-only preflight for the pinshuo skill: is the CLI installed, which directories would it use.
# Changes nothing. Usage: preflight.sh
set -u

bin=""
if command -v pinshuo >/dev/null 2>&1; then
  bin="$(command -v pinshuo)"
  echo "cli: $bin"
else
  # Fall back to a build in the repository this skill lives in (skills/pinshuo/scripts -> repo root).
  root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
  for candidate in "$root/target/release/pinshuo" "$root/target/debug/pinshuo"; do
    if [ -x "$candidate" ]; then
      bin="$candidate"
      echo "cli: $bin (not on PATH)"
      break
    fi
  done
fi

if [ -z "$bin" ]; then
  echo "cli: missing. From the pinshuo repository run: cargo build --release -p pinshuo-cli" >&2
  exit 1
fi

"$bin" paths
