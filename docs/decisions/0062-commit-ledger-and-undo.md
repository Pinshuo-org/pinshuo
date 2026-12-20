# 0062 Commit ledger and undo: a per-context ledger in the frontend core, insert-only first, deletion on fcitx5 only and off by default

Status: Accepted (2026-12-19). Phase 1 is on `main`; phase 2 is implemented (2026-12-20) except its real-application gate, see "Implementation notes (phase 2)". Phases 3 and 4 are not started. Research: `docs/research/commit-ledger-undo.md`. It builds on ADR 0030 (reopen the last choice) and ADR 0037 item 15 (retract the last commit's lexicon count) and changes neither.

## Context

Text reaches the application from five commit sites in the frontend core (pinyin result, symbols without a composition, streaming pinyin, panel input, voice including the suffix), each frontend ending in one low-level commit call. Nothing remembers what was committed, so the IME cannot undo or replace it. No frontend deletes text today: fcitx5's `deleteSurroundingText` exists and is unused, IBus has the API unbound, TSF would need `ITfRange` work. Only fcitx5 can read text before the cursor, and only with `PINSHUO_CONTEXT=1` (off by default); only fcitx5 can tell a field is sensitive.

## Decision

1. **A ledger in the frontend core**, shared per input context (the pinyin and voice controllers are separate objects, so neither may own it), fed by one commit helper that all five sites use. It records the exact string committed, suffix included.
2. **Memory only.** Never on disk, never in logs. At most 32 entries and 256 code points. Cleared on focus out, reset, caret move, and session close.
3. **Default-deny on sensitivity.** Record only when the adapter reports a known non-sensitive field kind. IBus and TSF never do, so the ledger stays off there until audited. Voice is already refused in sensitive fields (ADR 0037 addendum).
4. **Nothing deletes without a mismatch guard.** With a read path: compare the tail of the before-cursor text with the ledger and refuse on mismatch. Without one: refuse if any key was passed to the application, focus changed, or the caret moved since the commit. Without either: insert-only. The read-free guard cannot see application-side autocorrect, so it is best effort.
5. **Lexicon rollback first.** An undo calls the existing retract (`pinyin_retract_last_commit`) before anything else. After the Gateway's 5-second window the lexicon count stays; that is accepted and documented.
6. **Focus loss ends it.** The ledger clears on focus loss even though the Gateway can reopen the last voice choice later, so replacement after a field switch is refused and only insert is offered. Product decision to confirm.
7. **Anything that deletes is off by default** and has an off switch (unlike the 0030 double-tap).

## Phases and go/no-go

1. Core ledger, no visible change: all existing core tests pass unchanged and a test shows no text in logs.
2. fcitx5 local read path (not through the `PINSHUO_CONTEXT` channel to the Gateway): zero false mismatches over a manual matrix of at least three real applications.
3. fcitx5 replace on re-selection, default off: zero wrong deletions in 50 manual trials, and the 0030 double-tap still works.
4. Later: IBus (bindings and its own sensitive audit), TSF (move the proxy onto the core controller first), re-listen and spoken commands (protocol changes).

## Consequences

- Will not work in: IBus or Windows setups, terminals, games, applications that report no surrounding text, applications that autocorrect after commit, and any case after a focus change.
- Costs: the TSF proxy duplicates the pinyin controller, so changes there are made twice until it moves to the core. Code points do not match every application's delete unit (UTF-16 in TSF; emoji and combining marks differ). Pinyin reopen needs a new RPC and Gateway memory of the last pinyin commit.
- Way out: the ledger is internal; with deletion off the user sees no change.

## Implementation notes (phase 1, 2026-12-19)

Status of phase 1: implemented in `frontends/core` only, merged. Nothing is visible: no deletion, no protocol message, no setting, no shell or frontend change. Requirements C1 to C8 are in `docs/testing/pinyin-input-requirements.md`; the tests are in `frontends/core/tests/commit_ledger.rs`.

Choices made:

1. **Where it lives.** The ledger is a field of `GatewaySession` (`session.rs`), not a new object. `SessionTable` already gives pinyin and voice of one input context the same session, so both controllers record into and clear the same ledger without any new sharing mechanism. `GatewaySession::ledger()` is the read path for later phases.
2. **One commit helper.** `commit_text` (`commit_ledger.rs`) records, then calls the framework's commit. Recording comes first, so a commit that re-enters the core cannot leave a stale entry. The core has four physical framework calls: pinyin apply, symbol commit, the streaming host (`StreamHost::commit`), and voice's final result. `segment_input.rs` (panel input) reaches the framework only through the streaming host, so its call is not a separate site. The test `every_commit_call_goes_through_the_helper` (C8) scans the source and fails on any new framework commit call that bypasses the helper.
3. **Kinds.** `Pinyin` (classic path), `Symbol` (no composition), `Panel` (streaming segmented input; in production the only producer of streaming is the `pinyin-input` panel setting), `Voice` (final result, suffix included, as committed).
4. **Field kind source.** Voice uses `VoiceHost::field_kind()`, which the baseline already added. Pinyin uses the field kind in the input context the adapter sets. **This is a gap, see open question A.** No new trait method was added to `PinyinHost` or `VoiceHost`, so IBus and TSF keep compiling unchanged; IBus does not override `field_kind` and never sets an input context, so both of its paths record nothing.
5. **Recordable kinds.** An explicit list in `records_in`: `Normal`, `Url`, `Email`, `Number`, `Terminal`. `Unspecified`, `Sensitive`, and any kind added to the protocol later are not recorded until someone audits them.
6. **A commit that is not recorded clears the ledger.** This goes beyond the ADR's list of clear conditions. Without it, after an unrecorded commit (a sensitive one, or one over the cap) the last entry would be an older text, and a later phase could delete the wrong text. Clearing makes "last entry" absent instead of wrong. Empty text is not a commit and changes nothing.
7. **Caps.** 32 entries and 256 code points in total, counted with `chars()`. Oldest entries go first. A single text over 256 code points is not kept and clears the ledger (same reason as item 6).
8. **Clear conditions.** Focus out: `PinyinController::release` and drop, and `VoiceController::shutdown` and drop. Application reset: `PinyinController::reset_by_application` and `VoiceController::reset_by_application` (voice clears even when voice is not active). Caret move: `PinyinController::caret_moved`. Session close: `GatewaySession::close`, and also `GatewaySession::forget` (the Gateway no longer knows the session), which the ADR's list did not name.
9. **Privacy.** Time is a monotonic `Instant`, never printed. `Debug` for entries and the ledger prints kind, field and lengths, never the text. The tests check that the committed text never reaches the log callbacks.
10. **Tests.** The voice test points `XDG_CONFIG_HOME` and `XDG_RUNTIME_DIR` at temporary directories, because voice reads the suffix settings on each final result, and is the only test in its binary that commits a voice result.

Open questions for the owner (these need a decision before phase 2; phase 1 is not affected by them):

- **A. Pinyin on fcitx5 records nothing by default.** `input_context::kind_only` sends a context only for `Sensitive`, and the adapter sends a full context only when `PINSHUO_CONTEXT=1`. So with the default setting, an ordinary field reaches the core with no kind, and pinyin commits are not recorded. Voice is recorded. Fix options: the fcitx5 adapter always reports the field kind to the core (a shell change, deferred by phase 1 scope), or a core setter for the field kind that the adapter calls on focus. The owner should choose; it also decides whether phase 2's read path can be used without `PINSHUO_CONTEXT`.
- **B. The caret-move clear may fire after our own commit.** fcitx5 forwards `InputContextCursorRectChanged` to `pinshuo_pinyin_caret_moved` unconditionally (`frontends/fcitx5/src/pinyin.cpp`), and inserting the committed text can move the caret. If the application reports that, the ledger is emptied right after each commit and phase 2 would never see an entry. This is not verified at runtime (no desktop was available). Options: ignore caret events within a short window after a commit, compare the caret position with the one after the commit, or drop this clear and rely on the read path's mismatch check. Needs a decision and a manual check in phase 2.

## Decided by the owner (2026-12-19)

Decisions on the two phase 2 open questions above (implemented in phase 2, see below):

- **A. Always report `field_kind` from the fcitx5 adapter.** Even with `PINSHUO_CONTEXT` off, the fcitx5 adapter reports the focused field's kind to the core (without sending program ID or surrounding text to the Gateway), so pinyin commits are recorded in known non-sensitive fields and phase 2's local read path can be used without enabling `PINSHUO_CONTEXT`. Sensitive fields remain excluded by default-deny (`records_in`).
- **B. Measure `InputContextCursorRectChanged` timing on a real desktop first, and leave room for read-based or position-based handling.** Phase 2 will first verify in real desktop applications whether our own commit triggers `InputContextCursorRectChanged` and clears the ledger, while keeping the design ready to either compare the caret position against the post-commit position or rely on the local read path's mismatch check instead of an unconditional clear.

## Implementation notes (phase 2, 2026-12-20)

Status: implemented and tested in a container; the phase 2 go/no-go gate (zero false mismatches over a manual matrix of at least three real applications) is **not met yet because it has not been run**. Nothing deletes, nothing is sent to the Gateway, and no setting or protocol message changed. Requirements C9 to C15 are in `docs/testing/pinyin-input-requirements.md`; the tests are `frontends/core/tests/commit_ledger_read.rs` and the fcitx5 `shell` scenario `text-before-cursor`.

Choices made:

1. **Decision A, without touching the Gateway context.** `PinyinHost` gets a defaulted `field_kind()`. The fcitx5 host answers it with the existing `field_kind` callback (the one voice uses), so no adapter change and no new data flows: the kind is read locally and is never put into the `InputContext` sent to the Gateway. The core takes `Sensitive` from either the host or the input context if either says so, otherwise the host's kind, otherwise the context's. A host that cannot tell (IBus, TSF, which keep the default) and no context still record nothing.
2. **The local read path.** `PinyinHost` gets a defaulted `text_before_cursor(max_chars)` (`None`: no read path). In fcitx5 it is a new trailing callback `text_before_cursor` in `PinshuoHost`; it needs the application's `SurroundingText` capability and valid surrounding text, counts in characters (not bytes), and returns 0 rather than cutting when the buffer is too small. It is separate from `PINSHUO_CONTEXT`: the text stays in the process, is only compared, and is neither logged nor sent.
3. **The comparison.** `CommitLedger::check_tail` compares the most recent entry only (`Match`, `Mismatch`, `Unknown`); `PinyinController::last_commit_check` reads exactly as many characters as that entry has. It refuses to read (`Unknown`) when the entry's field or the current field is not one that records, so a field that turned sensitive after the commit is never read. A late surrounding-text update from the application shows up as `Mismatch`, which is the safe answer. Voice has no read path yet; phase 3 decides whether it needs one.
4. **Decision B, kept open.** `caret_moved` now logs how many milliseconds after the last commit the event came (a number only) and consults an own-commit window (`PinyinController::set_own_commit_caret_window`). **The default window is zero, so behaviour is exactly phase 1: every caret event clears.** The window is not turned on because the measurement the owner asked for, whether real applications report a caret event after our own commit and how soon, has not been made. The log line is what that measurement reads; once it is known, the window is one constant, and the read path's mismatch check remains as the second guard.

Reader added after phase 2 (ADR 0064 step 7): the session watches the most recent voice commit for five seconds and ends its utterance `Settled` or `Undone`. It reads no text. It ends `Settled` whenever the ledger is cleared or a newer commit is recorded, so it depends on this ledger's clear conditions, including decision B.

Still to do before phase 2 can be called passed:

- Run the manual matrix of at least three real applications (for example a GTK editor, a Qt editor and a browser text field) under fcitx5 and record, per application, whether `Match` is returned right after a commit, how long the surrounding text takes to catch up, and the delay of the caret event after our commit.
- Set the own-commit window from those numbers, or choose between the position comparison and the mismatch-check-only option.
