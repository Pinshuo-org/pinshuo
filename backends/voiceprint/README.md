# Voiceprint vote service

A local service that adds one opinion to the forks of the choice card, from the sound ([decision 0092](../../docs/decisions/0092-voiceprint-vote.md)). It remembers how each reading you confirmed sounded, and votes for the closest one when it is clearly ahead.

## Turn it on

1. Get the model (about 900 MB, once):

   ```
   hf download FunAudioLLM/SenseVoiceSmall --local-dir ~/.local/share/pinshuo/voiceprint-model
   ```

2. Build the image: `bash deploy/pinshuo.sh build voiceprint`.
3. In `gateway.toml`, set `speech_voiceprint_socket = "/run/pinshuo/voiceprint.sock"`. The Gateway must capture the audio itself (`PINSHUO_AUDIO_INPUT=1`).
4. `bash deploy/pinshuo.sh up` starts the service before the Gateway.

It starts with an empty memory and learns from each card you confirm. To learn from retained recordings first, run the image once with the same mounts plus the collector's event directory and the audio directory, both read-only:

```
bootstrap --model /models --memory /var/lib/pinshuo-voiceprint/memory.jsonl --events-dir /events --audio-dir /audio
```

Stop the service while this runs.

## Data

`memory.jsonl` under `$XDG_DATA_HOME/pinshuo/voiceprint` (mode 0600) holds the words you confirmed and vectors computed from your voice. Nothing is sent anywhere; the container has no network. Delete the file and restart the service to forget everything.

## Socket protocol

One request per connection: a JSON line, answered by a JSON line.

| `op` | Request | Reply |
| --- | --- | --- |
| `encode` | `key`, `bytes`, then that many bytes of 16 kHz s16le mono audio | `ok` |
| `vote` | `key`, `lanes` (`[[engine, text], …]`) | `votes` (`engine`, `start`, `len` in letters and digits of that engine's text); `detail`, one list per fork with `remembered` and `similarity` for every reading |
| `learn` | `key`, `lanes`, `text` (what was confirmed) | `learned` |

## Tests

`python3 -m unittest discover -s backends/voiceprint/tests` (the memory test needs numpy).
