# Speech adapter backend (backends/asr)

Exposes the recognition services of the taijie-ime family through Pinshuo's engine protocol (`protocol/engine`). One process serves one recognition service and declares only speech capability (feature `feature.pinshuo.dev/speech`), not `feature.pinshuo.dev/exclusive`.

The five recognition services (`sensevoice`, `funasr`, `qwen`, `azure`, `azurelive`) are all containerized: one container runs both the recognition service and the adapter backend (see "Containerized engines" below), with no dependency on systemd user services on the host. The adapter binary itself still supports `--socket` to connect to a recognition service you run yourself (the protocol is JSON lines), but the repository no longer ships an image that contains only the adapter backend; to use it that way, build the binary yourself or include it in another image.

Adapted services:

| Engine id | Service name | Notes |
| --- | --- | --- |
| `sensevoice` | `local-asr-service` | Local SenseVoice (CPU), **containerized** |
| `funasr` | `funasr-asr-service` | Fun-ASR-Nano (sherpa-onnx, CPU), **containerized** |
| `azure` | `azure-speech-service` | Azure Speech SDK streaming recognition, **containerized** (audio is uploaded to Azure) |
| `qwen` | `qwen-asr-service` | Qwen3-ASR (ONNX, CPU), **containerized** |
| `azurelive` | `azurelive-speech-service` | `gpt-live-transcribe` on Azure over the realtime WebSocket, **containerized** (audio is uploaded to Azure; decision 0077) |


## Containerized engines

`sensevoice`, `funasr`, `qwen`, `azure` and `azurelive` share one `services/Containerfile`. The build argument `ENGINE` selects the engine (`bash deploy/pinshuo.sh build asr-sensevoice|asr-funasr|asr-qwen|asr-azure`; `build asr` builds all of them). Each engine has one image, `pinshuo-backend-asr-<engine>:local`:

- The image contains the adapter backend, the shared recognition-service base class and the engine's recognition-service scripts (`services/common/`, `services/<engine>/`, copied from taijie-ime; origins and changes are in `services/README.md`), a Python virtual environment (dependencies in `services/<engine>/requirements.txt`), and `parec` for reading the microphone.
- **Models are not in the image.** They are mounted read-only at `/models` in the container. The directory is set with `PINSHUO_<ENGINE IN UPPERCASE>_MODEL_DIR` and defaults to the models the host's taijie-ime already has:

  | Engine | Default model directory (under `$XDG_DATA_HOME`) | Approx. size |
  | --- | --- | --- |
  | `sensevoice` | `local-asr-service/models/sense-voice` (`model.int8.onnx`, `tokens.txt`) | 228 MB |
  | `funasr` | `funasr-asr-service/models/funasr-nano-int8` (three `.int8.onnx` files plus the `Qwen3-0.6B/` tokenizer files) | 963 MB |
  | `qwen` | `qwen-asr-service/models/qwen3-asr-0.6b` (`onnx_models/` plus `onnx_inference.py`, `tokenizer.json`) | 2.5 GB |

  Qwen's inference code `onnx_inference.py` belongs to the model directory and is not in the image.
- **azure has no model; it needs a key and a vocabulary**. Both are mounted read-only at runtime, and the image contains no keys:
  - The key directory `PINSHUO_AZURE_CONFIG_DIR` (default `$XDG_CONFIG_HOME/azure-speech-service`; it must contain `credentials.env` with `AZURE_SPEECH_KEY` and `AZURE_SPEECH_REGION`) is mounted at `$XDG_CONFIG_HOME/azure-speech-service` in the container. The directory is mounted rather than a single file, so that when an editor replaces the file the container reads the new one.
  - **azurelive needs a deployment of `gpt-live-transcribe` on a Microsoft Foundry resource.** Its key directory `PINSHUO_AZURELIVE_CONFIG_DIR` (default `$XDG_CONFIG_HOME/azure-live-transcribe`) holds `credentials.env` with `AZURE_OPENAI_ENDPOINT` (`https://<resource>.openai.azure.com`), `AZURE_OPENAI_API_KEY` and `AZURE_OPENAI_DEPLOYMENT`, and is mounted read-only. The vocabulary is sent as `keywords` (at most 1000) and the language hints are `zh,en` (`AZURE_LIVE_LANGUAGES`). One WebSocket is reused across utterances; if it breaks, the utterance is sent again on a new one, once. A rate limit fails the utterance as `rate_limited`. Azure bills by audio duration.
  - The vocabulary directory `PINSHUO_VOCABULARY_DIR` (default `$XDG_DATA_HOME/taijie-ime/vocabulary`) is optional and is mounted at `/vocabulary`. The words in `voice-terms/` and `hotwords/` are passed to Azure as phrase hints (at most 500). If the directory does not exist it is not mounted; recognition still works, just without a phrase list. The Gateway also reads this vocabulary and pushes the whole table over the connection (`SetVocabulary`; the adapter declares it with `--vocabulary` and turns it into the recognition service's `vocabulary.set`; the entrypoint script enables this only for azure). Once a vocabulary has been received from the Gateway, that one takes precedence (an empty table counts); until then this directory is still read. The `sensevoice`, `funasr` and `qwen` recognition services have no hotword interface, so they do not declare it; for them the vocabulary is only the Gateway's local replacement (decision 0008).
  - This path uploads the recordings to Azure, the same as the host's `azure-speech-service`.
- The host's corresponding `local-asr-service`, `funasr-asr-service`, `qwen-asr-service` and `azure-speech-service` are no longer needed. While they run they only take up memory (Qwen about 3 GB), and Azure would also upload audio a second time, so they can be stopped. (On this machine the `funasr-asr-service`, `qwen-asr-service`, `azure-speech-service` and `xunfei-speech-service` units were deleted on 2026-12-17, and `local-asr-service` is still registered as temporary and disabled; the units are recorded in fedora-service.) `deploy/pinshuo.sh up` starts these engines when their model files (for azure, `credentials.env`) exist, and no longer checks the host socket.

## Known issues


## Running

```bash
pinshuo-backend-asr --listen unix:/run/pinshuo/sensevoice.sock --engine-id sensevoice \
  --socket /run/user/1000/local-asr-service/api.sock \
  --level-command "parec --raw --format=s16le --rate=8000 --channels=1 --latency-msec=40"
```

`--level-command` is optional. When set, the capability declaration includes the `feature.pinshuo.dev/speech-level` feature, and the Gateway receives the input level (only the volume is computed; no audio is saved).

### Audio pushed by the Gateway (`--audio-input`, decision 0045)

With `--audio-input`, the backend declares `feature.pinshuo.dev/audio-input`. The microphone is captured centrally by the Gateway, which pushes each utterance's audio to the backend over the `SpeechAudio` stream. The backend orders it by byte offset (removing duplicates and reordering; a gap is skipped after 500 ms) and sends it in order to the recognition service with its `speech.audio` method (base64 in the JSON line, at most 3000 bytes each).
The recognition service no longer uses `parec` to record the microphone (it uses `PushRecorder` when `ASR_AUDIO_INPUT=1`; the container entrypoint script sets this itself when it sees `--audio-input`). So the container **does not need the host's PulseAudio socket mounted**. The input level is computed by the Gateway from the same audio, and `--level-command` must not be given with it (setting both fails at startup).

- Release waits for the audio to finish: when `SpeechRelease` arrives, the backend waits until the audio after `end` has all been sent to the recognition service (up to `--audio-drain-max-ms`, default 3000) before it sends `speech.release` to the service.
  If the Gateway never opened an audio stream during the session, it does not wait (old Gateway: the recognition service receives no audio and fails with `no_audio`). **Upgrade the Gateway first, then add `--audio-input` to the container.**
- Local models do not need replay (`replay`): recognition starts only after release, so there is no "cloud connection failed, record again" case.
- Applies to sensevoice, funasr, qwen, azure (Azure's push input takes this audio directly) and iFlytek. The iFlytek recognition client reads the system microphone itself and cannot take a stream, so the iFlytek container runs a private PulseAudio as a virtual microphone (null-sink `pinshuo_mic`, `start_virtual_mic` in `xunfei_service.py`). The `speech.audio` audio is written into it by `pacat` at real-time speed, and on release it waits for this segment to finish playing before notifying the bridge. The container likewise does not mount the host audio socket. The image must include pulseaudio (the Containerfile in the private pinshuo-ime-adapters repository already installs it).
- The recognition service's `speech.audio` only checks the session id, not the connection; audio sent after release is rejected (`unknown_session`).

The containers and orchestration are in `services/` and `deploy/pinshuo.sh` (`bash deploy/pinshuo.sh build asr`; `up` starts one container for each engine whose models are complete). The entrypoint script in the container adds `--socket` for you.

## Behaviour

- Each speech session holds one connection to the recognition service (the service's session belongs to the connection, so a disconnect cancels it).
- Error mapping from the recognition service: `speech_busy` → `ENGINE_HELD_BY_SPEECH`, `unknown_session` → `UNKNOWN_SESSION`, `final_not_ready` → `FINAL_NOT_READY`, `recognition_failed` and others → `ENGINE_UNAVAILABLE`.
- Health: a recognition service `status.state` of ready means ready, starting means starting, and a socket that cannot be connected to is `DEPENDENCY_MISSING`.
- Pinyin RPCs return gRPC `UNIMPLEMENTED`.
- How multiple engines are merged and chosen: see `docs/decisions/0007-multi-engine-speech.md`.

## Tests

```bash
cargo test -p pinshuo-backend-asr
```

Protocol tests (10) run against a fake JSON service. Only the recognition services that were actually run on the test machine have been verified; the one that was not run (Qwen) has no end-to-end verification.
