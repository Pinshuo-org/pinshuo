#!/usr/bin/env bash
# IBus 最小引擎试验:在容器里起一个临时的 ibus-daemon,启动直通引擎,用客户端核对按键分发。
# 用法: frontends/ibus/experiment/run-in-container.sh
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
IMAGE=pinshuo-ibus-experiment

echo "[image] podman build $IMAGE"
timeout 900 podman build -t "$IMAGE" -f "$HERE/Containerfile" "$HERE" </dev/null

timeout 300 podman run --rm --network=none --security-opt label=disable \
    -v "$HERE:/src:ro" -w /work "$IMAGE" bash -c '
set -euo pipefail
cp /src/engine.c /src/client.c .
cp /src/pinshuo-exp.xml /usr/share/ibus/component/
gcc -Wall -Wextra -o engine engine.c $(pkg-config --cflags --libs ibus-1.0)
gcc -Wall -Wextra -o client client.c $(pkg-config --cflags --libs ibus-1.0)
dbus-uuidgen --ensure
export HOME=/work/home XDG_CONFIG_HOME=/work/home/.config XDG_RUNTIME_DIR=/work/run
mkdir -p "$HOME" "$XDG_RUNTIME_DIR"; chmod 700 "$XDG_RUNTIME_DIR"
exec dbus-run-session -- bash -c "
set -euo pipefail
ibus-daemon --replace --panel disable --xim=false --verbose >daemon.log 2>&1 &
# 守护进程真正能回答才算起来(只看地址文件不够):等到它能列出引擎。
for i in \$(seq 1 100); do ibus list-engine 2>/dev/null | grep -q xkb:us::eng && break; sleep 0.1; done
status=0
echo --- engines known to the daemon ---
ibus list-engine 2>&1 | grep -i \"pinshuo\|xkb:us::eng\" || true
./client engine.log || status=\$?
echo --- engine log ---
cat engine.log || true
echo --- daemon log ---
cat daemon.log || true
exit \$status
"
' </dev/null
