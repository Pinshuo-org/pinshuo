# Research: voice post-processing, what Pinshuo can do to the final text

Research date: 2026-12-19. Status: research note, not a decision. Nothing here is implemented. The decision record that takes it forward is ADR 0060 (Proposed).

**Verification, 2026-12-19 (implementation of ADR 0060 steps 0 and 1).** The emit sites, ITN lines, Azure functions, corpus line, decision-log function, merge normalization and the suffix ADR search were re-checked against the code. Corrections are marked **[corrected]** below. The privacy-gap paragraph is superseded: the baseline already refuses voice in sensitive fields.

**Provenance.** This note is the final report of a read-only agent session, lightly edited. The session could read files but could not run anything (the shell was refused), so every statement about runtime behaviour is "not verified", and code citations were not all re-checked by a second reader. Treat file and line references as pointers to verify before relying on them. No user data (history, collector events, retained audio, the personal lexicon) was read.

Nothing was edited, committed or pushed. I did not read `~/.local/share/pinshuo/history`, collector output, audio retention, `speech-history.jsonl`, the evaluation corpus file, or any real replay output.

## 1. Path of final voice text today

**There is no single exit.** Gateway has six places that push `SpeechFinal`, and the frontend has one commit site.

Transformations, in order:

1. **Engine, before the Gateway.** SenseVoice and FunASR run with inverse text normalization on (`backends/asr/services/common/local_asr_service.py:89` `use_itn=True`; `funasr/funasr_asr_service.py:116` `itn=True`). Azure runs `tidy_punctuation` and `join_text` (`azure/azure_service.py:175-203`).
2. **Exact vocabulary replacement (ADR 0008).** Multi-engine applies it to each lane's final result (`speech_multi.rs:587`, `gateway.rs:560`). Single-engine applies it at `speech.rs:530`. **[corrected: was 526]** Drafts are not touched.
3. **Fuzzy hotword matching (ADR 0036, off by default).** Single-engine runs it inside `correct_speech`. Multi-engine defers it to `try_finish` → `fuzzy_lanes` (`speech_multi.rs:738-764`, `826`), with the consensus guard.
4. **Merge and choice (ADR 0007, 0027, 0032).** Comparison-only normalization happens in `speech_merge.rs:36-61`: punctuation and spaces are dropped, letters lowercased, 她/它 mapped to 他, numerals unified. Homophones merge only on a strict majority. The committed text is the top-ranked lane's original text, not the normalized form.
5. **Emit `SpeechFinal`** at `speech.rs:542` **[corrected: was 538]**; `speech_multi.rs:912` (agreement or single lane), `:1014` (countdown auto-select), `:1094` (CONFIRM), `:1157` (PICK_LANE, ADR 0028), `:1333` (reopen CONFIRM, ADR 0030). The reopen path reuses stored lane texts and does not reprocess them.
6. **Frontend commit** at `frontends/core/src/voice.rs:870-871` (the `FinalResult` handler is at `voice.rs:862`) **[corrected: was 836-847]**. If the voice suffix is enabled and the program is not blacklisted (`voice.rs:62-76`), it commits `text（suffix）` with full-width brackets. This is the only frontend commit site for voice.

Not on the voice path: lexicon sentence correction (ADR 0044) runs only in `pinyin_multi.rs::fuse`. No speech file references the lexicon. I found no ADR for the voice suffix.

**Privacy gap, superseded [corrected].** This was true when the research was written and is not true of the baseline now. `speech::press` refuses a press in a sensitive field before anything starts (`speech.rs:130-132`, decision 0037 addendum of 2026-12-19). `SpeechPressRequest` carries the field kind (`client.proto:525-527`, field 3), and the frontend core sends it (`frontends/core/src/client.rs:279-283`). Residual: a frontend that cannot tell the kind sends unspecified, which is treated as a normal field (as the proto says). `decision_log::speech` still has no `no_learn` check of its own, but since the press is refused first, no voice text from a sensitive field reaches it.

## 2. Existing and missing

| Step | Status | Where |
|---|---|---|
| Exact term replacement | Done | ADR 0008, `vocabulary.rs` |
| Push hotwords to engine | Azure only | ADR 0008 item 6 |
| Fuzzy hotword matching | Done, off by default | ADR 0036 |
| Lexicon sentence correction | Not on voice | ADR 0044 |
| Voice suffix | Done, frontend | `voice.rs:62-76, 844` |
| Automatic punctuation | Azure only; SenseVoice/FunASR unverified; none in Gateway | `azure_service.py:175` |
| Inverse normalization (numbers, dates, units) | Engine-side only | `use_itn` / `itn` above |
| Filler removal | Not found | — |
| Self-correction ("no, I mean …") | Not found | — |
| EN/ZH spacing (Chinese and Latin inside one segment) | None found **[corrected: was "Azure only"]** | Azure's `join_text` (`azure_service.py:192`) only adds a space between English words of different segments; `tidy_punctuation` (`:175`) converts punctuation after English. Nothing adds a space between Chinese and English within a segment. |
| Term casing | Partial: exact form; fuzzy restores internal capitals (ADR 0036 item 3) | `vocabulary.rs` |
| Spoken commands (new line, delete last sentence) | Not found; delete needs a commit ledger (ADR 0030 item 5) | — |
| Per-application style | Partial: suffix blacklist per program only | `voice.rs:62-68` |

## 3. Rules, small model, or LLM

**Timing constraint.** The text is committed at `SpeechFinal`, and the frontend can only insert, not replace (ADR 0030 item 5). So post-processing must finish before `SpeechFinal`. The wait before commit is: release, then all lanes finish (straggler wait ≤4 s, `DEFAULT_SPEECH_STRAGGLER_WAIT_MS`), then the countdown (0 when lanes agree; 1.5 s with a majority; 3–10 s otherwise, ADR 0027/0032). The total ceiling is `speech_final_timeout_ms`, 10 s by default.

| Feature | Method | Budget |
|---|---|---|
| EN/ZH spacing, number/percent patterns, full/half-width punctuation | Rules | <5 ms (Gateway) |
| Filler removal (嗯, 呃, 额 only) | Rules, conservative list | <5 ms |
| Explicit self-correction cues (不对，我是说…) | Rules; wrong deletions likely | <5 ms |
| Sentence punctuation | Small punctuation model (BambooIME claims ~72 MB, 10–40 ms; not measured here) | ~30–80 ms CPU (estimate) |
| General self-correction, context-dependent fillers, per-app tone | Local LLM | 300–1500 ms (estimate); only during a countdown |
| Cloud LLM | Not on the hot path (ADR 0032 item 7, ADR 0036 "not done" item 4) | — |

**Timeout.** Fail open: commit the raw text, as ADR 0036 and BambooIME do. Use a per-stage cap (for example 150 ms for rules and punctuation, 1 s for an LLM). Logs record only counts and status. Run the model on the top candidate during the countdown so the budget overlaps the wait. When there is no countdown (lanes agree, or `speech_choice_wait_ms = 0`), only the rule and small-model budget applies.

## 4. Where it plugs in

| Option | Change | Verdict |
|---|---|---|
| A. Gateway stage: one `finalize_speech` called from the six emit sites | Gateway code and config keys; no protocol change | Start here |
| B. Engine feature `feature.pinshuo.dev/postprocess` (ADR 0023) | New RPC, minor bump, new kind label | Poor fit: features describe recognizers |
| C. Separate container with its own contract, like `protocol/ingest` | New `protocol/postprocess/`; Gateway calls with a timeout, fails open | Use for a model or LLM |

**Contract (C; A uses the same shape internally).**
- **Input:** session id (no audio); committed text after vocabulary and fuzzy steps, before the suffix; ready lanes as `[engine_id, text, score]`; hotwords as a version id, not content, unless the service is local; context kind `NORMAL | SENSITIVE | UNKNOWN` and an optional program id; `deadline_ms`; option flags.
- **Output:** text; `edits: [start, end, before, after, rule_id]`; status `APPLIED | UNCHANGED | SKIPPED_SENSITIVE | TIMEOUT | ERROR`; `elapsed_ms`.
- **Sensitive:** skip before any call, even to a local model. Done in the baseline: the press is refused for sensitive fields and carries the field kind (see §1, superseded paragraph).
- **Privacy:** logs carry status, rule counts and timing, never text (`client.proto:32-34`) **[corrected: was 34-35]**. Audio is never sent (ADR 0045 item 8). The evaluation corpus exception (ADR 0032 item 7) covers only person-confirmed text in a local file. If post-processing changes committed text, the corpus needs both raw and processed text, or replay compares the wrong thing. **[decided otherwise: the corpus and the decision log keep raw text only; the processed text is recomputed by the same rules. See ADR 0060, implementation notes.]**
- **Consistency:** the reopen path (`speech_multi.rs:1333`) must use the same finalize step. Choice-card items stay raw.

## 5. Offline evaluation (synthetic only)

- **Text-only rules:** a new `gateway/testdata/postprocess-eval.tsv` in the `vocab-eval.tsv` format (input, expected, must-leave-alone). A test asserts zero false edits, as `vocab_eval` does (ADR 0036). No audio or engine needed.
- **Speech level:** extend the `tools/vocab-corpus` pipeline (`synth.py` → `recognize.py` → replay). Add `punct` and `itn` stages beside the existing `raw / exact / fuzzy / peers` stages in `vocabulary_replay.rs`. Metrics: character error rate, punctuation precision and recall against hand-written reference, false edits. Caveat: TTS speech, and two correlated engines (`tools/vocab-corpus/README.md`).
- **`tools/pinshuo-voice-analysis`:** its tests generate synthetic audio, so it is usable with a synthetic store only. Never point it at real `history/audio`.
- **Reference labels:** I did not check whether `gen_corpus.py` labels punctuation, so the references would need to be written by hand.

## 6. Minimal prototype

- **Step 0, no behaviour change:** replace the six emit sites with one `finalize_speech(core, raw)`. Files: `speech.rs`, `speech_multi.rs`.
- **Step 1:** new `gateway/src/postprocess.rs` with a pure `apply(text, &Options) -> (String, Vec<Edit>)`. Rules: EN/ZH spacing (idempotent with Azure's output); explicit number patterns (二零二六年 → 2026年, 百分之五十 → 50%); filler removal only for 嗯/呃/额 at utterance edges. Config `[gateway] voice_postprocess = false`, plus sub-switches for numbers and fillers. Edit `config.rs` and `deploy/gateway.example.toml`.
- **Tests:** table-driven unit tests including must-leave-alone cases (一个, 一下, 二手) and idempotence. Integration in `gateway/tests/client_multi_speech.rs`: default off gives identical `SpeechFinal`; on gives processed text on single, CONFIRM, PICK_LANE and reopen paths. Plus `postprocess-eval.tsv`.
- **Decision record:** ADR 0060 (this note's companion).
- **A local-LLM version adds:** contract C, a new container with a compose profile, the sensitive skip, the context field on `SpeechPressRequest`, a latency measurement on this machine, and a licence check in `docs/compliance/`.

## Open questions and risks

- ~~Voice from password boxes can reach export and corpus.~~ Resolved in the baseline (see the superseded paragraph in §1).
- Six emit sites: a missed one would commit different text on that path. Test each one.
- Whether the card shows processed text or raw text is undecided. Reopen currently uses stored raw lane texts.
- Whether SenseVoice and FunASR already punctuate is unverified, and it decides whether punctuation is a real gap.
- Filler and self-correction rules can delete meaningful words. Only real speech can show this; the synthetic corpus cannot (ADR 0036 "not verified").
- Spoken commands need commit undo (ADR 0030 item 5, BambooIME point 1), and newline behaviour varies by application.
- BambooIME figures are its own README claims, not measured.
- Number normalization is ambiguous (一个 vs 1个); the rules must stay narrow.
