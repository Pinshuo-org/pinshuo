# pinshuo-voice-analysis

Reads the retained speech audio (ADR 0056) and the collector's decision events (ADR 0049), and writes a review of how the speech sounded and where the engines went wrong. Design and limits: ADR 0057.

Local only. Standard library only. Opus is decoded with `ffmpeg` or `opusdec`.

```sh
python3 voice_analysis.py --since 2026-12-01            # default directories, output in ~/.local/state/pinshuo/voice-analysis
python3 voice_analysis.py --no-audio --out ./report     # text-only, no decoder needed
python3 -I -m unittest discover -s tests                # tests
```

Options: `--audio-dir` (default `$PINSHUO_AUDIO_DIR` or `~/.local/share/pinshuo/history/audio`), `--events-dir` (default `~/.local/share/pinshuo/collector`), `--since yyyy-mm-dd`, `--no-audio`, `--out`.

Output (directory 0700, files 0600): `utterances.jsonl` (one row per utterance), `summary.json`, `report.md`. They hold recognised text and voice-derived figures: do not commit or upload them.

The numbers are signals, not a score. A low signal-to-noise ratio or a repeated misheard word may be the microphone, the room or the engine. Thresholds are constants at the top of `voice_analysis.py`.

## Fork experiment: does the audio help to choose between engines?

`fork_experiment.py` takes the utterances you confirmed on the choice card where the engines wrote different things. At each such place (a fork) it puts every reading back into one sentence and scores it with a local text model and with the CTC head of SenseVoiceSmall on the retained audio. The newest 40% of the utterances measure how often each method, alone or combined with per-engine history, picks the reading you confirmed.

Unlike `voice_analysis.py` it needs third-party packages and two models, fetched from Hugging Face on the first run; `uv` installs the packages. Audio and text stay on this machine. It writes counts to `summary.json` and per-fork scores without text to `forks.jsonl`, in `~/.local/state/pinshuo/fork-experiment`.

```sh
uv run fork_experiment.py --events-dir ~/.local/share/pinshuo/collector --audio-dir ~/.local/share/pinshuo/history/audio
```

Both `--events-dir` and `--audio-dir` can be given more than once. `--limit N` scores only the newest N utterances.

`fork_memory.py` takes the same directory options and runs after it. It tests two memories of earlier choices, each using only older utterances: what you confirmed before among the same readings, and how close the sound at a fork is to the cuts of the recording where you confirmed each reading. It writes `memory.json` in the same directory.

`fork_gate.py` takes the same directory options and needs no earlier run. It asks whether a learnt replacement (what your confirmations changed in an engine's text) should be applied only when the audio agrees. It compares replacing every time, replacing while you corrected that text more often than you kept it, and both behind an audio gate, and counts right text made wrong. The gate's threshold is chosen on the older 60% of the decisions; the numbers are from the rest. It writes counts to `gate.json` in the same directory.

## Offline English speaking coach prototype

`voice_coach.py` reviews clips you select, without reading the collector or changing what Pinshuo types. It uses local Qwen3-ASR in source-language mode. The report keeps the original-language transcript and replay together. English clips get pace, pauses, rough pitch span when measurable, and two suggestions for the next take. `--work` tailors the wording suggestions to a work setting. Chinese clips, detected Chinese–English mixtures, and unclear results don't get English feedback. Language detection can miss code-switching; check the transcript against the audio. This prototype doesn't grade pronunciation, grammar, professionalism, or proficiency.

Run from this directory with the existing local Qwen image and model installed. Put the WAV clips you choose in a separate directory. Each clip must be 16 kHz, mono, 16-bit PCM, up to 30 seconds. Convert a chosen recording first if needed (including an Opus file from `pinshuo voice-audio export`):

```sh
ffmpeg -nostdin -i /path/to/chosen.opus -ar 16000 -ac 1 -c:a pcm_s16le /path/to/clips/take.wav
```

```sh
clips=/path/to/clips
model="${HOME}/.local/share/qwen-asr-service/models/qwen3-asr-0.6b"
out="${XDG_STATE_HOME:-$HOME/.local/state}/pinshuo/voice-coach"
install -d -m 700 "$out"
podman run --rm --pull=never --network none --userns=keep-id --cap-drop=all \
  --read-only --tmpfs /tmp:rw,size=256m --env NUMBA_CACHE_DIR=/tmp/numba \
  --security-opt label=disable \
  -v "$PWD:/tool:ro" -v "$model:/models:ro" -v "$clips:/clips:ro" -v "$out:/out:rw" \
  --env PYTHONPATH=/opt/asr --entrypoint /opt/asr/venv/bin/python \
  localhost/pinshuo-backend-asr-qwen:local \
  -B /tool/voice_coach.py --model-dir /models --out /out/report.html --work /clips/take.wav
```

Open `report.html` from the output directory in a browser, replay a clip, then try one of the suggestions aloud. Use a fresh output filename for each run; the tool refuses to overwrite a report. The report embeds the private recording, so don't commit or upload it.
