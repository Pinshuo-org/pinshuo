# Research: clipboard features, which ones fit Pinshuo and what to expect

Research date: 2026-12-20. Status: research note, not a decision. **Item F (clipboard image handling) of section 4 is superseded by `docs/decisions/0067-image-candidates.md`**, which takes the picture case into scope. Nothing here is implemented. If the owner wants to go ahead, the decision goes in a new `docs/decisions/NNNN-clipboard.md`.

**Method and limits.** Read-only. I read `repos/pinshuo` docs and code, the public headers installed under `/usr/include` (Fcitx5 and IBus), and the checked-out qingjian source under `backends/qingjian-src` as a reference for what a shipped Chinese IME does with a clipboard. Nothing was built, run or measured. No user data (history, clipboard content, collector events, lexicon) was read. Statements marked **[not verified]** are general knowledge or inferred from names, not checked against the code or an API.

## 1. Where Pinshuo stands

- `mainstream-ime-gap.md` lists "Clipboard history" as **Not found** and puts the clipboard at P2 (high cost or a policy question).
- Searching `repos/pinshuo` for "clipboard" finds no code, protocol field or decision. The only hits are research notes (`bambooime.md`, `mainstream-ime-gap.md`) and the qingjian source, which is not part of our build.
- The pieces a clipboard feature would plug into already exist:
  - the hotword and lexicon paths (ADR 0008, 0036, 0037, 0044);
  - the commit ledger (ADR 0062), whose BambooIME source records clipboard commits too;
  - the utterance lifecycle and hooks (ADR 0064), which says how a text-changing step and a watching step are told apart;
  - the field kind, `InputFieldKind` in `protocol/client/client.proto` (lines 411-416, 554), with the rule that a sensitive field is not recorded and voice is refused there.

## 2. What other IMEs do (the candidate list)

| Feature | Seen in | Notes |
|---|---|---|
| Clipboard history panel (list, search, pin, paste) | Sogou/QQ Pinyin toolbox (`qqpinyin/NOTES.md` lists "剪贴板" as a tool; its installer asks to "开启剪贴板收集", default on), qingjian | The most common form. Needs a store and a window. |
| Use the current clipboard as a candidate or a parameter | qingjian: in `v` mode, `cb` is replaced by the clipboard text (off by default, in the shortcuts page) | Small, no history. |
| Split clipboard text into words and pick pieces | qingjian Android (`PiecesPanel`) | Mostly a phone feature. |
| Clipboard commits recorded in the undo ledger | BambooIME (`bambooime.md`, point 1) | Idea only, the licence is GPL-3.0. |
| Device-to-device clipboard sync | qingjian (LAN, paired, encrypted, off by default) | A policy question, see `lexicon-sync.md`. |
| Do-not-record rules | qingjian: skips KeePass, KeePassXC, 1Password, Bitwarden by default; on macOS it honours the "concealed / transient" pasteboard types | This is the part worth copying as an idea. |

Licence note: qingjian is GPL-3.0-or-later and this repository is Apache-2.0 (ADR 0031). Read it for ideas only; do not copy code.

## 3. What each frontend can actually reach

| | Read current clipboard | History | Notes |
|---|---|---|---|
| **fcitx5** | Yes. The `Clipboard` addon exposes `clipboard(ic)` and `primary(ic)` (`/usr/include/Fcitx5/Module/fcitx-module/clipboard/clipboard_public.h`), and `setClipboardV2(name, str, password)` for writing with a password flag. | The public header exposes **no** history getter. The addon keeps its own history for its own panel; we could read only the current value. | Depends on the user having the Clipboard addon enabled **[not verified at runtime]**. Calling an addon from the shell is C++ work in `frontends/fcitx5/src`, which does not use it today. |
| **IBus** | I found no clipboard API in `/usr/include/ibus-1.0` (`grep -il clipboard` returned nothing). | No | An IBus engine would have to open the clipboard itself (X11 selection, or a Wayland data-control protocol) **[not verified]**. |
| **TSF (Windows)** | Win32 clipboard APIs exist (`GetClipboardData`, `AddClipboardFormatListener`), but nothing in `frontends/tsf` uses them **[not verified]**. | No | TSF is not our own clipboard owner; Windows also has the system `Win+V` history. |
| **Wayland in general** | **[not verified]** Background clients usually cannot read the clipboard unless they are focused or the compositor offers a data-control protocol. | | Same class of problem as the candidate card on Wayland (`mainstream-ime-gap.md`, "Partial"). |

So the same feature costs three different amounts of work, and only fcitx5 has a ready API for the *current* value. That favours a design that asks the frontend for a value only when the person asks, rather than one that watches the clipboard in the background.

## 4. Candidate features for Pinshuo, graded

Grading uses four questions: does it help voice or pinyin accuracy (the product's reason to exist), does it need storage, does it widen the privacy surface, and does every frontend have a way to do it.

| # | Feature | Fit | Storage | Privacy | Frontend reach | Verdict |
|---|---|---|---|---|---|---|
| A | **Clipboard text as a hotword / lexicon hint.** On request (a command or a hotkey), offer the current clipboard text to `voice-hotword add` or the lexicon, with a confirm step. | High. It closes the loop "I copied this term, now I speak it". | None new (writes to the lexicon that exists) | Medium: content is read on request only; no background reading | fcitx5 yes; IBus and TSF need their own code | **Worth it, first.** |
| B | **Paste the current clipboard as a candidate** (last item only, or the last few kept in memory). | Medium. Saves a keystroke, helps mixed typing. | Memory only | Medium: reading the clipboard in a password field must be blocked | Same as A | **Worth it, after A**, and only with the sensitive-field gate working. |
| C | **Record clipboard commits in the commit ledger** (ADR 0062). | Medium. Keeps "undo the last input" honest when the last thing inserted came from the clipboard. | Memory only, same 32 entries / 256 code points | Low: same rule as other commits | Follows the ledger | **Cheap, but only if** a clipboard commit goes through the IME. A paste the application does itself never reaches the IME. |
| D | **Full history panel** (list, search, pin, images). | Low for voice or pinyin accuracy. | New persistent store | **High**: it keeps what the person copied, including secrets | Needs a window on every frontend | **Not recommended.** It competes with Klipper / `Win+V` and the Fcitx5 Clipboard addon. |
| E | **Device sync of the clipboard** | Low | Needs pairing and transport | High | | **No.** Same policy question as lexicon sync, with more sensitive content. |
| F | **Clipboard image or file handling** | Low | | High | | **No.** Pinshuo handles text. |

## 5. Rules that must hold for any version

These come from existing decisions, not new policy.

1. **Off by default.** The switch is declared as an engine or frontend feature the way ADR 0023 describes, not as a new protocol field.
2. **Read on request, never watch.** The IME does not poll or listen for clipboard changes by default. A listener is a separate, later opt-in, and then a tap hook under ADR 0064 (drops when busy, never slows input).
3. **Sensitive fields.** `InputFieldKind` sensitive means no clipboard read for the field, no record, no candidate. IBus and TSF cannot report the kind yet (ADR 0037 audit), so on those two frontends the feature stays off until they can, exactly as the ledger does.
4. **Password-manager copies.** Honour the "concealed / transient" hints where the platform offers them, and a short excluded-app list (KeePass, KeePassXC, 1Password, Bitwarden are the same defaults qingjian uses). The Fcitx5 write API has a `password` flag for this **[read from the header, behaviour not tested]**.
5. **Never in logs, the records center, collector events or `applied.json`.** Same rule as all text (ADR 0064, tap hooks).
6. **Bounded and short-lived.** Memory only, a small cap on entries and length, expiry on focus loss. Qingjian caps text at 1,000,000 characters; Pinshuo should not copy that number, since a hotword or a candidate is a few characters.
7. **A confirm step before anything is learned.** A is a suggestion, never an automatic import. Compare the existing candidate script (`scripts/lexicon-candidates.py`), which writes to a review file by default and imports only with `--apply`.

## 6. What we expect (the honest forecast)

- **Value.** Moderate, not large. The best case is A: it makes the hotword and lexicon features easier to feed, and those features are where Pinshuo already differs from other IMEs. B and C are conveniences.
- **Cost, by frontend** (all estimates, none measured):
  - fcitx5: small for A and B, because the addon already hands us the current text. Most of the work is the C++ shell call, the Rust core wiring and tests.
  - IBus: medium. We would write our own clipboard read (X11 and Wayland differ), and the sensitive-field gap blocks it until the IBus audit is done.
  - TSF: medium and cannot be compiled on the Linux development machine (`windows` crate missing, see ADR 0037 and 0062 notes), so changes there ship without compile verification, as before.
- **Risk.** The main risk is privacy, not code. A clipboard often holds passwords, tokens and one-time codes, and a bug that logs, stores or learns it is worse than the missing feature. The second risk is expectation: users who ask for "clipboard" usually mean the history panel (D), which we recommend against.
- **Order.** Do not start before the ledger's phase 2 gate in real applications is settled, since C depends on it and both depend on the same sensitive-field handling. A on fcitx5 can be a small first slice.
- **Not expected:** a clipboard that works equally on all frontends at once, or one that replaces the system clipboard manager.

## 7. Not checked

- Runtime behaviour of the Fcitx5 Clipboard addon (whether it is enabled by default on a fresh install, what it does in password fields).
- Wayland clipboard access for an IBus engine, and which compositors offer a data-control protocol.
- Windows clipboard listener behaviour inside a TSF text service.
- Current clipboard features of Sogou, WeType, iFlytek and Baidu IME (the gap table's own "Not checked" still applies).
- Whether the qingjian backend, when running under Pinshuo, already reads the clipboard for its `cb` parameter, and whether that path would reach a Pinshuo user. Pinshuo's frontend does not pass any such value.

## 8. Next steps if the owner wants it

1. Decide whether A and B are in scope, and that D to F are out. That is the main decision.
2. Write `docs/decisions/NNNN-clipboard.md` with the rules in section 5.
3. Prototype A on fcitx5 only: ask the Clipboard addon on a hotkey, show the text in the existing candidate or notice surface, and require a confirm before adding it as a hotword.
4. Before IBus or TSF, finish the field-kind reporting audit there.
