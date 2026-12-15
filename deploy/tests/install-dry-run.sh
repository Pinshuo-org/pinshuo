#!/usr/bin/env bash
#
# deploy/pinshuo-install.sh 的静态检查:不需要 podman、docker、网络和 sudo。
# 用法: bash deploy/tests/install-dry-run.sh
#
# 把假的 podman、docker、sudo、curl、uname 放到 PATH 最前面,HOME 和 XDG 目录指到临时目录,检查:
#   - install --dry-run 在 Fedora、Debian、Arch、不认识的发行版上打印的命令(包名、COPR 和 APT 源、容器参数),并且什么都没有执行;
#   - docker 运行时的参数和 podman 不同(没有 --userns、没有健康检查);
#   - 万象数据:校验和对得上就解压,对不上就拒绝,别人的数据不覆盖;
#   - 和 deploy/pinshuo.sh 起的同名容器共存时拒绝动它;
#   - DEFAULT_VERSION 那一行的格式是 release stamp-version 认得的。

set -euo pipefail

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
SCRIPT="$HERE/../pinshuo-install.sh"
[ "$(id -u)" != 0 ] || { echo "不要用 root 运行这个测试(脚本拒绝 root)" >&2; exit 2; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
STUBS="$WORK/stubs"
mkdir -p "$STUBS"
LOG="$WORK/calls.log"

# 假的容器运行时:记下每次调用。FAKE_CONTAINER=foreign 表示已经有一个没有本脚本标签的同名容器。
for rt in podman docker; do
  cat >"$STUBS/$rt" <<'EOF'
#!/usr/bin/env bash
echo "$(basename "$0") $*" >>"$FAKE_LOG"
case "$1" in
  --version) if [ "$(basename "$0")" = podman ]; then echo "podman version 5.4.0"; else echo "Docker version 27.0.0"; fi ;;
  info)
    case "$*" in
      *Rootless*) echo true ;;
      *SecurityOptions*) echo "[name=seccomp,profile=builtin name=rootless]" ;;
    esac
    ;;
  image) exit 1 ;;
  container)
    if [ "${FAKE_CONTAINER:-}" = foreign ]; then exit 0; else exit 1; fi ;;
  inspect)
    # 同名容器存在但没有标签 io.pinshuo.installer
    case "$*" in
      *"{{.State.Running}}"*) [ "${FAKE_CONTAINER:-}" = foreign ] && echo true || echo false ;;
      *) echo "" ;;
    esac
    ;;
  *) exit 0 ;;
esac
EOF
  chmod +x "$STUBS/$rt"
done
# shellcheck disable=SC2016
printf '#!/usr/bin/env bash\necho "sudo $*" >>"$FAKE_LOG"\n' >"$STUBS/sudo"
# shellcheck disable=SC2016
printf '#!/usr/bin/env bash\necho "curl $*" >>"$FAKE_LOG"\nexit 0\n' >"$STUBS/curl"
# shellcheck disable=SC2016
printf '#!/usr/bin/env bash\ncase "${1:-}" in -m) echo x86_64 ;; *) echo Linux ;; esac\n' >"$STUBS/uname"
chmod +x "$STUBS/sudo" "$STUBS/curl" "$STUBS/uname"

export FAKE_LOG="$LOG"
export HOME="$WORK/home"
export XDG_CONFIG_HOME="$WORK/home/.config"
export XDG_DATA_HOME="$WORK/home/.local/share"
export XDG_RUNTIME_DIR="$WORK/run"
mkdir -p "$HOME" "$XDG_RUNTIME_DIR"
unset PINSHUO_RUN_DIR PINSHUO_VERSION PINSHUO_REGISTRY PINSHUO_RUNTIME PINSHUO_WANXIANG_DIR PINSHUO_GATEWAY_CONFIG

# 发行版的 os-release
mkos() { printf 'ID=%s\nID_LIKE="%s"\n' "$1" "${2:-}" >"$WORK/os-$1"; }
mkos fedora
mkos debian
mkos ubuntu debian
mkos arch
mkos gentoo

PASS=0
FAIL=0
ok() { PASS=$((PASS + 1)); printf '  通过  %s\n' "$1"; }
bad() { FAIL=$((FAIL + 1)); printf '  失败  %s\n' "$1"; [ -z "${2:-}" ] || printf '%s\n' "$2" | sed 's/^/        /'; }

# run <名称> <命令...>:结果放在 OUT 和 CODE 里。
run() {
  : >"$LOG"
  set +e
  OUT=$(env PATH="$STUBS:$PATH" "$@" 2>&1)
  CODE=$?
  set -e
}
expect_contains() { # expect_contains <名称> <子串>
  if printf '%s\n' "$OUT" | grep -qF -- "$2"; then ok "$1"; else bad "$1(缺少: $2)" "$OUT"; fi
}
expect_not_contains() {
  if printf '%s\n' "$OUT" | grep -qF -- "$2"; then bad "$1(不该出现: $2)" "$OUT"; else ok "$1"; fi
}
check_that() { # check_that <名称> <命令...>
  local name=$1
  shift
  if "$@"; then ok "$name"; else bad "$name"; fi
}
expect_code() { if [ "$CODE" = "$2" ]; then ok "$1"; else bad "$1(退出码 $CODE,期望 $2)" "$OUT"; fi; }

echo "== Fedora:install --dry-run"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" install --dry-run --frontend fcitx5 --with-voice --with-ui
expect_code "退出码 0" 0
expect_contains "启用 COPR" "[dry-run] sudo dnf -y copr enable newbe36524/pinshuo"
expect_contains "装拼音、语音和界面包" "[dry-run] sudo dnf -y install pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-ui"
expect_contains "镜像取自 GHCR" "ghcr.io/pinshuo-org/pinshuo-gateway:latest"
expect_contains "后端镜像" "ghcr.io/pinshuo-org/pinshuo-backend-wanxiang:latest"
expect_contains "容器带标签" "io.pinshuo.installer=1"
expect_contains "podman 用 keep-id" "keep-id:uid=1000"
expect_contains "后端内存上限" "1536m"
expect_contains "健康检查" "--health-cmd"
expect_contains "后端参数" "--engine-id wanxiang"
expect_contains "前端地址写进 environment.d" "PINSHUO_GATEWAY_ADDR=unix:$WORK/run/pinshuo/gateway.sock"
expect_contains "没有万象数据时 dry-run 说明要下载" "[dry-run] curl https://github.com/amzxyz/rime_wanxiang/releases/download/v18.3.0/rime-wanxiang-base.zip"
if grep -qE '^podman (run|pull|rm|stop) ' "$LOG"; then bad "dry-run 没有真的执行 run/pull/rm/stop" "$(cat "$LOG")"; else ok "dry-run 没有真的执行 run/pull/rm/stop"; fi
if grep -q '^sudo ' "$LOG"; then bad "dry-run 没有调用 sudo" "$(cat "$LOG")"; else ok "dry-run 没有调用 sudo"; fi
if [ -e "$HOME/.config" ] || [ -e "$HOME/.local" ]; then bad "dry-run 没有写任何文件" "$(find "$HOME" -type f)"; else ok "dry-run 没有写任何文件"; fi

echo "== Fedora:只装 IBus 拼音"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" frontend --dry-run --frontend ibus
expect_contains "只装 ibus 拼音包" "[dry-run] sudo dnf -y install pinshuo-ibus-pinyin"
expect_not_contains "不装语音包" "pinshuo-ibus-voice"

echo "== Debian / Ubuntu:APT 源"
run env PINSHUO_OS_RELEASE="$WORK/os-debian" bash "$SCRIPT" frontend --dry-run --frontend fcitx5
expect_contains "取签名密钥" "curl -fsSL https://pinshuo-org.github.io/pinshuo/pinshuo-archive-keyring.gpg"
expect_contains "密钥装到专用路径" "/usr/share/keyrings/pinshuo-full-archive-keyring.gpg"
expect_contains "源文件装到专用路径" "/etc/apt/sources.list.d/pinshuo-full.list"
expect_contains "装包" "[dry-run] sudo apt-get install -y pinshuo-fcitx5-pinyin"
run env PINSHUO_OS_RELEASE="$WORK/os-ubuntu" bash "$SCRIPT" frontend --dry-run --frontend ibus --with-ui
expect_contains "Ubuntu 也走 APT" "[dry-run] sudo apt-get install -y pinshuo-ibus-pinyin pinshuo-ui"

echo "== Arch 和不认识的发行版:跳过前端"
run env PINSHUO_OS_RELEASE="$WORK/os-arch" bash "$SCRIPT" frontend --dry-run --frontend fcitx5
expect_contains "Arch 指向 AUR" "yay -S pinshuo-fcitx5"
expect_not_contains "Arch 不调用 sudo" "dry-run] sudo"
run env PINSHUO_OS_RELEASE="$WORK/os-gentoo" bash "$SCRIPT" frontend --dry-run --frontend fcitx5
expect_contains "不认识的发行版给出提示" "不认识的发行版"

echo "== docker 运行时"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" up --dry-run --runtime docker --no-data
expect_contains "docker run" "[dry-run] docker run"
expect_not_contains "docker 没有 keep-id" "keep-id"
expect_not_contains "docker 不加健康检查" "--health-cmd"
expect_contains "rootless docker 用 0:0" "--user 0:0"

echo "== 选项"
run bash "$SCRIPT" --bogus
expect_code "未知选项退出码 1" 1
run bash "$SCRIPT" --help
expect_contains "--help 打印用法" "用法: pinshuo-install.sh"
run bash "$SCRIPT" version --version v1.2.3
expect_contains "版本号去掉 v" "pinshuo-gateway:1.2.3"
run bash "$SCRIPT" up --dry-run --local --no-data
expect_contains "--local 用本机镜像" "pinshuo-gateway:local"
expect_not_contains "--local 不拉取" "pull"
run env PINSHUO_MEM_WANXIANG=2g bash "$SCRIPT" up --dry-run --no-data
expect_contains "内存上限可改" "--memory 2g"
run env PINSHUO_MEM_WANXIANG=lots bash "$SCRIPT" up --dry-run --no-data
expect_code "内存上限写法不对时报错" 1

echo "== 同名容器不是本脚本起的"
run env FAKE_CONTAINER=foreign bash "$SCRIPT" up --dry-run --no-data
expect_code "退出码 1" 1
expect_contains "指向 deploy/pinshuo.sh down" "deploy/pinshuo.sh down"
run env FAKE_CONTAINER=foreign bash "$SCRIPT" down --dry-run
expect_code "down 也不动它" 1

echo "== 万象数据"
DATA_SRC="$WORK/src"
mkdir -p "$DATA_SRC/pkg/custom" "$DATA_SRC/pkg/lua"
echo "schema: wanxiang" >"$DATA_SRC/pkg/wanxiang.schema.yaml"
echo x >"$DATA_SRC/pkg/custom/banner.jpg"
echo x >"$DATA_SRC/pkg/custom/keep.yaml"
if command -v zip >/dev/null 2>&1; then
  (cd "$DATA_SRC/pkg" && zip -qr ../wanxiang.zip .)
elif command -v python3 >/dev/null 2>&1; then
  python3 -I - "$DATA_SRC/pkg" "$DATA_SRC/wanxiang.zip" <<'PY'
import os, sys, zipfile
root, out = sys.argv[1:3]
with zipfile.ZipFile(out, "w") as z:
    for d, _, fs in os.walk(root):
        for f in fs:
            p = os.path.join(d, f)
            z.write(p, os.path.relpath(p, root))
PY
fi
echo "fake gram" >"$DATA_SRC/wanxiang.gram"
ZIP_SUM=$(sha256sum "$DATA_SRC/wanxiang.zip" | cut -d' ' -f1)
GRAM_SUM=$(sha256sum "$DATA_SRC/wanxiang.gram" | cut -d' ' -f1)
# 真的 curl:数据测试里用 file:// 地址,不联网。
REAL_CURL=$(command -v curl || true)
rm -f "$STUBS/curl"
if [ -n "$REAL_CURL" ]; then
  data_env=(PINSHUO_WANXIANG_ZIP_URL="file://$DATA_SRC/wanxiang.zip" PINSHUO_WANXIANG_GRAM_URL="file://$DATA_SRC/wanxiang.gram"
    PINSHUO_WANXIANG_ZIP_SHA256="$ZIP_SUM" PINSHUO_WANXIANG_GRAM_SHA256="$GRAM_SUM")
  D1="$WORK/data1"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D1"
  expect_code "校验和对得上:退出码 0" 0
  check_that "解出方案文件" test -f "$D1/wanxiang.schema.yaml"
  check_that "语法模型放进数据目录" test -f "$D1/wanxiang-lts-zh-hans.gram"
  check_that "删掉 custom 里的图片" test ! -e "$D1/custom/banner.jpg"
  check_that "custom 里的其他文件保留" test -f "$D1/custom/keep.yaml"
  check_that "写了标记文件" grep -q '^version=v18.3.0$' "$D1/.pinshuo-install-data"
  check_that "写了署名说明" test -f "$D1/PINSHUO-DATA-NOTICE.txt"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D1"
  expect_contains "已有数据时不再下载" "不下载"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D1" --refresh-data
  expect_code "自己下载的数据可以刷新" 0

  D2="$WORK/data2"
  run env "${data_env[@]}" PINSHUO_WANXIANG_GRAM_SHA256=0000000000000000000000000000000000000000000000000000000000000000 bash "$SCRIPT" data --wanxiang-dir "$D2"
  expect_code "语法模型校验和对不上:退出码 1" 1
  expect_contains "说明怎么办" "SHA-256 对不上"
  check_that "校验失败时不留数据" test ! -e "$D2/wanxiang.schema.yaml"

  D3="$WORK/data3"
  mkdir -p "$D3"
  echo mine >"$D3/something"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D3"
  expect_code "不往别人的非空目录里放数据" 1

  D4="$WORK/data4"
  mkdir -p "$D4"
  echo "schema: mine" >"$D4/wanxiang.schema.yaml"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D4" --refresh-data
  expect_code "不覆盖自己准备的数据" 1

  D5="$WORK/data5"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D5" --schema other
  expect_code "不是 wanxiang 方案时不下载" 1
else
  echo "  跳过  没有 curl,不测下载"
fi

echo "== 发布时的版本标记"
if grep -qE '^DEFAULT_VERSION="[^"]*" # release-stamp' "$SCRIPT"; then ok "DEFAULT_VERSION 行带 release-stamp 标记"; else bad "DEFAULT_VERSION 行带 release-stamp 标记"; fi
STAMPED="$WORK/stamped.sh"
sed -E 's/^DEFAULT_VERSION="[^"]*"( # release-stamp.*)$/DEFAULT_VERSION="9.9.9"\1/' "$SCRIPT" >"$STAMPED"
run bash "$STAMPED" version
expect_contains "写入版本后脚本默认用它" "脚本默认版本: 9.9.9"
expect_contains "镜像标签跟着变" "pinshuo-gateway:9.9.9"

echo
echo "通过 $PASS,失败 $FAIL"
[ "$FAIL" = 0 ]
