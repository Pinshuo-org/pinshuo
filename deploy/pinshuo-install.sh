#!/usr/bin/env bash
# 拼说一键部署脚本(Linux,rootless podman 或 docker;不需要 podman.socket、podman compose 和 docker compose)。
#
# 一条命令装好(拼音输入法前端 + Gateway + 万象后端;万象数据由脚本下载并校验):
#   curl -fsSL https://github.com/Pinshuo-org/pinshuo/releases/latest/download/pinshuo-install.sh | bash -s -- install
# 或者先下载、核对校验和(SHA256SUMS 在同一个发布里)、再运行:
#   bash pinshuo-install.sh install
#
# 用法: pinshuo-install.sh <命令> [选项]
#
# 命令:
#   install     检查环境 → 下载万象数据 → 拉镜像并启动 Gateway 和万象后端 → 装输入法前端 → 把本脚本装到 ~/.local/bin/pinshuo-install
#   frontend    只装输入法前端(选项 --frontend、--with-voice、--with-ui;用于已有后端,或重装前端)
#   data        只下载万象数据到数据目录(已有就什么也不做;--refresh-data 重新下载)
#   up          启动两个容器(已在运行就什么也不做)
#   down        停止并删除两个容器,保留万象数据和用户词库
#   restart     down 再 up
#   status      容器和 Gateway 的状态;两个容器都健康时退出码 0
#   logs [gateway|wanxiang] [容器运行时 logs 的选项,例如 -f]
#   doctor      逐项检查环境、容器、Gateway、前端,并给出处理办法
#   update      拉新镜像并重建容器(万象数据版本变了就重新下载;前端用发行版的包管理器更新)
#   build       从源码构建镜像(要在仓库里运行,标签 :local);之后用 --local 启动
#   autostart on|off|status   登录后自动启动(systemd 用户服务)
#   uninstall   停容器、去掉自启动、删脚本和配置;--purge 还会删万象数据和用户词库、镜像
#   version     脚本和镜像的版本
#
# 选项:
#   --runtime podman|docker       用哪个容器运行时。默认:有 podman 就用它,没有再用 docker;两个都装了想用 docker 就指定
#   --frontend fcitx5|ibus|none   装哪个前端。默认:本机有 fcitx5 就用它,否则有 IBus 就用 IBus,都没有就只装后端
#   --with-voice                  前端同时装语音包(pinshuo-<前端>-voice)。语音后端不在本脚本里,见 deploy/README.md
#   --with-ui                     同时装界面辅助进程 pinshuo-ui(候选卡片、语音面板、悬浮工具栏;带 Qt,体积较大)
#   --version X.Y.Z|latest        镜像标签(默认见 DEFAULT_VERSION;发布里的脚本已经写成发布的版本号)
#   --wanxiang-dir DIR            万象数据目录(可写,默认 ~/.local/share/pinshuo/wanxiang,和 deploy/pinshuo.sh 共用)。
#                                 里面有 <方案>.schema.yaml 就直接用,不再下载
#   --schema ID                   方案标识(默认 wanxiang)。不是 wanxiang 时不下载数据,数据目录要自己准备
#   --gateway-config FILE         用自己的 Gateway 配置(只读挂载),代替脚本生成的
#   --no-data                     不下载万象数据(数据目录要自己准备好,没有方案文件时后端起不来)
#   --refresh-data                data 和 update 时重新下载万象数据,即使已经有
#   --local                       用本机构建的镜像(pinshuo-gateway:local、pinshuo-backend-wanxiang:local),不拉取
#   --autostart                   install 时同时开启登录后自动启动
#   --purge                       uninstall 时同时删万象数据(只删本脚本下载的)、用户词库和镜像
#   --save                        把 --runtime、--version、--wanxiang-dir、--schema、--gateway-config、--local 记进配置
#                                 (install 和 update 总会记)
#   --no-wait                     up 之后不等 Gateway 就绪
#   --dry-run                     只打印会执行的改动命令(下载、拉镜像、起容器、装包、写文件),不执行
#   -h, --help                    显示本说明
#
# 环境变量(都有默认值):
#   PINSHUO_RUNTIME(podman 或 docker)  PINSHUO_VERSION  PINSHUO_REGISTRY(默认 ghcr.io/pinshuo-org)  PINSHUO_GATEWAY_IMAGE  PINSHUO_WANXIANG_IMAGE
#   PINSHUO_RUN_DIR(socket 目录,默认 $XDG_RUNTIME_DIR/pinshuo,前端读的地址也是它)  PINSHUO_WAIT_SECONDS(等就绪,默认 240)
#   PINSHUO_MEM_GATEWAY(默认 256m)  PINSHUO_MEM_WANXIANG(默认 1536m)  PINSHUO_WANXIANG_AUTO_PHRASE(默认 false,改后重建容器)
#   PINSHUO_COPR_PROJECT  PINSHUO_APT_URL  PINSHUO_BIN_DIR
#
# 它做什么、不做什么:
#   - 不碰输入法进程。装好前端后,要你自己重启 fcitx5 或 IBus 并添加输入法(见最后打印的提示)。
#   - 只用 sudo 装/卸发行版的包(Fedora 的 COPR、Debian/Ubuntu 的 APT 源),每条命令执行前都会打印。
#   - 前端要环境变量 PINSHUO_GATEWAY_ADDR 才知道 Gateway 在哪:脚本写 ~/.config/environment.d/60-pinshuo.conf,并设进当前的 systemd 用户环境;
#     已经在运行的 fcitx5 或 IBus 读不到它,注销再登录最稳妥。
#   - 容器名(pinshuo-gateway、pinshuo-wanxiang)、socket 目录和万象数据目录与 deploy/pinshuo.sh 相同:两个脚本管的是同一套服务,
#     不能同时运行。容器带标签 io.pinshuo.installer=1;遇到不带这个标签的同名容器,本脚本不动它,让你先用 deploy/pinshuo.sh down。
#   - 只部署拼音(Gateway + 万象后端)。语音识别后端不在这里,见 deploy/README.md 的"一键部署"。
#   - podman 和 docker 各有自己的容器,互不相通:换运行时之前先用旧的 down。
#   - docker 要求当前用户能直接用(在 docker 组里,或用 rootless docker),不要 sudo 运行本脚本。
#   - Windows 不用这个脚本:用发布里的安装包。

set -euo pipefail

DEFAULT_VERSION="latest" # release-stamp: 发布时由 release.yml 改成发布的版本号

REPO_URL="https://github.com/Pinshuo-org/pinshuo"
APT_URL="${PINSHUO_APT_URL:-https://pinshuo-org.github.io/pinshuo}"
COPR_PROJECT="${PINSHUO_COPR_PROJECT:-newbe36524/pinshuo}"
# 和 pinshuo-mini 的 APT 源分开命名:两个产品的源可以同时存在,密钥文件和源文件不互相覆盖。
APT_KEYRING="/usr/share/keyrings/pinshuo-full-archive-keyring.gpg"
APT_LIST="/etc/apt/sources.list.d/pinshuo-full.list"

# 容器名、镜像名、数据目录与 deploy/pinshuo.sh 一致(同一套服务的两种启动方式)。
GATEWAY_CONTAINER=pinshuo-gateway
BACKEND_CONTAINER=pinshuo-wanxiang
GATEWAY_IMAGE_NAME=pinshuo-gateway
BACKEND_IMAGE_NAME=pinshuo-backend-wanxiang
GATEWAY_SOCKET_IN_CONTAINER=/run/pinshuo/gateway.sock
BACKEND_SOCKET_IN_CONTAINER=/run/pinshuo/wanxiang.sock
HEALTH_BIN=/usr/local/bin/pinshuo-healthcheck
LABEL_KEY=io.pinshuo.installer

# 万象数据:和 pinshuo-mini 的镜像用同一份上游发布。升级时同时改版本和两个 SHA-256(上游发布页的 digest 字段);
# 校验和对不上就报错退出,不会悄悄换掉数据。LTS 语法模型是滚动更新的发布,上游重传后这里的校验和会过期:
# 可以用 PINSHUO_WANXIANG_GRAM_SHA256(方案包是 PINSHUO_WANXIANG_ZIP_SHA256)临时指定新的值,或改用 --wanxiang-dir 自己准备数据。
WANXIANG_VERSION="v18.3.0"
WANXIANG_ZIP_SHA256="${PINSHUO_WANXIANG_ZIP_SHA256:-b27218b5f5a417c5f18324d0a02f94e9b51aa9069564c400f435e07077febf9a}"
WANXIANG_GRAM_SHA256="${PINSHUO_WANXIANG_GRAM_SHA256:-8faf066988a00fdd31e0d80f231e0b8db8ea78f3412b3214c700fd3ebb53af0e}"
WANXIANG_ZIP_URL="${PINSHUO_WANXIANG_ZIP_URL:-https://github.com/amzxyz/rime_wanxiang/releases/download/${WANXIANG_VERSION}/rime-wanxiang-base.zip}"
WANXIANG_GRAM_URL="${PINSHUO_WANXIANG_GRAM_URL:-https://github.com/amzxyz/rime-wanxiang-data/releases/download/LTS/wanxiang-lts-zh-hans.gram}"
DATA_MARKER=".pinshuo-install-data"

SELF="${BASH_SOURCE[0]:-}"
CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CONFIG_DIR="$CONFIG_HOME/pinshuo-install"
CONFIG_FILE="$CONFIG_DIR/config"
GENERATED_GATEWAY_CONFIG="$CONFIG_DIR/gateway.toml"
ENV_FILE="$CONFIG_HOME/environment.d/60-pinshuo.conf"
BIN_DIR="${PINSHUO_BIN_DIR:-$HOME/.local/bin}"
BIN="$BIN_DIR/pinshuo-install"
UNIT_DIR="$CONFIG_HOME/systemd/user"
UNIT_FILE="$UNIT_DIR/pinshuo-install.service"
UNIT_NAME=pinshuo-install.service
SOCK_PATH_MAX=107

# ---------- 输出 ----------

QUIET=0
say() { [ "$QUIET" = 1 ] || printf '%s\n' "$*"; }
step() { [ "$QUIET" = 1 ] || printf '\n== %s\n' "$*"; }
warn() { printf '警告: %s\n' "$*" >&2; }
die() { printf '错误: %s\n' "$*" >&2; exit 1; }

DRY_RUN=0
# 所有会改动系统的命令都经过它:--dry-run 时只打印。
act() {
  if [ "$DRY_RUN" = 1 ]; then
    printf '[dry-run]'
    printf ' %q' "$@"
    printf '\n'
  else
    "$@"
  fi
}
# 同 act,但执行时丢掉标准输出(podman run 会打印容器 ID);--dry-run 时照常打印命令。
act_q() {
  if [ "$DRY_RUN" = 1 ]; then act "$@"; else "$@" >/dev/null; fi
}
# 要 root 的命令:打印出来再用 sudo 执行。
priv() {
  if [ "$DRY_RUN" = 1 ]; then
    printf '[dry-run] sudo'
    printf ' %q' "$@"
    printf '\n'
  elif [ "$(id -u)" = 0 ]; then
    # root(例如在容器里装前端)不需要 sudo。
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    "$@"
  else
    printf '+ sudo'
    printf ' %q' "$@"
    printf '\n'
    sudo "$@"
  fi
}

# ---------- 配置 ----------

CFG_VERSION="" CFG_WANXIANG_DIR="" CFG_GATEWAY_CONFIG="" CFG_SCHEMA="" CFG_LOCAL="" CFG_RUNTIME=""

load_config() {
  [ -f "$CONFIG_FILE" ] || return 0
  local k v
  while IFS='=' read -r k v; do
    case "$k" in
      VERSION|WANXIANG_DIR|GATEWAY_CONFIG|SCHEMA|LOCAL|RUNTIME) printf -v "CFG_$k" '%s' "$v" ;;
    esac
  done <"$CONFIG_FILE"
}

save_config() {
  [ "$DRY_RUN" = 1 ] && { say "[dry-run] 写 $CONFIG_FILE"; return 0; }
  mkdir -p "$CONFIG_DIR"
  {
    echo "# 拼说一键部署配置,由 pinshuo-install 写入;只认这几个键。"
    echo "VERSION=$VERSION"
    echo "WANXIANG_DIR=$WANXIANG_DIR"
    echo "GATEWAY_CONFIG=$USER_GATEWAY_CONFIG"
    echo "SCHEMA=$SCHEMA"
    echo "LOCAL=$LOCAL"
    echo "RUNTIME=${RT:-$RUNTIME_SETTING}"
  } >"$CONFIG_FILE"
}

# 优先级:命令行 > 环境变量 > 配置文件 > 默认值。命令行在 parse_args 之后再覆盖。
resolve_settings() {
  RUNTIME_SETTING="${OPT_RUNTIME:-${PINSHUO_RUNTIME:-$CFG_RUNTIME}}"
  case "$RUNTIME_SETTING" in ""|podman|docker) ;; *) die "容器运行时只能是 podman 或 docker,收到: $RUNTIME_SETTING" ;; esac
  VERSION="${OPT_VERSION:-${PINSHUO_VERSION:-${CFG_VERSION:-$DEFAULT_VERSION}}}"
  WANXIANG_DIR="${OPT_WANXIANG_DIR:-${PINSHUO_WANXIANG_DIR:-${CFG_WANXIANG_DIR:-$DATA_HOME/pinshuo/wanxiang}}}"
  USER_GATEWAY_CONFIG="${OPT_GATEWAY_CONFIG:-${PINSHUO_GATEWAY_CONFIG:-$CFG_GATEWAY_CONFIG}}"
  SCHEMA="${OPT_SCHEMA:-${PINSHUO_WANXIANG_SCHEMA:-${CFG_SCHEMA:-wanxiang}}}"
  LOCAL="${OPT_LOCAL:-${CFG_LOCAL:-0}}"
  REGISTRY="${PINSHUO_REGISTRY:-ghcr.io/pinshuo-org}"
  RUN_DIR="${PINSHUO_RUN_DIR:-${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/pinshuo}"
  WAIT_SECONDS="${PINSHUO_WAIT_SECONDS:-240}"
  GATEWAY_MEMORY="${PINSHUO_MEM_GATEWAY:-256m}"
  BACKEND_MEMORY="${PINSHUO_MEM_WANXIANG:-1536m}"
  case "$GATEWAY_MEMORY$BACKEND_MEMORY" in *[!0-9kKmMgG]*) die "内存上限写法不对(要写成 512m、1g 这样): PINSHUO_MEM_GATEWAY=$GATEWAY_MEMORY PINSHUO_MEM_WANXIANG=$BACKEND_MEMORY" ;; esac
  if [ "$LOCAL" = 1 ]; then
    GATEWAY_IMAGE="${PINSHUO_GATEWAY_IMAGE:-$GATEWAY_IMAGE_NAME:local}"
    BACKEND_IMAGE="${PINSHUO_WANXIANG_IMAGE:-$BACKEND_IMAGE_NAME:local}"
  else
    GATEWAY_IMAGE="${PINSHUO_GATEWAY_IMAGE:-$REGISTRY/$GATEWAY_IMAGE_NAME:$VERSION}"
    BACKEND_IMAGE="${PINSHUO_WANXIANG_IMAGE:-$REGISTRY/$BACKEND_IMAGE_NAME:$VERSION}"
  fi
  case "$WANXIANG_DIR" in /*) ;; *) WANXIANG_DIR="$PWD/$WANXIANG_DIR" ;; esac
  if [ -n "$USER_GATEWAY_CONFIG" ]; then
    [ -f "$USER_GATEWAY_CONFIG" ] || die "--gateway-config 不是文件: $USER_GATEWAY_CONFIG"
    USER_GATEWAY_CONFIG=$(cd -- "$(dirname -- "$USER_GATEWAY_CONFIG")" && pwd)/$(basename -- "$USER_GATEWAY_CONFIG")
    GATEWAY_CONFIG="$USER_GATEWAY_CONFIG"
  else
    GATEWAY_CONFIG="$GENERATED_GATEWAY_CONFIG"
  fi
}

# ---------- 环境检查 ----------

need_linux() {
  [ "$(uname -s)" = Linux ] || die "这个脚本只支持 Linux。Windows 请用发布里的安装包。"
}

# 容器运行时:RT 是命令名(podman 或 docker),RT_ROOTLESS 是 1 表示 rootless,0 表示守护进程以 root 运行(只有 docker 会)。
RT="" RT_ROOTLESS=1

detect_runtime() {
  case "$RUNTIME_SETTING" in
    podman|docker) RT="$RUNTIME_SETTING" ;;
    *)
      if command -v podman >/dev/null 2>&1; then RT=podman
      elif command -v docker >/dev/null 2>&1; then RT=docker
      else die "没有找到 podman 或 docker。Fedora: sudo dnf install podman;Debian/Ubuntu: sudo apt install podman。"
      fi
      ;;
  esac
}

runtime_install_hint() {
  case "$RT" in
    podman) echo "Fedora: sudo dnf install podman;Debian/Ubuntu: sudo apt install podman" ;;
    *) echo "安装方法见 https://docs.docker.com/engine/install/ ;装好后要让当前用户能用,或改用 rootless docker" ;;
  esac
}

need_runtime() {
  need_linux
  [ "$(id -u)" != 0 ] || die "不要用 root 运行:容器用 rootless podman 或当前用户的 docker,前端需要 sudo 的地方脚本会自己调用。"
  detect_runtime
  command -v "$RT" >/dev/null 2>&1 || die "没有找到 $RT。$(runtime_install_hint)。"
  case "$RT" in
    podman)
      local major
      major=$(podman --version | sed -n 's/^podman version \([0-9]*\)\..*/\1/p')
      [ "${major:-0}" -ge 4 ] || die "podman 版本太旧($(podman --version)),需要 4.x 以上。"
      [ "$(podman info --format '{{.Host.Security.Rootless}}' 2>/dev/null)" = true ] \
        || die "podman 不是 rootless 模式。请用普通用户运行,并确认 /etc/subuid、/etc/subgid 里有这个用户。"
      RT_ROOTLESS=1
      ;;
    docker)
      if docker --version 2>/dev/null | grep -qi podman; then
        die "这里的 docker 命令是 podman 的兼容外壳(podman-docker)。用 --runtime podman。"
      fi
      docker info >/dev/null 2>&1 \
        || die "连不上 docker:守护进程没有运行,或当前用户没有权限(加入 docker 组后重新登录,或改用 rootless docker)。"
      case "$(docker info --format '{{.SecurityOptions}}' 2>/dev/null)" in
        *rootless*) RT_ROOTLESS=1 ;;
        *) RT_ROOTLESS=0 ;;
      esac
      ;;
  esac
}

container_running() { [ "$("$RT" inspect -f '{{.State.Running}}' "$1" 2>/dev/null || true)" = true ]; }
container_exists() { "$RT" container inspect "$1" >/dev/null 2>&1; }
image_exists() { "$RT" image inspect "$1" >/dev/null 2>&1; }
container_ours() { [ "$("$RT" inspect -f "{{index .Config.Labels \"$LABEL_KEY\"}}" "$1" 2>/dev/null || true)" = 1 ]; }

check_sock_len() {
  local path=$1
  [ "${#path}" -le "$SOCK_PATH_MAX" ] || die "Unix socket 路径过长(${#path} > $SOCK_PATH_MAX 字节): $path,请缩短 PINSHUO_RUN_DIR"
}

# ---------- 万象数据 ----------

# 数据目录里有没有方案文件;有标记文件说明是本脚本下载的。
data_ready() { [ -f "$WANXIANG_DIR/$SCHEMA.schema.yaml" ]; }
data_ours() { [ -f "$WANXIANG_DIR/$DATA_MARKER" ]; }
data_marker_version() { sed -n 's/^version=//p' "$WANXIANG_DIR/$DATA_MARKER" 2>/dev/null | head -n 1; }

unzip_to() { # unzip_to <zip> <目录>
  if command -v unzip >/dev/null 2>&1; then unzip -q -o "$1" -d "$2"
  elif command -v bsdtar >/dev/null 2>&1; then bsdtar -xf "$1" -C "$2"
  elif command -v python3 >/dev/null 2>&1; then python3 -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$1" "$2"
  else return 1
  fi
}

cmd_data() {
  need_linux
  local refresh=0
  [ "${1:-}" = refresh ] && refresh=1
  if data_ready && [ "$refresh" = 0 ]; then
    say "万象数据已经在 $WANXIANG_DIR($SCHEMA.schema.yaml),不下载。"
    return 0
  fi
  [ "$OPT_NO_DATA" = 1 ] && { say "按 --no-data,不下载万象数据。"; return 0; }
  [ "$SCHEMA" = wanxiang ] || die "方案是 $SCHEMA:脚本只会下载万象(wanxiang)的数据。请把 $SCHEMA.schema.yaml 等数据放进 $WANXIANG_DIR,或用 --wanxiang-dir 指向别处。"
  if data_ready && ! data_ours; then
    die "$WANXIANG_DIR 里的万象数据不是本脚本下载的(没有 $DATA_MARKER),不覆盖。要用它就不加 --refresh-data;要换成脚本的版本,先删掉它或用 --wanxiang-dir 指向别处。"
  fi
  if ! data_ready && [ -d "$WANXIANG_DIR" ] && [ -n "$(ls -A "$WANXIANG_DIR" 2>/dev/null)" ] && ! data_ours; then
    die "$WANXIANG_DIR 不是空目录,里面也没有 $SCHEMA.schema.yaml,脚本不往里放数据。清空它,或用 --wanxiang-dir 指向别处。"
  fi
  step "下载万象数据(rime_wanxiang $WANXIANG_VERSION,约 400 MB)"
  command -v curl >/dev/null 2>&1 || die "需要 curl: sudo dnf install curl(Debian/Ubuntu: sudo apt install curl ca-certificates)"
  command -v sha256sum >/dev/null 2>&1 || die "需要 sha256sum(coreutils)"
  if ! command -v unzip >/dev/null 2>&1 && ! command -v bsdtar >/dev/null 2>&1 && ! command -v python3 >/dev/null 2>&1; then
    die "需要 unzip(或 bsdtar、python3)来解压: sudo dnf install unzip(Debian/Ubuntu: sudo apt install unzip)"
  fi
  if [ "$DRY_RUN" = 1 ]; then
    say "[dry-run] curl $WANXIANG_ZIP_URL"
    say "[dry-run] curl $WANXIANG_GRAM_URL"
    say "[dry-run] sha256sum -c 两个文件;解压到 $WANXIANG_DIR,写入 $DATA_MARKER 和署名说明"
    return 0
  fi
  local tmp progress=(--progress-bar)
  [ "$QUIET" = 1 ] && progress=(--silent --show-error)
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/pinshuo-data.XXXXXX")
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" EXIT
  curl -fL --retry 5 --retry-delay 3 "${progress[@]}" -o "$tmp/wanxiang.zip" "$WANXIANG_ZIP_URL" \
    || die "下载失败: $WANXIANG_ZIP_URL(没有网络,或上游发布换了地址)。也可以自己准备数据,用 --wanxiang-dir 指过去。"
  echo "$WANXIANG_ZIP_SHA256  $tmp/wanxiang.zip" | sha256sum -c --status - \
    || die "方案包的 SHA-256 对不上(期望 $WANXIANG_ZIP_SHA256),不使用。上游可能重传了发布:换新版脚本,或用 --wanxiang-dir 自己准备数据。"
  curl -fL --retry 5 --retry-delay 3 "${progress[@]}" -o "$tmp/wanxiang.gram" "$WANXIANG_GRAM_URL" \
    || die "下载失败: $WANXIANG_GRAM_URL"
  echo "$WANXIANG_GRAM_SHA256  $tmp/wanxiang.gram" | sha256sum -c --status - \
    || die "语法模型的 SHA-256 对不上(期望 $WANXIANG_GRAM_SHA256),不使用。上游的 LTS 发布是滚动更新的,可能已经重传:换新版脚本,或用 PINSHUO_WANXIANG_GRAM_SHA256 指定新的值(自己核对过上游发布页的 digest 之后),或用 --wanxiang-dir 自己准备数据。"
  mkdir -p "$tmp/data" "$WANXIANG_DIR"
  unzip_to "$tmp/wanxiang.zip" "$tmp/data" || die "解压方案包失败"
  [ -f "$tmp/data/wanxiang.schema.yaml" ] || die "方案包里没有 wanxiang.schema.yaml,上游目录结构变了?"
  rm -f "$tmp"/data/custom/*.jpg
  mv -f "$tmp/wanxiang.gram" "$tmp/data/wanxiang-lts-zh-hans.gram"
  # 换新版时旧的部署产物要作废,librime 会重新部署;用户词库(*.userdb)留着。
  rm -rf "$WANXIANG_DIR/build"
  cp -a "$tmp/data/." "$WANXIANG_DIR/"
  {
    echo "version=$WANXIANG_VERSION"
    echo "gram_sha256=$WANXIANG_GRAM_SHA256"
  } >"$WANXIANG_DIR/$DATA_MARKER"
  cat >"$WANXIANG_DIR/PINSHUO-DATA-NOTICE.txt" <<EOF
万象拼音(rime_wanxiang)方案数据和语法模型,由 pinshuo-install 从上游下载,没有随拼说分发。

作者:amzxyz 等,https://github.com/amzxyz/rime_wanxiang
方案包:$WANXIANG_VERSION 的 rime-wanxiang-base.zip
语法模型:https://github.com/amzxyz/rime-wanxiang-data(LTS 发布的 wanxiang-lts-zh-hans.gram)
许可证:CC BY 4.0,https://creativecommons.org/licenses/by/4.0/legalcode
修改:没有改动内容。为减小体积,删掉了方案包 custom/ 目录里的图片(*.jpg)。

这个目录是万象后端的可写目录:部署产物 build/ 和用户词库(*.userdb)也写在这里。
EOF
  say "万象数据就绪: $WANXIANG_DIR"
}

# ---------- 镜像 ----------

cmd_pull() {
  [ "$LOCAL" = 1 ] && { say "用本机构建的镜像,不拉取。"; return 0; }
  step "拉取镜像(版本 $VERSION)"
  local img
  for img in "$BACKEND_IMAGE" "$GATEWAY_IMAGE"; do
    act "$RT" pull "$img" || die "拉取 $img 失败:没有网络、版本不存在,或这个包还没有公开。可以在仓库里 deploy/pinshuo-install.sh build,再加 --local 使用本机镜像。"
  done
}

have_images() {
  image_exists "$BACKEND_IMAGE" && image_exists "$GATEWAY_IMAGE"
}

cmd_build() {
  need_runtime
  if [ -z "$SELF" ] || [ ! -f "$SELF" ]; then die "build 要从仓库里的 deploy/pinshuo-install.sh 运行。"; fi
  local repo
  repo=$(cd -- "$(dirname -- "$SELF")/.." && pwd)
  if [ ! -f "$repo/gateway/Containerfile" ] || [ ! -f "$repo/backends/wanxiang/Containerfile" ]; then
    die "$repo 不是拼说的仓库根。"
  fi
  step "构建镜像"
  act "$RT" build -f "$repo/backends/wanxiang/Containerfile" -t "$BACKEND_IMAGE_NAME:local" "$repo"
  act "$RT" build -f "$repo/gateway/Containerfile" -t "$GATEWAY_IMAGE_NAME:local" "$repo"
  say "构建完成。用本机镜像启动: pinshuo-install.sh up --local"
}

# ---------- 容器 ----------

NO_WAIT=0

stop_and_remove() {
  local c
  for c in "$GATEWAY_CONTAINER" "$BACKEND_CONTAINER"; do
    if container_exists "$c"; then
      container_ours "$c" || die "容器 $c 不是本脚本启动的(没有标签 $LABEL_KEY)。如果是 deploy/pinshuo.sh 起的,先在仓库里运行 bash deploy/pinshuo.sh down。"
      act "$RT" stop -t 10 "$c" >/dev/null 2>&1 || true
      act_q "$RT" rm -f "$c"
    fi
  done
}

# 容器之外的东西不归本脚本管:同名容器带别人的标签(或没有标签)时,up 前就报错,不动它。
refuse_foreign_containers() {
  local c
  for c in "$GATEWAY_CONTAINER" "$BACKEND_CONTAINER"; do
    if container_exists "$c" && ! container_ours "$c"; then
      die "容器 $c 已经存在,但不是本脚本启动的(没有标签 $LABEL_KEY)。如果是 deploy/pinshuo.sh 起的,先在仓库里运行 bash deploy/pinshuo.sh down;两个脚本管的是同一套服务,不能同时运行。"
    fi
  done
}

cmd_down() {
  need_runtime
  step "停止容器"
  stop_and_remove
  # 容器正常停止会删 socket;被强杀时会留下,留着会让下次启动失败。
  act rm -f "$RUN_DIR/gateway.sock" "$RUN_DIR/wanxiang.sock"
  say "已停止。万象数据和用户词库保留在 $WANXIANG_DIR。"
}

# 容器里没有 shell,也没有命令行客户端:用镜像里的健康检查程序。Gateway 只检查 socket 能连(它说的是客户端协议),后端调 GetHealth。
gateway_ok() { "$RT" exec "$GATEWAY_CONTAINER" "$HEALTH_BIN" --connect-only "$GATEWAY_SOCKET_IN_CONTAINER" 2>&1; }
backend_ok() { "$RT" exec "$BACKEND_CONTAINER" "$HEALTH_BIN" "$BACKEND_SOCKET_IN_CONTAINER" 2>&1; }

wait_ready() {
  [ "$DRY_RUN" = 1 ] && return 0
  [ "$NO_WAIT" = 1 ] && return 0
  say "等 Gateway 和万象后端就绪(第一次要部署万象方案,可能要一两分钟;最多等 ${WAIT_SECONDS} 秒)..."
  local waited=0 c
  while [ "$waited" -lt "$WAIT_SECONDS" ]; do
    for c in "$BACKEND_CONTAINER" "$GATEWAY_CONTAINER"; do
      if ! container_running "$c"; then
        warn "容器 $c 没有在运行。最近的日志:"
        "$RT" logs --tail 20 "$c" >&2 2>&1 || true
        return 1
      fi
    done
    if gateway_ok >/dev/null && backend_ok >/dev/null; then
      say "已就绪(用了 ${waited} 秒)。Gateway 每 5 秒扫描一次后端,几秒内会把万象登记进拼音列表。"
      return 0
    fi
    sleep 2
    waited=$((waited + 2))
  done
  warn "等了 ${WAIT_SECONDS} 秒,还没有就绪。看日志: pinshuo-install logs wanxiang"
  # 超时时把后端最近的日志直接打出来:后端失败的原因(例如数据目录不可写)只写在它的 stderr 里。
  warn "后端最近的日志:"
  "$RT" logs --tail 40 "$BACKEND_CONTAINER" >&2 2>&1 || true
  backend_ok >&2 || true
  return 1
}

# 脚本生成的 Gateway 配置:自动登记 socket 目录里的后端(语音后端以后放进同一个目录就会被登记,不用改配置),万象给长一点的超时。
write_gateway_config() {
  [ "$GATEWAY_CONFIG" = "$GENERATED_GATEWAY_CONFIG" ] || return 0
  if [ "$DRY_RUN" = 1 ]; then say "[dry-run] 写 $GENERATED_GATEWAY_CONFIG"; return 0; fi
  mkdir -p "$CONFIG_DIR"
  cat >"$GENERATED_GATEWAY_CONFIG" <<'EOF'
# 由 pinshuo-install 生成,每次 up 都会覆盖。要用自己的配置,用 --gateway-config 指定(参考 deploy/gateway.example.toml)。
[gateway]
listen = "unix:/run/pinshuo/gateway.sock"
# 自动登记:扫描 /run/pinshuo 里的 <后端 id>.sock,每 5 秒再扫一次,后端晚起也没关系。
discover = "/run/pinshuo"
discover_hosting = "container"
discover_interval_ms = 5000
speech_final_timeout_ms = 10000

# 万象的候选更新很快,超时留 1000 毫秒给首次建会话和偶发的重新部署。
[[backend]]
id = "wanxiang"
address = "unix:/run/pinshuo/wanxiang.sock"
hosting = "container"
request_timeout_ms = 1000
connect_timeout_ms = 1000
health_interval_ms = 1000
retry_initial_ms = 200
retry_max_ms = 5000
EOF
  chmod 0644 "$GENERATED_GATEWAY_CONFIG"
}

# podman 的健康检查:镜像里没有 shell,用 exec 形式调 pinshuo-healthcheck;连续 3 次不健康就重启容器(和 deploy/pinshuo.sh 一致)。
health_opts() { # health_opts <socket> <启动宽限> [--connect-only]
  local check
  if [ "${3:-}" = --connect-only ]; then
    check="[\"CMD\",\"$HEALTH_BIN\",\"--connect-only\",\"$1\"]"
  else
    check="[\"CMD\",\"$HEALTH_BIN\",\"$1\"]"
  fi
  HEALTH_OPTS=(--health-cmd "$check" --health-interval 30s --health-timeout 5s --health-retries 3
    --health-start-period "$2" --health-on-failure restart)
}

cmd_up() {
  need_runtime
  step "启动 Gateway 和万象后端"
  refuse_foreign_containers
  if container_running "$GATEWAY_CONTAINER" && container_running "$BACKEND_CONTAINER"; then
    say "两个容器已经在运行。"
    return 0
  fi
  if ! have_images; then
    if [ "$LOCAL" = 1 ]; then
      die "本机没有 $GATEWAY_IMAGE_NAME:local 和 $BACKEND_IMAGE_NAME:local。先运行: pinshuo-install.sh build"
    fi
    cmd_pull
  fi
  data_ready || [ "$OPT_NO_DATA" = 1 ] || [ "$DRY_RUN" = 1 ] || die "$WANXIANG_DIR 里没有 $SCHEMA.schema.yaml,后端起不来。先运行 pinshuo-install.sh data(下载万象数据),或用 --wanxiang-dir 指向准备好的数据。"
  check_sock_len "$RUN_DIR/gateway.sock"
  stop_and_remove
  act mkdir -p -m 0700 "$RUN_DIR"
  act mkdir -p "$WANXIANG_DIR"
  # 启动前删掉上次留下的 socket:崩溃或强杀时进程不会删它,留着会让下次启动失败。
  act rm -f "$RUN_DIR/gateway.sock" "$RUN_DIR/wanxiang.sock"
  write_gateway_config

  # 两个运行时的差别都在这里:
  # - podman(rootless)用 keep-id 把你的用户映射成容器里的 uid 1000,socket 和数据目录的属主因此对得上。
  # - docker 没有 keep-id:守护进程以 root 运行时让容器直接以你的 uid:gid 运行;rootless docker 里容器的 root 就是你,所以用 0:0。
  # 镜像里没有 shell,入口就是二进制本身:不覆盖入口,参数直接跟在镜像名后面。
  local common=(--detach --restart on-failure --security-opt label=disable --stop-signal SIGINT --label "$LABEL_KEY=1" -v "$RUN_DIR:/run/pinshuo")
  case "$RT" in
    podman) common+=(--userns 'keep-id:uid=1000,gid=1000' --log-driver k8s-file --log-opt max-size=10mb) ;;
    docker)
      common+=(--log-driver json-file --log-opt max-size=10m --log-opt max-file=1)
      if [ "$RT_ROOTLESS" = 1 ]; then common+=(--user 0:0); else common+=(--user "$(id -u):$(id -g)"); fi
      ;;
  esac

  local backend=("${common[@]}" --name "$BACKEND_CONTAINER" --init --memory "$BACKEND_MEMORY" --memory-swap "$BACKEND_MEMORY"
    -e "PINSHUO_WANXIANG_AUTO_PHRASE=${PINSHUO_WANXIANG_AUTO_PHRASE:-false}"
    -v "$WANXIANG_DIR:/var/lib/pinshuo/wanxiang")
  local gateway=("${common[@]}" --name "$GATEWAY_CONTAINER" --memory "$GATEWAY_MEMORY" --memory-swap "$GATEWAY_MEMORY"
    -v "$GATEWAY_CONFIG:/etc/pinshuo/gateway.toml:ro")
  if [ "$RT" = podman ]; then
    health_opts "$BACKEND_SOCKET_IN_CONTAINER" 60s
    backend+=("${HEALTH_OPTS[@]}")
    health_opts "$GATEWAY_SOCKET_IN_CONTAINER" 20s --connect-only
    gateway+=("${HEALTH_OPTS[@]}")
  fi
  backend+=("$BACKEND_IMAGE" --listen "unix:$BACKEND_SOCKET_IN_CONTAINER" --engine-id wanxiang --schema "$SCHEMA"
    --user-data-dir /var/lib/pinshuo/wanxiang)
  gateway+=("$GATEWAY_IMAGE" --config /etc/pinshuo/gateway.toml)

  act_q "$RT" run "${backend[@]}"
  act_q "$RT" run "${gateway[@]}"
  [ "$DRY_RUN" = 1 ] || say "容器已启动。"
  wait_ready
}

cmd_restart() {
  need_runtime
  # 先确认镜像拿得到,再停容器:拉不到时不要把正在运行的容器停掉。
  if ! have_images; then
    [ "$LOCAL" = 1 ] && die "本机没有 $GATEWAY_IMAGE_NAME:local 和 $BACKEND_IMAGE_NAME:local。先运行: pinshuo-install.sh build"
    cmd_pull
  fi
  cmd_down
  cmd_up
}

cmd_status() {
  need_runtime
  local c ok=1
  for c in "$BACKEND_CONTAINER" "$GATEWAY_CONTAINER"; do
    if container_running "$c"; then
      printf '%-18s 运行中  %s\n' "$c" "$("$RT" inspect -f '{{.Config.Image}}' "$c")"
    elif container_exists "$c"; then
      printf '%-18s 已停止(%s)\n' "$c" "$("$RT" inspect -f '{{.State.Status}}' "$c")"
      ok=0
    else
      printf '%-18s 不存在\n' "$c"
      ok=0
    fi
  done
  printf 'socket 目录        %s\n' "$RUN_DIR"
  printf '万象数据目录       %s\n' "$WANXIANG_DIR"
  local out
  if container_running "$GATEWAY_CONTAINER"; then
    out=$(gateway_ok) || ok=0
    printf 'gateway: %s\n' "$out"
  fi
  if container_running "$BACKEND_CONTAINER"; then
    out=$(backend_ok) || ok=0
    printf 'wanxiang: %s\n' "$out"
  fi
  [ "$ok" = 1 ] || return 1
}

cmd_logs() {
  need_runtime
  local which="${1:-}"
  case "$which" in
    gateway) shift; "$RT" logs "$@" "$GATEWAY_CONTAINER" ;;
    wanxiang|backend) shift; "$RT" logs "$@" "$BACKEND_CONTAINER" ;;
    *) "$RT" logs "$@" "$GATEWAY_CONTAINER"; echo "---- wanxiang ----"; "$RT" logs "$@" "$BACKEND_CONTAINER" ;;
  esac
}

cmd_update() {
  need_runtime
  [ "$LOCAL" = 1 ] && die "本机构建的镜像用 build 更新,不用 update。"
  # 万象数据是本脚本下载的,而且这版脚本要的版本和已有的不同(或 --refresh-data)时,换成新的;自己准备的数据不动。
  if [ "$OPT_REFRESH_DATA" = 1 ] || { data_ours && [ "$(data_marker_version)" != "$WANXIANG_VERSION" ]; }; then
    cmd_data refresh
  fi
  cmd_pull
  step "用新镜像重建容器"
  stop_and_remove
  cmd_up
  save_config
  say "前端不在这里更新:Fedora 用 sudo dnf upgrade 'pinshuo-*',Debian/Ubuntu 用 sudo apt install --only-upgrade 'pinshuo-*'。"
}

# ---------- 前端 ----------

OPT_FRONTEND=""
OPT_WITH_VOICE=0
OPT_WITH_UI=0
OPT_NO_DATA=0
OPT_REFRESH_DATA=0

# shellcheck disable=SC1090
os_field() { ( . "${PINSHUO_OS_RELEASE:-/etc/os-release}" 2>/dev/null && eval "printf '%s' \"\${$1:-}\"" ); }

# 打印 fedora、debian、arch 或 unsupported。
os_family() {
  local id like
  id=$(os_field ID); like=$(os_field ID_LIKE)
  case " $id $like " in
    *" fedora "*) [ "$id" = fedora ] && { echo fedora; return; } ;;
  esac
  case " $id $like " in
    *" debian "*|*" ubuntu "*) echo debian; return ;;
  esac
  case " $id $like " in
    *" arch "*) echo arch; return ;;
  esac
  echo unsupported
}

choose_frontend() {
  case "$OPT_FRONTEND" in
    fcitx5|ibus|none) echo "$OPT_FRONTEND"; return ;;
    "") ;;
    *) die "--frontend 只能是 fcitx5、ibus 或 none,收到: $OPT_FRONTEND" ;;
  esac
  local hint="${GTK_IM_MODULE:-}${QT_IM_MODULE:-}${XMODIFIERS:-}"
  if command -v fcitx5 >/dev/null 2>&1 && ! { [[ "$hint" == *ibus* ]] && command -v ibus-daemon >/dev/null 2>&1; }; then
    echo fcitx5
  elif command -v ibus-daemon >/dev/null 2>&1; then
    echo ibus
  else
    echo none
  fi
}

# 要装的包:拼音包(common 由它依赖带进来),可选语音包和界面辅助进程。
frontend_packages() { # frontend_packages <前端>
  PACKAGES=("pinshuo-$1-pinyin")
  [ "$OPT_WITH_VOICE" = 1 ] && PACKAGES+=("pinshuo-$1-voice")
  [ "$OPT_WITH_UI" = 1 ] && PACKAGES+=(pinshuo-ui)
  return 0
}

systemd_user_ok() { command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; }

# 前端不回退到默认地址:没有 PINSHUO_GATEWAY_ADDR,插件和引擎都拒绝加载。写进 environment.d(下次登录生效),
# 也设进当前的 systemd 用户环境(之后由 systemd 或 DBus 激活启动的 fcitx5、IBus 能读到)。
setup_gateway_env() {
  local addr="unix:$RUN_DIR/gateway.sock"
  step "设置 PINSHUO_GATEWAY_ADDR"
  check_sock_len "$RUN_DIR/gateway.sock"
  if [ "$DRY_RUN" = 1 ]; then
    say "[dry-run] 写 $ENV_FILE: PINSHUO_GATEWAY_ADDR=$addr"
    say "[dry-run] systemctl --user set-environment PINSHUO_GATEWAY_ADDR=$addr"
    return 0
  fi
  mkdir -p "$(dirname "$ENV_FILE")"
  {
    echo "# 由 pinshuo-install 写入:前端(fcitx5、IBus 的拼说插件)连接 Gateway 的地址。下次登录生效。"
    echo "PINSHUO_GATEWAY_ADDR=$addr"
  } >"$ENV_FILE"
  say "已写 $ENV_FILE(下次登录生效)。"
  if systemd_user_ok; then
    systemctl --user set-environment "PINSHUO_GATEWAY_ADDR=$addr" && say "已设进当前的 systemd 用户环境。"
  fi
}

install_frontend() {
  local fe family arch
  fe=$(choose_frontend)
  if [ "$fe" = none ]; then
    if [ "$OPT_FRONTEND" = none ]; then
      say "按 --frontend none,不装前端。"
    else
      say "没有选前端(本机没找到 fcitx5 或 IBus)。只装了后端。"
      say "要装前端:先装 fcitx5(或 IBus),再运行 pinshuo-install frontend --frontend fcitx5。"
    fi
    return 0
  fi
  family=$(os_family)
  arch=$(uname -m)
  frontend_packages "$fe"
  step "安装前端 ${PACKAGES[*]}($family)"
  case "$arch" in x86_64|amd64) ;; *) warn "前端包只有 x86_64。当前是 $arch,跳过前端。"; return 0 ;; esac
  case "$family" in
    fedora)
      priv dnf -y copr enable "$COPR_PROJECT"
      priv dnf -y install "${PACKAGES[@]}"
      ;;
    debian)
      command -v curl >/dev/null 2>&1 || die "需要 curl 来取 APT 源的签名密钥: sudo apt install curl ca-certificates"
      local tmp
      tmp=$(mktemp -d)
      if [ "$DRY_RUN" = 1 ]; then
        say "[dry-run] curl -fsSL $APT_URL/pinshuo-archive-keyring.gpg"
      else
        curl -fsSL "$APT_URL/pinshuo-archive-keyring.gpg" -o "$tmp/keyring.gpg"
      fi
      printf 'deb [signed-by=%s] %s stable main\n' "$APT_KEYRING" "$APT_URL" >"$tmp/pinshuo.list"
      priv install -m 0644 "$tmp/keyring.gpg" "$APT_KEYRING"
      priv install -m 0644 "$tmp/pinshuo.list" "$APT_LIST"
      priv apt-get update
      priv apt-get install -y "${PACKAGES[@]}"
      rm -rf "$tmp"
      ;;
    arch)
      warn "Arch/Manjaro 的包在 AUR(pinshuo-$fe$([ "$OPT_WITH_UI" = 1 ] && echo '、pinshuo-ui')),本脚本不调用 AUR 助手,跳过前端。后端已装好:用 AUR 助手装,例如 yay -S pinshuo-$fe。"
      return 0
      ;;
    *)
      warn "不认识的发行版($(os_field ID)),跳过前端。后端已装好。支持:Fedora 44+、Debian 13+、Ubuntu 25.04+。"
      return 0
      ;;
  esac
  FRONTEND_INSTALLED=$fe
}

FRONTEND_INSTALLED=""

frontend_next_steps() {
  case "$1" in
    fcitx5) cat <<'EOF'
下一步(前端):
  1. 注销再登录:让 fcitx5 重新加载插件,并读到 PINSHUO_GATEWAY_ADDR(KDE Wayland 上不要直接 kill fcitx5,会丢失输入)
  2. 在 fcitx5 配置里把「拼说」加进输入法列表,切过去在任意文本框输入 nihao,应该出现「你好」
  3. 打不出候选:pinshuo-install doctor;重启后要自动起后端:pinshuo-install autostart on
EOF
      ;;
    ibus) cat <<'EOF'
下一步(前端):
  1. 注销再登录(或在读得到 PINSHUO_GATEWAY_ADDR 的环境里运行 ibus restart)
  2. 在系统的输入法设置里添加「拼说」,切过去在任意文本框输入 nihao,应该出现「你好」
  3. 打不出候选:pinshuo-install doctor;重启后要自动起后端:pinshuo-install autostart on
EOF
      ;;
  esac
}

# ---------- 脚本本身、自启动 ----------

install_self() {
  step "安装命令 pinshuo-install"
  if [ "$DRY_RUN" = 1 ]; then say "[dry-run] 安装脚本到 $BIN"; return 0; fi
  mkdir -p "$BIN_DIR"
  if [ -n "$SELF" ] && [ -f "$SELF" ]; then
    [ "$(readlink -f "$SELF")" = "$(readlink -f "$BIN" 2>/dev/null || true)" ] || install -m 0755 "$SELF" "$BIN"
  else
    # 经 curl | bash 运行时没有脚本文件,从发布里再取一份(同一个版本)。
    local url="$REPO_URL/releases/latest/download/pinshuo-install.sh"
    [ "$DEFAULT_VERSION" = latest ] || url="$REPO_URL/releases/download/v$DEFAULT_VERSION/pinshuo-install.sh"
    if curl -fsSL "$url" -o "$BIN.tmp"; then
      chmod 0755 "$BIN.tmp" && mv -f "$BIN.tmp" "$BIN"
    else
      rm -f "$BIN.tmp"
      warn "没能下载脚本($url),没有安装 pinshuo-install 命令。重新下载后运行 bash pinshuo-install.sh install 即可。"
      return 0
    fi
  fi
  say "已装到 $BIN"
  case ":$PATH:" in *":$BIN_DIR:"*) ;; *) say "注意: $BIN_DIR 不在 PATH 里,需要时用完整路径,或把它加进 PATH。" ;; esac
}

installed_command() {
  if [ -x "$BIN" ]; then echo "$BIN"
  elif [ -n "$SELF" ] && [ -f "$SELF" ]; then readlink -f "$SELF"
  else return 1
  fi
}

cmd_autostart() {
  local action="${1:-status}"
  need_linux
  case "$action" in
    on)
      local cmd
      cmd=$(installed_command) || die "没有找到已安装的 pinshuo-install 命令。先运行 install。"
      systemd_user_ok || die "这台机器没有可用的 systemd 用户会话,不能自启动。"
      if [ "$DRY_RUN" = 1 ]; then say "[dry-run] 写 $UNIT_FILE 并 systemctl --user enable"; return 0; fi
      mkdir -p "$UNIT_DIR"
      cat >"$UNIT_FILE" <<EOF
[Unit]
Description=拼说:Gateway 和万象后端(podman 或 docker 容器)
Documentation=$REPO_URL

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=$cmd up --quiet
ExecStop=$cmd down --quiet
TimeoutStartSec=600

[Install]
WantedBy=default.target
EOF
      systemctl --user daemon-reload
      systemctl --user enable "$UNIT_NAME"
      say "已开启:登录后自动启动。关闭用 pinshuo-install autostart off。"
      ;;
    off)
      if [ -f "$UNIT_FILE" ]; then
        if [ "$DRY_RUN" = 1 ]; then say "[dry-run] systemctl --user disable $UNIT_NAME 并删 $UNIT_FILE"; return 0; fi
        systemctl --user disable "$UNIT_NAME" >/dev/null 2>&1 || true
        rm -f "$UNIT_FILE"
        systemctl --user daemon-reload 2>/dev/null || true
      fi
      say "已关闭自动启动。"
      ;;
    status)
      if [ -f "$UNIT_FILE" ]; then
        say "自启动:已配置($UNIT_FILE),$(systemctl --user is-enabled "$UNIT_NAME" 2>/dev/null || echo 未启用)"
      else
        say "自启动:未开启(pinshuo-install autostart on)"
      fi
      ;;
    *) die "autostart 的参数是 on、off 或 status" ;;
  esac
}

# ---------- install / uninstall / doctor / version ----------

OPT_AUTOSTART=0
OPT_PURGE=0
OPT_SAVE=0

cmd_install() {
  need_runtime
  [ "$DRY_RUN" = 1 ] && say "(--dry-run:下面只打印命令,不执行)"
  step "环境"
  say "$RT: $("$RT" --version)$([ "$RT_ROOTLESS" = 1 ] && echo ',rootless');镜像版本: $([ "$LOCAL" = 1 ] && echo 本机构建 || echo "$VERSION")"
  install_self
  cmd_data
  cmd_up
  save_config
  setup_gateway_env
  install_frontend
  [ "$OPT_AUTOSTART" = 1 ] && cmd_autostart on
  step "完成"
  [ "$DRY_RUN" = 1 ] || say "Gateway 和万象后端: $(container_running "$GATEWAY_CONTAINER" && container_running "$BACKEND_CONTAINER" && echo 运行中 || echo 未运行)"
  [ -n "$FRONTEND_INSTALLED" ] && frontend_next_steps "$FRONTEND_INSTALLED"
  say "常用命令: pinshuo-install status | doctor | logs wanxiang -f | down | update | autostart on"
  say "想用自己的万象数据: pinshuo-install restart --wanxiang-dir <目录>(加 --save 就记住,以后 up、update 和自启动都用它)"
  say "语音识别后端不在这里,见 $REPO_URL/blob/main/deploy/README.md 的「一键部署」一节。"
}

cmd_uninstall() {
  need_runtime
  step "卸载"
  stop_and_remove
  act rm -f "$RUN_DIR/gateway.sock" "$RUN_DIR/wanxiang.sock"
  cmd_autostart off
  act rm -f "$BIN" "$ENV_FILE"
  act rm -rf "$CONFIG_DIR"
  if systemd_user_ok; then act systemctl --user unset-environment PINSHUO_GATEWAY_ADDR || true; fi
  if [ "$OPT_PURGE" = 1 ]; then
    if data_ours; then
      act rm -rf "$WANXIANG_DIR"
      say "已删除万象数据和用户词库: $WANXIANG_DIR"
    elif [ -d "$WANXIANG_DIR" ]; then
      say "没有删 $WANXIANG_DIR:里面的数据不是本脚本下载的(没有 $DATA_MARKER),请自己处理。"
    fi
    act "$RT" rmi -f "$GATEWAY_IMAGE" "$BACKEND_IMAGE" >/dev/null 2>&1 || true
    say "已删除镜像。"
  else
    say "保留了万象数据和用户词库 $WANXIANG_DIR 和镜像。要一起删: pinshuo-install uninstall --purge"
  fi
  case "$(os_family)" in
    fedora) say "前端要自己卸: sudo dnf remove 'pinshuo-*'" ;;
    debian) say "前端要自己卸: sudo apt remove 'pinshuo-*'" ;;
  esac
}

cmd_frontend() {
  need_linux
  [ "$DRY_RUN" = 1 ] && say "(--dry-run:下面只打印命令,不执行)"
  # 前端装在本机,Gateway 在不在都不影响;但前端要的地址要先定下来。
  setup_gateway_env
  install_frontend
  [ -z "$FRONTEND_INSTALLED" ] || frontend_next_steps "$FRONTEND_INSTALLED"
  return 0
}

cmd_version() {
  say "脚本默认版本: $DEFAULT_VERSION"
  say "后端镜像: $BACKEND_IMAGE"
  say "Gateway 镜像: $GATEWAY_IMAGE"
  say "万象数据: rime_wanxiang $WANXIANG_VERSION($WANXIANG_DIR)"
}

DOCTOR_FAIL=0
check() { # check <名称> <命令...>:命令成功就是通过
  local name="$1"; shift
  if "$@" >/dev/null 2>&1; then printf '  [通过] %s\n' "$name"; else printf '  [失败] %s\n' "$name"; DOCTOR_FAIL=1; return 1; fi
}
hint() { printf '         → %s\n' "$*"; }

pkg_installed() {
  { command -v rpm >/dev/null 2>&1 && rpm -q "$1" >/dev/null 2>&1; } \
    || { command -v dpkg >/dev/null 2>&1 && dpkg -s "$1" >/dev/null 2>&1; }
}

cmd_doctor() {
  need_linux
  echo "环境"
  # 两个都没装时 detect_runtime 会退出;doctor 要报告而不是退出。
  if [ -n "$RUNTIME_SETTING" ] || command -v podman >/dev/null 2>&1 || command -v docker >/dev/null 2>&1; then detect_runtime; else RT=podman; fi
  check "容器运行时已安装($RT)" command -v "$RT" || hint "$(runtime_install_hint);要用另一个运行时就加 --runtime podman 或 --runtime docker"
  if command -v "$RT" >/dev/null 2>&1; then
    case "$RT" in
      podman)
        check "podman 是 rootless" test "$(podman info --format '{{.Host.Security.Rootless}}' 2>/dev/null)" = true \
          || hint "用普通用户运行,并确认 /etc/subuid、/etc/subgid 里有这个用户"
        ;;
      docker)
        check "能连上 docker 守护进程" docker info || hint "守护进程没有运行,或当前用户没有权限(加入 docker 组后重新登录,或改用 rootless docker)"
        ;;
    esac
  fi
  check "不是 root 用户" test "$(id -u)" != 0 || hint "用普通用户运行"
  check "socket 目录存在($RUN_DIR)" test -d "$RUN_DIR" || hint "pinshuo-install up 会创建它;重启后它会消失,需要重新 up(autostart on 可以自动做)"
  check "万象数据在($WANXIANG_DIR/$SCHEMA.schema.yaml)" test -f "$WANXIANG_DIR/$SCHEMA.schema.yaml" || hint "pinshuo-install data 下载万象数据,或用 --wanxiang-dir 指向自己的"

  echo "容器"
  local c
  for c in "$BACKEND_CONTAINER" "$GATEWAY_CONTAINER"; do
    check "$c 在运行" container_running "$c" || hint "pinshuo-install up;已经 up 的话看日志: pinshuo-install logs"
  done
  check "gateway.sock 存在" test -S "$RUN_DIR/gateway.sock" || hint "Gateway 没起来,或 socket 目录不是默认的(PINSHUO_RUN_DIR)"
  if container_running "$GATEWAY_CONTAINER"; then
    check "Gateway 可连" gateway_ok || hint "pinshuo-install logs gateway"
  fi
  if container_running "$BACKEND_CONTAINER"; then
    check "万象后端健康" backend_ok || {
      hint "刚启动的话,第一次要部署万象方案,等一两分钟再试"
      hint "一直不行:pinshuo-install logs wanxiang"
    }
  fi

  echo "前端"
  local found=0 fe
  for fe in fcitx5 ibus; do
    if pkg_installed "pinshuo-$fe-pinyin"; then found=1; echo "  [通过] 已装 pinshuo-$fe-pinyin"; fi
  done
  if [ "$found" = 0 ]; then
    echo "  [失败] 没有找到前端包"
    hint "pinshuo-install frontend --frontend fcitx5(或 ibus)"
    DOCTOR_FAIL=1
  fi
  check "写了 PINSHUO_GATEWAY_ADDR($ENV_FILE)" grep -q "^PINSHUO_GATEWAY_ADDR=unix:$RUN_DIR/gateway.sock\$" "$ENV_FILE" \
    || hint "pinshuo-install frontend 会写它;写完要注销再登录,正在运行的 fcitx5、IBus 读不到新环境"
  if [ -n "${PINSHUO_GATEWAY_ADDR:-}" ]; then
    echo "  当前 shell 里 PINSHUO_GATEWAY_ADDR=$PINSHUO_GATEWAY_ADDR"
  fi

  echo "其他"
  cmd_autostart status | sed 's/^/  /'
  if [ "$DOCTOR_FAIL" = 0 ]; then echo "一切正常。"; else echo "有问题,按上面的提示处理。"; fi
  return "$DOCTOR_FAIL"
}

# ---------- 参数 ----------

OPT_RUNTIME="" OPT_VERSION="" OPT_WANXIANG_DIR="" OPT_GATEWAY_CONFIG="" OPT_SCHEMA="" OPT_LOCAL=""
CMD="" ARGS=()

usage() {
  if [ -n "$SELF" ] && [ -f "$SELF" ]; then
    sed -n '2,/^set -euo/p' "$SELF" | sed '$d' | sed 's/^# \{0,1\}//'
  else
    echo "用法: pinshuo-install.sh <install|frontend|data|up|down|restart|status|logs|doctor|update|build|autostart|uninstall|version> [选项]"
    echo "完整说明: $REPO_URL/blob/main/deploy/README.md"
  fi
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    # logs 后面的参数原样交给容器运行时的 logs(例如 -f、--tail 50)。
    if [ "$CMD" = logs ]; then ARGS+=("$@"); break; fi
    case "$1" in
      -h|--help) usage; exit 0 ;;
      --runtime) [ "$#" -ge 2 ] || die "--runtime 缺少参数"; OPT_RUNTIME="$2"; shift 2 ;;
      --runtime=*) OPT_RUNTIME="${1#*=}"; shift ;;
      --frontend) [ "$#" -ge 2 ] || die "--frontend 缺少参数"; OPT_FRONTEND="$2"; shift 2 ;;
      --frontend=*) OPT_FRONTEND="${1#*=}"; shift ;;
      --with-voice) OPT_WITH_VOICE=1; shift ;;
      --with-ui) OPT_WITH_UI=1; shift ;;
      --version) [ "$#" -ge 2 ] || die "--version 缺少参数"; OPT_VERSION="${2#v}"; shift 2 ;;
      --version=*) OPT_VERSION="${1#*=}"; OPT_VERSION="${OPT_VERSION#v}"; shift ;;
      --wanxiang-dir) [ "$#" -ge 2 ] || die "--wanxiang-dir 缺少参数"; OPT_WANXIANG_DIR="$2"; shift 2 ;;
      --wanxiang-dir=*) OPT_WANXIANG_DIR="${1#*=}"; shift ;;
      --schema) [ "$#" -ge 2 ] || die "--schema 缺少参数"; OPT_SCHEMA="$2"; shift 2 ;;
      --schema=*) OPT_SCHEMA="${1#*=}"; shift ;;
      --gateway-config) [ "$#" -ge 2 ] || die "--gateway-config 缺少参数"; OPT_GATEWAY_CONFIG="$2"; shift 2 ;;
      --gateway-config=*) OPT_GATEWAY_CONFIG="${1#*=}"; shift ;;
      --no-data) OPT_NO_DATA=1; shift ;;
      --refresh-data) OPT_REFRESH_DATA=1; shift ;;
      --local) OPT_LOCAL=1; shift ;;
      --autostart) OPT_AUTOSTART=1; shift ;;
      --purge) OPT_PURGE=1; shift ;;
      --save) OPT_SAVE=1; shift ;;
      --no-wait) NO_WAIT=1; shift ;;
      --quiet) QUIET=1; shift ;;
      --dry-run) DRY_RUN=1; shift ;;
      --) shift; ARGS+=("$@"); break ;;
      -*) die "不认识的选项: $1(--help 看用法)" ;;
      *) if [ -z "$CMD" ]; then CMD="$1"; else ARGS+=("$1"); fi; shift ;;
    esac
  done
}

main() {
  parse_args "$@"
  [ -n "$CMD" ] || { usage; exit 2; }
  load_config
  resolve_settings
  case "$CMD" in
    install) cmd_install ;;
    frontend) cmd_frontend ;;
    data) if [ "$OPT_REFRESH_DATA" = 1 ]; then cmd_data refresh; else cmd_data; fi ;;
    up) cmd_up ;;
    down) cmd_down ;;
    restart) cmd_restart ;;
    status) cmd_status ;;
    logs) cmd_logs "${ARGS[@]+"${ARGS[@]}"}" ;;
    doctor) cmd_doctor ;;
    update) cmd_update ;;
    build) cmd_build ;;
    autostart) cmd_autostart "${ARGS[0]:-status}" ;;
    uninstall) cmd_uninstall ;;
    version) cmd_version ;;
    help) usage ;;
    *) die "不认识的命令: $CMD(--help 看用法)" ;;
  esac
  case "$CMD" in up|restart) [ "$OPT_SAVE" = 1 ] && save_config ;; esac
  return 0
}

main "$@"
