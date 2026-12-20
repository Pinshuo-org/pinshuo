# Research: a commit ledger and undo

Research date: 2026-12-19. Status: research note, not a decision. Nothing here is implemented. The decision record that takes it forward is ADR 0062 (Proposed).

**Provenance.** This note is the final report of a read-only agent session, lightly edited. The session could read files but could not run anything (the shell was refused), so every statement about runtime behaviour is "not verified", and code citations were not all re-checked by a second reader. Treat file and line references as pointers to verify before relying on them. No user data (history, collector events, retained audio, the personal lexicon) was read.

**Method and limits.** I read `repos/pinshuo` only, and cite files as `path:line` with decision numbers. I also grepped the installed IBus and fcitx5 headers under `/usr/include` to confirm that the APIs exist. Bash was refused in this session, so **no tests were run and no git state was checked**. Runtime behaviour is "not verified" unless stated. The decision docs were read in full. Sub-repo HEAD is not recorded here.

## 1. Where text is committed today

| Source | Call site (`frontends/core/src`) | Notes |
|---|---|---|
| Pinyin result: selection, space, Enter, digit, punctuation, injected or lexicon words | `pinyin.rs:754` in `apply()` | Gateway supplies `commit_text` |
| Symbols with no composition (full/half width, Chinese punctuation) | `pinyin.rs:569` `commit_symbol()` | Core converts the symbol |
| Streaming pinyin (ADR 0021) | `pinyin.rs:245` `StreamHost::commit` | Forwards to the same host |
| Panel input (0046): space, Enter, punctuation, digit | `segment_input.rs:306` in `run()` | |
| Voice final text, including reopen (0030) | `voice.rs:871-872` in `FinalResult` (checked 2026-12-19; the note said 845-846) | The suffix is appended on line 871. Reopen ends in `SpeechFinal`, so it uses this path. |

One low-level commit function per frontend:
- **fcitx5:** `fcitx5/core/src/host.rs:290` `commit_text` (the note said 278) → C ABI `PinshuoHost.commit` (`include/pinshuo_fcitx5.h:56`) → `src/shell.cpp:65` `commitString`. Pinyin and voice both use it (`host.rs:382`, `fcitx5/core/src/voice.rs:115`; the note said 370 and 113).
- **IBus:** `ibus/src/engine_base.rs:107` → `ibus_engine_commit_text`. Two host impls call it (`host.rs:117`, `:176`).
- **TSF:** `tsf/dll/src/service.rs:375` `commit_text`. It calls `SetText` on the composition range, or `InsertTextAtSelection`. The text comes over IPC (`tsf/proxy/src/conn.rs:142`) from the proxy's own `PinyinController` (`tsf/proxy/src/controller.rs:268`, `:406`). The proxy does not use the core's controller. It has no retract, context or panel path.

**Ledger placement.** Put it in core and route the commit sites above through one helper. Checked 2026-12-19: there are four framework calls in core, not five. Panel input (`segment_input.rs:306`) calls the streaming host, which is `StreamHost::commit` (`pinyin.rs:245`), so it is not a separate site. Pinyin apply (`pinyin.rs:754`) and `commit_symbol` (`pinyin.rs:569`) were checked and match. The pinyin and voice controllers are separate objects, so the ledger must be shared per input context, not owned by one controller. Record the exact string passed to commit, voice suffix included.

## 2. Capabilities per frontend

| | Read text before cursor | Delete N before cursor | Knows the field is sensitive |
|---|---|---|---|
| **fcitx5** | Yes, only with `PINSHUO_CONTEXT=1`, which is off by default (`fcitx5/core/src/lib.rs:411`). Watches `SurroundingTextUpdated` (`src/pinyin.cpp:26`). Core keeps 256 characters before the cursor (`core/src/input_context.rs:11`). | **No.** The C++ API has `deleteSurroundingText` (`/usr/include/Fcitx5/Core/fcitx/inputcontext.h:195`). The shell and Rust core never call it, and the test stub is a no-op (`tests/harness.h:146`). | **Yes.** `pinyin.cpp:52-54` reads `Password` and `Sensitive` (`capabilityflags.h:27,56`). A type-only context is always sent (`pinyin.cpp:46`). |
| **IBus** | **No.** No `set_surrounding_text` handler. `SURROUNDING_TEXT` is not declared (`ibus/src/ffi.rs:122-124`, test client `harness/client.rs:79`). The header has `ibus_engine_get_surrounding_text` (`/usr/include/ibus-1.0/ibusengine.h:463`). | **No.** `ibus_engine_delete_surrounding_text` exists (`ibusengine.h:443`) but is not bound in `ffi.rs`. | **No.** The `set_content_type` slot (`ffi.rs:93`) has no handler. |
| **TSF** | **No text read.** Uses `GetSelection` and `GetTextExt` only for position (`service.rs:501-511`). No `ITfRange::GetText`. | **No.** The edit-session route exists (`service.rs:357`, `:383`). Reading and deleting through `ITfRange` is general knowledge, not verified. | **No.** No `ITfInputScope` or `GUID_PROP_INPUTSCOPE` anywhere in `tsf/`. |

**General knowledge, not verified:** Wayland text-input v3 clients only report surrounding text if they implement it. Most terminals report none, so they are a known problem for deletion. Browsers and Electron apps give partial or inconsistent text. Games use custom input and usually report nothing. On Windows, TSF text stores vary by application, and Chromium-based apps are a known problem.

## 3. Ledger design

- **Entry:** `{text, code_points, kind (pinyin | symbol | panel | voice), time, field_kind, input-context id}`. Keep it in memory only, never on disk, and never in logs (same rule as M8 in `pinyin-input-requirements.md`).
- **Size:** 32 entries and at most 256 code points total. That matches the before-cursor window already used by fcitx5. BambooIME uses 50 entries (research note, point 1). This is an independent design, not copied code.
- **Clear on:** focus out, reset, caret move (`pinyin.cpp:21` already watches cursor-rect changes; IBus has `set_cursor_location` at `engine_base.rs:76`), and session close.
  **Risk (new, 2026-12-19):** `pinyin.cpp:21-23` forwards every `InputContextCursorRectChanged` to `pinshuo_pinyin_caret_moved`, with no filter. Inserting our own commit can move the caret, so a literal caret-move clear could empty the ledger right after each commit. This is not verified at runtime; phase 2 needs a rule for it.
- **Mismatch detection.**
  - *With read:* after each commit, compare the tail of the before-cursor text with the ledger's last entry, using the `SurroundingTextUpdated` push (`pinyin.rs:438`). On mismatch, clear the ledger and refuse to delete.
  - *Without read:* a read-free guard. Refuse if any key was passed to the app, focus changed, or the caret moved since the commit. The core already tracks pass-through keys (`pinyin.rs:587`, `:608-614`). This cannot see app-side autocorrect, so it is best effort.
  - *Neither:* insert-only behaviour. No deletion.
- **Sensitive fields:** never record when `field_kind == Sensitive` (`pinyin.rs:505`). Default-deny: record only when the adapter reports a known non-sensitive kind. IBus and TSF never do, so the ledger stays off there until audited (0037 audit table). **Corrected 2026-12-19:** voice does have a field-kind check now (`VoiceHost::field_kind`, `voice.rs:505`), which refuses to start in a sensitive field. The check still does not run at commit time, so a field that becomes sensitive after the press can still receive the final text.
- **Pinyin's field kind comes from the input context, and fcitx5 sends none by default (new, 2026-12-19).** `input_context::kind_only` returns a context only for `Sensitive` (`input_context.rs:54`), and a full context only when `PINSHUO_CONTEXT=1` (`pinyin.rs` `set_context`). With collection off, an ordinary fcitx5 field reaches the core with no kind, so pinyin commits would record nothing by default. Voice is unaffected because its kind comes from `VoiceHost::field_kind`.
- **0037 lexicon rollback (item 15):** the Gateway accepts a retract only for the most recent write, within 5 s, with no composition open (`client.proto:434-438`). A ledger undo should call `pinyin_retract_last_commit` first, as `pinyin.rs:607-609` does. After 5 s the lexicon count stays. That is acceptable and should be documented.
- **0030 re-selection:** the Gateway keeps the last choice without a time limit, and reopen works after focus loss (`client.proto:671`). The ledger clears on focus loss. So replacement after a field switch must be refused, and only insert is offered. This is a product decision to confirm.

## 4. Undo behaviours and what they need

| Behaviour | Delete | Read | Neither | Notes |
|---|---|---|---|---|
| Undo last commit and reopen candidates; old text stays | | | ✔ | Voice has reopen (`SpeechReopenChoice`). Pinyin needs a new RPC, since the Gateway keeps `last_choice` only for voice. |
| Replace on re-selection (0030 item 5) | ✔ | ✔ or read-free guard | | fcitx5 only |
| Undo a whole voice utterance and re-choose another lane | ✔ to remove | ✔ or guard | | Re-choosing among lanes already works without delete, as insert-only. |
| Re-listen with another engine | ✔ | ✔ | | Needs retained audio (0056, default off) and a new RPC. |
| Delete last sentence as a spoken command | ✔ | optional | Detection needs neither: intercept `FinalResult` before commit (`voice.rs:836`) | Sentence boundaries come from ledger voice entries. The command text must not be logged. |
| Backspace after commit (0037 today) | | | ✔ | Passes backspace to the app. Only the lexicon count is undone. |

## 5. Protocol, UI and settings

- **Client protocol:** the ledger and insert-only undo need no new messages. Pinyin reopen needs a new RPC modelled on `SpeechReopenChoice` (`client.proto:75`), plus Gateway memory of the last pinyin commit. Re-listen needs another RPC.
- **Toolbar button:** `Toolbar` is one-way, frontend to helper (`ui.proto:206`). A button needs a new `HelperMessage` variant (`ui.proto:241-250`) and a feature flag (`ui.proto:273`). The "尾" button avoids this by writing a file that the frontend reads (`pinshuo-config/src/suffix_override.rs`), at the cost of polling.
- **Hotkey:** frontend-only, like the double-tap in `voice.rs:43-49`.
- **Settings:** add an entry to `SETTINGS` in `crates/pinshuo-config/src/settings.rs` (see `toolbar` at `:180-189`). Mirror the choices in `frontends/ui/src/settings.rs` and `settings_panel.rs`, which the consistency test checks. Then regenerate `skills/pinshuo/references/settings.md`.
- **Default:** off for anything that deletes text. 0030 has no off switch for double-tap, and that should not be repeated for deletion.

## 6. Test strategy

**Runs in a container or on Linux without a desktop:**
- `cargo test -p pinshuo-frontend-core`: best place for ledger unit tests, using the mock host trait. Existing guards are `retract_commit.rs` (M15), `voice_choice.rs` (0030), `segmented_keys.rs`, `pinyin_events.rs` and `input_context.rs`.
- fcitx5: `frontends/fcitx5/tests/run-in-container.sh pinyin|voice|shell|rust`. The stub at `harness.h:146` can record delete calls, and `pinyin-harness.cpp:114-117` supplies fake surrounding text.
- IBus: `frontends/ibus/tests/run-in-container.sh unit|scenarios`. The harness has no surrounding text, so fake support is needed first.
- TSF: `cargo test --workspace` in `frontends/tsf/` (`proxy/tests/behavior.rs`). There is no existing undo test there, because the proxy has no undo path.

**Needs a real desktop or Windows:** KDE Wayland with fcitx5 and real apps (Kate, Konsole, Firefox, an Electron app, a terminal), and Windows with TSF (`scripts/desktop-test.ps1`). `frontends/ui/tests/real-desktop.sh` runs only with consent.

**CI:** per `AGENTS.md`, `rust.yml` does not run IBus, the fcitx5 shell, the UI, or Windows.

**Existing regression guards to re-run:** `retract_commit`, `voice_choice`, `segmented_keys`, `pinyin_events`.

## 7. Phased plan

1. **Core ledger, no user-visible change.** One commit helper, shared per context, with core unit tests. **Go:** all existing core tests pass unchanged, and a new test shows no text in logs.
2. **fcitx5 read path, local only.** Add a shell call that reads the before-cursor text for the ledger check. It must not go through the Gateway channel that `PINSHUO_CONTEXT` uses. **Go:** zero false mismatches over a manual matrix of at least 3 real apps, with counts only in logs.
3. **fcitx5 replace on re-selection, default off.** Covers voice reopen and pinyin commits. **Go:** zero wrong deletions in 50 manual replace trials, and the 0030 double-tap still works.
4. Later: IBus (needs `SURROUNDING_TEXT`, get and delete bindings, and its own sensitive audit). TSF (needs `ITfRange` read and delete, and the proxy moved onto the core controller first). Re-listen and spoken commands (need the protocol).

**Phase 3 will not work in:** any IBus or Windows setup; terminals; games; apps that do not report surrounding text; apps that autocorrect after commit (undetected); any case after a focus change (by design); and fcitx5 without a local read path.

## Open questions and risks

1. Voice refuses to start in a sensitive field (checked 2026-12-19), but the final text is not checked at commit time, as noted in section 3.
2. The TSF proxy duplicates the pinyin controller, so every change must be made twice, or the proxy must move to the core controller first.
3. The 0030 reopen survives focus loss, but the ledger cannot. This needs a product decision.
4. The read-free guard cannot see app-side autocorrect.
5. Code points do not match app delete units. TSF uses UTF-16, and emoji and combining marks differ.
6. `PINSHUO_CONTEXT` is off by default and sends text to the Gateway. The ledger needs a separate local-only read, which does not exist yet.
7. A lexicon undo after 5 s leaves the count in place, which should be documented.
8. Everything in sections 2 and 6 about runtime behaviour is unverified. No test was run.

## Corrections (phase 1 check, 2026-12-19)

The implementation work for ADR 0062 phase 1 read the code this note cites. Changes made in this note: the voice line number (871-872), the fcitx5 `commit_text` and voice line numbers, "four framework calls, not five", the voice field-kind correction, and two new risks (pinyin's field kind on fcitx5 by default, and the caret-move clear firing after our own commit). Still unverified at runtime: everything in sections 2 and 6 about real applications.
