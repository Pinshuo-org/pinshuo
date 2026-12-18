# 0036 Pronunciation-based fuzzy hotword matching: locally in the Gateway, turn fragments that sound like a hotword back into the hotword; LLM correction is not done for now

Status: Accepted (2026-12-14; a consensus guard was added the same day). **The feature is off by default** (`voice_fuzzy_correction = false`). Supplements ADR 0008 and ADR 0032: no protocol change and no engine change; it only adds one more step in the Gateway on the recognition result.

## Context

The local replacement in ADR 0008 only recognises mis-recognition spellings that are **stated in advance** in the vocabulary (`correct | misrecognised`). If an engine makes a different mistake, it is missed. Also, `sensevoice`, `funasr`, `qwen`, `xunfei`, and `doubao` have no hotword interface, so for them the vocabulary has only this one use. Each line of the hotword file already carries a pinyin (`word pinyin`), but `vocabulary.rs` never reads it. ADR 0032 already has a pronunciation comparison (`speech_phonetic.rs`: same 0, near-sound 0.4 or 0.7, different 1).

The question is: **without relying on the engines to cooperate, how many hotwords can we rescue ourselves, and at what cost in wrong edits?**

## Decision

1. **Pronunciation fuzzy matching (`gateway/src/vocabulary_fuzzy.rs`).** After ADR 0008's exact replacement, slide a window over the hotwords (including the correct spellings of terms): the recognised text and the hotwords are both converted to toneless pinyin, `speech_phonetic::substitution_cost` computes the window cost, and if it is low enough the window is replaced with the hotword. It reuses ADR 0032's pronunciation table; no new dependency.
2. **The threshold is narrow: better to miss than to wrongly edit.**
   - Only hotwords of **at least 3 characters**, all Chinese characters, are handled. Only windows of **equal length** are compared; a window that contains punctuation, English, or digits is broken off.
   - The total cost must not exceed `0.2 × number of characters` (3 characters allow at most one near-sound; 5 characters at most two), **and every character must be homophonous or near-sounding**; a character whose pronunciation is entirely different is not allowed.
   - If the window is already exactly a hotword, it is not touched, and it is not overlapped by a near-match window of another hotword. If two hotwords tie on cost for the same window, it is ambiguous and is not changed.
   - Overlapping candidates are chosen greedily: lower cost first, then longer, then earlier in position.
3. **English hotwords (added 2026-12-14 for approximate matching).** The targets are hotwords made of ASCII letters and digits whose skeleton (spaces and hyphens removed, lowercased) has at least 4 characters. If skeletons repeat with different spellings, the whole entry is discarded.
   - **Written apart:** `hagi code`, `hagi-code`, or `D S Py`, whose skeleton equals that of the hotword, are changed to the hotword (at least two words).
   - **Differing only in case:** when the hotword has an internal capital letter or digit, such as `HagiCode` or `DSPy`, `hagicode` is changed to its written form. Ordinary words such as `Gateway` or `token` are not changed (`gateway` appears in paths and commands, and `Token` should be capitalised at the start of a sentence anyway).
   - **Approximate:** also only for hotwords with an internal capital or digit, one or two adjacent words are joined together, and the match applies only if the **first letter is the same** and the edit distance (insertion, deletion, substitution, adjacent swap) is within range: a skeleton of 5 to 7 letters may differ by 1, 8 or more letters by 2; shorter ones are not approximated. Examples: `MK dos` → `MkDocs`, `no get` → `NuGet`, `pytoch` → `PyTorch`, `hash crop` → `HashiCorp`.
     All-lowercase ordinary words (`docker`, `cache`) are **not** approximated, because they would collide with `docket` and `cash`. At most two words are joined (`hag is code`, with three words, is normal English).
4. **Where it plugs in.** `Vocabulary::correct(raw, fuzzy)`: after exact replacement, when `fuzzy` is true, fuzzy matching is also applied. Each corrected place counts in `replaced` ("corrected N places"), and each place adds 60 to the sort score (exact replacement that corrects scores 100; the engine getting it right on its own scores 300). A pronunciation match is more uncertain than an exact replacement, so it ranks a little lower on the choice card.
5. **Switch.** `[gateway] voice_fuzzy_correction`, default `false`; it only takes effect when `voice_correction = true`. It changes only the local text: it is not submitted to the engine, the vocabulary file is not changed, and the original text is kept by the caller (consistent with ADR 0008).
6. **Two-character hotwords get no pronunciation matching.** See the measurements below: two-character words that sound the same collide with common words too often, so only ADR 0008's exact replacement is kept for them (the mis-recognised spelling must be written out).
7. **Multi-engine consensus guard (added 2026-12-14).** Homophone collisions cannot be told apart by pronunciation, but when several engines are involved there is an existing signal: if a window's original text is written the same way by a **majority** of lanes (counting this lane), it is taken that the engines agree it is right, and it is not changed by pronunciation. Only when the lanes write it differently, or only a minority write it that way, is it changed.
   - **Timing.** When each lane's final result arrives, only ADR 0008's exact replacement is done (`Gateway::correct_speech_exact`). Pronunciation fuzzy matching is done once in `try_finish` (`speech_multi::fuzzy_lanes`, `Gateway::fuzzy_speech`), after **all** lanes have reached a terminal state. The comparison uses a snapshot of the other ready lanes' text taken before this step, so the result does not depend on the order in which lanes finish. The function is idempotent: repeated calls do not change anything further and do not add the score again. After a change, the lane snapshot is pushed again, so the choice card and each lane show the same text.
   - **The user manually picks a lane mid-recognition** (`pick_lane`): the comparison uses the text other lanes currently have (drafts count too), and the same guard applies.
   - **Single engine** (`speech.rs`), and the case where the other lanes all failed and only one remains: there is no comparison, so this guard does not apply.
   - **Vote rule:** `agree × 2 > number of lanes` (counting this lane) counts as a majority; exactly half is not protected. The comparison text is a substring match, so differences outside the window do not affect it.
   - **Cost:** when several engines make the **same mistake**, that mistake is also protected, and fuzzy matching cannot rescue it. The evaluation set has two rows that record this. This is a trade of recall for precision.

## Evaluation

**The evaluation set (`gateway/testdata/vocab-eval.tsv`, test `vocabulary_fuzzy::tests::vocab_eval`).** 18 hotwords, 26 cases that **must be corrected**, 29 cases that **must be left as they are**, and 8 **known misses** (cases the current threshold deliberately does not handle: two-character hotwords, missing characters, Chinese-to-English). `cargo test -p pinshuo-gateway vocab_eval -- --nocapture` prints the metrics. The test asserts that wrong edits are 0, wrong corrections are 0, recall is at least 90%, fuzzy matching corrects more than exact replacement does, and that the "known misses" have not quietly become corrections (if one has, it should be moved to "must be corrected").

| Metric | Exact replacement only | With fuzzy matching |
| --- | --- | --- |
| The 26 cases that must be corrected | 1 (4%, the one written in the vocabulary) | 26 (100%) |
| The 29 cases that must be left alone that were wrongly edited | 0 | 0 |

The multi-engine consensus guard has 13 rows of cases (29 lanes) in format `M`: each row gives the text of each lane and what each lane is expected to become. The test runs fuzzy matching for each lane with the other lanes' text as context. All results match expectations; in total there are 15 lanes where "on its own the lane would be changed, but with the others' text as context it is not changed" (including the protected common mistakes). The cases cover: two lanes both writing `压缩文件` (protected); one lane writing `所文件` and another `锁文件` (disagreement, changed); two of three lanes agreeing (protected); one lane wrong against two (changed); exactly half (not protected); English written apart; a single lane (no comparison, changed).
The integration tests `client_multi_speech::fuzzy_correction_*` run the full path with fake backends: when two lanes write the same thing it is not changed; when they disagree it is changed and merged into one item that does not appear on the choice card; when the default is off the choice card still appears.

**These numbers cannot be taken as real-world effect.** The samples are synthesised by me from "common homophone and near-sound mis-recognitions", not real engine output, and my bias is large. 100% only shows that the rules work as designed. Their use is to guard against regressions when the threshold or the pronunciation cost changes.

**Stress test of the real vocabulary on real text (`vocab_scan`, `#[ignore]` by default).**
`PINSHUO_VOCAB_DIR=<vocabulary> PINSHUO_SCAN_DIR=<text> cargo test -p pinshuo-gateway vocab_scan -- --ignored --nocapture` scans a batch of Chinese text with the real vocabulary and prints the lines that were changed. Using the 248 hotwords on this machine to scan this repository's `docs/` (1544 lines containing Chinese characters; the topics overlap heavily with the hotwords, so this is a strict test):

| Rule | Lines changed | Notes |
| --- | --- | --- |
| Two-character homophones also changed (the first idea) | 34 lines (2.2%) | `话交`→`花椒`, `键只`→`剑指`, `青简之后`→`青剑指后`: the two-character hotwords are too common |
| Only ≥3 characters, single-character cost cap 1.0 | 6 lines (0.4%) | One more case: `豆包输入服务`→`豆包输入法务`: a 5-character hotword has a budget of 1.0, which allows one character with a completely different pronunciation |
| **≥3 characters, and every character homophonous or near-sounding (current)** | **4 lines (0.26%)** | `作用于`→`作用域`, `压缩文件`→`压锁文件`, `挤出去`→`集出去`, `显示`→`箱示` |
| ≥4 characters (control) | 2 lines | But in the synthetic evaluation, every 3-character hotword was missed, recall 69% |

The remaining 4 lines are **homophones colliding with ordinary words**: the hotwords `作用域` and `锁文件` (`lockfile`) are themselves right, but the ordinary text contains another word with the same sound (`作用于`, `压缩文件`). Pronunciation matching cannot tell them apart. This is an inherent limit of the method, not something a threshold can tune away: with only pronunciation and length, there is no information about whether "this window is already a normal word". **So it is off by default.**

## Synthetic corpus replay (2026-12-14)

How it was done and how to reproduce it are in `tools/vocab-corpus/README.md`: 84 hotwords (`en-special` 18, `en-common` 18, `zh-coined` 32, `zh-short` 10) were used to generate 812 positive example sentences and 76 negative examples with no hotwords in them. Speech was synthesised with edge-tts (two voices) or MeloTTS, recognised locally by SenseVoice and Fun-ASR-Nano, and then ADR 0008's exact replacement, this ADR's fuzzy matching, and the consensus guard were replayed. The table below is for edge-tts. The percentage is the proportion of expected hotword characters that appear in full (funasr / sensevoice):

| Category (number of items) | Engine as is | Exact replacement | With fuzzy matching | Plus consensus guard |
| --- | --- | --- | --- | --- |
| Self-coined concepts `zh-coined` (192) | 83% / 77% | 83% / 77% | **94% / 96%** | 85% / 86% |
| Two-character words `zh-short` (60) | 85% / 87% | same as left | 85% / 88% | 85% / 88% |
| Common English words `en-common` (144) | 49% / 66% | 49% / 66% | 60% / 70% | 58% / 68% |
| English proper nouns `en-special` (288) | 2% / 0% | 10% / 7% | 22% / 19% | 21% / 18% |
| All (812) | 41% / 42% | 44% / 44% | 54% / 57% | 50% / 53% |

- When either of the two engines hits after the consensus guard: all 61%, `zh-coined` 88%, `en-common` 82%, `en-special` 30%.
- Among the negative examples (76 sentences), fuzzy matching changed 8 or 9 sentences, **all of them deliberately placed pronunciation traps** (`压缩文件`→`压锁文件`, `作用于`→`作用域`). With the consensus guard on, this is 0 on edge and 1 or 2 on Melo. Exact replacement: 0.
- The near-match for English proper nouns raised `en-special` from 0 to 2% (fuzzy matching only handling the written-apart case) to 19 to 22%. But the engines' errors on proper nouns are at the letter level (`Docsy`→`doxy`/`Doc C`, `FFmpeg`→`F pack`, `KubeSphere`→`cubapher`, `Wowchemy`→`我猜你`), which edit distance cannot rescue, so most of them are still missed. For this category, either rely on the engine-side hotwords (ADR 0008's delivery to azure), or write the mis-recognised spellings in `voice-terms`.
- The consensus guard brought `zh-coined` back from about 95% to about 86%. Two engines often make the same mistake, and a majority agreeing is taken to mean "the engines think it is right". That is the cost described in item 7; in return, wrong edits on negative examples go to zero.
- MeloTTS reads English words it does not know letter by letter (`HagiCode` is read as letters), so English proper nouns almost entirely fail (0% as is). It does not represent the real performance on English proper nouns, so edge-tts is the reference.
- Limits: clean voices, only two voices; the two engines' errors are correlated; no qwen, azure, or xunfei. This is a "reference under ideal sound", and real recordings of people's voices are needed.

## Not verified

- **The consensus guard on real multi-engine speech.** It was measured on the synthetic corpus (see above), but the speech is synthetic and the two engines are correlated. The effect on human speech and on more engines has not been quantified.
- **Recall on human speech.** There is no real annotated data of "recognised text + the correct spelling confirmed by a person + where the hotword appears". The ADR 0032 evaluation corpus records only which lane the person chose, not the hotwords, so it cannot directly replay this feature. To evaluate it, the corpus would have to record one more item: "which hotword corresponds to the text the person finally committed" (still off by default, still a local file), or a separate manually annotated set must be made.
- **The real trigger rate of English-hotword approximate matching**: measured only on the synthetic corpus and this repository's documents. Known error: one lane reading `Hahi code` (actually `HashiCorp`) was changed to `HagiCode` (edit distance 1; the pronunciations cannot be told apart).
- **Polyphonic characters:** the first reading from the `pinyin` crate is used. A wrong reading can only cause fewer edits, not more (as in ADR 0032). The pinyin column of the hotword file is not used; polyphonic hotwords (`重庆`) would need it to correct, which is left for later.

## Not done, and why

- **LLM-constrained correction (decided against after this evaluation).** The idea was to first recall the top-k from the vocabulary by pronunciation similarity, then let a small model choose only within the candidate fragments. It is not done, for these reasons:
  1. **There is no data showing how many errors remain to be rescued after pronunciation matching.** The evaluation set is synthetic, and the real corpus has no hotword annotations. Before there is a measure of the remaining errors, adding an LLM means paying a cost for an unquantified gap.
  2. **Latency conflicts with the boundary ADR 0032 already drew.** ADR 0032 says that LLM or re-recognition re-scoring takes hundreds of milliseconds to seconds, so on the hot path it would slow the choice card; it is only suitable for a future asynchronous outbound channel.
  3. **It addresses the class that pronunciation matching cannot handle** (homophone collisions need context to judge). But this is exactly where an LLM is most likely to overreach and rewrite things, so it would need a constraint that only the matched fragment may change and never the whole sentence, plus its own evaluation. That is a substantial amount of work.
  4. **Privacy and dependencies:** the recognised text would have to be sent to a model (a local model also needs a resident process). The boundary from ADR 0008, that recognised text is only processed in memory and never written to logs, would need to be renegotiated.

  **Conditions for re-evaluation** (all must hold before doing it): (a) a real corpus with hotword annotations exists; (b) after pronunciation matching is turned on, the real corpus still has a noticeable share of hotwords that are either not rescued or wrongly edited, and in those samples **the pronunciation really cannot tell them apart** (homophone collisions); (c) the work can be placed on an asynchronous path (for example, "giving advice after the fact", not replacing text that has already been committed).
- **Soft correction (presenting the changed version as an extra item on the choice card, instead of changing it directly).** ADR 0032's slots can already express "this place has several candidates", which is the safer presentation. But it needs the protocol and the UI to decide how to use slots (ADR 0032 already lists this as not done). It is outside this decision's scope.
- **Windows of unequal length (missing or extra characters), and Chinese-to-English conversion** (`哈吉扣的`→`HagiCode`), **and two-character hotwords**: all three are in the "known misses" of the evaluation set. The first two could be done later (edit distance with a length penalty). If two-character hotwords are really often misheard, write their mis-recognised spellings explicitly in ADR 0008's `voice-terms`.
- **Using the pinyin column of the hotword file.** See above.

## Consequences

- One new module and one new configuration item are added. `speech_phonetic` changes from a private module of `frontend` to `pub(crate)`. No new dependency, and no protocol change.
- The default behaviour is unchanged (the switch is off). To try it: `voice_fuzzy_correction = true`, and watch whether the "corrected" count on the choice card looks reasonable.
- The quality of the hotword list directly affects wrong edits: if the list contains homophone spellings of other words (for example, if `锁文件` and `压缩文件` are both common), those places will be changed.
- The consensus guard means fuzzy matching waits until every lane has reached a terminal state. If a lane is lagging, fuzzy matching waits for `speech_straggler_wait_ms` to expire and then summarises, so it is never later than the original summary timing.
- Verification: `cargo test -p pinshuo-gateway --lib`, `--test backends`, and `--test client_multi_speech` (including `vocab_eval` and the three `fuzzy_correction_*` integration tests) all pass; `cargo clippy` reports no warnings on the new files; the `vocab_scan` figures above were produced on this machine's vocabulary and this repository's `docs/`.
