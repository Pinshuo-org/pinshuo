# translate-eval

Latency and rough quality of local CPU translation models for the voice translation hook (decision 0066). Results and what they mean: `docs/research/voice-translation.md`. This directory holds only the scripts and the test sentences. **Models, the `llama-server` build, converted weights and outputs stay outside the repository.**

- `corpus.tsv`: 31 synthetic sentences (`direction<TAB>source<TAB>reference`, 16 `zh-en`, 15 `en-zh`), written for this test in the register of dictated text. The references are the author's, so the scores are a coarse check. No user data: do not add history, collector events, retained audio, the personal lexicon or recognition output from real speech to this file.
- `bench.py`: one request at a time, greedy decoding, time per sentence (median, 95th percentile, maximum), chrF and BLEU with `sacrebleu`; writes every translation to `out-<label>.json`.
- `probe.py`: start-up time, resident memory, a terminology hint in the prompt, mixed-language text, a long paragraph, an instruction inside the text, a question.

## Running it

Needs Python 3 with `sacrebleu` (and, for Opus-MT, `ctranslate2`, `transformers`, `sentencepiece`, `torch`), and a CPU build of `llama.cpp`:

```
git clone --depth 1 https://github.com/ggml-org/llama.cpp && cd llama.cpp
cmake -B build -G Ninja -DCMAKE_BUILD_TYPE=Release -DGGML_NATIVE=ON -DLLAMA_CURL=OFF -DGGML_CUDA=OFF
cmake --build build --target llama-server llama-bench
```

Model files (the publisher's GGUF files; check the licence first, `docs/compliance/translation-models.md`): `Hy-MT3-1.8B-Q4_K_M.gguf` and `Hy-MT3-1.8B-Q8_0.gguf` from `tencent/Hy-MT3-1.8B-GGUF`.

```
export LLAMA_SERVER=<path>/llama.cpp/build/bin/llama-server OUT_DIR=<some directory>
python3 bench.py llama <path>/Hy-MT3-1.8B-Q4_K_M.gguf 4 hy3-q4-t4     # model, threads, label
python3 probe.py <path>/Hy-MT3-1.8B-Q4_K_M.gguf 4
PROMPT_STYLE=flow python3 bench.py llama <path>/Hy-MT3-1.8B-Q4_K_M.gguf 4 hy3-q4-flow   # the generic instruction of `Flow::translate` instead of the model card prompt
llama.cpp/build/bin/llama-bench -m <model.gguf> -t 4 -p 64 -n 32 -r 3   # raw throughput
```

Opus-MT baseline (CTranslate2, int8): `OPUS_DIR` holds `opus-zh-en`, `opus-en-zh` (the converted models) and `st-zh-en`, `st-en-zh` (the tokenizer files):

```
OPUS_DIR=<dir> OUT_DIR=<dir> python3 bench.py opus 4 opus-t4
```

The Opus-MT weights on Hugging Face are old-format pickle files (`pytorch_model.bin`). Loading one runs code from the file. Do it in a sandbox with no network and a read-only root (`bwrap --unshare-all --ro-bind / / ...`, writable only for the output directory), save the tensors as `safetensors`, and convert those with `ct2-transformers-converter --quantization int8`. The 2026-12-20 run did exactly that.

## Read the numbers with care

The figures in the research note come from a busy machine (load average 8 to 28) and vary by about 25% between runs of the same thing. Run on an idle machine, with the recognition containers running, and on the slowest CPU you care about, before relying on them.
