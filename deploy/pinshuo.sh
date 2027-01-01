#!/usr/bin/env bash
#
# Pinshuo container orchestration script (rootless podman; does not depend on podman.socket or docker-compose).
# Usage: bash deploy/pinshuo.sh <build|up|down|status|logs|probe> [options]

set -euo pipefail

DEPLOY_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$DEPLOY_DIR/.." && pwd)

GATEWAY_IMAGE=${PINSHUO_GATEWAY_IMAGE:-pinshuo-gateway:local}
DOUBAO_IMAGE=${PINSHUO_DOUBAO_IMAGE:-pinshuo-backend-doubao:local}
GATEWAY_CONTAINER=${PINSHUO_GATEWAY_CONTAINER:-pinshuo-gateway}
# Decision-event collector service (tools/pinshuo-collector, decision 0049): pulls events from Gateway's export service and writes them as JSON Lines, one file per day.
# It starts only when gateway.toml has export_listen set (export enabled) and the image exists. The export socket is always named export.sock and lives in the same shared directory as Gateway.
COLLECTOR_IMAGE=${PINSHUO_COLLECTOR_IMAGE:-pinshuo-collector:local}
COLLECTOR_CONTAINER=${PINSHUO_COLLECTOR_CONTAINER:-pinshuo-collector}
# The voiceprint vote service (decision 0092, backends/voiceprint): started only when gateway.toml has speech_voiceprint_socket.
VOICEPRINT_IMAGE=${PINSHUO_VOICEPRINT_IMAGE:-pinshuo-voiceprint:local}
VOICEPRINT_CONTAINER=${PINSHUO_VOICEPRINT_CONTAINER:-pinshuo-voiceprint}
DOUBAO_CONTAINER=${PINSHUO_DOUBAO_CONTAINER:-pinshuo-doubao}
# Records center (records/, decision 0050): read-only over the collector's data directory; counts input and output per day, and serves an API and a statistics page. It starts together with the collector (when export is enabled and the image exists).
# The port is published only on the host loopback. The local Traefik (localcool) runs in a docker container and cannot reach the host loopback, so the port is also published on the docker0 address (decision 0050, item 7).
RECORDS_IMAGE=${PINSHUO_RECORDS_IMAGE:-pinshuo-records:local}
RECORDS_CONTAINER=${PINSHUO_RECORDS_CONTAINER:-pinshuo-records}
RECORDS_PORT=${PINSHUO_RECORDS_PORT:-8787}
RECORDS_PROXY_BIND=${PINSHUO_RECORDS_PROXY_BIND:-auto}
# Wanxiang Pinyin backend (librime + Wanxiang scheme, decision 0010): an optional second pinyin provider, enabled in gateway.toml with pinyin_engines.
WANXIANG_IMAGE=${PINSHUO_WANXIANG_IMAGE:-pinshuo-backend-wanxiang:local}
WANXIANG_CONTAINER=${PINSHUO_WANXIANG_CONTAINER:-pinshuo-wanxiang}
# Speech engines: sensevoice funasr qwen azure azurelive xunfei tinyasr. One container per engine; the recognition service and the adapter backend share the same container
# (backends/asr/services/; xunfei uses its own Containerfile, the others choose the engine with the ENGINE build argument). No recognition service is needed on the host.
# One image per engine, pinshuo-backend-asr-<engine>:local, which can be overridden with PINSHUO_ASR_<ENGINE>_IMAGE.
# The container is named pinshuo-asr-<engine id>; the backend id in the Gateway config is the same as the engine id.
ASR_ENGINES="sensevoice funasr qwen azure azurelive xunfei tinyasr"
# Default start order (Gateway's priority comes from speech_engines in gateway.toml, not from this).
# tinyasr is experimental (decision 0084): not listed here, so it starts only when named (PINSHUO_ASR_ENGINES or restart-asr).
ASR_ENGINES_DEFAULT="sensevoice funasr azure azurelive xunfei qwen"

UID_NUM=$(id -u)
DEFAULT_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$UID_NUM}
DEFAULT_DATA_DIR=${XDG_DATA_HOME:-$HOME/.local/share}

RUN_DIR=${PINSHUO_RUN_DIR:-$DEFAULT_RUNTIME_DIR/pinshuo}
GATEWAY_CONFIG=${PINSHUO_GATEWAY_CONFIG:-$DEPLOY_DIR/gateway.toml}
PREFIX_DIR=${PINSHUO_PREFIX:-$DEFAULT_DATA_DIR/pinshuo/prefix}
BRIDGE_EXE=${PINSHUO_BRIDGE:-$DEFAULT_DATA_DIR/pinshuo/bridge.exe}
PULSE_SOCKET=${PINSHUO_PULSE_SOCKET:-$DEFAULT_RUNTIME_DIR/pulse/native}
# Multi-engine selection records (the data for the "selection rate" bar) are kept in this host directory, so the history survives container rebuilds (speech_history in gateway.toml points to the mount point inside the container).
HISTORY_DIR=${PINSHUO_HISTORY_DIR:-$DEFAULT_DATA_DIR/pinshuo/history}
# Retained speech audio (decision 0056) lives under the history directory; the records center mounts it read-only for the utterances page (decision 0058) when it exists.
AUDIO_DIR=${PINSHUO_AUDIO_DIR:-$HISTORY_DIR/audio}
# Event files and cursor directory of the collector (0700; the user inside the container is uid 1000). Events contain pinyin letters, candidates and the selected text; do not put them in a directory that syncs or is sent out.
COLLECTOR_DIR=${PINSHUO_COLLECTOR_DIR:-$DEFAULT_DATA_DIR/pinshuo/collector}
# What the voiceprint service remembers (confirmed words and vectors of the user's voice, 0700), and its model.
VOICEPRINT_DIR=${PINSHUO_VOICEPRINT_DIR:-$DEFAULT_DATA_DIR/pinshuo/voiceprint}
VOICEPRINT_MODEL_DIR=${PINSHUO_VOICEPRINT_MODEL_DIR:-$DEFAULT_DATA_DIR/pinshuo/voiceprint-model}
# Model directories of the containerized engines (mounted read-only at /models in the container; models are not in the image). Can be overridden with PINSHUO_<ENGINE>_MODEL_DIR.
SENSEVOICE_MODEL_DIR=${PINSHUO_SENSEVOICE_MODEL_DIR:-$DEFAULT_DATA_DIR/local-asr-service/models/sense-voice}
FUNASR_MODEL_DIR=${PINSHUO_FUNASR_MODEL_DIR:-$DEFAULT_DATA_DIR/funasr-asr-service/models/funasr-nano-int8}
QWEN_MODEL_DIR=${PINSHUO_QWEN_MODEL_DIR:-$DEFAULT_DATA_DIR/qwen-asr-service/models/qwen3-asr-0.6b}
TINYASR_MODEL_DIR=${PINSHUO_TINYASR_MODEL_DIR:-$DEFAULT_DATA_DIR/pinshuo/tinyasr-models}
# azure has no model; it needs a key and a vocabulary. The key directory must contain credentials.env (mounted read-only at $XDG_CONFIG_HOME/azure-speech-service in the container;
# keys are not in the image). The vocabulary directory (phrase hints, with voice-terms/ and hotwords/) is optional: if it does not exist it is not mounted, and recognition works without a phrase list.
AZURE_CONFIG_DIR=${PINSHUO_AZURE_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/azure-speech-service}
# azurelive (decision 0077): the same, for a gpt-live-transcribe deployment; credentials.env holds AZURE_OPENAI_ENDPOINT, AZURE_OPENAI_API_KEY and AZURE_OPENAI_DEPLOYMENT.
AZURELIVE_CONFIG_DIR=${PINSHUO_AZURELIVE_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/azure-live-transcribe}
# Vocabulary directory (hot words hotwords/, voice terms voice-terms/, decision 0008): Gateway uses it for local replacement and passes it to backends that declare vocabulary support;
# azure also reads it before it receives the vocabulary from Gateway. The default is Pinshuo's own directory; if that does not exist yet and the Taijie IME's vocabulary directory does, the Taijie one is shared.
if [ -n "${PINSHUO_VOCABULARY_DIR:-}" ]; then
  VOCABULARY_DIR=$PINSHUO_VOCABULARY_DIR
elif [ ! -d "$DEFAULT_DATA_DIR/pinshuo/vocabulary" ] && [ -d "$DEFAULT_DATA_DIR/taijie-ime/vocabulary" ]; then
  VOCABULARY_DIR=$DEFAULT_DATA_DIR/taijie-ime/vocabulary
else
  VOCABULARY_DIR=$DEFAULT_DATA_DIR/pinshuo/vocabulary
fi
# Settings directory (the files written by the settings panel and `pinshuo config`, decision 0051): Gateway mounts it read-only at /settings and reads engine-restart-times and
# engine-restart-engines from it; at the scheduled time, the supervisor in the engine container restarts the engine process. If the directory does not exist it is not mounted, and there is no scheduled restart.
SETTINGS_DIR=${PINSHUO_SETTINGS_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/pinshuo}
# Voice translation key directory (decision 0068): the Azure Translator subscription key, in the file azure.key (one line), mounted read-only at /etc/pinshuo/translate; gateway.toml points
# voice_translate_azure_key_file there. The key is not in gateway.toml and not in the image. If the directory does not exist it is not mounted (the Google endpoint needs no key).
TRANSLATE_KEY_DIR=${PINSHUO_TRANSLATE_KEY_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/pinshuo-translate}
OTEL_ENV_FILE=${PINSHUO_OTEL_ENV_FILE:-${XDG_CONFIG_HOME:-$HOME/.config}/pinshuo-otel.env}
# Picture gallery directory (decision 0067): Gateway mounts it read-only at /images and sets PINSHUO_IMAGES_DIR=/images so it can offer prefix and keyword candidates.
IMAGES_DIR=${PINSHUO_IMAGES_DIR:-$DEFAULT_DATA_DIR/pinshuo/images}
# Wanxiang data directory: a dedicated copy of a Wanxiang scheme (wanxiang.schema.yaml, lua/, wanxiang-lts-zh-hans.gram, *.custom.yaml),
# mounted writable at /var/lib/pinshuo/wanxiang in the container: the deployment output build/ and the user lexicon (librime learns the words you pick) are written there.
# Do not point it at a Rime directory that is in use. The Wanxiang container is not started if there is no wanxiang.schema.yaml in it.
WANXIANG_DIR=${PINSHUO_WANXIANG_DIR:-$DEFAULT_DATA_DIR/pinshuo/wanxiang}
# Other Rime scheme examples: rime-ice and rime-frost. They use the same backend image as Wanxiang; only the data directory, scheme id, engine id and priority differ.
# One container and one socket (<id>.sock) per scheme. The data directory is also a writable dedicated copy, and the container starts only if <scheme>.schema.yaml is in it.
# Get the data with backends/wanxiang/scripts/prepare-rime-data.sh. PINSHUO_RIME_ICE_DIR and PINSHUO_RIME_FROST_DIR can point to other directories.
RIME_VARIANTS="rime-ice rime-frost"
# Qingjian (backends/qingjian, prototype) and libime (backends/libime, prototype): each has one image and one container; the data is in the image
# (Qingjian's is a sample lexicon, libime uses Fedora's libime-data), so no data directory needs mounting. They start only when the image exists.
# They are not in `build all`: building Qingjian fetches source by QINGJIAN_REF (needs network the first time), and libime needs the C++ toolchain. Build them with `build qingjian` and `build libime`.
QINGJIAN_IMAGE=${PINSHUO_QINGJIAN_IMAGE:-pinshuo-backend-qingjian:local}
LIBIME_IMAGE=${PINSHUO_LIBIME_IMAGE:-pinshuo-backend-libime:local}
PROTO_PROTOTYPES="qingjian libime"
# Qingjian's real lexicon directory: if it contains dict.qj, it is mounted read-only at /data in the container and used (otherwise the sample lexicon in the image is used).
# To get it: run tools/release/dicts-fetch.py in backends/qingjian-src, then copy data/generated/dict.qj into this directory.
QINGJIAN_DICT_DIR=${PINSHUO_QINGJIAN_DICT_DIR:-$DEFAULT_DATA_DIR/pinshuo/qingjian}
prototype_image() { case "$1" in qingjian) printf '%s\n' "$QINGJIAN_IMAGE" ;; libime) printf '%s\n' "$LIBIME_IMAGE" ;; esac; }
prototype_container() { printf 'pinshuo-%s\n' "$1"; }
RIME_ICE_DIR=${PINSHUO_RIME_ICE_DIR:-$DEFAULT_DATA_DIR/pinshuo/rime-ice}
RIME_FROST_DIR=${PINSHUO_RIME_FROST_DIR:-$DEFAULT_DATA_DIR/pinshuo/rime-frost}
rime_variant_dir() { case "$1" in rime-ice) printf '%s\n' "$RIME_ICE_DIR" ;; rime-frost) printf '%s\n' "$RIME_FROST_DIR" ;; esac; }
rime_variant_schema() { case "$1" in rime-ice) printf 'rime_ice\n' ;; rime-frost) printf 'rime_frost\n' ;; esac; }
# Pinyin priority (lower number wins): Wanxiang 20, rime-frost 22, rime-ice 24; see the priority table in decision 0029.
rime_variant_priority() { case "$1" in rime-frost) printf '22\n' ;; rime-ice) printf '24\n' ;; esac; }
rime_variant_container() { printf 'pinshuo-%s\n' "$1"; }
# xunfei's base image: the Xunfei runtime image the user builds on this machine. The install package is proprietary software and is not in this repo, and this repo does not describe how to build it (Xunfei's adapter code is in the private repo pinshuo-ime-adapters).
XUNFEI_RUNTIME_IMAGE=${PINSHUO_XUNFEI_RUNTIME_IMAGE:-localhost/taijie-xunfei-runtime:2.0.51}

ENGINE_REL="drive_c/Doubao/versions/v1.1.1.12/ImeService.exe"

# Adapter code for the commercially licensed input methods (Doubao, Xunfei, Sogou) is not in this repo; it is in the private repo pinshuo-ime-adapters (see AGENTS.md).
# By default it is assumed to be checked out next to this repo (in mono it is repos/pinshuo-ime-adapters); PINSHUO_ADAPTERS_DIR can point elsewhere.
# Without that checkout, the matching builds and starts are skipped (or reported as missing); Gateway and the open-source backends are not affected.
ADAPTERS_ROOT=${PINSHUO_ADAPTERS_DIR:-$ROOT/../pinshuo-ime-adapters}
DOUBAO_SRC=backends/doubao/Containerfile
XUNFEI_SRC=backends/asr/services/xunfei/Containerfile
have_source() { [ -f "$ADAPTERS_ROOT/$1" ]; }
SOCK_PATH_MAX=107

# Self-cleaning for long runs: every container has a memory limit, restart on failure, a log size limit and a health check.
#  - Memory limit (swap equal to memory, no swap fallback): if a backend leaks, only this one container is killed and restarted by the restart policy; Gateway reconnects by itself, and the whole machine is not dragged down.
#    The values are only in limits.env (this repo manages the open-source backends and Gateway; pinshuo-ime-adapters' deploy/limits.env manages the commercial backends),
#    based on measured cgroup peaks. compose.yaml uses the same defaults, and `bash deploy/tests/check-limits.sh` checks that both agree.
#    One-off override: environment variable PINSHUO_MEM_<ROLE in uppercase, with - replaced by _>, e.g. PINSHUO_MEM_RIME_ICE=2g.
#  - Logs use the k8s-file driver; when a single container's log exceeds PINSHUO_LOG_MAX_SIZE (default 10mb), old content is truncated. The journald driver does not honor max-size, and all containers share one global quota.
#    Read logs with `bash deploy/pinshuo.sh logs <name>` (that is podman logs), not journalctl.
#  - Health check: pinshuo-healthcheck in the image calls the backend's GetHealth (Gateway only checks that its socket is reachable). Exec form, no shell (the Wanxiang and Gateway images have no shell).
#    After 3 consecutive failures (about 90 seconds), podman acts according to PINSHUO_HEALTH_ON_FAILURE: restart (default, restarts the container), kill, stop, or none (only marks it).
#    Failures inside the start period do not count; the first start of Wine-based backends takes tens of seconds. A missing dependency (no prefix mounted, no scheme data) counts as healthy, to avoid pointless restarts.
#    If the image has no pinshuo-healthcheck (an old image), no health check is added; it appears after rebuilding the image.
LOG_MAX_SIZE=${PINSHUO_LOG_MAX_SIZE:-10mb}
HEALTH_ON_FAILURE=${PINSHUO_HEALTH_ON_FAILURE:-restart}
HEALTH_BIN=/usr/local/bin/pinshuo-healthcheck
LIMITS_FILES=("$DEPLOY_DIR/limits.env" "$ADAPTERS_ROOT/deploy/limits.env")

# limits_lookup <role>: finds the role's value in limits.env (comments and whitespace removed); prints nothing if it is absent.
limits_lookup() {
  local f
  for f in "${LIMITS_FILES[@]}"; do
    [ -f "$f" ] || continue
    awk -F= -v role="$1" '{ sub(/#.*/, ""); gsub(/[ \t]/, "") } $1 == role && $2 != "" { print $2; exit }' "$f"
  done | head -n 1
}

# mem_limit_for <role>: environment variable > limits.env role > limits.env default > 1g. The value must be podman format (a number followed by k, m or g).
mem_limit_for() {
  local var value
  var=PINSHUO_MEM_$(printf '%s' "$1" | tr 'a-z-' 'A-Z_')
  value=${!var:-}
  [ -n "$value" ] || value=$(limits_lookup "$1")
  [ -n "$value" ] || value=$(limits_lookup default)
  [ -n "$value" ] || value=1g
  case "$value" in
    *[!0-9kKmMgG]*|"") die_usage "invalid memory limit: $1=$value (use values like 512m or 1g)" ;;
  esac
  printf '%s\n' "$value"
}

# Network-dependent containers (decision: pasta copies the host routes once, when the container starts).
# A container created before the host has a default route (right after boot, before DHCP finishes) never gets one; Doubao then
# refuses to start recording ("network precheck connected=0") until the container is restarted. Roles whose speech or translation needs the
# internet therefore also fail the health check when the container has no IPv4 default route, so the restart policy recreates their network.
NETWORK_ROLES=" doubao azure azurelive xunfei "
ROUTE_CHECK_RE='^[^[:space:]]+[[:space:]]+00000000[[:space:]]'

# host_has_default_route: whether the host has an IPv4 default route.
host_has_default_route() { grep -qE "$ROUTE_CHECK_RE" /proc/net/route 2>/dev/null; }

# wait_host_network: at boot the stack can start before DHCP gives the host a default route; wait for it (PINSHUO_NETWORK_WAIT seconds, default 90,
# 0 = do not wait), so the containers created next copy a working network. Offline use is allowed: on timeout it only prints a note.
wait_host_network() {
  local limit=${PINSHUO_NETWORK_WAIT:-90} waited=0
  case "$limit" in ''|*[!0-9]*) die_usage "invalid PINSHUO_NETWORK_WAIT: $limit (use a number of seconds)" ;; esac
  host_has_default_route && return 0
  [ "$limit" -gt 0 ] || return 0
  printf 'waiting for the host default route (up to %ss; set PINSHUO_NETWORK_WAIT=0 to skip)...\n' "$limit" >&2
  while [ "$waited" -lt "$limit" ]; do
    sleep 1
    waited=$((waited + 1))
    if host_has_default_route; then
      printf 'host default route is up after %ss\n' "$waited" >&2
      return 0
    fi
  done
  printf 'note: the host still has no default route after %ss; containers started now (Doubao, azure, Xunfei) will not reach the internet until restarted\n' "$limit" >&2
}

# health_start_period <role>: how long the first start may take before a failure counts (seconds).
health_start_period() {
  case "$1" in
    gateway) printf '20s\n' ;;
    qingjian|libime) printf '30s\n' ;;
    wanxiang|rime-ice|rime-frost|azure|azurelive) printf '60s\n' ;;
    *) printf '120s\n' ;;
  esac
}

# runtime_opts <role> [image]: puts this container's limit arguments into the array RUNTIME_OPTS.
# If an image is given, check that it contains pinshuo-healthcheck; if not, no health check is added. The socket name equals the role name (gateway is gateway.sock).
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
    case "$NETWORK_ROLES" in
      *" $role "*)
        # Also fail without an IPv4 default route in the container (needs sh and grep, which these images have).
        check="[\"CMD\",\"sh\",\"-c\",\"$HEALTH_BIN /run/pinshuo/$role.sock && grep -qE '$ROUTE_CHECK_RE' /proc/net/route\"]"
        ;;
    esac
    RUNTIME_OPTS+=(--health-cmd "$check" --health-interval 30s --health-timeout 5s --health-retries 3
      --health-start-period "$(health_start_period "$role")" --health-on-failure "$HEALTH_ON_FAILURE")
  fi
}

# image_has_healthcheck <image>: whether the image contains the health check program. Cached per image; within one up, each image is checked only once.
declare -A HEALTH_IMAGE_CACHE=()
image_has_healthcheck() {
  local image=$1
  if [ -z "${HEALTH_IMAGE_CACHE[$image]:-}" ]; then
    if podman run --rm --entrypoint "$HEALTH_BIN" "$image" --help >/dev/null 2>&1; then
      HEALTH_IMAGE_CACHE[$image]=yes
    else
      HEALTH_IMAGE_CACHE[$image]=no
      printf 'note: image %s has no %s, so no health check is added (it appears after rebuilding the image)\n' "$image" "$HEALTH_BIN" >&2
    fi
  fi
  [ "${HEALTH_IMAGE_CACHE[$image]}" = yes ]
}

usage() {
  cat <<'USAGE'
Usage: bash deploy/pinshuo.sh <command> [arguments]

Commands:
  build [all|voiceprint|gateway|collector|records|doubao|wanxiang|qingjian|libime|asr|asr-<engine>]   build images (default all; excludes the qingjian and libime prototypes, the collector service and the records center; asr builds all speech images except the experimental tinyasr, while asr-sensevoice, asr-funasr, asr-qwen, asr-azure, asr-azurelive, asr-xunfei and asr-tinyasr build just one)
  up [--gateway-only]          start the container set (--gateway-only starts only Gateway, no backends)
  down                         stop and remove the containers, and any leftover Unix sockets
  status                       show container state and socket paths
  restart-records              restart only the records center (after rebuilding its image; Gateway and backends are not touched)
  restart-asr <engine...>      restart only the given speech engine containers (use with PINSHUO_AUDIO_INPUT=1 to switch to Gateway pushing audio; upgrade Gateway first)
  restart-doubao               restart only the Doubao container (use with PINSHUO_AUDIO_INPUT=1 to switch to Gateway pushing audio)
  logs <gateway|voiceprint|collector|records|doubao|wanxiang|rime-ice|rime-frost|qingjian|libime|engine id>  show container logs
  probe [backend id ...] [-- probe options]  validate the backends registered in the Gateway config with tools/pinshuo-probe (all if no id is given; skips sockets that do not exist).
                               Required features are set per backend type (e.g. xunfei requires exclusive). The speech check presses and releases the record key,
                               so run it when nobody is using the input method; it does not change the speech services' config. Exit codes: 0 all passed, 1 some failed, 2 invalid arguments

Common environment variables:
  PINSHUO_RUN_DIR         shared socket directory (default $XDG_RUNTIME_DIR/pinshuo)
  PINSHUO_GATEWAY_CONFIG  Gateway config path (default deploy/gateway.toml)
  PINSHUO_PREFIX          local runtime data directory for the Doubao backend (default $XDG_DATA_HOME/pinshuo/prefix)
  PINSHUO_BRIDGE          local helper program path for the Doubao backend (default $XDG_DATA_HOME/pinshuo/bridge.exe)
  PINSHUO_PULSE_SOCKET    PulseAudio/PipeWire socket (default $XDG_RUNTIME_DIR/pulse/native)
  PINSHUO_AUDIO_INPUT     set to 1: speech recognition containers (doubao, sensevoice, funasr, qwen, azure, azurelive, xunfei) no longer mount the audio socket; Gateway pushes the audio instead (decision 0045; Gateway must be upgraded first).
                          Gateway itself: by default it mounts the host audio socket if one exists (decision 0048); 0 explicitly does not mount it; 1 is an error if the socket is missing
  PINSHUO_HISTORY_DIR     multi-engine selection record directory (default $XDG_DATA_HOME/pinshuo/history)
  PINSHUO_AUDIO_DIR       retained speech audio directory (default $PINSHUO_HISTORY_DIR/audio); the records center mounts it read-only for the utterances page when it exists
  PINSHUO_GATEWAY_IMAGE   Gateway image (default pinshuo-gateway:local)
  PINSHUO_COLLECTOR_IMAGE decision event collector image (default pinshuo-collector:local); starts only if export_listen is set in gateway.toml and the image exists;
                          PINSHUO_COLLECTOR_DIR is the event file directory (default $XDG_DATA_HOME/pinshuo/collector, mode 0700); build it with build collector
  PINSHUO_RECORDS_IMAGE   records center image (default pinshuo-records:local); starts together with the collector; build it with build records;
                          open http://127.0.0.1:$PINSHUO_RECORDS_PORT (default 8787) in a browser. PINSHUO_RECORDS_PROXY_BIND is a second publish address for the local reverse proxy:
                          auto (default; used if docker0 has an address), off (no publish), or an address
  PINSHUO_DOUBAO_IMAGE    Doubao backend image (default pinshuo-backend-doubao:local)
  PINSHUO_WANXIANG_IMAGE  Wanxiang Pinyin backend image (default pinshuo-backend-wanxiang:local)
  PINSHUO_WANXIANG_DIR    Wanxiang data directory, writable (default $XDG_DATA_HOME/pinshuo/wanxiang); Wanxiang starts only if wanxiang.schema.yaml is in it.
                          After starting, it must also be registered in gateway.toml and enabled with pinyin_engines; see backends/wanxiang/README.md
  PINSHUO_WANXIANG_AUTO_PHRASE  keep the Wanxiang auto-phrase filter (true/false, default false); recreate the container after changing it.
  PINSHUO_RIME_ICE_DIR    rime-ice data directory, writable (default $XDG_DATA_HOME/pinshuo/rime-ice); rime-ice starts only if rime_ice.schema.yaml is in it,
                          using the same Wanxiang image. PINSHUO_RIME_FROST_DIR (default .../rime-frost, rime_frost.schema.yaml) is for rime-frost.
                          Prepare the data with backends/wanxiang/scripts/prepare-rime-data.sh
  PINSHUO_QINGJIAN_IMAGE  Qingjian prototype image (default pinshuo-backend-qingjian:local); starts only if the image exists. PINSHUO_LIBIME_IMAGE
                          is the libime prototype image (default pinshuo-backend-libime:local). Build them with build qingjian and build libime
  PINSHUO_QINGJIAN_DICT_DIR Qingjian real lexicon directory (default $XDG_DATA_HOME/pinshuo/qingjian); if it contains dict.qj, it is mounted read-only into the container and used; otherwise the sample lexicon in the image is used
  PINSHUO_ASR_<engine>_IMAGE  image for a speech engine (SENSEVOICE, FUNASR, QWEN, AZURE, AZURELIVE, XUNFEI), including the recognition service and adapter backend (default pinshuo-backend-asr-<engine>:local)
  PINSHUO_<engine>_MODEL_DIR  model directory for SENSEVOICE, FUNASR, QWEN (default $XDG_DATA_HOME/<service name>/models/<model name>, see backends/asr/services/README.md) and TINYASR (default $XDG_DATA_HOME/pinshuo/tinyasr-models)
  PINSHUO_XUNFEI_RUNTIME_IMAGE  base image for xunfei, i.e. the built Xunfei runtime (default localhost/taijie-xunfei-runtime:2.0.51)
  PINSHUO_ADAPTERS_DIR    checkout directory of the commercial input method adapter repo pinshuo-ime-adapters (default ../pinshuo-ime-adapters)
  PINSHUO_AZURE_CONFIG_DIR azure key directory; it must contain credentials.env (default $XDG_CONFIG_HOME/azure-speech-service)
  PINSHUO_AZURELIVE_CONFIG_DIR azurelive key directory; it must contain credentials.env (default $XDG_CONFIG_HOME/azure-live-transcribe)
  PINSHUO_VOCABULARY_DIR  vocabulary directory, optional (default $XDG_DATA_HOME/pinshuo/vocabulary; if that does not exist and the Taijie IME's
                          $XDG_DATA_HOME/taijie-ime/vocabulary exists, the Taijie one is used). Gateway, azure and azurelive mount it read-only
  PINSHUO_SETTINGS_DIR    settings directory, optional (default $XDG_CONFIG_HOME/pinshuo). Gateway mounts it read-only to read the scheduled restart times (decision 0051)
  PINSHUO_TRANSLATE_KEY_DIR  voice translation key directory, optional (default $XDG_CONFIG_HOME/pinshuo-translate); the file azure.key in it is the Azure Translator key. Gateway mounts it read-only (decision 0068)
  PINSHUO_OTEL_ENV_FILE  env file with OTEL_* variables for Gateway metrics export, optional (default $XDG_CONFIG_HOME/pinshuo-otel.env; decision 0087)
  PINSHUO_LOG_MAX_SIZE    per-container log size limit (default 10mb; old content is truncated when it is exceeded; each container also has a memory limit and restart on failure, see the start of the script)
  PINSHUO_PROBE_BIN       path to the probe program (default: the one already built in target/release or target/debug; if neither exists, cargo run)
  PINSHUO_ASR_ENGINES     speech engines to start, space-separated (sensevoice funasr azure azurelive xunfei qwen, plus the experimental tinyasr, never started by default); none starts none;
                          if unset, start those whose model (azure: key; xunfei: image) is complete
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
  command -v podman >/dev/null 2>&1 || die_usage "podman not found"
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
    die_usage "Unix socket path too long ($len > $SOCK_PATH_MAX bytes): $path; shorten PINSHUO_RUN_DIR"
  fi
}

# Speech adapter backends to start. Given by PINSHUO_ASR_ENGINES (space-separated; none means start none);
# if unset, take those in the default list whose requirements are present (model file, key or image; see asr_model_present).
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

# Is it a known speech engine?
asr_known() {
  case " $ASR_ENGINES " in *" $1 "*) return 0 ;; *) return 1 ;; esac
}

# The engine's model directory, the file that shows the model is present, and the image name (azure has no model, it needs a key and vocabulary; xunfei needs a built image).
asr_model_dir() {
  case "$1" in
    sensevoice) printf '%s' "$SENSEVOICE_MODEL_DIR" ;;
    funasr) printf '%s' "$FUNASR_MODEL_DIR" ;;
    qwen) printf '%s' "$QWEN_MODEL_DIR" ;;
    tinyasr) printf '%s' "$TINYASR_MODEL_DIR" ;;
    azure) printf '%s' "$AZURE_CONFIG_DIR" ;;
    azurelive) printf '%s' "$AZURELIVE_CONFIG_DIR" ;;
    xunfei) printf '' ;;
  esac
}

asr_model_marker() {
  case "$1" in
    sensevoice) printf 'model.int8.onnx' ;;
    funasr) printf 'llm.int8.onnx' ;;
    qwen) printf 'onnx_inference.py' ;;
    tinyasr) printf 'zh.tzf' ;;
  esac
}

asr_engine_image() {
  local var
  var="PINSHUO_ASR_$(printf '%s' "$1" | tr '[:lower:]' '[:upper:]')_IMAGE"
  printf '%s' "${!var:-pinshuo-backend-asr-$1:local}"
}

# Whether what the engine needs is present: azure checks the key file, the others check the model file.
asr_model_present() {
  if [ "$1" = "azure" ] || [ "$1" = "azurelive" ]; then
    [ -f "$(asr_model_dir "$1")/credentials.env" ]
  elif [ "$1" = "xunfei" ]; then
    # Xunfei has no model file; it needs the built image (its base image must be on this machine first, see build asr-xunfei).
    podman image exists "$(asr_engine_image xunfei)"
  else
    [ -f "$(asr_model_dir "$1")/$(asr_model_marker "$1")" ]
  fi
}

asr_missing_message() {
  if [ "$1" = "xunfei" ]; then
    printf 'image not found: %s (first run bash deploy/pinshuo.sh build asr-xunfei; its base image %s must be on this machine first, see backends/asr/README.md)' "$(asr_engine_image xunfei)" "$XUNFEI_RUNTIME_IMAGE"
  elif [ "$1" = "azurelive" ]; then
    printf 'azurelive key not found: %s/credentials.env (can be set with PINSHUO_AZURELIVE_CONFIG_DIR; it must contain AZURE_OPENAI_ENDPOINT, AZURE_OPENAI_API_KEY and AZURE_OPENAI_DEPLOYMENT)' "$AZURELIVE_CONFIG_DIR"
  elif [ "$1" = "azure" ]; then
    printf 'azure key not found: %s/credentials.env (can be set with PINSHUO_AZURE_CONFIG_DIR; it must contain AZURE_SPEECH_KEY and AZURE_SPEECH_REGION)' "$AZURE_CONFIG_DIR"
  else
    printf 'model for %s not found: %s/%s (can be set with PINSHUO_%s_MODEL_DIR)' "$1" "$(asr_model_dir "$1")" "$(asr_model_marker "$1")" "$(printf '%s' "$1" | tr '[:lower:]' '[:upper:]')"
  fi
}

asr_container() {
  printf 'pinshuo-asr-%s' "$1"
}

start_asr_engine() {
  local id=$1
  asr_known "$id" || die_usage "unknown speech engine: $id (choose from ${ASR_ENGINES// /|})"
  local sock="$RUN_DIR/$id.sock"
  local name image
  name=$(asr_container "$id")
  image=$(asr_engine_image "$id")
  asr_model_present "$id" || die_usage "$(asr_missing_message "$id")"
  podman image exists "$image" || die_usage "image not found: $image (first run bash deploy/pinshuo.sh build asr-$id)"
  check_sock_len "$sock"
  if container_running "$name"; then
    die_usage "container already running: $name (to restart, first run bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$name"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "found a leftover socket path: $sock (first run bash deploy/pinshuo.sh down, or clean it up manually)"
  fi
  local mounts=(-v "$RUN_DIR:/run/pinshuo")
  local envs=()
  # The recognition service runs inside the container and its socket is in a private directory there; the image's entrypoint script adds --socket. Here only the adapter backend's arguments are given.
  local cmd=(--listen "unix:/run/pinshuo/$id.sock" --engine-id "$id")
  # Speech priority (decisions 0029, 0035): when Gateway auto-registers, it sorts the speech engine list by this; lower numbers win.
  # One adapter program runs several engines, so it is set here. Xunfei is its own program with the priority in its own declaration, so the argument is not passed.
  # Priorities for all backends: network recognizers first (Doubao 10, Sogou 20, azure 30, azurelive 31, Xunfei 40), local models after (sensevoice 50, funasr 60, qwen 70), the experimental tinyasr last (80).
  case "$id" in
    azure) cmd+=(--speech-priority 30) ;;
    azurelive) cmd+=(--speech-priority 31) ;;
    sensevoice) cmd+=(--speech-priority 50) ;;
    funasr) cmd+=(--speech-priority 60) ;;
    qwen) cmd+=(--speech-priority 70) ;;
    tinyasr) cmd+=(--speech-priority 80) ;;
  esac
  # Xunfei's runtime already runs as root in its container, so do not use keep-id;
  # in rootless podman the container's root is the host's current user, which can still read the host audio socket and write the shared socket directory.
  local userns=(--userns=keep-id:uid=1000,gid=1000)
  if [ "$id" = "xunfei" ]; then
    userns=()
  fi
  # Mount only the model or key (read-only); Xunfei mounts nothing.
  if [ "$id" = "azure" ]; then
    mounts+=(-v "$AZURE_CONFIG_DIR:/config/azure-speech-service:ro")
    if [ -d "$VOCABULARY_DIR" ]; then
      mounts+=(-v "$VOCABULARY_DIR:/vocabulary:ro")
    fi
  elif [ "$id" = "azurelive" ]; then
    mounts+=(-v "$AZURELIVE_CONFIG_DIR:/config/azure-live-transcribe:ro")
    if [ -d "$VOCABULARY_DIR" ]; then
      mounts+=(-v "$VOCABULARY_DIR:/vocabulary:ro")
    fi
  elif [ "$id" != "xunfei" ]; then
    mounts+=(-v "$(asr_model_dir "$id"):/models:ro")
  fi
  if [ "${PINSHUO_AUDIO_INPUT:-0}" = 1 ]; then
    # Audio is captured and pushed by Gateway (decision 0045): the container does not mount the host audio socket, and the level is computed by Gateway.
    # Xunfei is the same: it starts a private PulseAudio in its container, and the Xunfei input method reads the virtual microphone there (the image must be a new one that includes pulseaudio).
    # Gateway must already be upgraded to a version that supports audio-input (protocol 1.4), and must be able to capture the microphone.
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

# Wanxiang: starts only if the data directory has a scheme file. A missing image or incomplete data is not an error (it is an optional pinyin provider); just print one line.
# Waits for the running backend containers to create their <id>.sock. Container names are pinshuo-<id> or pinshuo-asr-<id>; Gateway itself is not counted.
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
      printf 'note: these backends have not created their sockets yet, so they will not be registered at startup (Gateway'\''s periodic scan registers them later; not if discover_interval_ms is 0): %s\n' "$missing" >&2
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
}

start_wanxiang() {
  local sock="$RUN_DIR/wanxiang.sock"
  if [ ! -f "$WANXIANG_DIR/wanxiang.schema.yaml" ]; then
    printf 'skipping Wanxiang: no wanxiang.schema.yaml in %s (can be set with PINSHUO_WANXIANG_DIR; for how to prepare it, see backends/wanxiang/README.md)\n' "$WANXIANG_DIR" >&2
    return 0
  fi
  if ! podman image exists "$WANXIANG_IMAGE"; then
    printf 'skipping Wanxiang: image not found %s (first run bash deploy/pinshuo.sh build wanxiang)\n' "$WANXIANG_IMAGE" >&2
    return 0
  fi
  check_sock_len "$sock"
  if container_running "$WANXIANG_CONTAINER"; then
    die_usage "container already running: $WANXIANG_CONTAINER (to restart, first run bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$WANXIANG_CONTAINER"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "found a leftover socket path: $sock (first run bash deploy/pinshuo.sh down, or clean it up manually)"
  fi
  # The first start deploys the scheme, which takes about ten seconds; meanwhile this backend shows as "starting" in Gateway and becomes available when deployment finishes.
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

# Start one Rime scheme instance (rime-ice, rime-frost): uses the Wanxiang backend image; skipped if the data directory has no scheme file.
start_rime_variant() {
  local id=$1 dir schema priority container sock
  dir=$(rime_variant_dir "$id")
  schema=$(rime_variant_schema "$id")
  priority=$(rime_variant_priority "$id")
  container=$(rime_variant_container "$id")
  sock="$RUN_DIR/$id.sock"
  if [ ! -f "$dir/$schema.schema.yaml" ]; then
    printf 'skipping %s: no %s.schema.yaml in %s (prepare it with backends/wanxiang/scripts/prepare-rime-data.sh %s)\n' "$id" "$schema" "$dir" "${id#rime-}" >&2
    return 0
  fi
  if ! podman image exists "$WANXIANG_IMAGE"; then
    printf 'skipping %s: image not found %s (first run bash deploy/pinshuo.sh build wanxiang)\n' "$id" "$WANXIANG_IMAGE" >&2
    return 0
  fi
  check_sock_len "$sock"
  if container_running "$container"; then
    die_usage "container already running: $container (to restart, first run bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$container"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "found a leftover socket path: $sock (first run bash deploy/pinshuo.sh down, or clean it up manually)"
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

# Start the Qingjian or libime prototype container: skipped if the image does not exist (build with `build qingjian` / `build libime` first).
start_prototype() {
  local id=$1 image container sock
  image=$(prototype_image "$id")
  container=$(prototype_container "$id")
  sock="$RUN_DIR/$id.sock"
  if ! podman image exists "$image"; then
    printf 'skipping %s: image not found %s (first run bash deploy/pinshuo.sh build %s)\n' "$id" "$image" "$id" >&2
    return 0
  fi
  check_sock_len "$sock"
  if container_running "$container"; then
    die_usage "container already running: $container (to restart, first run bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$container"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "found a leftover socket path: $sock (first run bash deploy/pinshuo.sh down, or clean it up manually)"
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

# Build one engine's image (the recognition service plus the adapter backend).
build_asr_engine() {
  if [ "$1" = "xunfei" ]; then
    have_source "$XUNFEI_SRC" || die_usage "Xunfei backend not found (commercially licensed input method, in the private repo pinshuo-ime-adapters; missing $ADAPTERS_ROOT/$XUNFEI_SRC; can be set with PINSHUO_ADAPTERS_DIR)"
    podman image exists "$XUNFEI_RUNTIME_IMAGE" || die_usage "missing Xunfei runtime base image: $XUNFEI_RUNTIME_IMAGE (build it on this machine with your own Xunfei install package, see the README of the Xunfei backend in pinshuo-ime-adapters, or set PINSHUO_XUNFEI_RUNTIME_IMAGE)"
    podman build -f "$ADAPTERS_ROOT/$XUNFEI_SRC" \
      --build-arg "XUNFEI_RUNTIME_IMAGE=$XUNFEI_RUNTIME_IMAGE" -t "$(asr_engine_image xunfei)" "$ADAPTERS_ROOT"
    return
  fi
  if [ "$1" = "tinyasr" ]; then
    podman build -f "$ROOT/backends/tinyasr/Containerfile" -t "$(asr_engine_image tinyasr)" "$ROOT"
    return
  fi
  podman build -f "$ROOT/backends/asr/services/Containerfile" --build-arg "ENGINE=$1" -t "$(asr_engine_image "$1")" "$ROOT"
}

build_asr_engines() {
  local id
  for id in $ASR_ENGINES; do
    # Experimental and GPL (decision 0084): built only by an explicit build asr-tinyasr.
    [ "$id" != "tinyasr" ] || continue
    # Machines without Xunfei source or its base image do not build Xunfei, so it does not block the other engines (only an explicit build asr-xunfei reports the error).
    if [ "$id" = "xunfei" ] && ! have_source "$XUNFEI_SRC"; then
      printf 'skipping xunfei: the Xunfei backend in pinshuo-ime-adapters was not found (commercial license, private repo)\n' >&2
      continue
    fi
    if [ "$id" = "xunfei" ] && ! podman image exists "$XUNFEI_RUNTIME_IMAGE"; then
      printf 'skipping xunfei: base image %s is missing\n' "$XUNFEI_RUNTIME_IMAGE" >&2
      continue
    fi
    build_asr_engine "$id"
  done
}

# Whether decision export is enabled in gateway.toml (an uncommented export_listen line).
export_enabled() {
  grep -Eq '^[[:space:]]*export_listen[[:space:]]*=' "$GATEWAY_CONFIG"
}

# Start the collector service. If export is off or the image is missing, skip it with a message and do not abort up. The collector waits for Gateway's export socket by itself and reconnects with backoff, so it need not wait for the socket here.
voiceprint_enabled() {
  grep -Eq '^[[:space:]]*speech_voiceprint_socket[[:space:]]*=' "$GATEWAY_CONFIG"
}

# The voiceprint service is an extra opinion: without its image or model it is skipped with a message, and speech works as before.
start_voiceprint() {
  voiceprint_enabled || return 0
  if ! podman image exists "$VOICEPRINT_IMAGE" || [ ! -f "$VOICEPRINT_MODEL_DIR/model.pt" ]; then
    printf 'skipping voiceprint: needs image %s (build voiceprint) and model.pt in %s (see backends/voiceprint/README.md)\n' "$VOICEPRINT_IMAGE" "$VOICEPRINT_MODEL_DIR" >&2
    return 0
  fi
  if container_running "$VOICEPRINT_CONTAINER"; then
    return 0
  fi
  remove_stopped_container "$VOICEPRINT_CONTAINER"
  mkdir -p -m 0700 "$VOICEPRINT_DIR"
  local mem
  mem=$(mem_limit_for voiceprint)
  podman run -d --name "$VOICEPRINT_CONTAINER" --init \
    --memory "$mem" --memory-swap "$mem" --cpus 8 --restart on-failure --network none \
    --log-driver k8s-file --log-opt "max-size=$LOG_MAX_SIZE" \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    -v "$VOICEPRINT_DIR:/var/lib/pinshuo-voiceprint" \
    -v "$VOICEPRINT_MODEL_DIR:/models:ro" \
    "$VOICEPRINT_IMAGE" serve --socket /run/pinshuo/voiceprint.sock --model /models --memory /var/lib/pinshuo-voiceprint/memory.jsonl --threads 8 >/dev/null
}

start_collector() {
  export_enabled || return 0
  if ! podman image exists "$COLLECTOR_IMAGE"; then
    printf 'skipping collector: image not found %s (first run bash deploy/pinshuo.sh build collector, or set PINSHUO_COLLECTOR_IMAGE)\n' "$COLLECTOR_IMAGE" >&2
    return 0
  fi
  if container_running "$COLLECTOR_CONTAINER"; then
    return 0
  fi
  remove_stopped_container "$COLLECTOR_CONTAINER"
  mkdir -p -m 0700 "$COLLECTOR_DIR"
  local mem
  mem=$(mem_limit_for collector)
  # The image has no pinshuo-healthcheck (it is a single static binary), so no health check is added; process exit is covered by --restart on-failure.
  podman run -d --name "$COLLECTOR_CONTAINER" --init \
    --memory "$mem" --memory-swap "$mem" --restart on-failure \
    --log-driver k8s-file --log-opt "max-size=$LOG_MAX_SIZE" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    -v "$COLLECTOR_DIR:/var/lib/pinshuo-collector" \
    "$COLLECTOR_IMAGE" >/dev/null
}

# Second publish address for the local reverse proxy. auto: used if docker0 has an address (no publish if there is no docker); off: no publish; other values are used as an address.
records_proxy_bind() {
  case "$RECORDS_PROXY_BIND" in
    off | "") return 0 ;;
    auto) ip -4 -o addr show docker0 2>/dev/null | awk '{sub(/\/.*/, "", $4); print $4; exit}' ;;
    *) printf '%s\n' "$RECORDS_PROXY_BIND" ;;
  esac
}

# Start the records center. Like the collector: skipped with a message if export is off or the image is missing; does not abort up. The data directory is mounted read-only (the records center does not write to it).
start_records() {
  export_enabled || return 0
  if ! podman image exists "$RECORDS_IMAGE"; then
    printf 'skipping records center: image not found %s (first run bash deploy/pinshuo.sh build records, or set PINSHUO_RECORDS_IMAGE)\n' "$RECORDS_IMAGE" >&2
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
  # The utterances page (decision 0058) shows text and plays sound; it is on only when the audio store exists. The command repeats the image's defaults because arguments replace them.
  local audio_mounts=() audio_args=()
  if [ -d "$AUDIO_DIR" ]; then
    audio_mounts=(-v "$AUDIO_DIR:/var/lib/pinshuo-audio:ro")
    audio_args=(--data-dir /var/lib/pinshuo-collector --listen 0.0.0.0:8787 --web-dir /usr/share/pinshuo-records/web --audio-dir /var/lib/pinshuo-audio)
  fi
  podman run -d --name "$RECORDS_CONTAINER" --init \
    --memory "$mem" --memory-swap "$mem" --restart on-failure \
    --log-driver k8s-file --log-opt "max-size=$LOG_MAX_SIZE" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    "${ports[@]}" \
    -v "$COLLECTOR_DIR:/var/lib/pinshuo-collector:ro" \
    "${audio_mounts[@]}" \
    "$RECORDS_IMAGE" "${audio_args[@]}" >/dev/null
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
        printf 'skipping doubao: the Doubao backend in pinshuo-ime-adapters was not found (commercial license, private repo)\n' >&2
      fi
      podman build -f "$ROOT/backends/wanxiang/Containerfile" -t "$WANXIANG_IMAGE" "$ROOT"
      build_asr_engines
      ;;
    gateway)
      podman build -f "$ROOT/gateway/Containerfile" -t "$GATEWAY_IMAGE" "$ROOT"
      ;;
    voiceprint)
      podman build -f "$ROOT/backends/voiceprint/Containerfile" -t "$VOICEPRINT_IMAGE" "$ROOT"
      ;;
    collector)
      podman build -f "$ROOT/tools/pinshuo-collector/Containerfile" -t "$COLLECTOR_IMAGE" "$ROOT"
      ;;
    records)
      podman build -f "$ROOT/records/Containerfile" -t "$RECORDS_IMAGE" "$ROOT"
      ;;
    doubao)
      have_source "$DOUBAO_SRC" || die_usage "Doubao backend not found (commercially licensed input method, in the private repo pinshuo-ime-adapters; missing $ADAPTERS_ROOT/$DOUBAO_SRC; can be set with PINSHUO_ADAPTERS_DIR)"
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
    asr-sensevoice|asr-funasr|asr-qwen|asr-azure|asr-azurelive|asr-xunfei|asr-tinyasr)
      build_asr_engine "${target#asr-}"
      ;;
    *)
      die_usage "unknown build target: $target (choose from all|voiceprint|gateway|collector|records|doubao|wanxiang|qingjian|libime|asr|asr-sensevoice|asr-funasr|asr-qwen|asr-azure|asr-azurelive|asr-xunfei|asr-tinyasr)"
      ;;
  esac
}

# Start the Doubao container. With PINSHUO_AUDIO_INPUT=1 the Gateway captures the microphone and pushes it to a virtual microphone inside the
# container (decision 0045); the host audio socket is not mounted then. Only engines that take pushed audio join continuous recording (decision 0078).
start_doubao() {
  local db_sock="$RUN_DIR/doubao.sock"
  if container_running "$DOUBAO_CONTAINER"; then
    die_usage "container already running: $DOUBAO_CONTAINER (to restart, first run bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$DOUBAO_CONTAINER"

  if [ -e "$db_sock" ] || [ -L "$db_sock" ]; then
    die_usage "found a leftover socket path: $db_sock (first run bash deploy/pinshuo.sh down, or clean it up manually)"
  fi

  [ -f "$PREFIX_DIR/$ENGINE_REL" ] || die_usage "missing the Pinshuo-dedicated Doubao prefix ($PREFIX_DIR/$ENGINE_REL); can be set with PINSHUO_PREFIX, or use --gateway-only to start only Gateway"
  [ -f "$BRIDGE_EXE" ] || die_usage "missing Doubao helper program: $BRIDGE_EXE; can be set with PINSHUO_BRIDGE, or use --gateway-only to start only Gateway"

  local audio=() cmd=()
  if [ "${PINSHUO_AUDIO_INPUT:-0}" = 1 ]; then
    audio=(-e PINSHUO_DOUBAO_VIRTUAL_MIC=1)
    # The image's default command reads the input level from the host microphone; --audio-input excludes that option (the Gateway computes the level).
    local arg skip=0
    while IFS= read -r arg; do
      [ -n "$arg" ] || continue
      if [ "$skip" -eq 1 ]; then skip=0; continue; fi
      if [ "$arg" = --level-command ]; then skip=1; continue; fi
      cmd+=("$arg")
    done < <(podman image inspect -f '{{range .Config.Cmd}}{{println .}}{{end}}' "$DOUBAO_IMAGE")
    [ "${#cmd[@]}" -gt 0 ] || die "cannot read the default command of $DOUBAO_IMAGE"
    cmd+=(--audio-input)
  else
    [ -S "$PULSE_SOCKET" ] || die_usage "missing audio socket: $PULSE_SOCKET (can be set with PINSHUO_PULSE_SOCKET)"
    audio=(-v "$PULSE_SOCKET:/tmp/pulse-native" -e PULSE_SERVER=unix:/tmp/pulse-native)
  fi

  runtime_opts doubao "$DOUBAO_IMAGE"
  podman run -d --name "$DOUBAO_CONTAINER" --init \
    "${RUNTIME_OPTS[@]}" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    -v "$PREFIX_DIR:/var/lib/pinshuo/prefix" \
    -v "$BRIDGE_EXE:/opt/pinshuo/bridge/bridge.exe:ro" \
    "${audio[@]}" \
    -e PINSHUO_RESOURCE_DISK_DIRS=/var/lib/pinshuo/prefix \
    "$DOUBAO_IMAGE" "${cmd[@]}" >/dev/null
}

# Restart only Doubao (Gateway and other backends are untouched). Used to switch it after changing PINSHUO_AUDIO_INPUT.
cmd_restart_doubao() {
  require_podman
  [ "$#" -eq 0 ] || die_usage "restart-doubao takes no arguments"
  podman image exists "$DOUBAO_IMAGE" || die "image not found $DOUBAO_IMAGE (first run bash deploy/pinshuo.sh build doubao)"
  stop_and_remove_container "$DOUBAO_CONTAINER"
  rm -f -- "$RUN_DIR/doubao.sock"
  start_doubao
  printf 'restarted doubao\n'
  warn_audio_input_mismatch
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
        die_usage "unknown argument: $1"
        ;;
    esac
  done

  [ -f "$GATEWAY_CONFIG" ] || die_usage "Gateway config file not found: $GATEWAY_CONFIG"
  podman image exists "$GATEWAY_IMAGE" || die_usage "image not found: $GATEWAY_IMAGE (first run bash deploy/pinshuo.sh build gateway)"

  mkdir -p -m 0700 "$RUN_DIR"
  local gw_sock="$RUN_DIR/gateway.sock"
  local db_sock="$RUN_DIR/doubao.sock"
  check_sock_len "$gw_sock"
  check_sock_len "$db_sock"

  if container_running "$GATEWAY_CONTAINER"; then
    die_usage "container already running: $GATEWAY_CONTAINER (to restart, first run bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$GATEWAY_CONTAINER"

  if [ -e "$gw_sock" ] || [ -L "$gw_sock" ]; then
    die_usage "found a leftover socket path: $gw_sock (first run bash deploy/pinshuo.sh down, or clean it up manually)"
  fi

  if [ "$gateway_only" -eq 0 ]; then
    wait_host_network
    if have_source "$DOUBAO_SRC" && ! podman image exists "$DOUBAO_IMAGE"; then
      # A missing image (cleaned up, or retagged) must not take down the whole stack: skip Doubao; pinyin and the other speech engines start as usual.
      printf 'skipping doubao: image not found %s (first run bash deploy/pinshuo.sh build doubao, or set PINSHUO_DOUBAO_IMAGE)\n' "$DOUBAO_IMAGE" >&2
    elif have_source "$DOUBAO_SRC"; then
      start_doubao
    else
      printf 'skipping doubao: the Doubao backend in pinshuo-ime-adapters was not found (commercial license, private repo)\n' >&2
    fi

    local engine
    while IFS= read -r engine; do
      [ -n "$engine" ] || continue
      # Same as Doubao: if the image is missing, skip this engine with a message and do not abort the whole up (a standalone restart-asr still errors strictly).
      if asr_known "$engine" && ! podman image exists "$(asr_engine_image "$engine")"; then
        printf 'skipping %s: image not found %s (first run bash deploy/pinshuo.sh build asr-%s, or set PINSHUO_ASR_%s_IMAGE)\n' \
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

  # Auto-registration (decisions 0029, 0035) first scans the shared directory once when Gateway starts, then rescans every discover_interval_ms.
  # Here we first wait for the just-started backends to create their sockets, so they enter the engine list at startup and need not wait for the next periodic scan;
  # slow-starting backends (Doubao, Sogou) that arrive later will still be registered by the periodic scan. Wait at most 30 seconds; if they have not appeared, only a hint is printed, not a failure.
  if [ "$gateway_only" -eq 0 ]; then
    wait_backend_sockets 30
  fi

  mkdir -p -m 0700 "$HISTORY_DIR"
  # The vocabulary directory is mounted read-only at /vocabulary (vocabulary_dir in gateway.toml points there); if it does not exist it is not mounted, and Gateway uses an empty vocabulary.
  local gateway_mounts=()
  if [ -d "$VOCABULARY_DIR" ]; then
    gateway_mounts+=(-v "$VOCABULARY_DIR:/vocabulary:ro")
  fi
  # Scheduled engine restart (decision 0051): the settings directory is mounted read-only at /settings (settings_dir in gateway.toml points there); without it there is no scheduled restart.
  if [ -d "$SETTINGS_DIR" ]; then
    gateway_mounts+=(-v "$SETTINGS_DIR:/settings:ro")
  fi
  # Voice translation (decision 0068): the Azure key directory, read-only; without it Azure translation is skipped (no key) and nothing else changes.
  if [ -d "$TRANSLATE_KEY_DIR" ]; then
    gateway_mounts+=(-v "$TRANSLATE_KEY_DIR:/etc/pinshuo/translate:ro")
  fi
  # Picture gallery (decision 0067): read-only mount so Gateway can match prefix (#3) and keywords without ever writing the index.
  if [ -d "$IMAGES_DIR" ]; then
    gateway_mounts+=(-v "$IMAGES_DIR:/images:ro" -e PINSHUO_IMAGES_DIR=/images)
  fi
  # Audio input (decisions 0045, 0048): Gateway captures the microphone itself, so it mounts the host audio socket (the image has parec).
  # Default: mount the socket if it exists on the host. When a backend that does not declare audio-input is present, Gateway does not start a capture command, so an extra socket mount has no effect;
  # conversely, if the recognition containers already use --audio-input and Gateway has no mount, their speech is entirely unavailable (decision 0045 item 6; no fallback).
  # PINSHUO_AUDIO_INPUT=1: error if the socket is missing; =0: explicitly do not mount it.
  case "${PINSHUO_AUDIO_INPUT:-}" in
    0) ;;
    1)
      [ -S "$PULSE_SOCKET" ] || die_usage "missing audio socket: $PULSE_SOCKET (Gateway must capture the microphone when PINSHUO_AUDIO_INPUT=1; can be set with PINSHUO_PULSE_SOCKET)"
      gateway_mounts+=(-v "$PULSE_SOCKET:/tmp/pulse-native" -e PULSE_SERVER=unix:/tmp/pulse-native)
      ;;
    *)
      if [ -S "$PULSE_SOCKET" ]; then
        gateway_mounts+=(-v "$PULSE_SOCKET:/tmp/pulse-native" -e PULSE_SERVER=unix:/tmp/pulse-native)
      fi
      ;;
  esac
  # OpenTelemetry metrics (decision 0087): off unless this file exists. It holds OTEL_* lines, usually with a credential (mode 0600).
  if [ -f "$OTEL_ENV_FILE" ]; then
    gateway_mounts+=(--env-file "$OTEL_ENV_FILE")
  fi
  runtime_opts gateway "$GATEWAY_IMAGE"
  start_voiceprint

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
      die "Gateway failed to start and has exited"
    fi
    i=$((i + 1))
    [ "$i" -lt 50 ] || die "timed out waiting for the Gateway socket: $gw_sock"
    sleep 0.2
  done

  start_collector
  start_records

  printf 'Started. Frontend environment variable:\n  export PINSHUO_GATEWAY_ADDR=unix:%s\n' "$gw_sock"
  warn_audio_input_mismatch
}

# Recognition containers already running with --audio-input (audio must be pushed by Gateway). One container name per line.
asr_containers_with_audio_input() {
  local name
  while IFS= read -r name; do
    [ -n "$name" ] || continue
    if podman inspect -f '{{.Config.Cmd}} {{.Config.Entrypoint}}' "$name" 2>/dev/null | grep -q -- '--audio-input'; then
      printf '%s\n' "$name"
    fi
  done < <(podman ps --filter 'name=^pinshuo-asr-' --format '{{.Names}}'; podman ps --filter "name=^${DOUBAO_CONTAINER}\$" --format '{{.Names}}')
}

# Whether the Gateway container has the audio socket mounted.
gateway_has_audio_socket() {
  podman inspect -f '{{range .Mounts}}{{.Destination}}{{"\n"}}{{end}}' "$GATEWAY_CONTAINER" 2>/dev/null | grep -qx '/tmp/pulse-native'
}

# Recognition containers use --audio-input but Gateway has no audio socket: those engines' speech is entirely unavailable, and they do not read another microphone (decision 0045 item 6).
# Only warn; change no containers. Say nothing if Gateway is not running (that is a different problem).
warn_audio_input_mismatch() {
  container_running "$GATEWAY_CONTAINER" || return 0
  gateway_has_audio_socket && return 0
  local names
  names=$(asr_containers_with_audio_input | tr '\n' ' ')
  [ -n "$names" ] || return 0
  printf 'warning: %s already use --audio-input (audio is captured by Gateway), but the Gateway container has no audio socket mounted, so the speech of these engines is unavailable now.\n' "$names" >&2
  printf '       restart Gateway (down first, or podman stop/rm), do not set PINSHUO_AUDIO_INPUT=0, and make sure %s exists.\n' "$PULSE_SOCKET" >&2
}

cmd_down() {
  require_podman
  # Stop the collector first: if Gateway goes first, the collector would reconnect with backoff for nothing.
  stop_and_remove_container "$RECORDS_CONTAINER"
  stop_and_remove_container "$COLLECTOR_CONTAINER"
  stop_and_remove_container "$GATEWAY_CONTAINER"
  stop_and_remove_container "$VOICEPRINT_CONTAINER"
  stop_and_remove_container "$DOUBAO_CONTAINER"
  stop_and_remove_container "$WANXIANG_CONTAINER"
  local id
  for id in $RIME_VARIANTS; do
    stop_and_remove_container "$(rime_variant_container "$id")"
  done
  for id in $PROTO_PROTOTYPES; do
    stop_and_remove_container "$(prototype_container "$id")"
  done
  for id in $ASR_ENGINES; do
    stop_and_remove_container "$(asr_container "$id")"
  done
  for sock in "$RUN_DIR/gateway.sock" "$RUN_DIR/voiceprint.sock" "$RUN_DIR/export.sock" "$RUN_DIR/doubao.sock" "$RUN_DIR/wanxiang.sock" "$RUN_DIR/rime-ice.sock" "$RUN_DIR/rime-frost.sock" "$RUN_DIR/qingjian.sock" "$RUN_DIR/libime.sock" "$RUN_DIR"/{sensevoice,funasr,azure,azurelive,xunfei,qwen,tinyasr}.sock; do
    if [ -S "$sock" ]; then
      rm -f -- "$sock"
    fi
  done
  printf 'Stopped and cleaned up the Pinshuo containers.\n'
}

# Restart only the given speech engine containers (Gateway and other backends are untouched). Used to replace the recognition containers after switching PINSHUO_AUDIO_INPUT.
cmd_restart_asr() {
  require_podman
  [ "$#" -gt 0 ] || die_usage "restart-asr needs at least one engine id (e.g. sensevoice funasr azure)"
  local id
  for id in "$@"; do
    asr_known "$id" || die_usage "unknown speech engine: $id (choose from ${ASR_ENGINES// /|})"
  done
  for id in "$@"; do
    stop_and_remove_container "$(asr_container "$id")"
    rm -f -- "$RUN_DIR/$id.sock"
    start_asr_engine "$id"
    printf 'restarted %s\n' "$id"
  done
  warn_audio_input_mismatch
}

# Restart only the records center (after rebuilding its image; Gateway and backends are untouched).
cmd_restart_records() {
  require_podman
  export_enabled || die "export_listen is not enabled in gateway.toml, so the records center has no data to show"
  podman image exists "$RECORDS_IMAGE" || die "image not found $RECORDS_IMAGE (first run bash deploy/pinshuo.sh build records)"
  stop_and_remove_container "$RECORDS_CONTAINER"
  start_records
  printf 'Records center: http://127.0.0.1:%s\n' "$RECORDS_PORT"
}

cmd_status() {
  require_podman
  podman ps -a --filter "name=^(${GATEWAY_CONTAINER}|${VOICEPRINT_CONTAINER}|${COLLECTOR_CONTAINER}|${RECORDS_CONTAINER}|${DOUBAO_CONTAINER}|${WANXIANG_CONTAINER}|pinshuo-rime-.*|pinshuo-qingjian|pinshuo-libime|pinshuo-asr-.*)$" \
    --format 'table {{.Names}}\t{{.Status}}\t{{.Image}}'
  printf '\nRun dir: %s\n' "$RUN_DIR"
  for sock in gateway.sock export.sock doubao.sock wanxiang.sock rime-ice.sock rime-frost.sock qingjian.sock libime.sock sensevoice.sock funasr.sock azure.sock azurelive.sock xunfei.sock qwen.sock tinyasr.sock; do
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
      printf 'note: the raw Doubao container logs may include the stderr of the engine helper; do not send them out directly.\n' >&2
      podman logs "$DOUBAO_CONTAINER"
      ;;
    voiceprint)
      podman logs "$VOICEPRINT_CONTAINER"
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
    sensevoice|funasr|azure|azurelive|xunfei|qwen|tinyasr)
      podman logs "$(asr_container "$target")"
      ;;
    *)
      die_usage "specify a logs target: gateway, collector, records, doubao, wanxiang, rime-ice, rime-frost, qingjian, libime, or a speech engine (sensevoice funasr azure azurelive xunfei qwen tinyasr)"
      ;;
  esac
}

# Reads the registered backends from the Gateway config: each line is "<id> <address>". It reads the id and address under [[backend]];
# when gateway.discover is set in the config (decision 0029), it also adds the backends that have a socket in the shared directory but no [[backend]] entry.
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

# The features a backend should have (the --require arguments of the probe). Decided by backend id, and only features that follow from the backend type are listed;
# an unknown id gets no expectations and is checked only against its own declaration.
probe_requires() {
  local f=feature.pinshuo.dev
  case "$1" in
    doubao|xunfei) printf '%s\n' --require "$f/pinyin=1" --require "$f/speech=1" --require "$f/exclusive=1" ;;
    wanxiang|rime-ice|rime-frost|qingjian|libime|sogou) printf '%s\n' --require "$f/pinyin=1" ;;
    sensevoice|funasr|qwen) printf '%s\n' --require "$f/speech=1" ;;
    azure|azurelive|tinyasr) printf '%s\n' --require "$f/speech=1" --require "$f/vocabulary=1" ;;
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
    command -v cargo >/dev/null 2>&1 || die_usage "pinshuo-probe not found, and no cargo either: first run cargo build -p pinshuo-probe, or set PINSHUO_PROBE_BIN"
    (cd "$ROOT" && cargo build -q -p pinshuo-probe) >&2
    printf '%s\n' "$ROOT/target/debug/pinshuo-probe"
  fi
}

cmd_probe() {
  local wanted=() extra=()
  while [ $# -gt 0 ]; do
    case "$1" in
      --) shift; extra=("$@"); break ;;
      -*) die_usage "probe options must come after --: $1" ;;
      *) wanted+=("$1"); shift ;;
    esac
  done
  [ -f "$GATEWAY_CONFIG" ] || die_usage "Gateway config not found: $GATEWAY_CONFIG"

  local entries id address
  entries=$(backend_entries)
  [ -n "$entries" ] || die_usage "$GATEWAY_CONFIG registers no backends"
  for id in "${wanted[@]}"; do
    printf '%s\n' "$entries" | awk -v id="$id" '$1 == id { found = 1 } END { exit !found }' \
      || die_usage "$GATEWAY_CONFIG has no backend $id"
  done

  local probe
  probe=$(probe_command)
  local passed=0 failed=0 skipped=0
  while read -r id address; do
    if [ ${#wanted[@]} -gt 0 ]; then
      printf '%s\n' "${wanted[@]}" | grep -qx -- "$id" || continue
    fi
    # A path in the config is the in-container /run/pinshuo; on the host it is RUN_DIR.
    case "$address" in
      unix:/run/pinshuo/*) address="unix:$RUN_DIR/${address#unix:/run/pinshuo/}" ;;
    esac
    case "$address" in
      unix:*)
        if [ ! -S "${address#unix:}" ]; then
          printf '== %s: skipped (socket not found: %s)\n' "$id" "${address#unix:}"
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

  printf 'Probe result: passed %d, failed %d, skipped %d\n' "$passed" "$failed" "$skipped"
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
  restart-doubao)
    shift
    cmd_restart_doubao "$@"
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
