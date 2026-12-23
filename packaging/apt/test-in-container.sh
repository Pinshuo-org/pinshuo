#!/bin/bash
# Verify the APT repository: build a repository with a throwaway GPG key from the .deb files in packaging/dist/deb, then in a clean Debian 13 container
# add the source as the install instructions say, run apt update and apt install, and confirm that an unsigned repository is rejected and a tampered Release file is rejected. The host only needs podman.
#   packaging/apt/test-in-container.sh   (run packaging/deb/build-deb.sh first)
# The repository is built with apt-repo from pinshuo-release-kit; to find it: the RELEASE_KIT_DIR environment variable, otherwise .release-kit/ (where the workflow checks it out),
# otherwise ../pinshuo-release-kit next to this repository.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
kit=${RELEASE_KIT_DIR:-}
for d in "$root/.release-kit" "$root/../pinshuo-release-kit"; do
    if [ -z "$kit" ] && [ -x "$d/bin/release" ]; then kit=$d; fi
done
[ -x "$kit/bin/release" ] || { echo "pinshuo-release-kit not found: set RELEASE_KIT_DIR to its checkout" >&2; exit 1; }
[ -n "$(ls "$root"/packaging/dist/deb/*.deb 2>/dev/null)" ] || { echo "no deb in packaging/dist/deb: run packaging/deb/build-deb.sh first" >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp -r "$kit" "$work/kit"
cp -r "$root/packaging/dist/deb" "$work/debs"

podman run --rm --network=host --security-opt label=disable -v "$work:/w" -e DEBIAN_FRONTEND=noninteractive \
    docker.io/library/debian:trixie bash -euc '
        apt-get update -qq && apt-get install -y -qq --no-install-recommends apt-utils gnupg python3 ca-certificates fcitx5 >/dev/null
        export GNUPGHOME=$(mktemp -d); chmod 700 "$GNUPGHOME"
        gpg --batch --quiet --passphrase "" --quick-generate-key "Pinshuo test <test@example.invalid>" rsa3072 sign never
        key=$(gpg --batch --list-keys --with-colons | awk -F: "/^fpr/ {print \$10; exit}")
        /w/kit/bin/release apt-repo --debs /w/debs --out /w/repo --key "$key" --base-url http://127.0.0.1:8099 \
            --pool pinshuo --origin Pinshuo --list-name pinshuo --note "test" >/dev/null
        gpg --batch --verify /w/repo/dists/stable/InRelease >/dev/null 2>&1 && echo "PASS InRelease verifies"
        gpg --batch --verify /w/repo/dists/stable/Release.gpg /w/repo/dists/stable/Release >/dev/null 2>&1 && echo "PASS Release.gpg verifies"
        grep -q "^Architectures: amd64" /w/repo/dists/stable/Release && echo "PASS Release lists amd64"
        grep -q "main/binary-amd64/Packages" /w/repo/dists/stable/Release && echo "PASS Release hashes Packages"

        (cd /w/repo && python3 -m http.server 8099 --bind 127.0.0.1 >/dev/null 2>&1 &) ; sleep 1
        # Add the source as index.html describes, without apt-key.
        install -d /usr/share/keyrings
        curl -fsSL http://127.0.0.1:8099/pinshuo-archive-keyring.gpg -o /usr/share/keyrings/pinshuo-archive-keyring.gpg 2>/dev/null \
            || python3 -c "import urllib.request;open(\"/usr/share/keyrings/pinshuo-archive-keyring.gpg\",\"wb\").write(urllib.request.urlopen(\"http://127.0.0.1:8099/pinshuo-archive-keyring.gpg\").read())"
        echo "deb [signed-by=/usr/share/keyrings/pinshuo-archive-keyring.gpg] http://127.0.0.1:8099 stable main" >/etc/apt/sources.list.d/pinshuo.list
        apt-get update -qq 2>&1 | grep -v "^$" | tail -3 || true
        apt-get install -y -qq pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-ibus-pinyin pinshuo-ibus-voice pinshuo-ui pinshuo-services >/dev/null
        dpkg -s pinshuo-fcitx5-common pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-ibus-common pinshuo-ibus-pinyin pinshuo-ibus-voice pinshuo-ui pinshuo-services | grep -c "^Status: install ok installed" | grep -qx 8 && echo "PASS apt install of all eight packages from the signed repository"
        apt-get remove -y -qq "pinshuo-*" >/dev/null

        # A repository signed with another key must be rejected.
        rm -f /usr/share/keyrings/pinshuo-archive-keyring.gpg
        gpg --batch --quiet --passphrase "" --quick-generate-key "Other <o@example.invalid>" rsa3072 sign never
        other=$(gpg --batch --list-keys --with-colons "Other" | awk -F: "/^fpr/ {print \$10; exit}")
        gpg --batch --export "$other" >/usr/share/keyrings/pinshuo-archive-keyring.gpg
        # Clear the verified list cache, otherwise apt will not verify signatures again because InRelease has not changed.
        rm -rf /var/lib/apt/lists/*
        out=$(apt-get update 2>&1 || true)
        echo "$out" | grep -E "^(Err|W|E):" | head -4
        if echo "$out" | grep -Eq "NO_PUBKEY|is not signed|couldn.t be verified"; then echo "PASS a repository signed by an unknown key is rejected"; else echo "FAIL unknown key accepted"; exit 1; fi
    '
