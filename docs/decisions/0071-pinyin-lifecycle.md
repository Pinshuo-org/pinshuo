# 0071 Pinyin lifecycle: a pinyin input is named and ends in one outcome, the way a voice input does

Status: Accepted (2026-12-21), on the owner's instruction to give the pinyin part the same lifecycle handling as voice. It is the "own record" that ADR 0064 (Decided by the owner, item 2) said pinyin would get. Steps 0 to 4 are implemented (see each step); the settings page and the lexicon tap are not (see Not done). It builds on ADR 0037 (personal lexicon and the Backspace undo), 0049 (decision export), 0062 (commit ledger) and 0064 (utterance lifecycle and hooks) and changes none of them.

## Context

ADR 0064 gave every voice input a named lifecycle (`Captured` to `Settled`), one outcome each, tap hooks on its edges, and a count of how it ended. It left pinyin out on purpose: "Pinyin has other stages (composition, candidates, segments)". Meanwhile pinyin already had the pieces, scattered:

- The frontend core kept `view.composing` and a `just_committed` flag; the flag was the whole of "right after the commit" (ADR 0037 item 15: Backspace as the first key after a commit asks the Gateway to retract the lexicon count).
- The Gateway kept `Composition`, `last_write` (the lexicon `Receipt`) and `last_decision_seq`, and called `decision_log` by hand from two places (`pinyin.rs`, `pinyin_multi.rs`) and from `reset(retract)`.
- Nothing said how a pinyin input ended. A person who typed `ni`, saw the candidates and pressed Esc left no trace except the absence of a decision. Nothing counted pinyin commits that stayed, and nothing named a composition the application or the Gateway dropped.

The owner wants pinyin handled the way voice is: a named lifecycle, one outcome per input, the same outcome names, the existing side effects hung on edges, and the same counts.

Constraints that stay: nothing in the main flow may wait for a tap (ADR 0064 item 2); text, letters and candidates never go into logs; nothing is recorded or learned in a sensitive field (ADR 0037 addendum); a Backspace right after a commit still retracts the lexicon count exactly as before (ADR 0037 item 15).

## Decision

1. **One lifecycle per commit attempt, not per composition.** It starts with the first letter and ends in exactly one outcome. A composition that commits part of its letters and goes on is two lifecycles: the first ends at the commit, the second starts at once for the letters that are left. This is the grain at which an outcome means something: `Undone` and `Settled` are about the text that went in, and a long composition can put in several texts.
2. **Two stages, five outcomes.**

   ```text
   Composing -> Committed -> Settled | Undone
       \
        +-> Cancelled | Lost | Failed
   ```

   | | Meaning |
   | --- | --- |
   | `Composing` | Letters are being typed: pre-edit exists; paging, highlighting and the lanes of several backends are all inside this one stage. |
   | `Committed` | A candidate (or the pre-edit) went into the application. |
   | `Cancelled` | The person ended the composition without a commit: Esc, Backspace down to nothing. |
   | `Lost` | It ended without the person asking: focus left, the application reset the field, the Gateway lost the composition, an adapter dropped it. Apart from `Cancelled` so statistics do not count it as a choice (the same split as ADR 0064). |
   | `Failed` | A call failed. |
   | `Undone` | The first key after the commit was Backspace (ADR 0037 item 15). |
   | `Settled` | The commit stayed. |

   Pinyin has no `Finalizing` (no text chain runs before the commit, and none is added here) and no `Missed` (a composition that gives nothing was cancelled). The outcome names are the same `Outcome` as voice, with the same meaning where they apply. The types are `PinyinStage`, `PinyinLifecycle` and `PinyinState` in `crates/pinshuo-chain/src/pinyin.rs`: a small table of its own and not more stages in the voice `Stage`, because the voice table is about recognition and merging and a pinyin input never passes them.
3. **The frontend core owns the lifecycle; the Gateway has no lifecycle object for pinyin.** `PinyinController` holds one `PinyinLifecycle` for the composition in progress (`composition_state`) and one for the most recent commit while it can be undone (`commit_state`). The Gateway sees a composition as it always did and learns the two outcomes only the frontend can see through messages it already receives or one new kind of report (item 6). This differs from voice, where the Gateway also keeps a `Lifecycle` for its stages, because pinyin has no Gateway-only stage: every stage change is a key the frontend sent.
4. **How the commit ends.** The first key after a commit decides: Backspace, with no composition and no voice in the way, is `Undone`; any other key is `Settled`. So do the clock (`SETTLE_WINDOW`, five seconds, the same constant as voice and the Gateway's lexicon rollback window), a newer commit, an application reset, and focus leaving. Whatever comes first wins and a second ending changes nothing. A picture commit (ADR 0067) ends `Settled` at once and is not reported: nothing was recorded and nothing can be undone, and the counts are about text.
5. **Where pinyin differs from voice, on purpose.**
   - **A caret event does not end a pinyin commit.** A voice commit ends `Settled` when the commit ledger is cleared, and ADR 0062 clears it on every caret event while the "own commit" window is zero. For pinyin that would stop the lexicon rollback from ever being sent in an application that reports a caret move right after our own commit, which is most of them; the rollback has always been armed by the first key alone. `commit_state` therefore does not follow the ledger.
   - **Five seconds now bounds the frontend side too.** Before, `just_committed` had no clock and only the Gateway's `ROLLBACK_WINDOW` limited the rollback. A Backspace more than five seconds after the commit no longer sends the retract request at all, so it also no longer exports an `UNDONE_BY_BACKSPACE` correction for a deletion that long after. The lexicon rollback was already refused by the Gateway after the same five seconds.
   - **Undone is not reported twice.** It reaches the Gateway as the `retract` flag of `PinyinReset`, which also undoes the lexicon count; the frontend sends no second report for it.
6. **Protocol, additive.** `SpeechOutcomeKind` gets `PINYIN_SETTLED = 3`, so the one fire-and-forget call serves both inputs. An older Gateway ignores a kind it does not know (it already answers an unknown kind with a plain success), so a newer frontend against an older Gateway loses only the count and does not miscount it as voice. `LifecycleHooksStatus` gets `pinyin_settled_total` (21) and `pinyin_undone_total` (22). A count and nothing else: no text, no letters, no decision number. A commit in a sensitive field is never reported, not even as a count.
7. **The Gateway's pinyin side effects hang on edges.** `taps.rs` gets `Edge::PinyinChosen` (a candidate was committed; carries the snapshot and the result, built only when export is on and the field is not sensitive), `Edge::PinyinUndone` and `Edge::PinyinSettled`. The decision log is the tap that records the pinyin decision and the Backspace correction; the outcome-statistics tap counts the two outcomes in two more counters. The two hand-written snapshot call sites and the correction call in `reset(retract)` now call `taps::emit`; the exported events are byte for byte what they were. One thing changes: the pinyin decision log now obeys the `tap-decision-log` override file that already switched the voice one off, because it is the same tap. Everything else in `taps.rs` stays as ADR 0064 left it.
8. **The lexicon is not a tap yet, and its `Receipt` does not move.** ADR 0064 (owner's decision, item 1) said the `Receipt` goes to a Gateway-side undo slot owned by the session. That slot already is `SessionState::last_write`: the learning writes it and `reset(retract)` reads it, and nothing in the commit ledger is involved. Learning itself (`lexicon::consider`, called from `pinyin_multi.rs` in the main flow) changes the next candidates, so it is state the flow reads, not a tap; turning it into a tap would need a different shape and stays its own change.

## Consequences

- Given up: a composition can no longer end with no name. Every input ends in one of five outcomes, and each is a transition in a table.
- Given up: the unbounded frontend window of `just_committed` (item 5).
- Costs: one small type pair, a timer per commit in the frontend, one more enum value and two more fields on the wire, three more edges on the tap registry.
- Way out: the new counters are behind the switch that already exists (`tap-outcome-stats`, on by default, two numbers in memory); the pinyin decision log is behind `tap-decision-log`; the lifecycle itself has no switch and holds only stage names.
- Statistics come from what the frontend already knew. There is no new data about the person: no letters, no text, no timing beyond the five-second window.

## Steps

- Step 0 (done 2026-12-21): this record, and the requirements `LC1` to `LC17` (`LC18` with step 5) in `docs/testing/pinyin-input-requirements.md`.
- Step 1 (done): `crates/pinshuo-chain/src/pinyin.rs`, the stages, the outcomes each allows and a lifecycle value; nothing reads it until step 2.
- Step 2 (done): `PinyinController` holds the two lifecycles; `just_committed` is gone, and "right after a commit" is read from `commit_state`. Composition ends `Cancelled` (the reply left no composition and no commit), `Lost` (`composition_lost`, a reset, focus leaving, an adapter's `drop_composition`) or `Failed` (a failed call). Only names are logged (`Composing -> Cancelled`, `Committed -> Settled`).
- Step 3 (done): the Gateway edges and taps of item 7.
- Step 4 (done): the protocol of item 6, the counters and the status fields; `frontends/ui` passes the two totals through to the page's data.
- Step 5 (done 2026-12-21): the settings page. The pinyin page (`拼音输入`) is a timeline like the voice lifecycle page, with the same renderer: the two stages `composing` and `committed` top to bottom, and the two taps it shares with voice (decision export, outcome statistics) hanging on the commit, each with its switch on the timeline. Picking a position shows its settings: the editing stage holds the engine profile, the engine switches and the candidate window; the commit stage holds a note on the undo window; each tap holds its switch. The overview lists every group and the five endings, with the two counted totals (`pinyinSettledTotal`, `pinyinUndoneTotal`, shown only when the outcome-statistics tap is on and the Gateway is known). A tap is the voice setting listed again under another row key (`pinyin_tap_decision_log`, `pinyin_tap_outcome_stats`; the same file, either row changes both, like the hold-to-talk key on the shortcuts page), so no new switch exists. History: it was first a block on the voice overview, then a text block at the top of the pinyin page; neither let the settings be reached from the stages, so the page now uses the timeline. Metadata is `pinyin_lifecycle_metadata()` in `settings_panel.rs` (the page's `lifecycle`, with `counts: "pinyin"` and no appearance view or skip paths); fixed copy, never text or letters. Tests: `the_pinyin_lifecycle_is_described_beside_the_voice_one_and_its_totals_reach_qml`, `the_pinyin_tap_rows_are_the_voice_taps_under_other_keys`, and the pinyin steps of the settings snapshot test.

## Not done, and why

- The settings page shows the pinyin lifecycle as a timeline on the pinyin page (step 5), with no switch of its own (its taps are the voice ones); the pinyin totals are not on a per-stage view because the Gateway sees only the two endings after the commit.
- The lexicon is not a tap (item 8).
- Container runs (2026-12-21, after steps 0 to 5): `frontends/fcitx5/tests/run-in-container.sh rust` (10 passed) and `pinyin` (all scenarios passed, no FAIL line), `frontends/ibus/tests/run-in-container.sh engine` (unit tests and all scenarios passed), `frontends/ui/tests/run-in-container.sh test` (360 passed, 0 failed, 28 ignored) and `shots` (42 passed). Not run: the fcitx5 `voice`, `load`, `shell` and `package` targets, the IBus `package` targets, `overlay`, the TSF cross build's tests beyond `cargo check`. The fcitx5 scenarios `commit-backspace` and `commit-settle` (added afterwards, requirements LC19 and LC20) do drive the lifecycle through the real plugin: they passed, and with the Backspace retract call removed they failed (2 checks), then the source was restored. IBus has no such scenario.
- A pinyin input has no id (ADR 0070 gives voice one so a late cloud result can be told from the next). Nothing pinyin-side is asynchronous in that way, and the decision number of ADR 0064 step 9 is not needed for pinyin because the Gateway already keeps `last_decision_seq` for the one commit whose Backspace it will hear about.
