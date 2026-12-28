# Recognition services (backends/asr/services)

Containerized speech engines. One `Containerfile` with the build argument `ENGINE` builds the images for `sensevoice`, `funasr`, `qwen`, `azure` and `azurelive`. Each image contains both the recognition service and the adapter backend (`backends/asr`), so one container is a complete speech backend.

```text
services/
  Containerfile      build argument ENGINE selects the engine
  entrypoint.sh      starts the recognition service first, then the adapter backend
  common/            shared recognition-service base class local_asr_service.py
  sensevoice/        requirements.txt (uses the SenseVoice engine built into the base class)
  funasr/            funasr_asr_service.py, requirements.txt
  qwen/              qwen_asr_service.py, requirements.txt
  azure/             azure_service.py, requirements.txt (does not use the shared base class)
  azurelive/         azurelive_service.py (reuses azure_service.py's session protocol and vocabulary reading), requirements.txt, test_azurelive.py
```

| Engine | Recognition | Status |
| --- | --- | --- |
| `sensevoice` | SenseVoice (sherpa-onnx, CPU) | containerized |
| `funasr` | Fun-ASR-Nano int8 (sherpa-onnx, CPU) | containerized |
| `qwen` | Qwen3-ASR-0.6B (ONNX Runtime, CPU) | containerized |
| `azure` | Azure Speech SDK (cloud service, audio is uploaded) | containerized |
| `azurelive` | `gpt-live-transcribe` over the Azure realtime WebSocket (cloud service, audio is uploaded) | containerized |
| `tinyasr` | tinyasr, Chinese model, with hotwords (CPU) | experimental, not started by default; its own image, see [`backends/tinyasr`](../../tinyasr/README.md) |

## Origins

The scripts are copied from taijie-ime's recognition services (installed under `~/.local/share/<service name>/`) and are **no longer synced from upstream**: changes are made in this repository.

| File | Origin | Changes |
| --- | --- | --- |
| `common/local_asr_service.py` | `funasr-asr-service/local_asr_service.py` (the same as the one in `qwen-asr-service`, and newer than the one in `local-asr-service`: the engine can be passed in, `serve` can specify the socket and label, and no draft is made when the draft interval is 0) | A service may set `max_request_bytes` for larger request lines (tinyasr's vocabulary). All these engines share this one file |
| `funasr/funasr_asr_service.py` | `funasr-asr-service/funasr_asr_service.py` | None |
| `qwen/qwen_asr_service.py` | `qwen-asr-service/qwen_asr_service.py` | None |
| `azure/azure_service.py` | `azure-speech-service/azure_service.py` | None |
| `tinyasr/tinyasr_asr_service.py` | Written in this repository | |

`azurelive/azurelive_service.py` was written in this repository (decision 0077). Its tests need no network or key: `python3 -B azurelive/test_azurelive.py`, run from this directory.

The socket, model directory and draft interval are given by environment variables (`LOCAL_ASR_*`, `FUNASR_ASR_*`, `QWEN_ASR_*`, `AZURE_SPEECH_SOCKET`), set by the entrypoint script. For azure, the key and vocabulary locations are passed to the script as `XDG_CONFIG_HOME=/config` and `TAIJIE_VOCABULARY_DIR=/vocabulary` (mounts are in `deploy/pinshuo.sh`). The draft interval defaults to 2 seconds, the same as taijie-ime's systemd units.
The recognition service may additionally support one socket method, `vocabulary.set` (`params.phrases`, replaces the whole table, an empty table clears it, returns `accepted`). Only azure implements it so far. The adapter backend passes the Gateway-pushed vocabulary to it only when started with `--vocabulary` (decision 0008).

## Conventions

- Models and keys are not in the image; they are mounted read-only at runtime. The image must be buildable on a machine without them (the same goes for azure's key directory and vocabulary directory).
- The recognition service's socket lives in a private container directory and is not mounted on the host.
- In the entrypoint script, if either the recognition service or the adapter backend exits, the container exits and the orchestration restarts it.
- Adding an engine = add `services/<engine>/` (script and `requirements.txt`), and register it in the entrypoint script, `deploy/pinshuo.sh` and `deploy/compose.yaml`.
