#!/usr/bin/env bash
# Checks that frontends/tsf/Cargo.lock matches the manifest, running the same command as CI (workflows/frontends.yml).
# When a shared crate adds a dependency without updating the lock file, this fails within seconds, instead of only failing after CI downloads the MSVC CRT.
#   scripts/check-lock.sh
# On failure: run cargo metadata --offline (or cargo update -p <pkg>) in frontends/tsf, then commit Cargo.lock.
set -euo pipefail
cd "$(dirname "$0")/.."
command -v cargo >/dev/null 2>&1 || { echo "check-lock: cargo not found" >&2; exit 1; }
if cargo metadata --locked --format-version 1 >/dev/null; then
  echo "check-lock: frontends/tsf/Cargo.lock matches the manifest"
else
  echo "check-lock: frontends/tsf/Cargo.lock is stale; run cargo metadata --offline in frontends/tsf, then commit Cargo.lock" >&2
  exit 1
fi
