#!/usr/bin/env bash
#
# Checks for deploy/windows/pinshuo-install.ps1 that need neither Windows, a container runtime nor the network.
# Usage: bash deploy/tests/install-ps1-dry-run.sh        (needs pwsh, PowerShell 7, on PATH; prints "skipped" and exits 0 without it)
#
# It runs the script under PowerShell 7 on Linux with a fake `docker` first on PATH and the Windows folders pointed at a temp directory, and checks:
#   - the script parses;
#   - the pinned Wanxiang version and both SHA-256 values equal the ones in deploy/pinshuo-install.sh;
#   - up -DryRun prints the container arguments (user, label, loopback-only port, volumes, images) and runs nothing that changes the system;
#   - no runtime: the script stops with the next action and nothing was changed;
#   - a same-named container without our label is refused;
#   - up writes the Gateway config and the address file without a byte order mark;
#   - stamp-version.sh writes the release version into $DefaultVersion and nothing else;
#   - data: extracted when the checksums match, refused when they do not, and someone else's data is never overwritten.
#
# This does NOT test Windows behaviour (Docker Desktop, paths with drive letters, PowerShell 5.1) or a real runtime.

# `A && ok || bad` is used throughout: ok never fails, so it is safe here.
# shellcheck disable=SC2015,SC2016
set -euo pipefail

command -v pwsh >/dev/null 2>&1 || { echo "skipped: pwsh (PowerShell 7) is not installed"; exit 0; }

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
PS1_SCRIPT="$HERE/../windows/pinshuo-install.ps1"
SH_SCRIPT="$HERE/../pinshuo-install.sh"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
STUBS="$WORK/stubs"
EMPTY="$WORK/empty"
mkdir -p "$STUBS" "$EMPTY"
LOG="$WORK/calls.log"
PWSH=$(command -v pwsh)
ln -s "$PWSH" "$EMPTY/pwsh"

cat >"$STUBS/docker" <<'EOF'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_LOG"
case "$1" in
  info) exit 0 ;;
  image) case "$*" in *sensevoice*) [ -n "${FAKE_VOICE:-}" ] || exit 1 ;; esac; exit 0 ;;
  container) [ -n "${FAKE_CONTAINER:-}" ] && exit 0 || exit 1 ;;
  inspect)
    case "$*" in
      *State.Running*) [ -n "${FAKE_CONTAINER:-}" ] && echo true || echo false ;;
      *Labels*) [ "${FAKE_CONTAINER:-}" = ours ] && echo '{"io.pinshuo.installer":"1"}' || echo '{}' ;;
      *) echo "" ;;
    esac ;;
  *) exit 0 ;;
esac
EOF
chmod +x "$STUBS/docker"

PASS=0
FAIL=0
ok() { PASS=$((PASS + 1)); echo "  ok    $1"; }
bad() { FAIL=$((FAIL + 1)); echo "  FAIL  $1"; }
expect_contains() { # expect_contains <label> <text> <needle>
  if printf '%s' "$2" | grep -qF -- "$3"; then ok "$1"; else bad "$1 (missing: $3)"; fi
}
expect_not_contains() {
  if printf '%s' "$2" | grep -qF -- "$3"; then bad "$1 (found: $3)"; else ok "$1"; fi
}

run() { # run <PATH> <args...>; sets OUT and RC
  local path="$1"
  shift
  : >"$LOG"
  set +e
  OUT=$(PATH="$path" FAKE_LOG="$LOG" PINSHUO_LOCALAPPDATA="$WORK/local" PINSHUO_APPDATA="$WORK/roaming" \
    pwsh -NoProfile -NonInteractive -File "$PS1_SCRIPT" "$@" 2>&1)
  RC=$?
  set -e
}
PATH_FAKE="$STUBS:$(dirname "$PWSH"):/usr/bin:/bin"

echo "== parse"
if PS1_PATH="$PS1_SCRIPT" pwsh -NoProfile -Command '$e=$null;$t=$null;[void][System.Management.Automation.Language.Parser]::ParseFile($env:PS1_PATH,[ref]$t,[ref]$e); if($e){$e|ForEach-Object{$_.ToString()};exit 1}'; then ok "script parses"; else bad "script does not parse"; fi

echo "== pinned data equals deploy/pinshuo-install.sh"
a=$(sed -n 's/^WANXIANG_VERSION="\(.*\)"/\1/p' "$SH_SCRIPT")
b=$(sed -n "s/^\$WanxiangVersion = '\(.*\)'/\1/p" "$PS1_SCRIPT")
[ -n "$a" ] && [ "$a" = "$b" ] && ok "Wanxiang version ($a)" || bad "Wanxiang version differs (sh '$a', ps1 '$b')"
a=$(sed -n 's/^WANXIANG_ZIP_SHA256=.*:-\([0-9a-f]\{64\}\)}".*/\1/p' "$SH_SCRIPT")
b=$(grep -o "else { '[0-9a-f]\{64\}' }" "$PS1_SCRIPT" | sed -n 1p | grep -o '[0-9a-f]\{64\}')
[ -n "$a" ] && [ "$a" = "$b" ] && ok "schema package SHA-256" || bad "schema package SHA-256 differs (sh '$a', ps1 '$b')"
a=$(sed -n 's/^WANXIANG_GRAM_SHA256=.*:-\([0-9a-f]\{64\}\)}".*/\1/p' "$SH_SCRIPT")
b=$(grep -o "else { '[0-9a-f]\{64\}' }" "$PS1_SCRIPT" | sed -n 2p | grep -o '[0-9a-f]\{64\}')
[ -n "$a" ] && [ "$a" = "$b" ] && ok "grammar model SHA-256" || bad "grammar model SHA-256 differs (sh '$a', ps1 '$b')"
MAC_SCRIPT="$HERE/../macos/pinshuo-install.sh"
a=$(sed -n 's/^SENSEVOICE_NAME=//p' "$MAC_SCRIPT")
b=$(sed -n "s/^\$SenseVoiceName = '\(.*\)'/\1/p" "$PS1_SCRIPT")
[ -n "$a" ] && [ "$a" = "$b" ] && ok "SenseVoice model name" || bad "SenseVoice model name differs (mac '$a', ps1 '$b')"
a=$(sed -n 's/^SENSEVOICE_SHA256=.*:-\([0-9a-f]\{64\}\)}".*/\1/p' "$MAC_SCRIPT")
[ -n "$a" ] && grep -qF "'$a'" "$PS1_SCRIPT" && ok "SenseVoice model SHA-256" || bad "SenseVoice model SHA-256 differs"
grep -q "^\$DefaultVersion = 'latest' # release-stamp" "$PS1_SCRIPT" && ok "DEFAULT version line carries the release-stamp marker" || bad "DefaultVersion line lost its release-stamp marker"

echo "== up -DryRun"
run "$PATH_FAKE" up -DryRun -NoData
[ "$RC" = 0 ] && ok "exit 0" || bad "exit $RC: $OUT"
expect_contains "Gateway port is published on the host loopback only" "$OUT" "-p 127.0.0.1:50151:50151"
expect_contains "containers run as root in the VM" "$OUT" "--user 0:0"
expect_contains "label" "$OUT" "--label io.pinshuo.installer=1"
expect_contains "log rotation Docker Desktop accepts" "$OUT" "max-file=2"
expect_contains "socket volume" "$OUT" "-v pinshuo-run:/run/pinshuo"
expect_contains "backend image" "$OUT" "ghcr.io/pinshuo-org/pinshuo-backend-wanxiang:latest"
expect_contains "the same Gateway image as on Linux" "$OUT" "ghcr.io/pinshuo-org/pinshuo-gateway:latest"
expect_not_contains "no separate Windows image" "$OUT" "gateway-win"
expect_contains "backend listens on the shared socket" "$OUT" "--listen unix:/run/pinshuo/wanxiang.sock"
expect_not_contains "nothing was run that changes the system" "$(cat "$LOG")" "run "
expect_not_contains "no volume created" "$(cat "$LOG")" "volume create"
[ ! -e "$WORK/roaming/pinshuo/gateway-addr" ] && ok "no address file in dry run" || bad "address file written in dry run"

run "$PATH_FAKE" up -DryRun -NoData -Local -Version 1.2.3
expect_contains "-Local uses local images" "$OUT" "pinshuo-gateway:local"
run "$PATH_FAKE" up -DryRun -NoData -Version 1.2.3
expect_contains "-Version sets the image tag" "$OUT" "pinshuo-gateway:1.2.3"

echo "== no runtime"
run "$EMPTY" up
[ "$RC" != 0 ] && ok "exits with an error" || bad "exit 0 without a runtime"
expect_contains "says what to install" "$OUT" "Install Docker Desktop"
expect_contains "says nothing was changed" "$OUT" "Nothing was changed"

echo "== foreign container"
export FAKE_CONTAINER=foreign
run "$PATH_FAKE" up -NoData -NoWait
unset FAKE_CONTAINER
[ "$RC" != 0 ] && ok "refused" || bad "touched a container that is not ours"
expect_contains "explains the label" "$OUT" "io.pinshuo.installer"
expect_not_contains "did not remove it" "$(cat "$LOG")" "rm -f pinshuo"

echo "== our own containers are replaced, not refused"
mkdir -p "$WORK/local/pinshuo/wanxiang"
: >"$WORK/local/pinshuo/wanxiang/wanxiang.schema.yaml"
export FAKE_CONTAINER=ours
run "$PATH_FAKE" down
unset FAKE_CONTAINER
[ "$RC" = 0 ] && ok "accepted" || bad "refused our own container: $OUT"
expect_contains "old container removed" "$(cat "$LOG")" "rm -f pinshuo-gateway"

echo "== up (fake runtime)"
mkdir -p "$WORK/local/pinshuo/wanxiang"
: >"$WORK/local/pinshuo/wanxiang/wanxiang.schema.yaml"
run "$PATH_FAKE" up -NoWait
[ "$RC" = 0 ] && ok "exit 0" || bad "exit $RC: $OUT"
expect_contains "backend started" "$(cat "$LOG")" "--name pinshuo-wanxiang"
expect_contains "Gateway started" "$(cat "$LOG")" "--name pinshuo-gateway"
[ -f "$WORK/local/pinshuo/install/gateway.toml" ] && ok "Gateway config written" || bad "Gateway config missing"
expect_contains "Gateway config listens inside the container" "$(cat "$WORK/local/pinshuo/install/gateway.toml" 2>/dev/null)" 'listen = "tcp:0.0.0.0:50151"'
expect_contains "Gateway config has the opt-in" "$(cat "$WORK/local/pinshuo/install/gateway.toml" 2>/dev/null)" 'listen_any_interface = true'
addr="$WORK/roaming/pinshuo/gateway-addr"
if [ -f "$addr" ] && [ "$(cat "$addr")" = "127.0.0.1:50151" ] && [ "$(head -c 3 "$addr" | od -An -tx1 | tr -d ' ')" != efbbbf ]; then ok "address file: first line 127.0.0.1:50151, no BOM"; else bad "address file wrong"; fi
if grep -q $'\r' "$WORK/local/pinshuo/install/gateway.toml"; then bad "Gateway config has CR line ends"; else ok "Gateway config has LF line ends"; fi

echo "== data"
mk_zip() { # mk_zip <path>: a package with wanxiang.schema.yaml and a jpg that must be dropped
  local d="$WORK/pkg"
  rm -rf "$d"
  mkdir -p "$d/custom"
  echo "schema: {}" >"$d/wanxiang.schema.yaml"
  echo jpg >"$d/custom/a.jpg"
  (cd "$d" && python3 - "$1" <<'PY'
import sys, zipfile, os
with zipfile.ZipFile(sys.argv[1], "w") as z:
    for root, _, files in os.walk("."):
        for f in files:
            p = os.path.join(root, f)
            z.write(p, os.path.relpath(p, "."))
PY
  )
}
mk_zip "$WORK/pkg.zip"
echo "gram" >"$WORK/pkg.gram"
zsum=$(sha256sum "$WORK/pkg.zip" | cut -d' ' -f1)
gsum=$(sha256sum "$WORK/pkg.gram" | cut -d' ' -f1)
rm -rf "$WORK/local"
export PINSHUO_WANXIANG_ZIP_URL="file://$WORK/pkg.zip" PINSHUO_WANXIANG_GRAM_URL="file://$WORK/pkg.gram"

PINSHUO_WANXIANG_ZIP_SHA256=$zsum PINSHUO_WANXIANG_GRAM_SHA256=$gsum run "$PATH_FAKE" data
[ "$RC" = 0 ] && ok "download with matching checksums" || bad "exit $RC: $OUT"
d="$WORK/local/pinshuo/wanxiang"
[ -f "$d/wanxiang.schema.yaml" ] && [ -f "$d/wanxiang-lts-zh-hans.gram" ] && [ -f "$d/.pinshuo-install-data" ] && [ -f "$d/PINSHUO-DATA-NOTICE.txt" ] && ok "schema, grammar model, marker and notice in place" || bad "data files missing"
[ ! -e "$d/custom/a.jpg" ] && ok "images in custom/ dropped" || bad "custom/*.jpg kept"

rm -rf "$WORK/local"
PINSHUO_WANXIANG_ZIP_SHA256=$(printf '0%.0s' {1..64}) PINSHUO_WANXIANG_GRAM_SHA256=$gsum run "$PATH_FAKE" data
[ "$RC" != 0 ] && ok "refused on a schema checksum mismatch" || bad "accepted a bad checksum"
expect_contains "reports the mismatch" "$OUT" "SHA-256 mismatch"
[ ! -e "$WORK/local/pinshuo/wanxiang/wanxiang.schema.yaml" ] && ok "nothing extracted after a mismatch" || bad "data extracted after a mismatch"

mkdir -p "$WORK/local/pinshuo/wanxiang"
echo "mine" >"$WORK/local/pinshuo/wanxiang/wanxiang.schema.yaml"
PINSHUO_WANXIANG_ZIP_SHA256=$zsum PINSHUO_WANXIANG_GRAM_SHA256=$gsum run "$PATH_FAKE" data -RefreshData
[ "$RC" != 0 ] && ok "someone else's data is not overwritten" || bad "overwrote data that was not ours"
[ "$(cat "$WORK/local/pinshuo/wanxiang/wanxiang.schema.yaml")" = mine ] && ok "their file is intact" || bad "their file changed"

echo "== speech"
expect_not_contains "no speech container without the model" "$(PATH="$PATH_FAKE" FAKE_LOG="$LOG" PINSHUO_LOCALAPPDATA="$WORK/none" PINSHUO_APPDATA="$WORK/roaming" pwsh -NoProfile -NonInteractive -File "$PS1_SCRIPT" up -DryRun -NoData 2>&1)" "pinshuo-asr-sensevoice --memory"
pkg="$WORK/voice/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17"
mkdir -p "$pkg"
echo model >"$pkg/model.int8.onnx"
echo tokens >"$pkg/tokens.txt"
(cd "$WORK/voice" && tar -cjf "$WORK/voice.tar.bz2" .)
export PINSHUO_SENSEVOICE_URL="file://$WORK/voice.tar.bz2"
rm -rf "$WORK/local"
PINSHUO_SENSEVOICE_SHA256=$(printf '0%.0s' {1..64}) PINSHUO_WANXIANG_ZIP_SHA256=$zsum PINSHUO_WANXIANG_GRAM_SHA256=$gsum run "$PATH_FAKE" data -Voice
[ "$RC" != 0 ] && [ ! -e "$WORK/local/pinshuo/sense-voice/model.int8.onnx" ] && ok "a bad model checksum is refused" || bad "accepted a bad model checksum"
PINSHUO_SENSEVOICE_SHA256=$(sha256sum "$WORK/voice.tar.bz2" | cut -d' ' -f1) PINSHUO_WANXIANG_ZIP_SHA256=$zsum PINSHUO_WANXIANG_GRAM_SHA256=$gsum run "$PATH_FAKE" data -Voice
[ "$RC" = 0 ] && [ -f "$WORK/local/pinshuo/sense-voice/model.int8.onnx" ] && [ -f "$WORK/local/pinshuo/sense-voice/tokens.txt" ] && ok "model downloaded and extracted" || bad "model missing: $OUT"
export FAKE_VOICE=1
run "$PATH_FAKE" up -NoWait
unset FAKE_VOICE
[ "$RC" = 0 ] && ok "up with speech" || bad "exit $RC: $OUT"
expect_contains "speech container takes uploaded audio" "$(cat "$LOG")" "--engine-id sensevoice --speech-priority 50 --audio-input"
expect_contains "the Gateway sees the settings" "$(cat "$LOG")" ":/settings:ro"
expect_contains "the Gateway config names them" "$(cat "$WORK/local/pinshuo/install/gateway.toml")" 'settings_dir = "/settings"'
run "$PATH_FAKE" up -NoWait
expect_not_contains "no speech container without its image" "$(cat "$LOG")" "--name pinshuo-asr-sensevoice"

# The release stamp: the version lands in $DefaultVersion, the rest of the file is untouched, and a file without the marker is refused.
STAMP="$HERE/../windows/stamp-version.sh"
"$STAMP" --file "$PS1_SCRIPT" --out "$WORK/stamped.ps1" --version 1.2.3-rc1
[ "$(diff "$PS1_SCRIPT" "$WORK/stamped.ps1" | grep -c '^>')" = 1 ] && ok "stamping changes exactly one line" || bad "stamping changed more than one line"
grep -qF "\$DefaultVersion = '1.2.3-rc1' # release-stamp" "$WORK/stamped.ps1" && ok "stamped version is in DefaultVersion" || bad "DefaultVersion not stamped"
printf 'no marker here\n' >"$WORK/plain.ps1"
"$STAMP" --file "$WORK/plain.ps1" --out "$WORK/plain-out.ps1" --version 1.2.3 2>/dev/null && bad "stamped a file without the marker" || ok "a file without the marker is refused"
"$STAMP" --file "$PS1_SCRIPT" --out "$WORK/x.ps1" --version "1.2;rm" 2>/dev/null && bad "accepted an unsafe version" || ok "an unsafe version is refused"

echo
echo "passed $PASS, failed $FAIL"
[ "$FAIL" = 0 ]
