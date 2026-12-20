#!/usr/bin/env bash
# Starts or stops one librime backend for the double-pinyin eval, in a throwaway container.
#
#   run-backend.sh start <flypy|full> <data source dir> <work dir>
#   run-backend.sh stop  <flypy|full>
#
# start: copies the data source (only the files prepare_data.py selected) into <work dir>/data, writes a
#        synthetic default.custom.yaml whose schema_list names only the scheme under test (the upstream default.yaml
#        lists other schemes), starts a container named <PINSHUO_EVAL_NAME>-<id> (default pinshuo-wt-doublepy) with
#        --network=none and a fresh user directory, and waits until the backend logs "engine ready" (the line
#        main.rs prints once bring-up succeeds; the scheme check, if any, runs before it). The socket is <work dir>/run/wanxiang.sock.
#        Keep <work dir> short: a unix socket path is limited to 107 bytes.
# stop:  removes that container (and nothing else). Use the same PINSHUO_EVAL_NAME as for start.
#
# Never point <data source dir> at a Rime or Wanxiang directory in use: librime writes build/ and *.userdb there.
set -euo pipefail

image=${PINSHUO_WANXIANG_IMAGE:-localhost/pinshuo-backend-wanxiang:local}
cmd=${1:?usage: run-backend.sh start|stop flypy|full [data dir] [work dir]}
which=${2:?usage: run-backend.sh start|stop flypy|full [data dir] [work dir]}

case "$which" in
  flypy) schema=double_pinyin_flypy; engine_id=wanxiang-flypy ;;
  full)  schema=rime_ice;            engine_id=wanxiang-full ;;
  *) echo "unknown backend $which (flypy or full)" >&2; exit 2 ;;
esac
name=${PINSHUO_EVAL_NAME:-pinshuo-wt-doublepy}-$which

case "$cmd" in
  stop)
    podman rm -f "$name" >/dev/null 2>&1 || true
    echo "removed $name (if it existed)"
    exit 0
    ;;
  start) ;;
  *) echo "unknown command $cmd (start or stop)" >&2; exit 2 ;;
esac

src=${3:?data source dir}
work=${4:?work dir}
[ -d "$src" ] || { echo "data source is not a directory: $src" >&2; exit 2; }
[ ! -e "$work/data" ] || { echo "$work/data exists; remove it first (a fresh copy is needed)" >&2; exit 2; }

if [ "${#work}" -gt 60 ]; then
  echo "work dir is long ($(printf '%s' "$work" | wc -c) bytes); the socket path must stay under 107 bytes" >&2
fi

mkdir -p "$work/run"
cp -r "$src" "$work/data"
rm -f "$work/data/user.yaml" "$work/data/installation.yaml"
printf 'patch:\n  schema_list:\n    - schema: %s\n' "$schema" > "$work/data/default.custom.yaml"

podman rm -f "$name" >/dev/null 2>&1 || true
podman run -d --name "$name" --network=none \
  --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
  --memory=1536m --memory-swap=1536m \
  -e PINSHUO_WANXIANG_AUTO_PHRASE=false \
  -v "$work/run:/run/pinshuo" \
  -v "$work/data:/var/lib/pinshuo/wanxiang" \
  "$image" \
  --listen unix:/run/pinshuo/wanxiang.sock \
  --engine-id "$engine_id" --schema "$schema" \
  --user-data-dir /var/lib/pinshuo/wanxiang --auto-phrase false >/dev/null

for _ in $(seq 1 60); do
  if podman logs "$name" 2>&1 | grep -q "engine ready"; then
    echo "ready: $name ($schema) socket $work/run/wanxiang.sock"
    exit 0
  fi
  if [ "$(podman inspect -f '{{.State.Running}}' "$name" 2>/dev/null)" != "true" ]; then
    echo "$name exited before ready; logs:" >&2
    podman logs "$name" 2>&1 | tail -20 >&2
    exit 1
  fi
  sleep 2
done
echo "$name not ready after 120 s; logs:" >&2
podman logs "$name" 2>&1 | tail -20 >&2
exit 1
