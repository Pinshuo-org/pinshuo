# 0084 tinyasr as an experimental speech backend

Status: Proposed (2026-12-27), on trial on the development machine. Supplements ADR 0003 (backend languages and sources) and ADR 0008 (vocabulary).

## Context

[tinyasr](https://github.com/dkaraush/tinyasr) is the recognizer Telegram publishes as [TelegramMessenger/TinyASR](https://huggingface.co/TelegramMessenger/TinyASR): Rust, CPU only, one model of about 35 MiB per language group, GPL-3.0-or-later. It can bias recognition toward hotwords, which the local SenseVoice and Fun-ASR engines cannot.

Measured on 2026-12-27 on one machine (100 public recordings per set; 888 synthetic clips and 78 terms from `tools/vocab-corpus`), Chinese model against SenseVoice:

| | tinyasr `zh` | SenseVoice |
| --- | --- | --- |
| English, FLEURS, word error rate | 12.1% | 8.0% |
| Chinese, FLEURS, character error rate | 9.3% | 7.1% |
| Mixed Chinese and English, ASCEND | 17.4% | 13.8% |
| Terms found, synthetic clips, no hotwords | 52.1% | 52.0% |
| Terms found with the 78 terms as hotwords, score 1.3 | 75.4% | no hotword interface |
| Peak memory of the process | about 110 MiB | about 400 MiB |

The synthetic clips are clean voices, so the hotword figures are an upper bound.

## Decision

1. **An optional engine `tinyasr` with the Chinese model**, which also handles mixed speech. The English model fails on mixed speech (93% error). It runs beside the other engines and does not replace SenseVoice.
2. **The GPL code runs as its own program.** `backends/tinyasr` is a separate Cargo workspace whose only binary, `pinshuo-tinyasr-decode` (GPL-3.0-or-later), takes hotwords and audio on stdin and writes text on stdout. The recognition service (`backends/asr/services/tinyasr`, Apache-2.0) and the adapter backend do not link it. The source is checked out at `TINYASR_REF` and is not kept in this repository.
3. **Two changes to tinyasr, kept as a patch** (`backends/tinyasr/patches/`, GPL-3.0-or-later): explicit hotwords were cut to the first 64, now 1000 (the most the Gateway sends); and a Chinese hotword was encoded with the word-start marker, so it matched almost only at the start of a sentence (Chinese terms found: 78.8% before, 95.9% after). The patch also lets the hotword graph be built once per vocabulary instead of once per recording.
4. **The hotwords are the Gateway's vocabulary** (the adapter's `--vocabulary`, as for Azure). The score stays at the library default, 1.3: at 2.0, 28 of 100 real English recordings gained a word nobody said, and at 3.0 recognition broke.
5. **Opt-in.** `deploy/pinshuo.sh` never builds or starts it by default: `build asr-tinyasr`, then `restart-asr tinyasr`. Speech priority 80, so it is never preferred on a tie. A user with an explicit `speech-engines` list has to switch it on in the settings.
6. **Not published.** It is in no CI workflow, release manifest, install script or compose file.

## Consequences

- With the development machine's own vocabulary (448 entries) the synthetic recall was 71.4% with nothing added on the negative examples; on 300 real recordings the error rates stayed within 0.2 points, and 5 recordings gained a hotword nobody said.
- Recognition is of the whole recording, repeated about once a second for drafts, as with SenseVoice. tinyasr's own streaming session is not used.
- Capitals are often wrong in hotword output; correcting them is left to the Gateway.
- `deploy/pinshuo.sh down` removes the container, and `up` brings it back only if `PINSHUO_ASR_ENGINES` names it.

## Before it is published

- Distributing the image or the decoder means distributing GPL-3.0-or-later code: ship its license text and the corresponding source (`TINYASR_REF`, the patch and `backends/tinyasr`).
- Whether a program that only talks to the decoder through a pipe is a separate work is our reading, not legal advice. Check it first.
- The models were trained mostly on CC BY 3.0 YouTube audio (YODAS); carry the attribution the model page gives.
- Offer the two changes to tinyasr upstream, so the patch can be dropped.
