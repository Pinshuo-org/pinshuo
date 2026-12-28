#!/bin/bash
# Container entrypoint: starts the recognition service first, then the adapter backend; if either exits, the whole container exits and the orchestration restarts it.
# The engine is set by ASR_ENGINE in the image (sensevoice, funasr, qwen, azure, azurelive, xunfei, tinyasr).
# The recognition service's socket is in the container's private directory /tmp/asr and is not mounted to the host: the adapter backend and the recognition service always restart together,
# so the "adapter container holds a stale socket directory after the recognition service restarts" problem no longer happens.
# The adapter backend's arguments (--listen, --engine-id, --level-command, etc.) come as-is from the `podman run` command line;
# this script only adds --socket.
set -eu

ADAPTER_ARGS=()
# The adapter backend is given --audio-input (audio pushed by the Gateway, decision 0045): the recognition service must also use push mode and no longer records the microphone itself.
# Both must match, so this script sets ASR_AUDIO_INPUT from the command line; it does not rely on the orchestration passing a separate environment variable.
for arg in "$@"; do
  if [ "$arg" = "--audio-input" ]; then
    export ASR_AUDIO_INPUT=1
  fi
done
ASR_DIR=/tmp/asr
SOCKET="$ASR_DIR/api.sock"
mkdir -p -m 0700 "$ASR_DIR"

# Per-engine script, socket and model-directory environment variable names, and their defaults (taken from taijie-ime's systemd units).
case "${ASR_ENGINE:?image does not set ASR_ENGINE}" in
  sensevoice)
    SCRIPT=local_asr_service.py
    export LOCAL_ASR_SOCKET="$SOCKET" LOCAL_ASR_MODEL_DIR=/models
    ;;
  funasr)
    SCRIPT=funasr_asr_service.py
    export FUNASR_ASR_SOCKET="$SOCKET" FUNASR_ASR_MODEL_DIR=/models
    # Pseudo-streaming: while recording, the recorded part is recognized again every 2 seconds (the model itself has no real streaming).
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
    # The key (credentials.env) and the vocabulary are mounted read-only by the orchestration and are not in the image: the key directory is mounted at $XDG_CONFIG_HOME/azure-speech-service,
    # and the vocabulary (phrase hints) directory at /vocabulary; without a mount there is no phrase list.
    export XDG_CONFIG_HOME=/config TAIJIE_VOCABULARY_DIR=/vocabulary
    # The Gateway-pushed vocabulary (hotwords and terms) is given to it as phrase hints; the adapter backend uses this to declare feature.pinshuo.dev/vocabulary.
    ADAPTER_ARGS=(--vocabulary)
    ;;
  azurelive)
    SCRIPT=azurelive_service.py
    export AZURELIVE_SOCKET="$SOCKET"
    # Same mounts as azure: the key directory at $XDG_CONFIG_HOME/azure-live-transcribe and the vocabulary (sent as keywords) at /vocabulary.
    export XDG_CONFIG_HOME=/config TAIJIE_VOCABULARY_DIR=/vocabulary
    ADAPTER_ARGS=(--vocabulary)
    ;;
  tinyasr)
    # Experimental (decision 0084); its image is backends/tinyasr/Containerfile.
    SCRIPT=tinyasr_asr_service.py
    export TINYASR_ASR_SOCKET="$SOCKET" TINYASR_MODEL_DIR=/models
    # The Gateway-pushed vocabulary becomes its hotwords.
    ADAPTER_ARGS=(--vocabulary)
    ;;
  xunfei)
    SCRIPT=xunfei_service.py
    export XUNFEI_SPEECH_SOCKET="$SOCKET"
    # The microphone in the container: the host PulseAudio/PipeWire socket mounted by the orchestration (PULSE_SERVER is given by podman run).
    ;;
  *)
    echo "unknown engine: $ASR_ENGINE" >&2
    exit 2
    ;;
esac

# Python in the image's virtual environment for the other engines; the xunfei image is based on an Ubuntu runtime and uses only the system python3 (ASR_PYTHON is set by its Containerfile).
"${ASR_PYTHON:-/opt/asr/venv/bin/python}" -I "/opt/asr/$SCRIPT" serve &
SERVICE_PID=$!

i=0
while [ ! -S "$SOCKET" ]; do
  kill -0 "$SERVICE_PID" 2>/dev/null || { echo "$ASR_ENGINE recognition service failed to start" >&2; exit 1; }
  i=$((i + 1))
  [ "$i" -lt 100 ] || { echo "timed out waiting for the $ASR_ENGINE recognition service socket" >&2; exit 1; }
  sleep 0.1
done

/usr/local/bin/pinshuo-backend-asr --socket "$SOCKET" ${ADAPTER_ARGS[@]+"${ADAPTER_ARGS[@]}"} "$@" &
ADAPTER_PID=$!

STOPPING=0
stop() {
  kill -TERM "$ADAPTER_PID" "$SERVICE_PID" 2>/dev/null || true
}
# A stop signal is a normal stop and exits with code 0; a child that exits on its own carries its own exit code.
trap 'STOPPING=1; stop' INT TERM

STATUS=0
wait -n "$SERVICE_PID" "$ADAPTER_PID" || STATUS=$?
stop
wait 2>/dev/null || true
[ "$STOPPING" -eq 0 ] || exit 0
exit "$STATUS"
