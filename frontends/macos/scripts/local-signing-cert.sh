#!/usr/bin/env bash
# Creates a self-signed code-signing certificate for builds installed on this Mac, so macOS keeps the microphone permission across reinstalls
# (an ad hoc signature changes with every build). Run it once. It adds one keychain of its own to the user's search list; the login keychain's
# items are not touched. Then build with: PINSHUO_MACOS_LOCAL_SIGN_IDENTITY="Pinshuo Local Signing" frontends/macos/scripts/bundle.sh --ui
# Undo: security delete-keychain ~/Library/Keychains/pinshuo-signing.keychain-db && rm -r ~/.config/pinshuo-signing
set -euo pipefail

name="Pinshuo Local Signing"
dir="$HOME/.config/pinshuo-signing"
keychain="$HOME/Library/Keychains/pinshuo-signing.keychain-db"
if [ -e "$dir" ] || [ -e "$keychain" ]; then
  echo "local-signing-cert.sh: $dir or $keychain already exists; nothing changed" >&2
  exit 1
fi

umask 077
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$dir"
/usr/bin/openssl rand -hex 24 >"$dir/keychain-password"
password="$(cat "$dir/keychain-password")"

cat >"$work/cert.cnf" <<CNF
[req]
distinguished_name=dn
x509_extensions=v3
prompt=no
[dn]
CN=$name
[v3]
basicConstraints=critical,CA:false
keyUsage=critical,digitalSignature
extendedKeyUsage=critical,codeSigning
CNF
/usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$work/cert.cnf" -keyout "$work/key.pem" -out "$work/cert.pem" 2>/dev/null
/usr/bin/openssl pkcs12 -export -inkey "$work/key.pem" -in "$work/cert.pem" -out "$work/identity.p12" -passout "pass:$password"

security create-keychain -p "$password" "$keychain"
security set-keychain-settings "$keychain" # no auto-lock while logged in
security unlock-keychain -p "$password" "$keychain"
security import "$work/identity.p12" -k "$keychain" -P "$password" -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null

# `list-keychains -s` replaces the list, so the existing entries go back in.
existing=()
while IFS= read -r line; do
  line="${line#*\"}"
  existing+=("${line%\"*}")
done < <(security list-keychains -d user)
security list-keychains -d user -s "${existing[@]}" "$keychain"

security find-identity -p codesigning "$keychain"
echo "done: certificate \"$name\" is in $keychain"
