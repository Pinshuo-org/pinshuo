# 0057 Voice history tools: `pinshuo voice-audio` manages the store, `tools/pinshuo-voice-analysis` reads it and the events and writes a review

Status: Accepted (2026-12-19). Follows ADR 0056, which left two things open: a command for the store and an analysis service. The body of 0056 is not changed.

## Decision

1. **`pinshuo voice-audio list|export|clear|path`** (`tools/pinshuo-cli/src/voice_audio.rs`) works on the files of ADR 0056 directly, like the other `pinshuo` commands; it does not connect to the Gateway. The layout logic is in `crates/pinshuo-config/src/audio_store.rs`, and a Gateway test (`store_layout_agrees_with_the_cli_library`) keeps the writer and the reader in agreement.
   - Directory: `--audio-dir`, else `PINSHUO_AUDIO_DIR`, else `$XDG_DATA_HOME/pinshuo/history/audio`. `pinshuo paths` shows it.
   - Filters: `--day`, `--since`, `--before`, `--id`. Duration is read from the Ogg Opus headers, with no decoder.
   - `export <dest>` copies the selected files, and nothing is sent anywhere.
   - `clear` needs a filter or `--all`, and refuses both at once. Without `--yes` it only reports what it would delete and exits 1. It touches only `<yyyy-mm-dd>/*.opus` files.
   - The skill `skills/pinshuo/SKILL.md` says the audio is the user's private voice: export only when asked, clear only with the user's agreement.
2. **`tools/pinshuo-voice-analysis`** is a stdlib-only Python program (`voice_analysis.py`), not part of the Cargo workspace and not in the image. It joins the collector's `events-*.jsonl` (ADR 0049) with the audio store by `utterance_id`, and writes `utterances.jsonl`, `summary.json` and `report.md` into `$XDG_STATE_HOME/pinshuo/voice-analysis` (directory 0700, files 0600).
   - Per utterance, from the audio: speech level, peak and clipping, signal-to-noise, speech ratio, pauses, and speaking rate (Chinese characters per second, English words per minute, only when the speech is long enough to mean something). From the events: how far the engines agree, whether the person chose between engines, whether the choice was undone or re-chosen. Flags: `low_level`, `clipping`, `noisy`, `long_pause`, `slow`, `fast`, `engines_disagree`, `corrected`, `person_chose_between_engines`, `miss_*`.
   - Across the period: per-day figures, and short stretches that the engines repeatedly heard differently from the final text, each with a ready `pinshuo voice-term add` line.
   - It is rule-based and deterministic. There is no model and no score of the person. Every number is a signal to listen again to, because an engine can be wrong on a clear voice.
   - Opus is decoded with `ffmpeg` (or `opusdec`); `--no-audio` runs the text-only part without either.
3. **Nothing leaves the machine.** Neither tool uploads. The analysis output holds recognised text, so it is private as well; it is never written under the repository or into logs.

## Not done

- **No pronunciation scoring against a reference** (phoneme alignment, tone accuracy). That needs a speech model and reference text for what was meant, not what was recognised. The signals above are the part that can be done without them.
- **No coaching text.** The report lists what to listen to; it does not advise.
- **The analysis tool is not packaged or scheduled.** It is run by hand.
- **Engines that do not declare `audio-input` have no audio** (ADR 0056), so their utterances show only the text part.

## Verification

- `python3 -I -m unittest discover -s tests` in `tools/pinshuo-voice-analysis`: synthetic audio for level, noise, clipping, pauses and silence; rate and confusion extraction; event loading (duplicates, marker lines, corrections); a real `opusenc` file decoded and measured (skipped where `opusenc` or a decoder is missing); the command line's output modes.
- `cargo test -p pinshuo-config -p pinshuo-cli` (store logic and the `voice-audio` subcommands, on a temporary directory).
