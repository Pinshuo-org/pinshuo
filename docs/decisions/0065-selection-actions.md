# 0065 Selection actions: selecting text offers a small button group at the selection, a switch on the floating toolbar turns it on, and a click starts a lifecycle shaped like the voice one

Status: Proposed (2026-12-20), revised the same day after the owner's answer (selecting is the trigger; the person turns it on and off on the toolbar; the lifecycle only has to look like the existing ones and reuse what it can). Nothing is implemented. Research: `docs/research/selection-actions.md`. It builds on ADR 0060 (post-processing and the model contract), 0062 (commit ledger, read and delete limits) and 0064 (lifecycle and hooks) and changes none of them.

## Context

Pinyin and voice input can already trigger processing: rules, and later models, run in the inline chain of ADR 0064, and the prompt flow `LlmHook` in `crates/pinshuo-chain/src/llm.rs` is one configurable hook for translation, rewriting and similar work. All of it starts from something the person is typing or saying now.

The owner wants the same processing for words the person selects in an application. Selecting is the trigger: when it is switched on, a small group of buttons appears at the selection and a click runs one action. Three facts from the research shape how:

- Only fcitx5 can read a selection today, through an API that exists but is unused. IBus needs bindings and a sensitive-field audit. TSF needs new work in the thin DLL, a new IPC message and the same audit (research section 2).
- A frontend cannot append after a selection. A commit while text is selected normally replaces it, and no frontend can collapse the selection first without sending keys the person did not press. How applications treat a commit over a selection is not measured (research 3.1).
- A selection is text that was already there, so it can hold anything. Reading it on every selection change, even locally, is a new kind of access, which is why the switch and the refusal rules below matter (research 3.2).

Constraints that stay: the frontend inserts and deletes only under the ledger's guards (0062); a cloud model is off the hot path and off by default (0060, 0064); sensitive fields are refused; no text in logs; models never get audio and fail open.

## Decision

1. **A switch on the floating toolbar, owned by the person.** "Selection actions" is on or off, and the person decides. It sits on the floating toolbar and in the settings panel (the toolbar can be closed, so the panel must have it too). Like the other toolbar items it is a setting of the UI helper (ADR 0005, 0006), and the helper tells the frontend its state. The message is added to `protocol/ui` as optional fields, and the frontend re-reads the state on every connect, as it does for the toolbar. The default state is an open question (below); until it is answered the implementation ships it off.
2. **While it is on, selecting is the trigger.** The frontend core watches the selection of the focused field (fcitx5: `InputContextSurroundingTextUpdated`, comparing cursor and anchor) and, when a non-empty selection has been stable for a short time (about 300 ms, so a drag does not flash), asks the UI helper to show the button group. It hides the group when the selection collapses or changes, on focus loss, on any key sent to the application, on a click elsewhere, and after a timeout. While it is off, the frontend does not read the selection at all.
3. **The selection is read locally and stays local until a button is clicked.** The core keeps the selected text only in memory, only while the group is shown, and drops it when the group hides. Showing the group sends nothing to the Gateway and shows no text: the group holds buttons, not the selection. The selection never travels on the `PINSHUO_CONTEXT` channel. The group is shown only when the selection is within the length window of at least one action, and never in a sensitive field, a terminal field, or an application that reports no surrounding text.
4. **The button group.** A small floating window of the UI helper, placed next to the selection: the frontend sends the caret rectangle (fcitx5 `caretRect`, which the shell already reports); the exact rectangle of the selection is not available from the API, so the group sits just above or below the caret end of the selection and flips at a screen edge. It takes no keyboard focus, like the toolbar and the ghost panel (`overlay.cpp`), so it does not move the focus away from the application. Whether a click on it keeps the selection and the focus in real applications is not verified and is a gate of step 1. The buttons are the actions the person configured, in the order written. Placement and timing values are settings with defaults, not protocol.
5. **The lifecycle is new, with the same shape, and reuses what it can.** A selection action has `source = selection` and an id of its own, and starts at the click, at `Finalizing` (a constructor next to `Lifecycle::reopened`, the same stages, table and terminal outcomes `Cancelled`, `Failed`, `Committed`, `Settled`, no audio stages). "The buttons were shown" is a state of the UI, not an utterance; it is not recorded. Reuse, so that selection does not become a second code path:

   | Part | Reused or new |
   | --- | --- |
   | `Lifecycle`, `Stage`, `Outcome` (`crates/pinshuo-chain/src/lifecycle.rs`) | Reused; one new entry point |
   | `Chain`, `Hook`, `Intent`, deadlines, fail-open, sensitive skip (`pinshuo-chain`) | Reused unchanged |
   | `LlmHook`, `Flow`, `Completer` (`llm.rs`) and the container contract of ADR 0060 item 5 | Reused unchanged; an action is a `Flow` or a rule hook |
   | The Gateway finalize step and its log line (status, counts, microseconds, no text) | Reused through a second entry that takes text instead of a recognition result |
   | The choice-card UI and diff in the UI helper | Reused to show original and result |
   | The commit ledger and its mismatch guard (0062) | Reused for Replace |
   | Taps (decision log, retention, corpus, export) | Not reused: the selection text and the result go to none of them (item 8) |
   | Audio, merging, voting, countdown, `SpeechFinal` | Not applicable |
   | Selection watcher, the button group, the toolbar switch | New |

   `protocol/client` keeps `SpeechPhase`; additions are optional fields only.
6. **One new request, in `protocol/client`, additive.** On a click the frontend sends the Gateway the selected text, the action id and the field kind, as a unary call with a deadline, and gets back the final text and annotations or a status without text (`skipped`, `timed-out`, `failed`, `refused`). No audio, no program name, no surrounding text. A companion call lists the configured actions (id and display name) so the buttons are built from configuration. Message shapes are written when step 2 starts, with a frozen-list contract test as for the other contracts. The frontend never talks to a model.
7. **After a click the result comes back as a card, and the person confirms.** The helper shows the original and the result (the choice-card diff) with a progress state while the model works, and the person can cancel. Three results, by what the frontend can prove:
   - **Replace (fcitx5 only, guarded).** Before committing, the frontend reads the selection again and compares it with the text it sent. If it is the same, it commits the result and lets the application replace the selection. If it differs, or the read fails, it refuses and offers Copy. This is the 0062 mismatch guard applied to a selection. It depends on the commit-over-selection behaviour measured in step 1.
   - **Copy.** The helper places the result on the clipboard on the person's confirm, for the person to paste. This is the delivery wherever a guarded Replace is not available.
   - **Show.** `Annotate` results (an explanation, a summary) are only shown, never written to the application.

   There is no "append after the selection", because no frontend can do it. A flow that declares `Append` is shown as a card whose confirm is Copy. Whether an action may skip the card and replace in one click is left to the owner (open question 3).
8. **The selection text and the result are never recorded.** They do not reach the decision log, the evaluation corpus, audio retention, the export (ADR 0049), lexicon learning or logs. A selection action writes one log line with status, the action id, character counts and microseconds. A confirmed Replace is not undoable by us until phase 3 of ADR 0062 exists, and the card says so.
9. **Refuse by default where the product cannot tell.** Sensitive fields are refused. IBus and TSF report no field kind, so they refuse until each has its own sensitive-field audit (the 0062 default-deny): the switch may be on and nothing appears there. Terminal fields are refused because a terminal's selection is screen text, not an editable field. There is no fallback to Ctrl+C, the clipboard or accessibility APIs (research section 4).
10. **Cloud models are opt-in per action**, off until the person turns on that flow in the settings (ADR 0064 owner item 4). The card shows where the text goes before the first run of such an action and each time it changes. A local model container does not need that switch, but it still only runs when the toolbar switch is on and a button is clicked.
11. **Voice and speech actions are later steps with their own gates.** Reading the selection aloud (output; needs a speech-synthesis contract that does not exist), and speaking an instruction for the selection ("make this formal"), which makes a voice utterance whose text is a command and needs the spoken-command handling of ADR 0060 and 0062 phase 4. Both would use this lifecycle. They stay out until step 4.

## Steps

Each step is its own change with its own tests, and each can be stopped without leaving the product worse.

0. **This record and the research note.** Done with these files.
1. **Measure, no product change.** The fcitx5 read function next to `textBeforeCursor` behind a test, using the existing harness (`giveSurroundingText` in `pinyin-harness.cpp` already sets cursor and anchor apart). Then the manual matrix of the research note, section 5, on at least three real applications. Gates:
   - Does the surrounding-text update arrive when the selection changes, and how often during a drag? If it does not arrive in at least two of three applications, the trigger cannot be selection and the owner must choose another (a key, or a click on the toolbar).
   - Does a click on the button group keep the selection and the focus? If not in at least two of three, the Replace guard cannot work and delivery is Copy only (the text read when the group appeared is then the one used).
   - Does a commit over a selection replace it? If not in at least two of three, Replace is dropped.
2. **The switch, the selection watcher and the button group, with rule actions, on fcitx5.** The toolbar and panel switch with its `protocol/ui` message, the watcher with its debounce and hide rules, the group window, the request and action list in `protocol/client`, the Gateway entry (chain with one rule hook, for example Chinese and English spacing), the lifecycle entry point, the card, Copy and the guarded Replace. No model. Tests: nothing is read while off, sensitive and terminal fields show no group, a selection changed between read and confirm is refused, no text in logs.
3. **One model action.** One `Flow` through a real `Completer` behind the container contract of ADR 0060 item 5, local first. Needs the latency measurement and licence check that item names, and an asynchronous runner (the hooks are synchronous, so a slow model would hold the segment). ADR 0066 (voice translation) builds on the same flow; if it is decided first, this step reuses its choice of model and contract.
4. **IBus and TSF**, each after its own bindings or IPC message and sensitive-field audit. The speech actions of item 11 are decided separately.

## Consequences

- Given up: acting on a selection in terminals, in applications that report no surrounding text, in games, and (until their steps) in IBus and Windows setups. There is no clipboard fallback, so some applications simply do not work.
- Given up: appending after the selection, and exact placement beside the selected words (the group sits at the caret end).
- New exposure, accepted by the owner's choice of trigger: with the switch on, the core reads the selected text of every non-sensitive field on every selection. It stays in memory for as long as the group is shown, and nothing leaves the process until a click. That is why the switch is visible, why sensitive and terminal fields are refused, and why IBus and TSF stay refused until audited.
- Costs: a watcher with a debounce, a new floating window, one setting message in `protocol/ui`, one RPC pair and a contract test, one lifecycle entry point, a card with a confirm, a settings page for actions, and a manual test matrix that needs real applications and a Windows machine.
- The chain, the flows, the model contract, the lifecycle table and the card are reused, so selection does not fork how voice and pinyin processing is configured.
- Way out: switching off restores today's behaviour exactly, and while it is off the frontend does not read the selection.

## Open questions for the owner

1. Default state of the switch on a new install: off (recommended, because it reads the selection of every field once on) or on?
2. If step 1 finds that the surrounding-text update does not arrive on selection in most applications, which trigger is acceptable instead: a hotkey, a click on the toolbar, or "fcitx5 only"?
3. May a single action be set to apply without the confirm card (one click replaces the selection), or is the card always shown?
4. Which actions appear in the group by default, and how many buttons at most (the group is small)?
5. Which first model action matters most: translation, rewrite in a given tone, or explain? It decides which `Flow` step 3 builds first.
