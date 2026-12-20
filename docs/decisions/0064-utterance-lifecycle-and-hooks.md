# 0064 Utterance lifecycle and hooks: one named lifecycle per voice input, inline hooks that change the text, tap hooks that only watch

Status: Accepted (2026-12-19), with the owner's answers to the four open questions recorded below. Nothing here is implemented; the inventory of existing taps below is a reading of the current code, not a change to it. It builds on ADR 0049 (decision export), 0056 (audio retention), 0060 (voice post-processing) and 0062 (commit ledger and undo) and changes none of them.

## Context

A voice input already passes through a fixed series of steps, but each step is wired by hand where it happens:

- The Gateway records, merges, selects and finalizes the text (`speech.rs`, `speech_multi.rs`, `speech_merge.rs`, `finalize_speech`). Six places push `SpeechFinal` (ADR 0060). The protocol has only three phases (`SpeechPhase`: LISTENING, RECOGNIZING, ENDED), and the Gateway and the frontend each keep their own state for the rest.
- The frontend core appends the voice suffix and commits (`frontends/core/src/voice.rs`, `FinalResult`), and the commit ledger remembers what was committed (ADR 0062).
- Side effects are called from the same places: the decision log (`decision_log.rs`, nine speech call sites in `speech.rs` and `speech_multi.rs`), audio retention (`retain.rs`, from `audio.rs`), the evaluation corpus, traffic statistics, lexicon learning.

The owner wants to add more of both kinds of thing: steps that change the text (rules, translation, later models) and steps that only watch (statistics, monitoring, a later summary). Today every new step means editing the emit sites again, and nothing says which of them may slow the input down, which may fail it, and which must never see text from a sensitive field.

Constraints that stay (ADR 0030 item 5, 0032 item 7, 0036, 0037 addendum, 0049, 0062):

- The frontend can only insert. Text already committed to an application cannot be replaced unless the ledger's guards allow it, and that is off by default.
- A cloud model is not on the hot path by default.
- Voice is refused in a sensitive field, so no audio, no text and no event exists for it.
- Nothing downstream of the main flow may slow it down or make it fail, and text never goes into logs.

## Decision

1. **One named lifecycle per voice input, internal to the Gateway and the frontend core.** An utterance (identified by the `utterance_id` that ADR 0056 already puts on decisions and misses) moves through `Captured` (key down to key up), `Recognizing` (engines work), `Merging` (reading merge, slot alignment, vote), `Selecting` (agreement, countdown or a person's choice), `Finalizing` (vocabulary replacement is already behind it; the inline chain runs), `Committed` (inserted into the application, ledger written) and `Settled` (the undo window has passed). Terminal outcomes: `Cancelled`, `Missed` (no sound or no text), `Failed`, `Undone`, and `Settled`. Every utterance ends in exactly one of them. The transitions are a table, not scattered flags. `protocol/client` is not changed: `SpeechPhase` keeps its three values, and any addition later is optional fields only.
2. **Two kinds of hook, told apart by whether the next step waits for them.**

   | | Inline hook | Tap hook |
   | --- | --- | --- |
   | Relation to the flow | On the chain. The next step waits for it and uses its result. | Off the chain. It gets a copy and nobody waits. |
   | Result | Used: it may change the text, append text, or annotate what is shown. | Discarded. It returns nothing to the flow. |
   | Slow or failing | Has its own deadline and fails open: the text of the step before it goes on. A panic is caught. | Never affects the flow. When busy, the copy is dropped. |
   | Where it may sit | Only where a later step consumes the text: the draft shown in the panel, the choice card, `Finalizing`, and the frontend step just before commit. | At the edge of any stage, entering or leaving. |
   | Typical use | Spacing, numbers, filler words, translation, the voice suffix. | Decision export, audio retention, statistics, monitoring (collecting data about voice input). |

   The owner accepts that an inline hook may make the text arrive later (2026-12-19). That is a per-hook deadline and a setting, not a design goal, and an inline hook that is slow still has a ceiling.
3. **Inline hook contract.** Input: the utterance's raw text (the text before the chain, which the choice card, the decision log and the evaluation corpus keep recording, ADR 0060), the current text, the field kind, the program (frontend side only), and the edits so far. Output is an intent, not a string: `Replace(text)`, `Append(text)` or `Annotate(text)` (shown only in our own interface, never inserted), or `Skip` (does not apply) or `Stop` (no later hook runs). Hooks run in declared order; a declaration names its stage, its deadline, and which intents it may return. The runner enforces the deadline, catches panics, writes one log line with status, counts and microseconds and never text, and skips the whole chain in a sensitive field.
4. **The chain is in two segments, one per process.** The Gateway segment sees only text (spacing, numbers, fillers, later models). The frontend segment also sees the program, the field kind and the toolbar override, and holds the voice suffix as its last hook: it must stay last, or the earlier rules would treat the suffix as text. Exact and fuzzy vocabulary replacement (ADR 0008, 0036) stay outside the chain: the multi-engine vote needs them first and the raw-text records are taken after them.
5. **Replacing committed text is a request to the frontend, not a promise.** An inline hook after `Committed` (or an intent that would replace) asks the frontend whether the ledger's guards allow a deletion here (ADR 0062). If not, the intent falls back to `Append`, or to `Annotate` where only our own interface can show it.
6. **Tap hook contract.**
   - It receives an owned, read-only copy, built only when something subscribes. Building the copy is lazy, as `decision_log` already does with its closures.
   - It returns nothing to the flow. It cannot change the utterance, and the utterance never waits for it.
   - Its queue or buffer is bounded and drops, never blocks and never retries. It must not make a candidate, a final text or a commit later.
   - It does not run in a sensitive field (nothing exists there to tap, ADR 0037 addendum).
   - It never writes text into logs. Anything that leaves the process (a collector, a cloud service) is off until the person turns it on in the settings interface, hook by hook (see Decided by the owner, item 4). The decision export keeps leaving by being pulled, not pushed (ADR 0049).
   - A tap that wants to change what the person sees does so by making a new input (a command, a file, a button) that starts its own lifecycle. It never does it through a return value.
7. **The existing taps are inventoried here and stay as they are.** The table is the list a new tap is added to.

   | Tap | Code | Reads at | Drop rule | Sensitive field | Fits the contract? |
   | --- | --- | --- | --- | --- | --- |
   | Decision events (ADR 0049, 0053, 0054) | `frontend/decision_log.rs` into `export.rs` | Leaving `Selecting`; speech miss at a terminal outcome | Ring buffer overwrites the oldest; writes never block or fail | Pinyin not recorded (`no_learn`); voice refused | Yes. Payload is built lazily. Nine hand-written speech call sites. |
   | Audio retention (ADR 0056) | `retain.rs`, from `audio.rs` | Leaving `Captured` | `MAX_ENCODERS`; all busy means the audio is dropped, not queued | Voice refused, so nothing captured | Yes. Off by default. |
   | Evaluation corpus (ADR 0032) | `frontend/speech_corpus.rs` | Leaving `Selecting`, only when a person confirmed | Write is in `spawn_blocking`; a failure logs one line; the file is trimmed at `MAX_BYTES` | Voice refused | Yes, with its one stated exception: it records recognized text, locally, 0600, off by default. |
   | Backend traffic statistics (ADR 0034) | `traffic.rs`, at the single exit `BackendHandle::call` | Each backend call, not a lifecycle stage | Fixed window and cap | No text at all | Yes, but it is about backend calls, not utterances. It stays outside the lifecycle. |
   | Personal lexicon learning (ADR 0037, 0042) | `lexicon.rs` `consider`, from `pinyin_multi.rs` | Pinyin only (not part of the voice lifecycle yet) | Flush is a background task, coalesced | Skipped when `no_learn` | Partly. It keeps a `Receipt` (`st.last_write`) so a backspace can retract the count, which is a return value, and what it learns changes later candidates. The `Receipt` moves into the commit ledger (Decided by the owner, item 1), so the tap itself returns nothing. |
   | Commit ledger (ADR 0062) | `frontends/core/src/commit_ledger.rs` | `Committed` | Memory only, 32 entries and 256 code points | Cleared on focus loss | No, and it is not meant to be one. It is state that the undo path in the main flow reads, so it is not a tap. |

   What the inventory shows: the taps are already correct in kind. What is missing is one place to hang them. The decision log has nine speech call sites in two files, retention is called from the audio code, and the corpus is written from the choice path. A lifecycle edge replaces those call sites without changing what any tap records.
8. **No change of behaviour comes with this record.** Steps, each its own change with its own tests:
   - Step 0: this record and the inventory. Done with this file.
   - Step 1: a lifecycle type and transition table in the Gateway, with the six `SpeechFinal` sites and their existing tests unchanged. Done (2026-12-19) in `gateway/src/frontend/utterance.rs`: `Stage`, `Outcome`, the transition table, a `Lifecycle` value and the mapping from today's `Phase`. Nothing in the flow reads it yet; step 2 is the first reader. Found while writing the table: a reopened choice card (`SpeechReopenChoice`, then CONFIRM) pushes a second `SpeechFinal` for an utterance that already ended, so it is modelled as a new lifecycle for the same id that starts at `Selecting` and has its own outcome. Also, once `SpeechFinal` is out the Gateway cannot cancel, so `Finalizing` allows only `Failed`.
   - Step 2a (done 2026-12-19): `Segment` carries a `Lifecycle`, driven from `set_phase`, `enter`, `finish` and `close` in `speech.rs`; every `SpeechFinal` of a live segment goes through `push_final` (the reopened choice card uses `send_final`, with no lifecycle); `end_segment` gives the segment its outcome. An illegal move is logged by name and is a `debug_assert` failure. Nothing else reads it yet. Over `client_voice` and `client_multi_speech` the segments end as `Finalizing` (handed to the frontend), `Cancelled`, `Failed` and `Missed`, and no move is rejected. The wiring found one edge the first table lacked: `PICK_LANE` while the key is still down finishes the utterance from `Captured`.
   - Step 2b (done 2026-12-19): `gateway/src/frontend/taps.rs` has the `Edge` type (`Selected`, `Missed`, `Rechosen`), the `Tap` trait, a registry (`TAPS`) and `emit`, which catches a panic in a tap and logs its name only. The decision log is the first tap, and all nine hand-written call sites (three in `speech.rs`, five in `speech_multi.rs` plus the reopened-card correction) now call `taps::emit`; the exported events are unchanged and `export`, `client_voice` and `client_multi_speech` pass as before. Found on the way: `decision_log::speech` also writes the decision's sequence number into the last choice, and the reopened-card correction reads it back. That is state a tap writes and the main flow reads later, the same shape as the lexicon undo slot, so it is listed with it and stays until the two are moved together. Audio retention and the evaluation corpus are still called from their own places; they move in step 2c.
   - Step 2c onward: the remaining taps subscribe to stage edges; the call sites move behind the edge; the exported events and the corpus lines stay byte-for-byte the same, which the existing tests (`ingest_contract`, corpus tests, `client_multi_speech`) already check.
   - Step 3: the inline chain, built from `finalize_speech` (three rules become three hooks) and, in the frontend, the voice suffix; `postprocess-eval.tsv` and the six path tests pass unchanged.
   - Step 4: the first hook that is not a rule (translation as an opt-in mode on a local model), with its latency measured and its licence checked first (ADR 0060 item 5).

## Consequences

- Given up: a hook that is both waited for and allowed to fail the flow. An inline hook fails open; a tap fails silently. There is no third kind.
- Given up: letting a tap change the display directly. A summary or a monitor that wants to show something does it through a new input, which costs one more path but keeps the main flow free of hidden dependencies.
- Costs: one lifecycle type, a transition table, two small runners (the inline runner with deadline and panic guard, the tap runner with a bounded drop queue), and migrating call sites in step 2 and 3. Each migration is covered by tests that already exist.
- Way out: every step is behind the existing switches (`voice_postprocess`, `export_listen`, `speech_audio_retain_dir`, `speech_corpus`). Nothing is on by default that was off.
- A summary over several utterances needs a hook whose input is a group, not one utterance. It is not in this record.

## Decided by the owner (2026-12-19)

1. **Lexicon `Receipt`: it moves to a Gateway-side undo slot, not to the commit ledger (confirmed 2026-12-19 after the correction below).** The owner first chose the ledger; the code check showed it cannot hold the `Receipt` (see the correction at the end). The session owns one undo slot. The lexicon tap writes it, `reset(retract)` reads it. The tap returns nothing to the flow, so "a tap returns nothing" keeps its meaning, and the slot is state the main flow reads, like the commit ledger, not a return value. Lexicon learning is pinyin only today, so this is its own change, made when the pinyin path joins the lifecycle (item 2), with the existing tests for "a backspace right after commit retracts the count" kept unchanged. It is not part of steps 1 to 4.
2. **Pinyin path: later, voice only first.** This record builds the lifecycle for voice. Pinyin has other stages (composition, candidates, segments) and gets its own record; until then the tap contract and the inventory already apply to it, and no lifecycle type is added for it.
3. **"Monitoring" means a tap that collects data about voice input.** It is a side path. It does not change what is shown and has no display path of its own, so the question "where does a summary or monitor show text" does not arise in this version. A summary over several utterances stays out of this record (see Consequences) and gets its own record, with its own answer on where it runs and where its text goes.
4. **Leaving the machine is the person's choice, shown in the interface.** Every hook, inline or tap, is listed in the settings interface with its stage, its deadline, and whether it sends data out and to where. The person decides whether it runs and whether it sends. Nothing is on by default that was off, and a hook that sends data out is off until it is switched on (ADR 0032 item 7 and 0036: no cloud model on the hot path by default, which stays the default). Not decided here: the settings interface itself, and whether a hook that sends text out in the middle of the chain needs more than a per-hook switch. Both are settled when the first such hook is designed (step 4).

### Correction to item 1: what the code does (2026-12-19)

Checked against `commit_ledger.rs`, `gateway/src/lexicon.rs` and `gateway/src/frontend/pinyin.rs` before any move:

- The ledger is phase 1 of ADR 0062: nothing reads it. It lives in the frontend core, in memory, and is cleared on focus loss and caret move.
- The lexicon undo is entirely in the Gateway. `consider` returns a `Receipt` (a handle into the lexicon file's counts), the session keeps it in `SessionState::last_write`, the first letter key of a new composition clears it, and `reset(retract = true)` (the frontend reports a backspace right after a commit) rolls it back inside `ROLLBACK_WINDOW` (5 seconds). Voice has no undo at all today.
- So the ledger cannot hold the `Receipt`: it is a Gateway object, and moving it to the frontend would need a protocol change for no gain. The "undo window" of `Committed` to `Settled` is two different things: the 5-second Gateway window for pinyin learning, and the ledger guards of ADR 0062 (not implemented yet) for any text replacement.

What stays true: the rule "a tap returns nothing to the flow". What changes: the receipt goes to a Gateway-side undo slot owned by the session, which the lexicon tap writes and the `reset(retract)` path reads, not to the ledger. That is the same shape as today, so it is a naming and ownership change, not a behaviour change. It still waits for the pinyin lifecycle (item 2). The owner confirmed this reading (2026-12-19).
