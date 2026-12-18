# 0027 Multi-engine speech: default to the majority when it agrees, and fold the choice card into one line

Status: Accepted (2026-12-10). Changes the "automatically select the highest-priority engine" and "countdown of 3 to 10 seconds" in items 5 and 6 of ADR 0007; everything else is unchanged.

## Context

The ADR 0007 choice card sorts items by the number of engines that said that text, from most to fewest, but when the countdown ends, the automatic choice is the item containing the engine that comes first in the configuration order. With two or three engines this makes little difference. With ten engines, seven may agree while the default is one of the other three; and most of the time, when the user holds the key to speak, most engines agree, yet the user still has to read a card listing every engine and wait more than 3 seconds. The goal is for the choice to stay fast when there are fewer than ten engines.

## Decision

1. **Automatically select the item with the most votes (`speech_merge::auto_index`).** If several items tie for the most votes (including two engines each with one vote), take, among the tied items, the one whose engine comes first in the configuration order and has a result. This is the original ADR 0007 rule. The vocabulary score affects only the ordering, not automatic selection (ADR 0008 unchanged).
2. **Majority agreement (`speech_merge::has_majority`):** the leading item has at least 60% of all engines that returned a result, and is strictly more than the second item.
3. **When there is a majority, the countdown is capped at 1.5 seconds (`MAJORITY_WAIT`).** The 3-to-10-second range that varied with the number of differing characters applies only when there is no majority. If `speech_choice_wait_ms` is configured, the configuration still wins (0 means no countdown, any other value is fixed), so this rule has no effect in that case. Highlighting an item stops the countdown, as in ADR 0007.
4. **The protocol does not change.** `SpeechChoice` gains no new field: the UI helper process itself works out "majority agreement" from the per-item engine counts using the rule in item 2 (`tally` in `frontends/ui/src/view.rs`). When the rule changes, both places change together.
5. **UI: the choice card folds when there is a majority.**
   - Only the full text of the item with the most votes is drawn (not aligned into diff columns). On the left it says `N 路一致` ("N lanes agree"); the title says `票数/总数 路一致` ("votes/total lanes agree"); the selection-rate bar and the "focus differences / full text" toggle are hidden.
   - Below the card, a vote bar: one segment per item, with segment width proportional to its engine count. The first segment is bright and the others faded; on the right it says `另 N 种` ("N others"). The footer only shows the hints `Enter 确认` ("Enter to confirm") and `↓ 看另外 N 种` ("↓ to see the other N").
   - **Expanding:** the arrow keys move the highlight (the highlight is not on the default item), or clicking the vote bar expands the card into the ADR 0007 per-item cards, and it does not fold back afterwards. Digit keys, clicking an item, and `Esc` behave as before. When there is no majority, the card starts expanded.
   - No new keys: the frontend core's key mapping (`ChoiceKey`) does not change.
6. **Abbreviate long engine names.** When an item has more than three engines, the name column shows only the first two followed by `等 N 路` ("and N more"); otherwise, if ten engines say the same sentence, the names would make the row very tall.

## Consequences

- Given up: "the preferred engine is always the default". If the user especially trusts one engine, it only takes precedence when the votes tie.
- Risk: when most engines are wrong together, the default is wrong; the user has to press an arrow key within 1.5 seconds to stop it. Selection-rate statistics are not affected (automatic selection when the countdown ends is still not counted, ADR 0007 items 7 and 8).
- Expanding is by arrow keys or mouse; in the folded state, the digit keys still select the matching item directly (1 is the majority item).
- The engine display-name and colour table (`frontends/ui/src/engines.rs`) has only eleven known ids for now; more engines are shown as their raw id in neutral grey, and the vote bar cannot tell them apart by colour. The table must be extended before there are more than ten engines.
- Verification: the unit tests in `gateway/src/frontend/speech_merge.rs` and `gateway/tests/client_multi_speech.rs` (a majority outside the minority engines selects the majority automatically; the default countdown is shortened); the unit tests in `view.rs` of the UI helper process and `a_majority_choice_folds_to_one_line_and_opens_when_the_highlight_moves` in `session_tests.rs`. Not tested with ten real engines.
