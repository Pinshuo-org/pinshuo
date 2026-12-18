# 0044 Whole-sentence correction from the personal lexicon: substitute the lexicon's spelling into the voted sentence, as a candidate right after it

Status: Accepted (2026-12-15). Does not change the voting rule (ADR 0018) or the injection (ADR 0037 items 6–8); it adds one step after injection and before truncation in `fuse`.

## Context

A sentence chosen by multi-engine voting is sometimes wrong in only one word. For example, typing `dongbeihuanyingni`, the engines vote for `冬北欢迎你`, while the lexicon has learned `dongbei → 东北`.
ADR 0037's injection only adds entries whose letters equal the whole preedit, so it cannot produce this sentence; and a word in the lexicon can only come up if an engine happens to give the whole sentence.

## Decision

1. **Correction, not replacement.** For each of the first `PAGE_SIZE` (5) candidates in the voting result that consume the whole preedit and are not injected, check each lexicon entry with `count >= 2` whose letters appear in this preedit and whose text differs from the candidate's text on that span: then replace that span with the lexicon's text, producing a corrected candidate. The voting result itself is not touched at all.
2. **Position.** A corrected candidate is placed immediately after the candidate it corrects (`冬北欢迎你`, then `东北欢迎你`). It goes to the first place only if the lowest score among the entries used is `>= lexicon_first_threshold` (ADR 0037, default 5.0).
   So a word that has only just been learned does not displace the voting result; it becomes the first line directly only after it has been used up to the threshold.
3. **Matching is by letters, not by similar pronunciation.** The alignment works like this: each candidate is converted character by character to toneless pinyin, and the result must concatenate to exactly the preedit, so that the lexicon entry's letter positions can be found on character boundaries. If it does not match (for example, an engine gives `频数输入法` with a different reading, while the preedit is `pinshuoshurufa`), there is no correction. The number of characters in the entry's text must equal the number of characters it occupies in the candidate.
   Polyphonic characters use only the first reading; other readings are not handled. A span that is already the correct spelling is not changed, but it counts as used. Several entries are used together only if they do not overlap.
4. **Limits.** At most 3 corrected candidates per composition; only the first page of candidates is considered; only candidates that consume the whole preedit are considered (when an engine does not report `consumed`, every candidate counts as consuming the whole preedit; see the known gap below).
   A correction is not added if its text is the same as an existing candidate. When the list is already full, corrected candidates are added first and then the whole list is truncated to `limit`, so they are not cut off.
5. **Selecting a corrected candidate.** It is a candidate from the `Lexicon` origin, and it goes through ADR 0037's injected-selection path: its text is committed according to `consumed`, all lanes are reset, the count goes up by one, and it can be rolled back by backspace. It has no source engine.
6. **Switch.** `[gateway] lexicon_correct`, default `true`. When `false`, behaviour is exactly as before. When the lexicon itself is off, or there is only one pinyin backend, this step has no effect.

## Consequences

- Code: `gateway/src/frontend/lexicon_correct.rs` (alignment, correction, insertion); `Lexicon::spans_in` in `lexicon.rs`; the call from `pinyin_multi.rs::fuse`; `lexicon_correct` in `config.rs`.
- Tests: 8 unit tests in `lexicon_correct.rs`; 7 in `personal_tests` of `pinyin_multi.rs`; 4 `lexicon_correction_*` tests in `client_multi_pinyin.rs` (including committing the selected text for real after selection, and turning the switch off).
- Verification on a real machine (an isolated Gateway, with a copy of the lexicon, connected to the real backends): `qingjianhuanyingni` voted `请见欢迎你`, and after correction the second place is `青简欢迎你`. `houxuanchuangmoshi` voted `候选床模式`, and the second place is `候选窗模式`. With `lexicon_correct = false`, neither of these appears for the same input. `pinshuoshurufa` was not corrected, because the engine's reading (`pin shu`) does not match the preedit (`pin shuo`).
- Side effect: general entries that have crept into the lexicon (for example `已实现` or `自定义`) are also used for correction, as long as `count >= 2`. The lexicon needs periodic cleaning, or it will add an extra candidate to sentences that do not need correcting (it will not take first place unless its score passes the threshold).

## Injected candidates are no longer cut by the truncation line (a follow-up in the same decision)

Most real backends do not report `consumed_lens`, so every candidate counts as consuming the whole preedit, and `merge` already fills all 15 positions. ADR 0037's injection placed the injected word at the end of its group (position 16), and then `truncate(limit)` cut it off. On the real machine, none of the 109 lexicon entries with `count >= 2` was injected.

Now `fuse` uses `truncate_keeping_injected`: lexicon candidates beyond the truncation line (injected and corrected ones) are kept, at the cost of dropping the last few engine candidates within the line (the first item is never touched), and the order of the rest is unchanged.
Tests: `an_injected_word_survives_when_engines_fill_the_list` (fails if this fix is removed), `a_full_list_without_injected_words_is_cut_as_before`, and `injected_words_beyond_the_line_never_displace_the_first_item`.

## Position of injected words: the last slot of the first page (changes ADR 0037's "end of the group")

Fixing only the truncation left injected words at position 15, where they were barely visible. The position is changed as follows:

- In the group that comes first (the whole-preedit group), an injected word is placed at position `PAGE_SIZE` (5), which is the last slot of the first page. If the group is not long enough, it goes to the end of the group. Among the injected words in the same group, those with higher scores are placed first, and the rest follow in order.
- The other groups (those consuming only a prefix) still place injected words at the end of the group. Where there are no candidates in the same group, the rule is unchanged.
- The rule for first place is unchanged: to reach first place, the score must still be `>= lexicon_first_threshold`.

It was not done by "placing them after the candidates that most lanes agree on": on the real machine with 9 lanes, all 15 candidates (including single characters) were given by at least 5 lanes, so they all counted as a "majority", the majority block ran all the way to the end, and the position did not change (confirmed with debug output).
Effect (real machine, isolated Gateway): `青简` from `qingjian` and `拼说` from `pinshuo` went from missing to 5th place; the first four positions remained the engines' voted results.
Tests: `an_injected_word_takes_the_last_slot_of_the_first_page` and `a_short_group_gets_the_injected_word_at_its_end`; the existing `injected_candidates_sit_at_the_end_of_their_group` (for prefix groups) is unchanged.
Cost: each whole-preedit injected word takes one slot on the first page (at most 3 per composition, the constant `DEFAULT_INJECT_LIMIT`, not configurable), pushing engine candidates 5 to 7 down. Only words with `count >= 2`, whose letters exactly match the preedit and which no engine gave, are injected.

## Measurements on real sentences (2026-12-15)

An isolated Gateway (built from the repository's source, connected to the real 8 pinyin backends, with a copy of the lexicon). For each sentence, the real text was converted to toneless pinyin as the preedit, and the 15 candidates after fusion were taken.
Corpus: A = 200 Chinese fragments of 6–14 characters sampled at random from the Pinshuo documents (the lexicon entries come from this kind of document, so this is optimistic); B = 200 sampled from NEU's mono documents (outside the domain).
Corrected candidates were identified in the results by taking the lexicon entry together with a candidate of the same length that differs (the backend itself returns slightly different results each time, so the lists with the switch on and off cannot be subtracted directly).

| Lexicon | Corpus | Sentences with a corrected candidate | Corrected candidate equals the original (corrected right) | Corrected candidate's original was already right (corrected wrongly) | Neither equals the original |
| --- | --- | --- | --- | --- | --- |
| After cleaning (36 entries) | A | 11 / 200 | 5 | 0 | 6 |
| After cleaning | B | 0 / 200 | 0 | 0 | 0 |
| Before cleaning (115 entries) | A | 15 / 200 | 5 | 0 | 10 |
| Before cleaning | B | 8 / 200 | 3 | 0 | 5 |

- Correction never once turned a sentence that was right into a wrong one; nor did it ever change the first place (the imported entries have count 3, below the first-place threshold of 5.0).
- The 8 corrections before cleaning in the out-of-domain corpus were all `转写` (the engines often give `撰写`); in these documents it is often the right word, but in other text it would just be one more candidate. Keeping a general entry does no harm does not mean it helps, so the cleaning rule of ADR 0044 is applied.
- The engines' first place alone hits the original sentence only 68/200 for A and 85/200 for B (whole sentences, with no context; this is not the level of everyday input). The first-place hit rate is the same with the switch on and off (A 68/68, B 85/86; the one difference is because the backend returned different results twice). Correction only adds one more candidate that matches the original for those sentences.
- The script and raw results used for this measurement are not in the repository (they were in this session's temporary directory); it was not made into a repeatable acceptance script.

## Known gap

- The consumed length is not inferred for backends that do not report `consumed`.
