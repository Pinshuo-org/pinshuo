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
