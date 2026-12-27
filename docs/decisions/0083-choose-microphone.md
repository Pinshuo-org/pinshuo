# 0083 The microphone for voice input can be chosen

Status: Accepted (2026-12-27). Supplements ADR 0045 (the Gateway captures the microphone).

## Context

The Gateway records from the system default microphone. To use another one for voice input, the user had to change the default for the whole desktop, or edit `speech_audio_command` in `gateway.toml` and restart the Gateway.

## Decision

1. **One setting, `audio-input-device`**, in the settings directory: `default` (no file means the same) follows the system default; anything else is a PulseAudio source name. It is written by the settings panel and by `pinshuo config set audio-input-device <name>`.
2. **The Gateway reads it at the start of each recording** (no restart) and passes it to the capture command as `PULSE_SOURCE`. The command itself does not change, so a custom `speech_audio_command` that is a PulseAudio client follows the setting too.
3. **A device that is not there does not break voice input.** PipeWire's PulseAudio server gives a client that names a missing source the default one (checked with `parec` on this machine). The panel keeps the choice listed and says so. This is not the fallback ADR 0045 item 6 rejects: there is still one capture, shared by all engines.
4. **The panel lists the devices with `pactl`**, without the speaker monitors, on Linux only. Without `pactl` only "follow the system" (and a stored choice) is listed.

## Consequences

- The setting covers every engine that declares `audio-input`. A backend started without `--audio-input` reads the microphone itself and ignores it.
- The settings directory has to be mounted into the Gateway (`settings_dir`, ADR 0051).
- The Gateway image and the UI helper both need an update before the setting works.
