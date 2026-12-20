# Research: acting on selected text (what each frontend can read and replace)

Research date: 2026-12-20. Status: research note, not a decision. Nothing here is implemented. The decision record that takes it forward is ADR 0065 (Proposed).

**Method and limits.** Read-only. I read the frontends in `frontends/` and the installed headers under `/usr/include` (`Fcitx5/Core/fcitx/surroundingtext.h`, `inputcontext.h`, `ibus-1.0/ibusengine.h`, `ibustypes.h`). **No code was run, no real application was tried, and no Windows machine was used.** Everything about what an application does at runtime is "not verified". File and line references point at the code as of this date and are pointers to re-check, not proof. No user data was read.

## 1. The question

The product can already act on what the person types (pinyin) or says (voice). The new case: the person selects words that are already in an application and asks for one of the existing kinds of processing (language model, rules, speech). What must a frontend be able to do for that?

| Need | What it means for a frontend |
| --- | --- |
| **Read the selection** | The exact selected text, at the moment the person asks. |
| **Know it is safe to read** | The field is not a password or other sensitive field. |
| **Hand a result back** | Either put text into the application, or show it and let the person take it. |
| **Check nothing moved** | Between reading and handing back, the selection must still be the same text. |

## 2. What each frontend has today

| | Read the selection | Replace or delete | Sensitive-field check | Verdict |
| --- | --- | --- | --- | --- |
| **fcitx5** | The API exists and is unused. `SurroundingText::selectedText()`, `anchor()` and `cursor()` (`surroundingtext.h:36-42`; offsets are in characters). Needs the application to set `CapabilityFlag::SurroundingText`. The shell already reads before-cursor text from the same object (`src/shell.cpp`, `textBeforeCursor`, and refuses when the flag is missing or the text is not valid). | `InputContext::deleteSurroundingText(offset, size)` exists (`inputcontext.h:195`); nothing calls it (ADR 0062). `commitString` is the only write used today. | Yes (`fieldKind`, `src/pinyin.cpp`). | **Feasible now.** A new read function next to `textBeforeCursor`, same limits. |
| **IBus** | The call exists but is not bound. `ibus_engine_get_surrounding_text` (`ibusengine.h:463`) and the `set_surrounding_text(text, cursor_pos, anchor_pos)` vtable slot (`frontends/ibus/src/ffi.rs:90`, declared but no handler is installed). The client must declare `IBUS_CAP_SURROUNDING_TEXT` (`ibustypes.h:124`, `1 << 5`); the engine side of that capability is not declared in `ffi.rs`. A selection exists when `cursor_pos != anchor_pos`. | `ibus_engine_delete_surrounding_text(offset, nchars)` exists (`ibusengine.h:443`), not bound. | **No.** The `set_content_type` slot has no handler (`ffi.rs:93`). | **Needs bindings and a sensitive-field audit first.** Until then, refuse. |
| **TSF (Windows)** | Not implemented. The DLL calls `ITfContext::GetSelection` only to place the window (`tsf/dll/src/service.rs:498-512`, `GetTextExt`). Reading the text would be `ITfRange::GetText` inside an edit session (the edit-session route exists, `service.rs:88-120`, `:364`). | `ITfRange::SetText` inside a read-write edit session. Not used on a selection today. | **No.** No `ITfInputScope` anywhere in `tsf/`. | **Needs new work in a thin DLL plus a new IPC message, and the sensitive-field audit.** The proxy has its own controller, so changes are made twice (ADR 0062 consequences). |

General knowledge, not verified here: on Wayland, text-input-v3 reports surrounding text with cursor and anchor only when the application implements it. Most terminals, many games, and some Electron or browser fields report nothing or a partial window. In those the selection cannot be read this way, and that is the same limit as ADR 0062.

## 3. Two findings that shape the decision

**3.1 Committing while text is selected is not "insert".** Standard text-input behaviour is that committed text replaces the active selection. The frontends have no API to collapse a selection first (that would mean sending keys to the application, which the product does not do). So "append the answer after the selection" is not something a frontend can do. What it can do is commit once and let the application replace the selection, or deliver the result some other way. How each application treats a commit over a selection is **not verified**; it must be measured on real applications.

**3.2 The selection text is more sensitive than anything the product handles today.** Voice and pinyin text is what the person is typing now. A selection is text that was already there: a password manager's visible text, a private message, a document. Three existing rules carry over unchanged and one is new:

- Sensitive fields are refused (ADR 0037 addendum). IBus and TSF cannot say, so they refuse until audited (the ADR 0062 default-deny).
- Text never goes into logs (ADR 0060 item 3, 0064).
- Anything that leaves the process (a cloud model) stays off until the person turns it on for that action (ADR 0064, owner item 4).
- **New:** the owner chose selecting as the trigger (2026-12-20), so with the switch on the frontend reads the selection on every change. That is acceptable only if it stays in memory, shows no text, sends nothing until a click, and is off while the switch is off. The existing `PINSHUO_CONTEXT` channel also reads surrounding text on every change; a selection must never travel on it.

## 4. Fallbacks and why they are not proposed

| Fallback | Why not (for now) |
| --- | --- |
| Send Ctrl+C to the application and read the clipboard | Sends keys the person did not press, overwrites the clipboard, fails in terminals (Ctrl+C is interrupt), and sees selections in sensitive fields the frontend never checked. |
| Read the Wayland primary selection | Compositor policy usually ties it to focus and a recent user action, differs per compositor, and the frontends do not speak the protocol. Not checked. |
| Accessibility APIs (AT-SPI, UI Automation) | A different, much larger permission surface; the product has no accessibility code. |

None of these is ruled out forever. Each would be its own decision, off by default.

## 5. What has to be measured (nothing below is done)

A manual matrix, per frontend, at least three real applications each (one native toolkit, one browser or Electron, one that reports no surrounding text):

1. Does the application set the surrounding-text capability, and does `selectedText()` (or `cursor != anchor`) match what is highlighted? **Does the surrounding-text update arrive when the selection changes, and how many updates come during one mouse drag?** (Selecting is the trigger, so this decides whether the trigger works at all.)
2. Is the text complete for a long selection, a multi-line selection, one with emoji or combining marks (the unit of offsets differs: characters in fcitx5, UTF-16 in TSF)?
3. What does `commitString` do over a selection: replace it, insert before it, or insert after it?
4. After the selection changes between read and commit (the person clicks elsewhere), is the change visible through the surrounding-text update? **Does a click on our floating button group keep the selection and the focus in the application?** The group takes no keyboard focus (like the toolbar), but this is not verified.
4a. Can the caret rectangle be used to place the group next to the selection? The API gives the caret rectangle, not the rectangle of the selected words.
5. Which of them report a sensitive field correctly (fcitx5 only for now)?

The fcitx5 harness can stub the surrounding text, so questions 1 and 4 can be tested without a desktop. Questions 2, 3 and 5 need real applications. The IBus harness has no surrounding text and needs a fake first; TSF needs Windows (`scripts/desktop-test.ps1`).

## 6. Pointers

- ADR 0062 (commit ledger, the same read and delete limits, default-deny on sensitivity)
- ADR 0064 (hooks, intents `Replace`, `Append`, `Annotate`; "a tap that wants to change what the person sees starts its own input")
- ADR 0060 item 5 (models behind a container contract, fail open, never audio)
- `crates/pinshuo-chain/src/llm.rs` (the general prompt flow, `LlmHook`, `Flow`, `Completer`; uncommitted at the time of writing)
