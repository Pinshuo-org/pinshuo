#!/bin/bash
# 容器入口:先起识别服务,再起适配后端;任何一个退出,整个容器就退出,由编排重启。
# 引擎由镜像里的 ASR_ENGINE 决定(sensevoice、funasr、qwen、azure、xunfei)。
# 识别服务的 socket 在容器私有目录 /tmp/asr,不挂到宿主机:适配后端和识别服务总是一起重启,
# 不会再出现"识别服务重启后适配容器挂着旧 socket 目录"的问题。
# 适配后端的参数(--listen、--engine-id、--level-command 等)原样来自 `podman run` 的命令行,
# 本脚本只补上 --socket。
set -eu

ADAPTER_ARGS=()
# 适配后端带 --audio-input(音频由 Gateway 推来,决策 0045):识别服务也要用推送模式,不再自己录麦克风。
# 两边必须一致,所以由这里按命令行统一设置 ASR_AUDIO_INPUT,不依赖编排另外给环境变量。
for arg in "$@"; do
  if [ "$arg" = "--audio-input" ]; then
    export ASR_AUDIO_INPUT=1
  fi
done
ASR_DIR=/tmp/asr
SOCKET="$ASR_DIR/api.sock"
mkdir -p -m 0700 "$ASR_DIR"

# 每个引擎的脚本、socket 和模型目录用的环境变量名,以及默认值(取自台阶输入法的 systemd 单元)。
case "${ASR_ENGINE:?镜像没有设置 ASR_ENGINE}" in
  sensevoice)
    SCRIPT=local_asr_service.py
    export LOCAL_ASR_SOCKET="$SOCKET" LOCAL_ASR_MODEL_DIR=/models
    ;;
  funasr)
    SCRIPT=funasr_asr_service.py
    export FUNASR_ASR_SOCKET="$SOCKET" FUNASR_ASR_MODEL_DIR=/models
    # 伪流式:录音时每 2 秒对已录部分重新识别一次(模型本身没有真正的流式)。
    export FUNASR_ASR_DRAFT_INTERVAL="${FUNASR_ASR_DRAFT_INTERVAL:-2}"
    ;;
  qwen)
    SCRIPT=qwen_asr_service.py
    export QWEN_ASR_SOCKET="$SOCKET" QWEN_ASR_MODEL_DIR=/models
    export QWEN_ASR_DRAFT_INTERVAL="${QWEN_ASR_DRAFT_INTERVAL:-2}"
    ;;
  azure)
    SCRIPT=azure_service.py
    export AZURE_SPEECH_SOCKET="$SOCKET"
    # 密钥(credentials.env)和词表由编排只读挂进来,不进镜像:密钥目录挂在 $XDG_CONFIG_HOME/azure-speech-service,
    # 词表(短语提示)目录挂在 /vocabulary,没有挂载时就没有短语表。
    export XDG_CONFIG_HOME=/config TAIJIE_VOCABULARY_DIR=/vocabulary
    # Gateway 下发的词表(热词和术语)交给它做短语提示;适配后端据此声明 feature.pinshuo.dev/vocabulary。
    ADAPTER_ARGS=(--vocabulary)
    ;;
  xunfei)
    SCRIPT=xunfei_service.py
    export XUNFEI_SPEECH_SOCKET="$SOCKET"
    # 容器里的麦克风:编排挂进来的宿主机 PulseAudio/PipeWire socket(PULSE_SERVER 由 podman run 给出)。
    ;;
  *)
    echo "未知引擎: $ASR_ENGINE" >&2
    exit 2
    ;;
esac

# 其他引擎的 Python 在镜像里的虚拟环境;讯飞镜像基于 Ubuntu 运行时,只用系统 python3(ASR_PYTHON 由它的 Containerfile 设置)。
"${ASR_PYTHON:-/opt/asr/venv/bin/python}" -I "/opt/asr/$SCRIPT" serve &
SERVICE_PID=$!

i=0
while [ ! -S "$SOCKET" ]; do
  kill -0 "$SERVICE_PID" 2>/dev/null || { echo "$ASR_ENGINE 识别服务启动失败" >&2; exit 1; }
  i=$((i + 1))
  [ "$i" -lt 100 ] || { echo "等待 $ASR_ENGINE 识别服务的 socket 超时" >&2; exit 1; }
  sleep 0.1
done

/usr/local/bin/pinshuo-backend-asr --socket "$SOCKET" ${ADAPTER_ARGS[@]+"${ADAPTER_ARGS[@]}"} "$@" &
ADAPTER_PID=$!

STOPPING=0
stop() {
  kill -TERM "$ADAPTER_PID" "$SERVICE_PID" 2>/dev/null || true
}
# 收到停止信号是正常停止,退出码 0;子进程自己退出才带它的退出码。
trap 'STOPPING=1; stop' INT TERM

STATUS=0
wait -n "$SERVICE_PID" "$ADAPTER_PID" || STATUS=$?
stop
wait 2>/dev/null || true
[ "$STOPPING" -eq 0 ] || exit 0
exit "$STATUS"
