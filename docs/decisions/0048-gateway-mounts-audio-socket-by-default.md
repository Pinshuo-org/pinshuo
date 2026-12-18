# 0048 The Gateway mounts the host's audio socket by default, and warns when the settings disagree

Status: Accepted (2026-12-16). Supplements ADR 0045: the protocol and the Gateway code are unchanged; only the default behaviour of `deploy/pinshuo.sh` changes.

## Context

ADR 0045 has the recognition containers (sensevoice, funasr, qwen, azure, xunfei) use `--audio-input`: they no longer read the microphone themselves, and the Gateway captures audio with `parec` and pushes it to them. The single switch `PINSHUO_AUDIO_INPUT=1` controlled two things at once: the recognition containers get `--audio-input` and do not mount the audio socket, and the Gateway mounts the host's audio socket.

If the variable was forgotten when the Gateway was restarted, the Gateway had no audio socket, and capture could not start. Under ADR 0045 item 6, the speech path for an engine that declares `audio-input` is then wholly unavailable, and it does not fall back to reading another microphone. This failure is silent: the Gateway health check is green, pinyin works as usual, and it is discovered only when the speech key is pressed. On 2026-12-16 this was discovered only by observing the mounts of an old container, when restarting the Gateway required the variable.

## Decision

1. **The Gateway mounts the audio socket by default: if the host has `PINSHUO_PULSE_SOCKET` (default `$XDG_RUNTIME_DIR/pulse/native`), it is mounted; if not, it is not mounted, and no error is raised.** If no backend declares `audio-input`, the Gateway never starts the capture command (`speech_audio_command`), so an extra mounted socket has no effect.
2. **What `PINSHUO_AUDIO_INPUT` means for the Gateway:** unset gives the default above; `0` explicitly does not mount; `1` requires the socket to exist and reports an error if it does not (as before).
3. **The recognition containers' half is unchanged.** Only `PINSHUO_AUDIO_INPUT=1` adds `--audio-input` to the recognition containers and stops them mounting the socket; by default they still read the microphone themselves. ADR 0045 requires the recognition container images to be the new versions, so this half cannot be turned on by default.
4. **`up` and `restart-asr` check once at the end:** if a recognition container is already `--audio-input` but the running Gateway has no audio socket mounted, a warning is printed to standard error, explaining that these engines' speech is now unavailable and how to fix it. It only warns; it changes no containers. If the Gateway is not running, it says nothing.

## Alternatives given up

- **Defaulting `PINSHUO_AUDIO_INPUT` entirely to 1.** It would leave people who start recognition containers from old images with no sound at all.
- **Having the Gateway fall back to another microphone when capture fails.** ADR 0045 item 6 already rejected this: the same press would have two audio streams out of sync.
- **`compose.yaml` is not changed.** Its Gateway service has its own mount syntax; this item covers only `deploy/pinshuo.sh`.

## Implementation status

2026-12-16: the Gateway mount in `deploy/pinshuo.sh`, `asr_containers_with_audio_input`, `gateway_has_audio_socket`, and `warn_audio_input_mismatch`, plus the help text. Verification:

- Four combinations under a fake `podman`: not mounted and `--audio-input` (warns); mounted, not `--audio-input`, Gateway not running (no warning); and the other two (no warning).
- Read-only check in the real environment: 5 containers with `--audio-input` are found, the Gateway has the socket mounted, no warning.
- Restarting the Gateway without `PINSHUO_AUDIO_INPUT`: the container mounts `/tmp/pulse-native`, is healthy, and speech works.

There are no automated tests (the script has no test framework); `deploy/tests/probe-smoke.sh` covers only the validator.
