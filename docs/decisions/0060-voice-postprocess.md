# 0060 Voice post-processing: one finalize step in the Gateway, rules first, default off

Status: Proposed (2026-12-19). Steps 0 and 1 are implemented in the working tree (see Implementation notes; not committed yet). Steps 2 and later are not. Research: `docs/research/voice-postprocess.md`. It adds a step after ADR 0008 (exact replacement) and ADR 0036 (fuzzy hotwords) and does not change either.

## Context

Final voice text is produced by up to six places in the Gateway that push `SpeechFinal` (single engine, agreement or single lane, countdown auto-select, CONFIRM, PICK_LANE, reopen), and committed by one frontend site that may append the voice suffix. Between engine and commit it gets exact term replacement and, if enabled, fuzzy hotword matching. Nothing handles spacing between Chinese and English, number and percent forms, filler words, or punctuation on engines that do not add it.

The frontend can only insert, not replace (ADR 0030 item 5), so any post-processing must finish before `SpeechFinal`. The wait before commit already ranges from zero (lanes agree) to several seconds (countdown), with an overall ceiling of `speech_final_timeout_ms`.

## Decision

1. **Step 0, no behaviour change:** route the six emit sites through one `finalize_speech(core, raw)` function. The reopen path must use it too. Choice-card items stay raw.
2. **Step 1: a pure rule stage** `gateway/src/postprocess.rs`, `apply(text, &Options) -> (String, Vec<Edit>)`, default **off** (`[gateway] voice_postprocess = false`, with sub-switches). First rules: Chinese/English spacing (idempotent with what Azure already does), narrow number patterns (二零二六年 to 2026年, 百分之五十 to 50%), and filler removal only for 嗯, 呃, 额 at the edges of an utterance. Rules stay narrow on purpose: 一个, 一下, 二手 must be left alone.
3. **Fail open.** Any stage that errors or exceeds its cap hands back the raw text. Logs carry status, rule counts and timing, never text.
4. **Sensitive fields skip the stage.** This depends on the sensitive-field fix (voice is refused outright there, ADR 0037 addendum of 2026-12-19), so no text from such a field reaches the stage at all.
5. **Models are a later, separate contract.** A punctuation model or an LLM runs as a separate container behind its own contract (`protocol/postprocess/`, modelled on `protocol/ingest`), called with a deadline, failing open, never with audio. A cloud LLM stays off the hot path (ADR 0032 item 7, ADR 0036). Not decided here; it needs a latency measurement on the target machine and a licence check (`docs/compliance/`).
6. **Evaluation first.** A text-only table `gateway/testdata/postprocess-eval.tsv` in the `vocab-eval.tsv` format (input, expected, must-leave-alone) with a test that asserts zero false edits. Speech-level evaluation extends `tools/vocab-corpus` with `punct` and `itn` stages (not started). If post-processing changes committed text, the evaluation corpus must keep raw and processed text, or replay compares the wrong thing (decided below: it keeps the raw text).

## Consequences

- Given up: spoken commands (delete last sentence, new line) and self-correction handling. They need the commit ledger (ADR 0062) or real speech to tune, and are not part of step 1.
- Costs: one new Gateway module, two or three config keys, one eval table. The six emit sites are touched in step 0, so each needs a test (a missed one would commit different text on that path).
- Way out: `voice_postprocess = false` is the default and restores today's text exactly.
- Open: whether the choice card shows processed or raw text (raw for now); whether SenseVoice and FunASR already punctuate, which decides if punctuation is a real gap; BambooIME's model size and latency figures are its own claims, not measured here.

## Implementation notes (steps 0 and 1)

**Emit sites, recounted.** The baseline has six places that construct `SpeechFinal`, the same six the research names: `speech.rs` (single engine, after `correct_speech`), `speech_multi.rs` in `try_finish` (agreement or single lane), `countdown_task` (auto-select), `choose` (CONFIRM), `pick_lane` (PICK_LANE) and `choose_reopened` (reopen CONFIRM). A search for `FinalResult(` and `SpeechFinal` across `gateway/src` finds no seventh site. All six now call `speech::finalize_speech(core, text)` as the last step before the send. Step 0 was an identity function, and its tests passed unchanged.

**Tests.** Stage off: each path asserts the exact raw text (`single_engine_final_text_follows_the_postprocess_switch`, `agreeing_engines_…`, `countdown_auto_pick_…`, `confirm_commits_…`, `picking_a_lane_…`, `reopened_card_confirm_…`), in `gateway/tests/client_multi_speech.rs`. Each test runs the same path with the switch on and asserts the processed text. A single engine takes the single-engine path (`speech.rs`), so that test uses one configured engine. The choice card keeps the raw items in both cases.

**Configuration.** `[gateway] voice_postprocess = false`, with sub-switches `voice_postprocess_spacing`, `_numbers` and `_fillers`, each `true` by default, so turning the master on enables every rule. Documented in `deploy/gateway.example.toml` and `gateway/README.md`. These are Gateway TOML keys, not frontend settings, so `pinshuo config` and `skills/pinshuo/references/settings.md` do not change.

**Rules.** `gateway/src/postprocess.rs`: pure, no I/O. Spacing inserts one space between a Chinese character and an ASCII letter, never removes one, and never spaces digits, so `2026年` and Azure-style output are unchanged. Numbers convert exactly four digit characters before 年 (not preceded by another numeral), and plain positional numbers from 1 to 100 after 百分之, with an optional 点 and one digit. Fillers (嗯, 呃, 额) are removed only at the edges, only when set off by punctuation or a space, and never when that would leave nothing. The rules repeat until the text stops changing, so `apply(apply(x)) == apply(x)`. A text that does not settle in 8 passes returns the raw text.

**Fail open.** `postprocess::run` returns the raw text for: more than 2000 characters (`skipped`), a run over 50 ms (`timed-out`), a panic (`failed`, caught with `catch_unwind`). The `failed` and `timed-out` branches have no test, because there is no seam to inject a panic or a stall. The log line, one per final result with the switch on, carries status, rule counts and microseconds. It never carries text.

**Evaluation.** `gateway/testdata/postprocess-eval.tsv`: 24 rows that must change (`+`) and 34 that must come out exactly as they went in (`=`), including 一个, 一下, 二手, 一年, 三十年, 额度, 数额 and mid-sentence fillers. `evaluation_set_has_no_false_edits_and_is_idempotent` asserts no false edit and that every row is a fixed point.

**Decision: the decision log and the evaluation corpus record the raw text.** Both are written from the text before `finalize_speech`: the decision's `text` and `lanes`, the corpus's `text`, and the card item the person confirmed. Reasons:
- The corpus replay compares the merge with the person's choice, and both sides must be in the raw domain. `normalize` (`speech_merge.rs`) maps numerals and drops punctuation, but it does not map `百分之五十` to `50%` or drop a filler `嗯`. Recording the processed text would make a correct choice count as wrong.
- The processed text is a pure function of the recorded raw text and the config, so the replay can recompute it with `postprocess::apply`. Nothing is lost.
- The export contract has no field for committed text, and adding one would change `protocol/ingest`, which is out of scope for this step.
- Consequence: the voice records page (`records/`, which shows decision text) shows the engine-side text, not what was committed. See the open questions.

Test: `the_corpus_and_the_card_keep_the_raw_text` (corpus) and `a_human_confirm_with_postprocess_on_records_the_text_before_the_rules` (decision log).

**Open questions for the owner.**
1. Should the voice records page show the committed text too? That needs a new field in `protocol/ingest`, so it is a protocol change to decide on separately.
2. ~~Should `voice_postprocess_fillers` default to off?~~ **Decided 2026-12-19 by the owner: yes, off.** `voice_postprocess_spacing` and `voice_postprocess_numbers` still default to on once the master switch is on; the filler rule is turned on separately.
3. Whether the choice card should show processed text. It stays raw for now.
