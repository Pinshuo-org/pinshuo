#!/usr/bin/env bash
#
# 拼说容器编排脚本(rootless podman,不依赖 podman.socket 或 docker-compose)。
# 用法: bash deploy/pinshuo.sh <build|up|down|status|logs|probe> [选项]

set -euo pipefail

DEPLOY_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$DEPLOY_DIR/.." && pwd)

GATEWAY_IMAGE=${PINSHUO_GATEWAY_IMAGE:-pinshuo-gateway:local}
DOUBAO_IMAGE=${PINSHUO_DOUBAO_IMAGE:-pinshuo-backend-doubao:local}
GATEWAY_CONTAINER=${PINSHUO_GATEWAY_CONTAINER:-pinshuo-gateway}
# 决策事件收集服务(tools/pinshuo-collector,决策 0049):从 Gateway 的导出服务拉事件,写成按天分文件的 JSON Lines。
# 只有 gateway.toml 里写了 export_listen(导出开着)而且镜像在时才启动;导出 socket 固定叫 export.sock,和 Gateway 在同一个共享目录里。
COLLECTOR_IMAGE=${PINSHUO_COLLECTOR_IMAGE:-pinshuo-collector:local}
COLLECTOR_CONTAINER=${PINSHUO_COLLECTOR_CONTAINER:-pinshuo-collector}
DOUBAO_CONTAINER=${PINSHUO_DOUBAO_CONTAINER:-pinshuo-doubao}
# 记录中心(records/,决策 0050):只读收集服务的数据目录,按天统计输入输出,给 API 和统计页面。随收集服务一起起(导出开着、镜像在才启动)。
# 端口只发布到宿主回环;本机 Traefik(localcool)在 docker 容器里,到不了宿主的回环,所以再发布一份到 docker0 的地址(决策 0050 第 7 条)。
RECORDS_IMAGE=${PINSHUO_RECORDS_IMAGE:-pinshuo-records:local}
RECORDS_CONTAINER=${PINSHUO_RECORDS_CONTAINER:-pinshuo-records}
RECORDS_PORT=${PINSHUO_RECORDS_PORT:-8787}
RECORDS_PROXY_BIND=${PINSHUO_RECORDS_PROXY_BIND:-auto}
# 万象拼音后端(librime + 万象方案,决策 0010):可选的第二个拼音提供者,在 gateway.toml 里用 pinyin_engines 启用。
WANXIANG_IMAGE=${PINSHUO_WANXIANG_IMAGE:-pinshuo-backend-wanxiang:local}
WANXIANG_CONTAINER=${PINSHUO_WANXIANG_CONTAINER:-pinshuo-wanxiang}
# 语音引擎:sensevoice funasr qwen azure xunfei。每个引擎一个容器,识别服务和适配后端在同一个容器里
# (backends/asr/services/,xunfei 用自己的 Containerfile,其余用 ENGINE 构建参数选引擎),宿主机上不需要任何识别服务。
# 每个引擎一个镜像 pinshuo-backend-asr-<引擎>:local,可用 PINSHUO_ASR_<引擎大写>_IMAGE 覆盖。
# 容器名为 pinshuo-asr-<引擎标识>,Gateway 配置里的后端 id 与引擎标识相同。
ASR_ENGINES="sensevoice funasr qwen azure xunfei"
# 默认启动的顺序(Gateway 的优先级来自 gateway.toml 的 speech_engines,与此无关)。
ASR_ENGINES_DEFAULT="sensevoice funasr azure xunfei qwen"

UID_NUM=$(id -u)
DEFAULT_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$UID_NUM}
DEFAULT_DATA_DIR=${XDG_DATA_HOME:-$HOME/.local/share}

RUN_DIR=${PINSHUO_RUN_DIR:-$DEFAULT_RUNTIME_DIR/pinshuo}
GATEWAY_CONFIG=${PINSHUO_GATEWAY_CONFIG:-$DEPLOY_DIR/gateway.toml}
PREFIX_DIR=${PINSHUO_PREFIX:-$DEFAULT_DATA_DIR/pinshuo/prefix}
BRIDGE_EXE=${PINSHUO_BRIDGE:-$DEFAULT_DATA_DIR/pinshuo/bridge.exe}
PULSE_SOCKET=${PINSHUO_PULSE_SOCKET:-$DEFAULT_RUNTIME_DIR/pulse/native}
# 多引擎选择记录("选中率"条的数据)放在宿主机的这个目录,容器重建后历史还在(gateway.toml 里 speech_history 指向容器内的挂载点)。
HISTORY_DIR=${PINSHUO_HISTORY_DIR:-$DEFAULT_DATA_DIR/pinshuo/history}
# 收集服务的事件文件和游标目录(0700,容器内用户是 uid 1000)。事件里有拼音字母、候选和选中的文字,不要放进会同步或外发的目录。
COLLECTOR_DIR=${PINSHUO_COLLECTOR_DIR:-$DEFAULT_DATA_DIR/pinshuo/collector}
# 已容器化引擎的模型目录(只读挂进容器的 /models;模型不进镜像)。可用 PINSHUO_<引擎大写>_MODEL_DIR 覆盖。
SENSEVOICE_MODEL_DIR=${PINSHUO_SENSEVOICE_MODEL_DIR:-$DEFAULT_DATA_DIR/local-asr-service/models/sense-voice}
FUNASR_MODEL_DIR=${PINSHUO_FUNASR_MODEL_DIR:-$DEFAULT_DATA_DIR/funasr-asr-service/models/funasr-nano-int8}
QWEN_MODEL_DIR=${PINSHUO_QWEN_MODEL_DIR:-$DEFAULT_DATA_DIR/qwen-asr-service/models/qwen3-asr-0.6b}
# azure 没有模型,要的是密钥和词表:密钥目录里要有 credentials.env(只读挂到容器的 $XDG_CONFIG_HOME/azure-speech-service,
# 密钥不进镜像);词表目录(短语提示,有 voice-terms/、hotwords/)可选,不存在就不挂,识别照常只是没有短语表。
AZURE_CONFIG_DIR=${PINSHUO_AZURE_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/azure-speech-service}
# 词表目录(热词 hotwords/、语音术语 voice-terms/,决策 0008):Gateway 用它做本地替换并下发给声明了词表能力的后端,
# azure 在没收到 Gateway 的词表之前也读它。默认用拼说自己的目录;它还不存在而台阶输入法的词表目录存在时,共用台阶的。
if [ -n "${PINSHUO_VOCABULARY_DIR:-}" ]; then
  VOCABULARY_DIR=$PINSHUO_VOCABULARY_DIR
elif [ ! -d "$DEFAULT_DATA_DIR/pinshuo/vocabulary" ] && [ -d "$DEFAULT_DATA_DIR/taijie-ime/vocabulary" ]; then
  VOCABULARY_DIR=$DEFAULT_DATA_DIR/taijie-ime/vocabulary
else
  VOCABULARY_DIR=$DEFAULT_DATA_DIR/pinshuo/vocabulary
fi
# 设置目录(设置面板和 `pinshuo config` 写的文件,决策 0051):Gateway 只读挂到 /settings,只读里面的 engine-restart-times、
# engine-restart-engines,到点让引擎容器里的监督程序重启引擎进程。目录不存在就不挂,没有定时重启。
SETTINGS_DIR=${PINSHUO_SETTINGS_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/pinshuo}
# 万象数据目录:一份万象方案的专用拷贝(wanxiang.schema.yaml、lua/、wanxiang-lts-zh-hans.gram、*.custom.yaml),
# 可写挂到容器的 /var/lib/pinshuo/wanxiang:部署产物 build/ 和用户词库(librime 会学习你的选词)写在里面。
# 不要指向正在用的 Rime 目录。里面没有 wanxiang.schema.yaml 时不启动万象容器。
WANXIANG_DIR=${PINSHUO_WANXIANG_DIR:-$DEFAULT_DATA_DIR/pinshuo/wanxiang}
# 其他 Rime 方案样例:雾凇(rime-ice)、白霜(rime-frost)。和万象同一份后端镜像,只换数据目录、方案标识、引擎标识和排位,
# 每个方案一个容器、一个套接字(<id>.sock)。数据目录也是可写的专用拷贝,里面有 <方案>.schema.yaml 才启动;
# 用 backends/wanxiang/scripts/prepare-rime-data.sh 取数据。可用 PINSHUO_RIME_ICE_DIR、PINSHUO_RIME_FROST_DIR 指定目录。
RIME_VARIANTS="rime-ice rime-frost"
# 青简(backends/qingjian,原型)和 libime(backends/libime,原型):各自一个镜像、一个容器,数据在镜像里
# (青简是样例词库,libime 是 Fedora 的 libime-data),不需要挂数据目录。镜像在才启动。
# 它们不在 `build all` 里:青简的构建要按 QINGJIAN_REF 取源码(第一次要联网),libime 要装 C++ 工具链。用 `build qingjian`、`build libime` 构建。
QINGJIAN_IMAGE=${PINSHUO_QINGJIAN_IMAGE:-pinshuo-backend-qingjian:local}
LIBIME_IMAGE=${PINSHUO_LIBIME_IMAGE:-pinshuo-backend-libime:local}
PROTO_PROTOTYPES="qingjian libime"
# 青简的真词库目录:里面有 dict.qj 就只读挂到容器的 /data 并用它(没有就用镜像里的样例词库)。
# 取法:在 backends/qingjian-src 里运行 tools/release/dicts-fetch.py,再把 data/generated/dict.qj 复制到这个目录。
QINGJIAN_DICT_DIR=${PINSHUO_QINGJIAN_DICT_DIR:-$DEFAULT_DATA_DIR/pinshuo/qingjian}
prototype_image() { case "$1" in qingjian) printf '%s\n' "$QINGJIAN_IMAGE" ;; libime) printf '%s\n' "$LIBIME_IMAGE" ;; esac; }
prototype_container() { printf 'pinshuo-%s\n' "$1"; }
RIME_ICE_DIR=${PINSHUO_RIME_ICE_DIR:-$DEFAULT_DATA_DIR/pinshuo/rime-ice}
RIME_FROST_DIR=${PINSHUO_RIME_FROST_DIR:-$DEFAULT_DATA_DIR/pinshuo/rime-frost}
rime_variant_dir() { case "$1" in rime-ice) printf '%s\n' "$RIME_ICE_DIR" ;; rime-frost) printf '%s\n' "$RIME_FROST_DIR" ;; esac; }
rime_variant_schema() { case "$1" in rime-ice) printf 'rime_ice\n' ;; rime-frost) printf 'rime_frost\n' ;; esac; }
# 拼音优先级(数字越小越优先):万象 20,白霜 22,雾凇 24,见决策 0029 的排位表。
rime_variant_priority() { case "$1" in rime-frost) printf '22\n' ;; rime-ice) printf '24\n' ;; esac; }
rime_variant_container() { printf 'pinshuo-%s\n' "$1"; }
# xunfei 的基础镜像:用户在本机自己构建的讯飞运行时镜像;安装包是专有软件,不在本仓库里,本仓库也不写怎么构建(讯飞的适配代码在私有仓库 pinshuo-ime-adapters)。
XUNFEI_RUNTIME_IMAGE=${PINSHUO_XUNFEI_RUNTIME_IMAGE:-localhost/taijie-xunfei-runtime:2.0.51}

ENGINE_REL="drive_c/Doubao/versions/v1.1.1.12/ImeService.exe"

# 商业授权输入法(豆包、讯飞、搜狗)的适配代码不在本仓库里,在私有仓库 pinshuo-ime-adapters(见 AGENTS.md)。
# 默认认为它与本仓库相邻检出(mono 里是 repos/pinshuo-ime-adapters),可用 PINSHUO_ADAPTERS_DIR 指定。
# 没有这个检出时,对应的构建和启动就跳过(或明说没有),不影响 Gateway 和开源后端。
ADAPTERS_ROOT=${PINSHUO_ADAPTERS_DIR:-$ROOT/../pinshuo-ime-adapters}
DOUBAO_SRC=backends/doubao/Containerfile
XUNFEI_SRC=backends/asr/services/xunfei/Containerfile
have_source() { [ -f "$ADAPTERS_ROOT/$1" ]; }
SOCK_PATH_MAX=107

# 长时间运行的自清洁:每个容器都带内存上限、失败重启、日志大小上限和健康检查。
#  - 内存上限(swap 与内存相等,不拿交换空间兜底):后端泄漏时只有这一个容器被杀,由重启策略拉起,Gateway 会自己重连,不拖垮整机。
#    数值只在 limits.env 里(本仓库管开源后端和 Gateway,pinshuo-ime-adapters 的 deploy/limits.env 管商业后端),
#    依据是实测的 cgroup 峰值;compose.yaml 用同样的默认值,`bash deploy/tests/check-limits.sh` 检查两边一致。
#    单次覆盖:环境变量 PINSHUO_MEM_<角色大写,- 换成 _>,例如 PINSHUO_MEM_RIME_ICE=2g。
#  - 日志用 k8s-file 驱动,单个容器日志超过 PINSHUO_LOG_MAX_SIZE(默认 10mb)就截断旧内容;journald 驱动不认 max-size,所有容器共用一份全局额度。
#    用 `bash deploy/pinshuo.sh logs <名字>`(即 podman logs)看日志,不再走 journalctl。
#  - 健康检查:镜像里的 pinshuo-healthcheck 调后端的 GetHealth(Gateway 只检查 socket 可连)。exec 形式,不经 shell(万象、Gateway 的镜像没有 shell)。
#    连续 3 次(约 90 秒)不健康,podman 按 PINSHUO_HEALTH_ON_FAILURE 处理:restart(默认,重启容器)、kill、stop 或 none(只标记)。
#    start-period 内的失败不计入,Wine 类后端的首次启动要几十秒。缺依赖(没挂前缀、没有方案数据)算健康,免得无谓重启。
#    镜像没有 pinshuo-healthcheck 时(旧镜像)不加健康检查,重新 build 后才有。
LOG_MAX_SIZE=${PINSHUO_LOG_MAX_SIZE:-10mb}
HEALTH_ON_FAILURE=${PINSHUO_HEALTH_ON_FAILURE:-restart}
HEALTH_BIN=/usr/local/bin/pinshuo-healthcheck
LIMITS_FILES=("$DEPLOY_DIR/limits.env" "$ADAPTERS_ROOT/deploy/limits.env")

# limits_lookup <角色>:在 limits.env 里找角色的值(去掉注释和空白),没有就什么也不输出。
limits_lookup() {
  local f
  for f in "${LIMITS_FILES[@]}"; do
    [ -f "$f" ] || continue
    awk -F= -v role="$1" '{ sub(/#.*/, ""); gsub(/[ \t]/, "") } $1 == role && $2 != "" { print $2; exit }' "$f"
  done | head -n 1
}

# mem_limit_for <角色>:环境变量 > limits.env 的角色 > limits.env 的 default > 1g。值必须是 podman 的写法(数字加 k、m、g)。
mem_limit_for() {
  local var value
  var=PINSHUO_MEM_$(printf '%s' "$1" | tr 'a-z-' 'A-Z_')
  value=${!var:-}
  [ -n "$value" ] || value=$(limits_lookup "$1")
  [ -n "$value" ] || value=$(limits_lookup default)
  [ -n "$value" ] || value=1g
  case "$value" in
    *[!0-9kKmMgG]*|"") die_usage "内存上限写法不对: $1=$value(要写成 512m、1g 这样)" ;;
  esac
  printf '%s\n' "$value"
}

# health_start_period <角色>:首次启动要多久才算失败(秒)。
health_start_period() {
  case "$1" in
    gateway) printf '20s\n' ;;
    qingjian|libime) printf '30s\n' ;;
    wanxiang|rime-ice|rime-frost|azure) printf '60s\n' ;;
    *) printf '120s\n' ;;
  esac
}

# runtime_opts <角色> [镜像]:把该容器的限制参数放进数组 RUNTIME_OPTS。
# 镜像给了就检查里面有没有 pinshuo-healthcheck,没有就不加健康检查。socket 名等于角色名(gateway 是 gateway.sock)。
runtime_opts() {
  local role=$1 image=${2:-} mem check
  mem=$(mem_limit_for "$role")
  RUNTIME_OPTS=(--memory "$mem" --memory-swap "$mem" --restart on-failure --log-driver k8s-file --log-opt "max-size=$LOG_MAX_SIZE")
  if [ -n "$image" ] && image_has_healthcheck "$image"; then
    if [ "$role" = gateway ]; then
      check="[\"CMD\",\"$HEALTH_BIN\",\"--connect-only\",\"/run/pinshuo/$role.sock\"]"
    else
      check="[\"CMD\",\"$HEALTH_BIN\",\"/run/pinshuo/$role.sock\"]"
    fi
    RUNTIME_OPTS+=(--health-cmd "$check" --health-interval 30s --health-timeout 5s --health-retries 3
      --health-start-period "$(health_start_period "$role")" --health-on-failure "$HEALTH_ON_FAILURE")
  fi
}

# image_has_healthcheck <镜像>:镜像里有健康检查程序。结果按镜像缓存,一次 up 里同一镜像只看一次。
declare -A HEALTH_IMAGE_CACHE=()
image_has_healthcheck() {
  local image=$1
  if [ -z "${HEALTH_IMAGE_CACHE[$image]:-}" ]; then
    if podman run --rm --entrypoint "$HEALTH_BIN" "$image" --help >/dev/null 2>&1; then
      HEALTH_IMAGE_CACHE[$image]=yes
    else
      HEALTH_IMAGE_CACHE[$image]=no
      printf '提示: 镜像 %s 里没有 %s,不加健康检查(重新 build 后才有)\n' "$image" "$HEALTH_BIN" >&2
    fi
  fi
  [ "${HEALTH_IMAGE_CACHE[$image]}" = yes ]
}

usage() {
  cat <<'USAGE'
用法: bash deploy/pinshuo.sh <命令> [参数]

命令:
  build [all|gateway|collector|records|doubao|wanxiang|qingjian|libime|asr|asr-<引擎>]   构建镜像(默认 all,不含 qingjian、libime 两个原型、collector 收集服务和 records 记录中心;asr 构建全部语音镜像,asr-sensevoice、asr-funasr、asr-qwen、asr-azure、asr-xunfei 只构建一个)
  up [--gateway-only]          启动容器编排(--gateway-only 只启动 Gateway,不启动任何后端)
  down                         停止并清理容器,以及遗留的 Unix socket
  status                       查看容器状态与 socket 通路
  restart-records              只重启记录中心(重新构建镜像之后用,不动 Gateway 和后端)
  restart-asr <引擎...>        只重启指定的语音引擎容器(配合 PINSHUO_AUDIO_INPUT=1 切换成 Gateway 推音频,先升级 Gateway)
  logs <gateway|collector|records|doubao|wanxiang|rime-ice|rime-frost|qingjian|libime|引擎标识>  查看容器日志
  probe [后端 id ...] [-- 校验程序选项]  用 tools/pinshuo-probe 校验 Gateway 配置里登记的后端(不给 id 就全部;socket 不存在的跳过)。
                               按后端类型带上期望的特性(例如 xunfei 要求 exclusive)。语音检查会按下并松开录音键,
                               请在没人使用输入法时跑;识别服务不会因此被改配置。退出码:0 全部通过,1 有失败,2 参数无效

常用环境变量:
  PINSHUO_RUN_DIR         共享 socket 目录(默认 $XDG_RUNTIME_DIR/pinshuo)
  PINSHUO_GATEWAY_CONFIG  Gateway 配置路径(默认 deploy/gateway.toml)
  PINSHUO_PREFIX          豆包后端的本机运行数据目录(默认 $XDG_DATA_HOME/pinshuo/prefix)
  PINSHUO_BRIDGE          豆包后端的本机辅助程序路径(默认 $XDG_DATA_HOME/pinshuo/bridge.exe)
  PINSHUO_PULSE_SOCKET    PulseAudio/PipeWire 套接字(默认 $XDG_RUNTIME_DIR/pulse/native)
  PINSHUO_AUDIO_INPUT     设为 1:语音识别容器(sensevoice、funasr、qwen、azure、xunfei)不再挂音频 socket,音频由 Gateway 推来(决策 0045;Gateway 须已升级)。
                          Gateway 自己:默认宿主机有音频 socket 就挂给它(决策 0048),设为 0 明确不挂,设为 1 时 socket 不存在会报错
  PINSHUO_HISTORY_DIR     多引擎选择记录目录(默认 $XDG_DATA_HOME/pinshuo/history)
  PINSHUO_GATEWAY_IMAGE   Gateway 镜像(默认 pinshuo-gateway:local)
  PINSHUO_COLLECTOR_IMAGE 决策事件收集服务镜像(默认 pinshuo-collector:local),gateway.toml 里开了 export_listen 且镜像在才启动;
                          PINSHUO_COLLECTOR_DIR 是事件文件目录(默认 $XDG_DATA_HOME/pinshuo/collector,权限 0700),用 build collector 构建
  PINSHUO_RECORDS_IMAGE   记录中心镜像(默认 pinshuo-records:local),随收集服务一起启动,用 build records 构建;
                          浏览器打开 http://127.0.0.1:$PINSHUO_RECORDS_PORT(默认 8787)。PINSHUO_RECORDS_PROXY_BIND 是给本机反向代理的第二个发布地址:
                          auto(默认,docker0 有地址就用它)、off(不发布)或一个地址
  PINSHUO_DOUBAO_IMAGE    豆包后端镜像(默认 pinshuo-backend-doubao:local)
  PINSHUO_WANXIANG_IMAGE  万象拼音后端镜像(默认 pinshuo-backend-wanxiang:local)
  PINSHUO_WANXIANG_DIR    万象数据目录,可写(默认 $XDG_DATA_HOME/pinshuo/wanxiang);里面有 wanxiang.schema.yaml 才启动万象。
                          启动后还要在 gateway.toml 里登记并用 pinyin_engines 启用,见 backends/wanxiang/README.md
  PINSHUO_WANXIANG_AUTO_PHRASE  保留无感造词过滤器(true/false,默认 false);改值后重建容器。
  PINSHUO_RIME_ICE_DIR    雾凇数据目录,可写(默认 $XDG_DATA_HOME/pinshuo/rime-ice);里面有 rime_ice.schema.yaml 才启动 rime-ice,
                          用同一个万象镜像。PINSHUO_RIME_FROST_DIR(默认 .../rime-frost,rime_frost.schema.yaml)是白霜。
                          数据用 backends/wanxiang/scripts/prepare-rime-data.sh 准备
  PINSHUO_QINGJIAN_IMAGE  青简原型镜像(默认 pinshuo-backend-qingjian:local),镜像存在才启动;PINSHUO_LIBIME_IMAGE
                          是 libime 原型镜像(默认 pinshuo-backend-libime:local)。用 build qingjian、build libime 构建
  PINSHUO_QINGJIAN_DICT_DIR 青简真词库目录(默认 $XDG_DATA_HOME/pinshuo/qingjian),里面有 dict.qj 就只读挂进容器并用它,否则用镜像里的样例词库
  PINSHUO_ASR_<引擎>_IMAGE  语音引擎(SENSEVOICE、FUNASR、QWEN、AZURE、XUNFEI)的镜像,含识别服务和适配后端(默认 pinshuo-backend-asr-<引擎>:local)
  PINSHUO_<引擎>_MODEL_DIR  LOCAL、FUNASR、QWEN 的模型目录(默认 $XDG_DATA_HOME/<服务名>/models/<模型名>,见 backends/asr/services/README.md)
  PINSHUO_XUNFEI_RUNTIME_IMAGE  xunfei 的基础镜像,即已构建的讯飞运行时(默认 localhost/taijie-xunfei-runtime:2.0.51)
  PINSHUO_ADAPTERS_DIR    商业输入法适配仓库 pinshuo-ime-adapters 的检出目录(默认 ../pinshuo-ime-adapters)
  PINSHUO_AZURE_CONFIG_DIR azure 的密钥目录,里面要有 credentials.env(默认 $XDG_CONFIG_HOME/azure-speech-service)
  PINSHUO_VOCABULARY_DIR  词表目录,可选(默认 $XDG_DATA_HOME/pinshuo/vocabulary;它不存在而台阶的
                          $XDG_DATA_HOME/taijie-ime/vocabulary 存在时用台阶的)。Gateway 和 azure 只读挂载
  PINSHUO_SETTINGS_DIR    设置目录,可选(默认 $XDG_CONFIG_HOME/pinshuo)。Gateway 只读挂载它读定时重启的时刻(决策 0051)
  PINSHUO_LOG_MAX_SIZE    单个容器的日志大小上限(默认 10mb,超过就截断旧内容;每个容器另有内存上限和失败重启,见脚本开头)
  PINSHUO_PROBE_BIN       校验程序的路径(默认用 target/release 或 target/debug 里已构建的,都没有就 cargo run)
  PINSHUO_ASR_ENGINES     要启动的语音引擎,空格分隔(sensevoice funasr azure xunfei qwen);none 为不启动;
                          未设置时启动模型(azure 是密钥、xunfei 是镜像)齐全的那些
USAGE
}

die() {
  printf 'pinshuo: %s\n' "$*" >&2
  exit 1
}

die_usage() {
  printf 'pinshuo: %s\n' "$*" >&2
  exit 2
}

require_podman() {
  command -v podman >/dev/null 2>&1 || die_usage "找不到 podman"
}

container_running() {
  local name=$1
  podman container exists "$name" && [ "$(podman inspect -f '{{.State.Running}}' "$name")" = "true" ]
}

remove_stopped_container() {
  local name=$1
  if podman container exists "$name"; then
    if [ "$(podman inspect -f '{{.State.Running}}' "$name")" = "true" ]; then
      return 1
    fi
    podman rm "$name" >/dev/null
  fi
  return 0
}

stop_and_remove_container() {
  local name=$1
  if ! podman container exists "$name"; then
    return 0
  fi
  if [ "$(podman inspect -f '{{.State.Running}}' "$name")" = "true" ]; then
    podman stop -t 10 "$name" >/dev/null
  fi
  podman rm "$name" >/dev/null
}

check_sock_len() {
  local path=$1
  local len=${#path}
  if [ "$len" -gt "$SOCK_PATH_MAX" ]; then
    die_usage "Unix socket 路径过长($len > $SOCK_PATH_MAX 字节): $path,请缩短 PINSHUO_RUN_DIR"
  fi
}

# 要启动的语音适配后端。PINSHUO_ASR_ENGINES 给出(空格分隔,none 表示不启动);
# 未设置时取默认清单里需要的东西都在的那些(模型文件、密钥或镜像,见 asr_model_present)。
asr_engines() {
  local list=${PINSHUO_ASR_ENGINES-}
  local id
  if [ -n "$list" ]; then
    [ "$list" = "none" ] && return 0
    printf '%s\n' $list
    return 0
  fi
  for id in $ASR_ENGINES_DEFAULT; do
    if asr_model_present "$id"; then
      printf '%s\n' "$id"
    fi
  done
}

# 是不是已知的语音引擎。
asr_known() {
  case " $ASR_ENGINES " in *" $1 "*) return 0 ;; *) return 1 ;; esac
}

# 引擎的模型目录、判断模型在不在的文件、镜像名(azure 没有模型,要密钥和词表;xunfei 要构建好的镜像)。
asr_model_dir() {
  case "$1" in
    sensevoice) printf '%s' "$SENSEVOICE_MODEL_DIR" ;;
    funasr) printf '%s' "$FUNASR_MODEL_DIR" ;;
    qwen) printf '%s' "$QWEN_MODEL_DIR" ;;
    azure) printf '%s' "$AZURE_CONFIG_DIR" ;;
    xunfei) printf '' ;;
  esac
}

asr_model_marker() {
  case "$1" in
    sensevoice) printf 'model.int8.onnx' ;;
    funasr) printf 'llm.int8.onnx' ;;
    qwen) printf 'onnx_inference.py' ;;
  esac
}

asr_engine_image() {
  local var
  var="PINSHUO_ASR_$(printf '%s' "$1" | tr '[:lower:]' '[:upper:]')_IMAGE"
  printf '%s' "${!var:-pinshuo-backend-asr-$1:local}"
}

# 引擎需要的东西在不在:azure 看密钥文件,其余看模型文件。
asr_model_present() {
  if [ "$1" = "azure" ]; then
    [ -f "$AZURE_CONFIG_DIR/credentials.env" ]
  elif [ "$1" = "xunfei" ]; then
    # 讯飞没有模型文件,要的是构建好的镜像(它的基础镜像要先在本机,见 build asr-xunfei)。
    podman image exists "$(asr_engine_image xunfei)"
  else
    [ -f "$(asr_model_dir "$1")/$(asr_model_marker "$1")" ]
  fi
}

asr_missing_message() {
  if [ "$1" = "xunfei" ]; then
    printf '镜像不存在: %s(先运行 bash deploy/pinshuo.sh build asr-xunfei;它的基础镜像 %s 要先在本机,见 backends/asr/README.md)' "$(asr_engine_image xunfei)" "$XUNFEI_RUNTIME_IMAGE"
  elif [ "$1" = "azure" ]; then
    printf '找不到 azure 的密钥: %s/credentials.env(可用 PINSHUO_AZURE_CONFIG_DIR 指定,里面要有 AZURE_SPEECH_KEY 和 AZURE_SPEECH_REGION)' "$AZURE_CONFIG_DIR"
  else
    printf '找不到 %s 的模型: %s/%s(可用 PINSHUO_%s_MODEL_DIR 指定)' "$1" "$(asr_model_dir "$1")" "$(asr_model_marker "$1")" "$(printf '%s' "$1" | tr '[:lower:]' '[:upper:]')"
  fi
}

asr_container() {
  printf 'pinshuo-asr-%s' "$1"
}

start_asr_engine() {
  local id=$1
  asr_known "$id" || die_usage "未知语音引擎: $id(可选 ${ASR_ENGINES// /|})"
  local sock="$RUN_DIR/$id.sock"
  local name image
  name=$(asr_container "$id")
  image=$(asr_engine_image "$id")
  asr_model_present "$id" || die_usage "$(asr_missing_message "$id")"
  podman image exists "$image" || die_usage "镜像不存在: $image(先运行 bash deploy/pinshuo.sh build asr-$id)"
  check_sock_len "$sock"
  if container_running "$name"; then
    die_usage "容器已在运行: $name(如需重启请先运行 bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$name"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "发现残留的 socket 路径: $sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
  fi
  local mounts=(-v "$RUN_DIR:/run/pinshuo")
  local envs=()
  # 识别服务在容器里,它的 socket 在容器私有目录,由镜像的入口脚本补上 --socket;这里只给适配后端的参数。
  local cmd=(--listen "unix:/run/pinshuo/$id.sock" --engine-id "$id")
  # 语音优先级(决策 0029、0035):Gateway 自动登记时按它排语音引擎列表,数字越小越优先。
  # 同一个适配程序跑多个引擎,所以由这里给;讯飞是自己的程序,优先级写在它自己的声明里,不传这个参数。
  # 全部后端的排位:联网识别的在前(豆包 10、搜狗 20、azure 30、讯飞 40),本地模型在后(sensevoice 50、funasr 60、qwen 70)。
  case "$id" in
    azure) cmd+=(--speech-priority 30) ;;
    sensevoice) cmd+=(--speech-priority 50) ;;
    funasr) cmd+=(--speech-priority 60) ;;
    qwen) cmd+=(--speech-priority 70) ;;
  esac
  # 讯飞的运行时原本就在容器里以 root 运行,不要用 keep-id;
  # rootless podman 里容器的 root 就是宿主机的当前用户,仍能读宿主机的音频 socket、写共享 socket 目录。
  local userns=(--userns=keep-id:uid=1000,gid=1000)
  if [ "$id" = "xunfei" ]; then
    userns=()
  fi
  # 只挂模型或密钥(只读);讯飞什么都不挂。
  if [ "$id" = "azure" ]; then
    mounts+=(-v "$AZURE_CONFIG_DIR:/config/azure-speech-service:ro")
    if [ -d "$VOCABULARY_DIR" ]; then
      mounts+=(-v "$VOCABULARY_DIR:/vocabulary:ro")
    fi
  elif [ "$id" != "xunfei" ]; then
    mounts+=(-v "$(asr_model_dir "$id"):/models:ro")
  fi
  if [ "${PINSHUO_AUDIO_INPUT:-0}" = 1 ]; then
    # 音频由 Gateway 采集并推来(决策 0045):容器不挂宿主机的音频 socket,电平由 Gateway 算。
    # 讯飞也一样:它的容器里起私有 PulseAudio,讯飞输入法读里面的虚拟麦克风(要求镜像是新版,含 pulseaudio)。
    # 要求 Gateway 已升级到支持 audio-input(协议 1.4),并且能采集麦克风。
    cmd+=(--audio-input)
  elif [ -S "$PULSE_SOCKET" ]; then
    mounts+=(-v "$PULSE_SOCKET:/tmp/pulse-native")
    envs+=(-e PULSE_SERVER=unix:/tmp/pulse-native)
    cmd+=(--level-command "parec --raw --format=s16le --rate=8000 --channels=1 --latency-msec=40")
  fi
  runtime_opts "$id" "$image"
  podman run -d --name "$name" --init \
    "${RUNTIME_OPTS[@]}" \
    --stop-signal SIGINT \
    "${userns[@]}" --security-opt label=disable \
    "${mounts[@]}" "${envs[@]}" \
    "$image" "${cmd[@]}" >/dev/null
}

# 万象:数据目录里有方案文件才启动。镜像不在或数据不全都不算错误(它是可选的拼音提供者),只提示一句。
# 等正在运行的后端容器把 <id>.sock 建出来。容器名 pinshuo-<id> 或 pinshuo-asr-<id>,Gateway 自己不算。
wait_backend_sockets() {
  local limit=$1 waited=0 name id missing
  while :; do
    missing=""
    while IFS= read -r name; do
      id=${name#pinshuo-}
      id=${id#asr-}
      [ "$id" = "gateway" ] && continue
      [ -S "$RUN_DIR/$id.sock" ] || missing="$missing $id"
    done < <(podman ps --format '{{.Names}}' --filter 'name=^pinshuo-')
    [ -z "$missing" ] && return 0
    if [ "$waited" -ge "$limit" ]; then
      printf '提示:这些后端的套接字还没建出来,启动时不会登记(之后由 Gateway 的周期扫描登记,discover_interval_ms 为 0 时不会):%s\n' "$missing" >&2
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
}

start_wanxiang() {
  local sock="$RUN_DIR/wanxiang.sock"
  if [ ! -f "$WANXIANG_DIR/wanxiang.schema.yaml" ]; then
    printf '跳过万象:%s 里没有 wanxiang.schema.yaml(可用 PINSHUO_WANXIANG_DIR 指定,准备方法见 backends/wanxiang/README.md)\n' "$WANXIANG_DIR" >&2
    return 0
  fi
  if ! podman image exists "$WANXIANG_IMAGE"; then
    printf '跳过万象:镜像不存在 %s(先运行 bash deploy/pinshuo.sh build wanxiang)\n' "$WANXIANG_IMAGE" >&2
    return 0
  fi
  check_sock_len "$sock"
  if container_running "$WANXIANG_CONTAINER"; then
    die_usage "容器已在运行: $WANXIANG_CONTAINER(如需重启请先运行 bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$WANXIANG_CONTAINER"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "发现残留的 socket 路径: $sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
  fi
  # 首次启动要部署方案,十几秒;期间 Gateway 里这一路显示"启动中",部署完自动可用。
  runtime_opts wanxiang "$WANXIANG_IMAGE"
  podman run -d --name "$WANXIANG_CONTAINER" --init \
    -e "PINSHUO_WANXIANG_AUTO_PHRASE=${PINSHUO_WANXIANG_AUTO_PHRASE:-false}" \
    "${RUNTIME_OPTS[@]}" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    -v "$WANXIANG_DIR:/var/lib/pinshuo/wanxiang" \
    "$WANXIANG_IMAGE" >/dev/null
}

# 启动一个 Rime 方案实例(雾凇、白霜):用万象后端的镜像,数据目录里没有方案文件就跳过。
start_rime_variant() {
  local id=$1 dir schema priority container sock
  dir=$(rime_variant_dir "$id")
  schema=$(rime_variant_schema "$id")
  priority=$(rime_variant_priority "$id")
  container=$(rime_variant_container "$id")
  sock="$RUN_DIR/$id.sock"
  if [ ! -f "$dir/$schema.schema.yaml" ]; then
    printf '跳过 %s:%s 里没有 %s.schema.yaml(用 backends/wanxiang/scripts/prepare-rime-data.sh %s 准备)\n' "$id" "$dir" "$schema" "${id#rime-}" >&2
    return 0
  fi
  if ! podman image exists "$WANXIANG_IMAGE"; then
    printf '跳过 %s:镜像不存在 %s(先运行 bash deploy/pinshuo.sh build wanxiang)\n' "$id" "$WANXIANG_IMAGE" >&2
    return 0
  fi
  check_sock_len "$sock"
  if container_running "$container"; then
    die_usage "容器已在运行: $container(如需重启请先运行 bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$container"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "发现残留的 socket 路径: $sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
  fi
  runtime_opts "$id" "$WANXIANG_IMAGE"
  podman run -d --name "$container" --init \
    "${RUNTIME_OPTS[@]}" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    -v "$dir:/var/lib/pinshuo/wanxiang" \
    "$WANXIANG_IMAGE" \
    --listen "unix:/run/pinshuo/$id.sock" --engine-id "$id" --schema "$schema" \
    --pinyin-priority "$priority" --user-data-dir /var/lib/pinshuo/wanxiang >/dev/null
}

# 启动青简或 libime 原型容器:镜像不存在就跳过(先 `build qingjian` / `build libime`)。
start_prototype() {
  local id=$1 image container sock
  image=$(prototype_image "$id")
  container=$(prototype_container "$id")
  sock="$RUN_DIR/$id.sock"
  if ! podman image exists "$image"; then
    printf '跳过 %s:镜像不存在 %s(先运行 bash deploy/pinshuo.sh build %s)\n' "$id" "$image" "$id" >&2
    return 0
  fi
  check_sock_len "$sock"
  if container_running "$container"; then
    die_usage "容器已在运行: $container(如需重启请先运行 bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$container"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "发现残留的 socket 路径: $sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
  fi
  runtime_opts "$id" "$image"
  local extra_mounts=() extra_args=()
  if [ "$id" = "qingjian" ] && [ -f "$QINGJIAN_DICT_DIR/dict.qj" ]; then
    extra_mounts+=(-v "$QINGJIAN_DICT_DIR:/data:ro")
    extra_args+=(--listen "unix:/run/pinshuo/qingjian.sock" --engine-id qingjian --dict /data/dict.qj)
  fi
  podman run -d --name "$container" --init \
    "${RUNTIME_OPTS[@]}" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    "${extra_mounts[@]}" \
    "$image" "${extra_args[@]}" >/dev/null
}

# 构建一个引擎的镜像(识别服务加适配后端)。
build_asr_engine() {
  if [ "$1" = "xunfei" ]; then
    have_source "$XUNFEI_SRC" || die_usage "没有找到讯飞后端(商业授权的输入法,在私有仓库 pinshuo-ime-adapters;缺 $ADAPTERS_ROOT/$XUNFEI_SRC,可用 PINSHUO_ADAPTERS_DIR 指定)"
    podman image exists "$XUNFEI_RUNTIME_IMAGE" || die_usage "缺少讯飞运行时基础镜像: $XUNFEI_RUNTIME_IMAGE(要用你自己的讯飞安装包在本机构建,见 pinshuo-ime-adapters 里讯飞后端的 README,或用 PINSHUO_XUNFEI_RUNTIME_IMAGE 指定)"
    podman build -f "$ADAPTERS_ROOT/$XUNFEI_SRC" \
      --build-arg "XUNFEI_RUNTIME_IMAGE=$XUNFEI_RUNTIME_IMAGE" -t "$(asr_engine_image xunfei)" "$ADAPTERS_ROOT"
    return
  fi
  podman build -f "$ROOT/backends/asr/services/Containerfile" --build-arg "ENGINE=$1" -t "$(asr_engine_image "$1")" "$ROOT"
}

build_asr_engines() {
  local id
  for id in $ASR_ENGINES; do
    # 没有讯飞源码或基础镜像的机器不构建讯飞,不拖垮其他引擎(单独 build asr-xunfei 才会报错)。
    if [ "$id" = "xunfei" ] && ! have_source "$XUNFEI_SRC"; then
      printf '跳过 xunfei:没有找到 pinshuo-ime-adapters 里的讯飞后端(商业授权,私有仓库)\n' >&2
      continue
    fi
    if [ "$id" = "xunfei" ] && ! podman image exists "$XUNFEI_RUNTIME_IMAGE"; then
      printf '跳过 xunfei:缺少基础镜像 %s\n' "$XUNFEI_RUNTIME_IMAGE" >&2
      continue
    fi
    build_asr_engine "$id"
  done
}

# gateway.toml 里是否开着决策导出(有一行没注释的 export_listen)。
export_enabled() {
  grep -Eq '^[[:space:]]*export_listen[[:space:]]*=' "$GATEWAY_CONFIG"
}

# 启动收集服务。导出没开或镜像不在就跳过并提示,不中止 up。收集服务自己会等 Gateway 的导出 socket、断了会退避重连,所以不必等它建好。
start_collector() {
  export_enabled || return 0
  if ! podman image exists "$COLLECTOR_IMAGE"; then
    printf '跳过收集服务:镜像不存在 %s(先运行 bash deploy/pinshuo.sh build collector,或用 PINSHUO_COLLECTOR_IMAGE 指定)\n' "$COLLECTOR_IMAGE" >&2
    return 0
  fi
  if container_running "$COLLECTOR_CONTAINER"; then
    return 0
  fi
  remove_stopped_container "$COLLECTOR_CONTAINER"
  mkdir -p -m 0700 "$COLLECTOR_DIR"
  local mem
  mem=$(mem_limit_for collector)
  # 镜像里没有 pinshuo-healthcheck(只有一个静态二进制),不加健康检查;进程退出由 --restart on-failure 兜底。
  podman run -d --name "$COLLECTOR_CONTAINER" --init \
    --memory "$mem" --memory-swap "$mem" --restart on-failure \
    --log-driver k8s-file --log-opt "max-size=$LOG_MAX_SIZE" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    -v "$COLLECTOR_DIR:/var/lib/pinshuo-collector" \
    "$COLLECTOR_IMAGE" >/dev/null
}

# 给本机反向代理用的第二个发布地址。auto:docker0 有地址就用它(没有 docker 就不发布);off:不发布;其他值当作地址用。
records_proxy_bind() {
  case "$RECORDS_PROXY_BIND" in
    off | "") return 0 ;;
    auto) ip -4 -o addr show docker0 2>/dev/null | awk '{sub(/\/.*/, "", $4); print $4; exit}' ;;
    *) printf '%s\n' "$RECORDS_PROXY_BIND" ;;
  esac
}

# 启动记录中心。和收集服务一样:导出没开或镜像不在就跳过并提示,不中止 up。数据目录只读挂载(记录中心不写它)。
start_records() {
  export_enabled || return 0
  if ! podman image exists "$RECORDS_IMAGE"; then
    printf '跳过记录中心:镜像不存在 %s(先运行 bash deploy/pinshuo.sh build records,或用 PINSHUO_RECORDS_IMAGE 指定)\n' "$RECORDS_IMAGE" >&2
    return 0
  fi
  if container_running "$RECORDS_CONTAINER"; then
    return 0
  fi
  remove_stopped_container "$RECORDS_CONTAINER"
  mkdir -p -m 0700 "$COLLECTOR_DIR"
  local mem proxy_bind
  mem=$(mem_limit_for records)
  proxy_bind=$(records_proxy_bind)
  local ports=(-p "127.0.0.1:$RECORDS_PORT:8787")
  [ -z "$proxy_bind" ] || ports+=(-p "$proxy_bind:$RECORDS_PORT:8787")
  podman run -d --name "$RECORDS_CONTAINER" --init \
    --memory "$mem" --memory-swap "$mem" --restart on-failure \
    --log-driver k8s-file --log-opt "max-size=$LOG_MAX_SIZE" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    "${ports[@]}" \
    -v "$COLLECTOR_DIR:/var/lib/pinshuo-collector:ro" \
    "$RECORDS_IMAGE" >/dev/null
}

cmd_build() {
  require_podman
  local target=${1:-all}
  case "$target" in
    all)
      podman build -f "$ROOT/gateway/Containerfile" -t "$GATEWAY_IMAGE" "$ROOT"
      if have_source "$DOUBAO_SRC"; then
        podman build -f "$ADAPTERS_ROOT/$DOUBAO_SRC" -t "$DOUBAO_IMAGE" "$ADAPTERS_ROOT"
      else
        printf '跳过 doubao:没有找到 pinshuo-ime-adapters 里的豆包后端(商业授权,私有仓库)\n' >&2
      fi
      podman build -f "$ROOT/backends/wanxiang/Containerfile" -t "$WANXIANG_IMAGE" "$ROOT"
      build_asr_engines
      ;;
    gateway)
      podman build -f "$ROOT/gateway/Containerfile" -t "$GATEWAY_IMAGE" "$ROOT"
      ;;
    collector)
      podman build -f "$ROOT/tools/pinshuo-collector/Containerfile" -t "$COLLECTOR_IMAGE" "$ROOT"
      ;;
    records)
      podman build -f "$ROOT/records/Containerfile" -t "$RECORDS_IMAGE" "$ROOT"
      ;;
    doubao)
      have_source "$DOUBAO_SRC" || die_usage "没有找到豆包后端(商业授权的输入法,在私有仓库 pinshuo-ime-adapters;缺 $ADAPTERS_ROOT/$DOUBAO_SRC,可用 PINSHUO_ADAPTERS_DIR 指定)"
      podman build -f "$ADAPTERS_ROOT/$DOUBAO_SRC" -t "$DOUBAO_IMAGE" "$ADAPTERS_ROOT"
      ;;
    wanxiang)
      podman build -f "$ROOT/backends/wanxiang/Containerfile" -t "$WANXIANG_IMAGE" "$ROOT"
      ;;
    qingjian)
      podman build -f "$ROOT/backends/qingjian/Containerfile" -t "$QINGJIAN_IMAGE" "$ROOT"
      ;;
    libime)
      podman build -f "$ROOT/backends/libime/Containerfile" -t "$LIBIME_IMAGE" "$ROOT"
      ;;
    asr)
      build_asr_engines
      ;;
    asr-sensevoice|asr-funasr|asr-qwen|asr-azure|asr-xunfei)
      build_asr_engine "${target#asr-}"
      ;;
    *)
      die_usage "未知构建目标: $target(可选 all|gateway|collector|records|doubao|wanxiang|qingjian|libime|asr|asr-sensevoice|asr-funasr|asr-qwen|asr-azure|asr-xunfei)"
      ;;
  esac
}

cmd_up() {
  require_podman
  local gateway_only=0
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --gateway-only)
        gateway_only=1
        shift
        ;;
      *)
        die_usage "未知参数: $1"
        ;;
    esac
  done

  [ -f "$GATEWAY_CONFIG" ] || die_usage "Gateway 配置文件不存在: $GATEWAY_CONFIG"
  podman image exists "$GATEWAY_IMAGE" || die_usage "镜像不存在: $GATEWAY_IMAGE(先运行 bash deploy/pinshuo.sh build gateway)"

  mkdir -p -m 0700 "$RUN_DIR"
  local gw_sock="$RUN_DIR/gateway.sock"
  local db_sock="$RUN_DIR/doubao.sock"
  check_sock_len "$gw_sock"
  check_sock_len "$db_sock"

  if container_running "$GATEWAY_CONTAINER"; then
    die_usage "容器已在运行: $GATEWAY_CONTAINER(如需重启请先运行 bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$GATEWAY_CONTAINER"

  if [ -e "$gw_sock" ] || [ -L "$gw_sock" ]; then
    die_usage "发现残留的 socket 路径: $gw_sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
  fi

  if [ "$gateway_only" -eq 0 ]; then
    if have_source "$DOUBAO_SRC" && ! podman image exists "$DOUBAO_IMAGE"; then
      # 镜像不在(被清理、改过标签)不能拖垮整个栈:跳过豆包,拼音和其余语音引擎照常起。
      printf '跳过 doubao:镜像不存在 %s(先运行 bash deploy/pinshuo.sh build doubao,或用 PINSHUO_DOUBAO_IMAGE 指定)\n' "$DOUBAO_IMAGE" >&2
    elif have_source "$DOUBAO_SRC"; then
      if container_running "$DOUBAO_CONTAINER"; then
        die_usage "容器已在运行: $DOUBAO_CONTAINER(如需重启请先运行 bash deploy/pinshuo.sh down)"
      fi
      remove_stopped_container "$DOUBAO_CONTAINER"

      if [ -e "$db_sock" ] || [ -L "$db_sock" ]; then
        die_usage "发现残留的 socket 路径: $db_sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
      fi

      [ -f "$PREFIX_DIR/$ENGINE_REL" ] || die_usage "缺少拼说专用豆包前缀($PREFIX_DIR/$ENGINE_REL);可用 PINSHUO_PREFIX 指定,或加 --gateway-only 仅启动 Gateway"
      [ -f "$BRIDGE_EXE" ] || die_usage "缺少豆包辅助程序: $BRIDGE_EXE;可用 PINSHUO_BRIDGE 指定,或加 --gateway-only 仅启动 Gateway"
      [ -S "$PULSE_SOCKET" ] || die_usage "缺少音频套接字: $PULSE_SOCKET(可用 PINSHUO_PULSE_SOCKET 指定)"

      runtime_opts doubao "$DOUBAO_IMAGE"
      podman run -d --name "$DOUBAO_CONTAINER" --init \
        "${RUNTIME_OPTS[@]}" \
        --stop-signal SIGINT \
        --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
        -v "$RUN_DIR:/run/pinshuo" \
        -v "$PREFIX_DIR:/var/lib/pinshuo/prefix" \
        -v "$BRIDGE_EXE:/opt/pinshuo/bridge/bridge.exe:ro" \
        -v "$PULSE_SOCKET:/tmp/pulse-native" \
        -e PULSE_SERVER=unix:/tmp/pulse-native \
        -e PINSHUO_RESOURCE_DISK_DIRS=/var/lib/pinshuo/prefix \
        "$DOUBAO_IMAGE" >/dev/null
    else
      printf '跳过 doubao:没有找到 pinshuo-ime-adapters 里的豆包后端(商业授权,私有仓库)\n' >&2
    fi

    local engine
    while IFS= read -r engine; do
      [ -n "$engine" ] || continue
      # 同豆包:镜像不在就跳过这个引擎并提示,不中止整个 up(单独的 restart-asr 仍然严格报错)。
      if asr_known "$engine" && ! podman image exists "$(asr_engine_image "$engine")"; then
        printf '跳过 %s:镜像不存在 %s(先运行 bash deploy/pinshuo.sh build asr-%s,或用 PINSHUO_ASR_%s_IMAGE 指定)\n' \
          "$engine" "$(asr_engine_image "$engine")" "$engine" "$(printf '%s' "$engine" | tr '[:lower:]' '[:upper:]')" >&2
        continue
      fi
      start_asr_engine "$engine"
    done < <(asr_engines)

    start_wanxiang
    local variant
    for variant in $RIME_VARIANTS; do
      start_rime_variant "$variant"
    done
    for variant in $PROTO_PROTOTYPES; do
      start_prototype "$variant"
    done
  fi

  # 自动登记(决策 0029、0035)在 Gateway 启动时先扫一次共享目录,之后按 discover_interval_ms 周期重扫。
  # 这里先等刚起的后端把套接字建出来,让它们在启动时就进入引擎列表,不必等下一次周期扫描;
  # 启动慢的后端(豆包、搜狗)晚到也会被周期扫描登记。最多等 30 秒,等不到只给提示,不算失败。
  if [ "$gateway_only" -eq 0 ]; then
    wait_backend_sockets 30
  fi

  mkdir -p -m 0700 "$HISTORY_DIR"
  # 词表目录只读挂到 /vocabulary(gateway.toml 里 vocabulary_dir 指向它);目录不存在就不挂,Gateway 当作空词表。
  local gateway_mounts=()
  if [ -d "$VOCABULARY_DIR" ]; then
    gateway_mounts+=(-v "$VOCABULARY_DIR:/vocabulary:ro")
  fi
  # 定时重启引擎(决策 0051):设置目录只读挂到 /settings(gateway.toml 里 settings_dir 指向它);没有就没有定时重启。
  if [ -d "$SETTINGS_DIR" ]; then
    gateway_mounts+=(-v "$SETTINGS_DIR:/settings:ro")
  fi
  # 音频输入(决策 0045、0048):Gateway 自己采集麦克风,要挂宿主机的音频 socket(镜像里有 parec)。
  # 默认:宿主机上有这个 socket 就挂。没有声明 audio-input 的后端在场时 Gateway 不会起采集命令,多挂一个 socket 没有影响;
  # 反过来,识别容器已经是 --audio-input 而 Gateway 没挂,它们的语音就整体不可用(0045 第 6 条,不回退)。
  # PINSHUO_AUDIO_INPUT=1:socket 不存在就报错;=0:明确不挂。
  case "${PINSHUO_AUDIO_INPUT:-}" in
    0) ;;
    1)
      [ -S "$PULSE_SOCKET" ] || die_usage "缺少音频套接字: $PULSE_SOCKET(PINSHUO_AUDIO_INPUT=1 时 Gateway 要采集麦克风;可用 PINSHUO_PULSE_SOCKET 指定)"
      gateway_mounts+=(-v "$PULSE_SOCKET:/tmp/pulse-native" -e PULSE_SERVER=unix:/tmp/pulse-native)
      ;;
    *)
      if [ -S "$PULSE_SOCKET" ]; then
        gateway_mounts+=(-v "$PULSE_SOCKET:/tmp/pulse-native" -e PULSE_SERVER=unix:/tmp/pulse-native)
      fi
      ;;
  esac
  runtime_opts gateway "$GATEWAY_IMAGE"
  podman run -d --name "$GATEWAY_CONTAINER" \
    "${RUNTIME_OPTS[@]}" \
    --stop-signal SIGINT \
    --tz=local \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    -v "$HISTORY_DIR:/var/lib/pinshuo/history" \
    "${gateway_mounts[@]}" \
    -v "$GATEWAY_CONFIG:/etc/pinshuo/gateway.toml:ro" \
    "$GATEWAY_IMAGE" >/dev/null

  local i=0
  while [ ! -S "$gw_sock" ]; do
    if ! container_running "$GATEWAY_CONTAINER"; then
      podman logs "$GATEWAY_CONTAINER" >&2 || true
      die "Gateway 启动失败并已退出"
    fi
    i=$((i + 1))
    [ "$i" -lt 50 ] || die "等待 Gateway socket 超时: $gw_sock"
    sleep 0.2
  done

  start_collector
  start_records

  printf '已启动。前端连接环境变量:\n  export PINSHUO_GATEWAY_ADDR=unix:%s\n' "$gw_sock"
  warn_audio_input_mismatch
}

# 已经是 --audio-input 的识别容器(音频要靠 Gateway 推来)。每行一个容器名。
asr_containers_with_audio_input() {
  local name
  while IFS= read -r name; do
    [ -n "$name" ] || continue
    if podman inspect -f '{{.Config.Cmd}} {{.Config.Entrypoint}}' "$name" 2>/dev/null | grep -q -- '--audio-input'; then
      printf '%s\n' "$name"
    fi
  done < <(podman ps --filter 'name=^pinshuo-asr-' --format '{{.Names}}')
}

# Gateway 在运行的容器有没有挂音频 socket。
gateway_has_audio_socket() {
  podman inspect -f '{{range .Mounts}}{{.Destination}}{{"\n"}}{{end}}' "$GATEWAY_CONTAINER" 2>/dev/null | grep -qx '/tmp/pulse-native'
}

# 有识别容器是 --audio-input、Gateway 却没挂音频 socket:这些引擎的语音会整体不可用,而且不会去读别的麦克风(决策 0045 第 6 条)。
# 只警告,不改任何容器;Gateway 没在运行时不说(那是另一个问题)。
warn_audio_input_mismatch() {
  container_running "$GATEWAY_CONTAINER" || return 0
  gateway_has_audio_socket && return 0
  local names
  names=$(asr_containers_with_audio_input | tr '\n' ' ')
  [ -n "$names" ] || return 0
  printf '警告: %s已用 --audio-input(音频由 Gateway 采集),但 Gateway 容器没有挂音频 socket,这些引擎的语音现在不可用。\n' "$names" >&2
  printf '       重启 Gateway(先 down 或 podman stop/rm),不要设 PINSHUO_AUDIO_INPUT=0,且保证 %s 存在。\n' "$PULSE_SOCKET" >&2
}

cmd_down() {
  require_podman
  # 收集服务先停:Gateway 先走的话它会白白退避重连。
  stop_and_remove_container "$RECORDS_CONTAINER"
  stop_and_remove_container "$COLLECTOR_CONTAINER"
  stop_and_remove_container "$GATEWAY_CONTAINER"
  stop_and_remove_container "$DOUBAO_CONTAINER"
  stop_and_remove_container "$WANXIANG_CONTAINER"
  local id
  for id in $RIME_VARIANTS; do
    stop_and_remove_container "$(rime_variant_container "$id")"
  done
  for id in $PROTO_PROTOTYPES; do
    stop_and_remove_container "$(prototype_container "$id")"
  done
  for id in $ASR_ENGINES_DEFAULT; do
    stop_and_remove_container "$(asr_container "$id")"
  done
  for sock in "$RUN_DIR/gateway.sock" "$RUN_DIR/export.sock" "$RUN_DIR/doubao.sock" "$RUN_DIR/wanxiang.sock" "$RUN_DIR/rime-ice.sock" "$RUN_DIR/rime-frost.sock" "$RUN_DIR/qingjian.sock" "$RUN_DIR/libime.sock" "$RUN_DIR"/{sensevoice,funasr,azure,xunfei,qwen}.sock; do
    if [ -S "$sock" ]; then
      rm -f -- "$sock"
    fi
  done
  printf '已停止并清理拼说容器。\n'
}

# 只重启指定的语音引擎容器(不动 Gateway 和别的后端)。用来在切换 PINSHUO_AUDIO_INPUT 之后换掉识别容器。
cmd_restart_asr() {
  require_podman
  [ "$#" -gt 0 ] || die_usage "restart-asr 需要至少一个引擎标识(例如 sensevoice funasr azure)"
  local id
  for id in "$@"; do
    asr_known "$id" || die_usage "未知语音引擎: $id(可选 ${ASR_ENGINES// /|})"
  done
  for id in "$@"; do
    stop_and_remove_container "$(asr_container "$id")"
    rm -f -- "$RUN_DIR/$id.sock"
    start_asr_engine "$id"
    printf '已重启 %s\n' "$id"
  done
  warn_audio_input_mismatch
}

# 只重启记录中心(重新构建镜像后用,不动 Gateway 和后端)。
cmd_restart_records() {
  require_podman
  export_enabled || die "gateway.toml 里没有开 export_listen,记录中心没有数据可看"
  podman image exists "$RECORDS_IMAGE" || die "镜像不存在 $RECORDS_IMAGE(先运行 bash deploy/pinshuo.sh build records)"
  stop_and_remove_container "$RECORDS_CONTAINER"
  start_records
  printf '记录中心: http://127.0.0.1:%s\n' "$RECORDS_PORT"
}

cmd_status() {
  require_podman
  podman ps -a --filter "name=^(${GATEWAY_CONTAINER}|${COLLECTOR_CONTAINER}|${RECORDS_CONTAINER}|${DOUBAO_CONTAINER}|${WANXIANG_CONTAINER}|pinshuo-rime-.*|pinshuo-qingjian|pinshuo-libime|pinshuo-asr-.*)$" \
    --format 'table {{.Names}}\t{{.Status}}\t{{.Image}}'
  printf '\nRun dir: %s\n' "$RUN_DIR"
  for sock in gateway.sock export.sock doubao.sock wanxiang.sock rime-ice.sock rime-frost.sock qingjian.sock libime.sock sensevoice.sock funasr.sock azure.sock xunfei.sock qwen.sock; do
    if [ -S "$RUN_DIR/$sock" ]; then
      printf '  %s: present (%s)\n' "$sock" "$(stat -c '%a %U:%G' "$RUN_DIR/$sock")"
    else
      printf '  %s: absent\n' "$sock"
    fi
  done
}

cmd_logs() {
  require_podman
  local target=${1:-}
  case "$target" in
    gateway)
      podman logs "$GATEWAY_CONTAINER"
      ;;
    doubao)
      printf '提示:豆包容器原始日志可能包含引擎辅助程序的 stderr,请勿直接外传。\n' >&2
      podman logs "$DOUBAO_CONTAINER"
      ;;
    collector)
      podman logs "$COLLECTOR_CONTAINER"
      ;;
    records)
      podman logs "$RECORDS_CONTAINER"
      ;;
    wanxiang)
      podman logs "$WANXIANG_CONTAINER"
      ;;
    rime-ice|rime-frost)
      podman logs "$(rime_variant_container "$target")"
      ;;
    qingjian|libime)
      podman logs "$(prototype_container "$target")"
      ;;
    sensevoice|funasr|azure|xunfei|qwen)
      podman logs "$(asr_container "$target")"
      ;;
    *)
      die_usage "请指定 logs 目标: gateway、collector、records、doubao、wanxiang、rime-ice、rime-frost、qingjian、libime 或语音引擎(sensevoice funasr azure xunfei qwen)"
      ;;
  esac
}

# 从 Gateway 配置里读出登记的后端:每行 "<id> <地址>"。认 [[backend]] 下的 id 和 address;
# 配置里写了 gateway.discover(决策 0029)时,再加上共享目录里有套接字、但没写 [[backend]] 的后端。
backend_entries() {
  local listed
  listed=$(awk '
    function flush() { if (id != "" && address != "") print id, address; id = ""; address = "" }
    /^[[:space:]]*\[\[backend\]\]/ { flush(); inside = 1; next }
    /^[[:space:]]*\[/ { flush(); inside = 0; next }
    inside && $1 == "id" { v = $3; gsub(/"/, "", v); id = v }
    inside && $1 == "address" { v = $3; gsub(/"/, "", v); address = v }
    END { flush() }
  ' "$GATEWAY_CONFIG")
  [ -z "$listed" ] || printf '%s\n' "$listed"
  if grep -Eq '^[[:space:]]*discover[[:space:]]*=' "$GATEWAY_CONFIG"; then
    local sock id
    for sock in "$RUN_DIR"/*.sock; do
      [ -S "$sock" ] || continue
      id=$(basename "$sock" .sock)
      [ "$id" = "gateway" ] && continue
      printf '%s\n' "$listed" | awk -v id="$id" '$1 == id { found = 1 } END { exit !found }' && continue
      printf '%s unix:/run/pinshuo/%s.sock\n' "$id" "$id"
    done
  fi
}

# 一个后端应该具备的特性(校验程序的 --require 参数)。按后端 id 判断,只写那些由后端类型决定的特性;
# 不认识的 id 不加期望,只按它自己的声明检查。
probe_requires() {
  local f=feature.pinshuo.dev
  case "$1" in
    doubao|xunfei) printf '%s\n' --require "$f/pinyin=1" --require "$f/speech=1" --require "$f/exclusive=1" ;;
    wanxiang|rime-ice|rime-frost|qingjian|libime|sogou) printf '%s\n' --require "$f/pinyin=1" ;;
    sensevoice|funasr|qwen) printf '%s\n' --require "$f/speech=1" ;;
    azure) printf '%s\n' --require "$f/speech=1" --require "$f/vocabulary=1" ;;
  esac
}

probe_command() {
  if [ -n "${PINSHUO_PROBE_BIN:-}" ]; then
    printf '%s\n' "$PINSHUO_PROBE_BIN"
  elif [ -x "$ROOT/target/release/pinshuo-probe" ]; then
    printf '%s\n' "$ROOT/target/release/pinshuo-probe"
  elif [ -x "$ROOT/target/debug/pinshuo-probe" ]; then
    printf '%s\n' "$ROOT/target/debug/pinshuo-probe"
  else
    command -v cargo >/dev/null 2>&1 || die_usage "找不到 pinshuo-probe,也没有 cargo:先 cargo build -p pinshuo-probe,或设置 PINSHUO_PROBE_BIN"
    (cd "$ROOT" && cargo build -q -p pinshuo-probe) >&2
    printf '%s\n' "$ROOT/target/debug/pinshuo-probe"
  fi
}

cmd_probe() {
  local wanted=() extra=()
  while [ $# -gt 0 ]; do
    case "$1" in
      --) shift; extra=("$@"); break ;;
      -*) die_usage "probe 的选项要写在 -- 后面:$1" ;;
      *) wanted+=("$1"); shift ;;
    esac
  done
  [ -f "$GATEWAY_CONFIG" ] || die_usage "找不到 Gateway 配置: $GATEWAY_CONFIG"

  local entries id address
  entries=$(backend_entries)
  [ -n "$entries" ] || die_usage "$GATEWAY_CONFIG 里没有登记任何后端"
  for id in "${wanted[@]}"; do
    printf '%s\n' "$entries" | awk -v id="$id" '$1 == id { found = 1 } END { exit !found }' \
      || die_usage "$GATEWAY_CONFIG 里没有后端 $id"
  done

  local probe
  probe=$(probe_command)
  local passed=0 failed=0 skipped=0
  while read -r id address; do
    if [ ${#wanted[@]} -gt 0 ]; then
      printf '%s\n' "${wanted[@]}" | grep -qx -- "$id" || continue
    fi
    # 配置里的路径是容器内的 /run/pinshuo;宿主机上是 RUN_DIR。
    case "$address" in
      unix:/run/pinshuo/*) address="unix:$RUN_DIR/${address#unix:/run/pinshuo/}" ;;
    esac
    case "$address" in
      unix:*)
        if [ ! -S "${address#unix:}" ]; then
          printf '== %s: 跳过(socket 不存在: %s)\n' "$id" "${address#unix:}"
          skipped=$((skipped + 1))
          continue
        fi
        ;;
    esac
    printf '== %s (%s)\n' "$id" "$address"
    local requires=()
    mapfile -t requires < <(probe_requires "$id")
    if "$probe" "$address" "${requires[@]}" "${extra[@]}"; then
      passed=$((passed + 1))
    else
      failed=$((failed + 1))
    fi
    printf '\n'
  done <<<"$entries"

  printf '校验结果:通过 %d,失败 %d,跳过 %d\n' "$passed" "$failed" "$skipped"
  [ "$failed" -eq 0 ]
}

case "${1:-}" in
  build)
    shift
    cmd_build "$@"
    ;;
  up)
    shift
    cmd_up "$@"
    ;;
  down)
    shift
    cmd_down "$@"
    ;;
  restart-asr)
    shift
    cmd_restart_asr "$@"
    ;;
  restart-records)
    shift
    cmd_restart_records "$@"
    ;;
  status)
    shift
    cmd_status "$@"
    ;;
  logs)
    shift
    cmd_logs "$@"
    ;;
  probe)
    shift
    cmd_probe "$@"
    ;;
  -h|--help|"")
    usage
    ;;
  *)
    usage >&2
    exit 2
    ;;
esac
