# 0040 Choice card: a repeated difference is shown only once

Status: Accepted (2026-12-15). Supplements ADR 0007 and ADR 0027: the diff alignment of the multi-engine speech choice card.

## Context

Today's speech recognition is mostly done by large language models. After recognition, they correct the original text as a whole according to their own language setting. How a word is changed within one recognition is usually consistent: in a sentence where "哈基" appears three times, an engine either reads all three as "哈吉" or reads all three as "哈基". Each engine has its own language setting, so this consistency is the norm.

The comparison on the choice card draws every difference as a changed cell. The same word appearing several times is drawn as several identical cells, and "N differences" counts them by occurrence. This repeats information, takes up width, and in long sentences forces the choice card down to a tighter folding level.

## Decision

1. **Repetition is judged in `choice_layout` in `frontends/ui/src/diff.rs`.** If a difference column's readings across the rows (one row per engine or per reading) are exactly the same as those of an earlier difference column, this column is a repeat. Readings are compared by key (the same rules: ignoring punctuation, whitespace, and case). Only when the combination of readings across the rows is exactly the same is it a repeat: if one lane reads the text inconsistently before and after, or the combinations of readings differ across the three lanes, it is not a repeat and is shown as usual.
2. **Only the first occurrence is kept.** A repeated column keeps its number and position; the texts of the rows, concatenated, are still the original text. In the folded level, a repeated column's cell is `…` (the rows are the same there, so the vertical alignment of changed cells is unaffected); if one row has no text in that column (a pure insertion), it remains empty. In the full text, it is ordinary text and is not marked as changed. `ChoiceLayout.repeats` records how many columns were treated as repeats.
3. **"N differences" counts distinct readings.** Each row's `diffs` and the `diffs` of `lane_marks` are de-duplicated by (this row's reading, the other side's reading). The total difference count in the choice card's title: when there are repeats, `choice_json` in `view.rs` replaces the value from the Gateway's `differences` with the maximum of the de-duplicated per-row counts (which can only be smaller); when there are no repeats, the Gateway's value is used unchanged.
4. **The lane view is unchanged.** In the lane view during recognition, every difference within the text is still marked (that is marking the differences in the original text, not showing a repeat); only the count is de-duplicated.
5. **The Gateway is unchanged.** `speech_merge::differences` still counts per character, and it still determines the countdown length, so it is not changed here.

## Consequences

- Repeated differences in the full text are no longer highlighted; only the first occurrence is marked amber. To highlight the whole sentence would need a new cell type and QML changes, which were not done.
- The title's "N differences" comes from the UI's count when there are repeats, which differs in basis from the Gateway's value (word-level, de-duplicated) and may not match the number the countdown is based on.
- Verification: `a_difference_read_the_same_way_every_time_is_shown_once`, `different_readings_of_the_same_word_are_all_shown`, and `repeated_differences_keep_columns_aligned_across_many_lanes` in `frontends/ui/src/diff.rs`; `a_repeated_difference_is_shown_once_in_the_choice` in `session_tests.rs` (the title's count, the number of changed cells; screenshots in `frontends/ui/target-shots/`).
