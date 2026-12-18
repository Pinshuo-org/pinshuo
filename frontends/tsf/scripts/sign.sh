#!/usr/bin/env bash
# Signing hook: Authenticode-signs one file. build-installer.sh and the NSIS !finalize both call it.
#   scripts/sign.sh <file>
# The signing command comes from the environment variable PINSHUO_SIGN_CMD and runs in bash; the path of the file to sign is in $PINSHUO_SIGN_FILE; the command must sign in place.
# Example (the certificate and password are not in the repo; keep them in CI secrets or the local environment):
#   PINSHUO_SIGN_CMD='osslsigncode sign -pkcs12 "$CERT" -pass "$CERT_PASS" -h sha256 -t http://timestamp.digicert.com -in "$PINSHUO_SIGN_FILE" -out "$PINSHUO_SIGN_FILE.signed" && mv "$PINSHUO_SIGN_FILE.signed" "$PINSHUO_SIGN_FILE"'
#   PINSHUO_SIGN_CMD='jsign --storetype TRUSTEDSIGNING ... "$PINSHUO_SIGN_FILE"'      # Azure Trusted Signing
# If PINSHUO_SIGN_CMD is not set, it only prints a notice and skips (local build, no certificate); with PINSHUO_REQUIRE_SIGN=1 it fails instead (for release builds, so an unsigned package is not shipped).
set -euo pipefail
file=${1:?usage: sign.sh <file>}
if [ -z "${PINSHUO_SIGN_CMD:-}" ]; then
  if [ "${PINSHUO_REQUIRE_SIGN:-0}" = 1 ]; then
    echo "sign: PINSHUO_SIGN_CMD is not set but PINSHUO_REQUIRE_SIGN=1: refusing to leave $file unsigned" >&2
    exit 1
  fi
  echo "sign: PINSHUO_SIGN_CMD not set, $file stays unsigned" >&2
  exit 0
fi
PINSHUO_SIGN_FILE="$file" bash -c "$PINSHUO_SIGN_CMD"
echo "sign: signed $file" >&2
