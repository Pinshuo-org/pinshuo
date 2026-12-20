#!/usr/bin/env bash
# Checks that frontends/tsf/Cargo.lock matches the manifest, running the same command as CI (workflows/frontends.yml).
# When a shared crate adds a dependency without updating the lock file, this fails within seconds, instead of only failing after CI downloads the MSVC CRT.
# A stale lock is regenerated here (cargo metadata, offline first) and checked again. It fails when the lock is still stale, or when the regenerated lock is not committed yet (the push sends HEAD).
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
  # The pushed commit is HEAD, so a regenerated lock that is not committed would reach CI still stale.
  if git rev-parse --is-inside-work-tree >/dev/null 2>&1 && ! git diff --quiet HEAD -- Cargo.lock; then
    cat >&2 <<'MSG'
check-lock: Cargo.lock was regenerated and matches the manifest, but the change is not committed, so the push would send a stale lock to CI.
  Commit it, then push again:
    git add frontends/tsf/Cargo.lock
    git commit -m "chore(tsf): refresh Cargo.lock"
    git push origin <branch>
MSG
    exit 1
  fi
  echo "check-lock: Cargo.lock regenerated and matches the manifest" >&2
  exit 0
fi

echo "check-lock: frontends/tsf/Cargo.lock is still stale after regenerating; run cargo metadata in frontends/tsf and read the error" >&2
exit 1
