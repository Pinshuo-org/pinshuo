# vocab-corpus: synthetic corpus with hotword labels

It answers one question: **how many of the expected hotwords does the recognition result gain when the hotword list is combined with the Gateway's vocabulary correction (decision 0008 exact replacement, decision 0036 pronunciation-fuzzy matching and multi-engine consensus)?** Method: write sentences from the hotwords, synthesize speech, recognize it with local recognition models, then replay the recognized text through the Gateway's correction code, and count whether the expected hotwords appear.

## What it is not

- **Not real human speech.** The synthetic voices are clean, standard in pronunciation, and free of accents and noise. The result is "an upper-bound reference under ideal voices", not a real recall rate.
- The two recognition engines (SenseVoice, Fun-ASR-Nano) often make the same mistakes, so the "multi-engine consensus" column is both more pessimistic and more optimistic than a real multi-engine setup (shared errors are protected). Do not treat it as independent evidence.
- There are no results for qwen, azure or xunfei.
- The corpus, audio and recognition results are **not kept in the repository**: all are written to `~/.local/share/pinshuo/vocab-corpus/` (the audio is several hundred MB). The repository holds only the scripts that generate them and the hotword list.

## Files

| File | Purpose |
| --- | --- |
| `terms.tsv` | 84 terms in four categories: `en-special` (English proper names, `HagiCode`, `MkDocs`, `SQLite`), `en-common` (common English words, `token`, `rebase`), `zh-coined` (coined Chinese concepts, `锁文件`, `作用域`), `zh-short` (two-character words). Has a "念法" (pronunciation) column; English proper names can have several pronunciations. |
| `vocabulary/hotwords/corpus.txt`, `vocabulary/voice-terms/corpus.txt` | The matching hotword and term lists; same format as `hotwords/` and `voice-terms/` (decision 0008). |
| `gen_corpus.py` | Deterministically generates sentences: each term is placed in 12 Chinese and 4 English carrier sentences, plus concatenated sentences of two terms, plus negative examples without hotwords (including sound-alike traps such as `压缩文件` and `作用于`). Writes to standard output. |
| `synth.py` | Synthesizes speech (`--tts melo` for local MeloTTS, or `--tts edge` for online edge-tts). |
| `recognize.py` | Recognizes with local sherpa-onnx models (`sensevoice`, `funasr`) and writes `results-<engine>.jsonl`. |
| `../../gateway/src/vocabulary_replay.rs` | Ignored test `vocab_replay`: applies four treatments in turn to each recognition result (as-is / exact / fuzzy / multi-engine comparison) and tabulates by engine and category. |

## Run it

Setup (once):

```sh
uv venv ~/.local/share/pinshuo/vocab-corpus/venv
~/.local/share/pinshuo/vocab-corpus/venv/bin/pip install sherpa-onnx numpy edge-tts   # also needs ffmpeg
# MeloTTS model (only needed for --tts melo):
# https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/vits-melo-tts-zh_en.tar.bz2  extract into a new directory
# Recognition models: the int8 models for SenseVoice and Fun-ASR-Nano; the paths are in the constants at the top of recognize.py (the same files used by Pinshuo's sensevoice and funasr services).
```

```sh
D=~/.local/share/pinshuo/vocab-corpus; PY=$D/venv/bin/python
T=tools/vocab-corpus
mkdir -p $D/edge && python3 $T/gen_corpus.py > $D/corpus.jsonl && cp $D/corpus.jsonl $D/edge/
$PY $T/synth.py --tts edge --corpus $D/corpus.jsonl --out $D/edge --concurrency 3   # needs network; too much concurrency fails to connect
$PY $T/recognize.py --engine sensevoice --dir $D/edge
$PY $T/recognize.py --engine funasr --dir $D/edge --threads 6

PINSHUO_VOCAB_DIR=$PWD/$T/vocabulary PINSHUO_REPLAY_DIR=$D/edge PINSHUO_REPLAY_OUT=$D/edge/replay-details.jsonl \
  cargo test -p pinshuo-gateway --lib vocab_replay -- --ignored --nocapture
```

`PINSHUO_REPLAY_OUT` is optional; it writes each entry's as-is, exact, fuzzy and comparison text (including the recognized text, local only).

## Privacy

- The sentences used for synthesis are made up and contain no real content. edge-tts is Microsoft's online service and only receives these synthetic sentences. **Do not** send real recordings or real recognized text through this pipeline.
- The replay test reads and writes files only on the local machine and writes no logs.

## Reading the table

- **As-is**: the proportion of expected hotwords that appear verbatim (case-sensitive) in the engine's output.
- **Lenient**: the proportion that appears after ignoring case, spaces and punctuation; used to tell "not recognized at all" from "recognized but spelled differently".
- **Exact / fuzzy / multi-engine comparison**: the proportion after successively adding exact replacement, pronunciation-fuzzy matching and consensus protection.
- **False-change sentences**: the number of negative-example sentences in which a vocabulary word appears out of nothing (not present in the as-is text).
