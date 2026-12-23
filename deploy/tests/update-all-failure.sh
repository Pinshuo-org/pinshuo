#!/usr/bin/env bash
#
# update-all.sh must stop before it touches anything that is running when an image build fails, and exit non-zero.
# Regression test: `set -e` is ignored inside a function called in an `||` context, so a failed build in the middle of
# step_images used to be lost and only the last build decided the result (the Doubao image was not rebuilt while the
# script reported success and restarted the stack).
#
# Uses a copy of the script with stub `deploy/pinshuo.sh`, `podman`, `cargo` and `systemctl`; builds and starts nothing.
# Usage: bash deploy/tests/update-all-failure.sh
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/adapters/deploy" "$work/tree/deploy" "$work/bin" "$work/run"
cp "$here/../update-all.sh" "$work/tree/deploy/update-all.sh"

# The stub fails the build of "all" and succeeds for every other command, like a failed Doubao build followed by good ones.
cat > "$work/tree/deploy/pinshuo.sh" <<'STUB'
#!/usr/bin/env bash
echo "pinshuo.sh $*" >> "$STUB_LOG"
[ "${1:-}" = build ] && [ "${2:-all}" = all ] && [ "${STUB_FAIL:-0}" = 1 ] && exit 1
exit 0
STUB
# The later steps only need to exist and succeed.
mkdir -p "$work/tree/target/release" "$work/tree/frontends/fcitx5/scripts"
printf '#!/usr/bin/env bash\nexit 0\n' > "$work/tree/target/release/pinshuo"
printf '#!/usr/bin/env bash\nexit 0\n' > "$work/tree/frontends/fcitx5/scripts/pinshuo-fcitx5.sh"
chmod +x "$work/tree/target/release/pinshuo"
export PINSHUO_BIN_DIR="$work/home/bin"
# Stub of the adapters' deploy/commercial.sh: logs the call; `build` fails when STUB_FAIL_COMMERCIAL=1.
cat > "$work/adapters/deploy/commercial.sh" <<'STUB'
#!/usr/bin/env bash
echo "commercial.sh $*" >> "$STUB_LOG"
[ "${1:-}" = build ] && [ "${STUB_FAIL_COMMERCIAL:-0}" = 1 ] && exit 1
exit 0
STUB
# podman stub: before the build two images carry a pinshuo tag; afterwards "old" has lost its tag (replaced) and "kept" still has one.
cat > "$work/bin/podman" <<'STUB'
#!/usr/bin/env bash
echo "podman $*" >> "$STUB_LOG"
case "$1 ${2:-}" in
  "images "*) printf 'sha256:old\nsha256:kept\n' ;;
  "image inspect") case "$*" in *sha256:old*) echo 0 ;; *) echo 1 ;; esac ;;
esac
exit 0
STUB
chmod +x "$work/bin/podman"
for tool in cargo systemctl; do
  printf '#!/usr/bin/env bash\necho "%s $*" >> "$STUB_LOG"\nexit 0\n' "$tool" > "$work/bin/$tool"
  chmod +x "$work/bin/$tool"
done

run() {
  : > "$work/log"
  set +e
  STUB_FAIL=$1 STUB_LOG="$work/log" XDG_RUNTIME_DIR="$work/run" XDG_STATE_HOME="$work/state" HOME="$work/home" \
    PATH="$work/bin:$PATH" PINSHUO_ADAPTERS_DIR="$work/adapters" \
    bash "$work/tree/deploy/update-all.sh" --no-pull --no-sound > "$work/out" 2>&1
  code=$?
  set -e
}

fail() { printf 'FAIL: %s\n' "$*" >&2; cat "$work/out" >&2; exit 1; }

run 1
[ "$code" -ne 0 ] || fail "a failed image build must make update-all exit non-zero (exit code was $code)"
grep -q "build records\|build collector" "$work/log" && fail "after the failed build nothing else may be built"
grep -q "systemctl --user restart" "$work/log" && fail "the stack must not be restarted after a failed build"
grep -q "pinshuo.sh down" "$work/log" && fail "the containers must not be stopped after a failed build"
grep -q "podman rmi" "$work/log" && fail "no image may be removed after a failed build"

# A failed commercial image build also stops before anything is restarted.
STUB_FAIL_COMMERCIAL=1 run 0
[ "$code" -ne 0 ] || fail "a failed commercial image build must make update-all exit non-zero"
grep -q "systemctl --user restart" "$work/log" && fail "nothing may be restarted after a failed commercial build"
grep -q "commercial.sh up" "$work/log" && fail "the commercial containers must not be recreated after a failed build"

run 0
[ "$code" -eq 0 ] || fail "with working builds update-all must succeed (exit code was $code)"
grep -q "systemctl --user restart" "$work/log" || fail "the stack must be restarted when everything built"
grep -q "commercial.sh build" "$work/log" && grep -q "commercial.sh up" "$work/log" || fail "the commercial backends must be built and recreated"

grep -q "podman rmi sha256:old" "$work/log" || fail "the image that lost its tag must be removed after a good update"
grep -q "podman rmi sha256:kept" "$work/log" && fail "an image that still has a tag must not be removed"

PINSHUO_UPDATE_PRUNE=off run 0
[ "$code" -eq 0 ] || fail "PINSHUO_UPDATE_PRUNE=off must not fail the update"
grep -q "podman rmi" "$work/log" && fail "PINSHUO_UPDATE_PRUNE=off must keep the replaced images"

echo "update-all failure handling: ok"
