#!/usr/bin/env bash
# Checks that frontends/tsf/Cargo.lock matches the manifest, running the same command as CI (workflows/frontends.yml).
# When a shared crate adds a dependency without updating the lock file, this fails within seconds, instead of only failing after CI downloads the MSVC CRT.
# A stale lock is regenerated here (cargo metadata, offline first) and checked again; the script fails only when it is still stale after that.
# Git hooks do not load the login shell, so ~/.cargo/bin is put on PATH when cargo is installed there.
#   scripts/check-lock.sh
set -euo pipefail
cd "$(dirname "$0")/.."

cargo_home="${CARGO_HOME:-$HOME/.cargo}"
if ! command -v cargo >/dev/null 2>&1 && [ -x "$cargo_home/bin/cargo" ]; then
  export PATH="$cargo_home/bin:$PATH"
fi
command -v cargo >/dev/null 2>&1 || { echo "check-lock: cargo not found (checked PATH and $cargo_home/bin)" >&2; exit 1; }

locked() { cargo metadata --locked --format-version 1 >/dev/null 2>&1; }

if locked; then
  echo "check-lock: frontends/tsf/Cargo.lock matches the manifest"
  exit 0
fi

echo "check-lock: frontends/tsf/Cargo.lock looks stale; regenerating it and checking again" >&2
cargo metadata --offline --format-version 1 >/dev/null 2>&1 || cargo metadata --format-version 1 >/dev/null
if locked; then
  echo "check-lock: Cargo.lock regenerated and matches the manifest; commit frontends/tsf/Cargo.lock so CI sees it" >&2
  exit 0
fi

echo "check-lock: frontends/tsf/Cargo.lock is still stale after regenerating; run cargo metadata in frontends/tsf and read the error" >&2
exit 1
