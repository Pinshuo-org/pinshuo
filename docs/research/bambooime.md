# Research: what Pinshuo can learn from BambooIME

Research date: 2026-12-13. Status: research note, not a decision. Nothing here has been decided yet. Before doing any of it, write a decision record (`docs/decisions/`), numbered after the highest existing one.

## Source and scope

- Repository: <https://github.com/renwei0416-maker/BambooIME> (mainly Kotlin, about 27 stars, still receiving pushes on the research date).
- What it is: a Rime input method for Android. It is a derivative of the Trime input method, with LyraIME as the host branch and librime as the engine, and it bundles Wanxiang pinyin as its scheme. On top of Rime it adds fallback, AI calls, sending voice to AI, automatic punctuation, long-sentence reordering, custom phrases, clipboard enhancements, external keyboard support, and scheme tools.
- What was read: `README.md`, `AGENTS.md`, `LICENSE`, the full file tree, and four source files: `RevertLedger.kt`, `VoiceAi.kt`, `NnlmContext.kt` and `SchemeSyncPlanner.kt`.
- Not done: the code was not read in full, the project was not built or run, and its features were not checked against the README. The "how it works" points below are based on the README and the source files above.

## License: learn the ideas only, do not copy code

- BambooIME is released under GPL-3.0-or-later (the start of `LICENSE` and the "Upstream and license" section of the README both say so; GitHub's metadata shows "Other", so the file is authoritative).
- This repository is Apache-2.0. Copying BambooIME code, themes, word packs or resources into it would create a license conflict.
- So: borrow only the design ideas and rewrite them ourselves. Do not copy code, prompts, theme files or data. Before reusing any implementation, do a compliance assessment (`docs/compliance/`).

## Points to borrow (by priority)

### 1. Commit ledger and continuous revert

- **How BambooIME does it**: `RevertLedger` records only what text was committed and its code-point count, up to 50 entries, with no positions. A revert deducts from the newest entry backwards, and the amount deducted is the number of code points the editor actually deleted. Password fields are not recorded. Voice commits and clipboard commits are also recorded; an entry is written only when the commit actually succeeds, otherwise the ledger would hold text that is not on screen. It is triggered by the code `qq/` or a swipe-right on backspace.
- **Known limitation (acknowledged by the project)**: if the user edits the text elsewhere by hand, the ledger no longer matches the screen.
- **What it means for us**: decision 0030, item 5, states that the frontend only has `commit` and cannot "delete N characters before the cursor", so re-selection can only insert, not replace. The alternative "replace when the application supports it and the cursor has not moved" was deferred. A ledger plus a surrounding-text deletion interface is a feasible path to that alternative.
- **To find out first**: whether IBus, fcitx5 and Windows TSF can each read surrounding text and delete N characters before the cursor, and which applications do not support it.

### 2. A single exit for voice results

- **How BambooIME does it**: `VoiceAi.handleFinal` is the only exit for final voice text. Both voice paths (the built-in sherpa and an external service) hand the final text to it, and callers no longer commit anything themselves. The order is: first decide whether to process the text, then decide whether to commit it (the reverse would swallow the original text when the mode is not entered). If it is not sent, the original text is committed as-is and recorded in the ledger. If it is sent, the settings decide whether the original text is also committed; if not, the composition text from recognition is cleared.
- **What it means for us**: we have multi-engine voice (decisions 0007, 0028, 0030, 0032) and vocabulary correction (0008). We should check whether there is only one exit for final voice text between the frontend and the Gateway. With one exit, vocabulary correction, the revert ledger and any later post-processing have one common attachment point.

### 3. Voice post-processing chain (correction, polishing, punctuation)

- **How BambooIME does it**: voice results can be passed to AI. There are send-timing options (send only when AI mode is entered, always send, never send), a prompt added on top saying "this is speech recognition output, first fix obvious recognition errors", no sending when the text is too short, truncation when it is too long, timeouts, and on failure the original text is committed. There is also a local punctuation model: it triggers at the end of a sentence and processes only the span between the previous full stop and the cursor, about 10–40 ms; English paragraphs are skipped, and it is skipped automatically when the target application does not allow rewriting. The model is about 72 MB and shared with voice input.
- **What it means for us**: this maps to the reserved `protocol/ingest/` and the Reducer (not built in this phase). We could first add an optional, asynchronous, switchable post-processing step in the Gateway, registered as a feature under the convention in `protocol/engine/features.md`, without adding `GetCapabilitiesResponse` fields. Note that AI processing sends text off the device, so it must keep our constraint that recognized text does not appear in logs or records, and it must be off by default.

### 4. Candidate reordering (long-sentence reordering)

- **How BambooIME does it**: a neural language model re-sorts the candidates the input scheme has already produced; it does not generate candidates. Latency rises by about 20 ms, depending on the number and length of candidates; memory and CPU use go up. The model must be downloaded or imported by the user. It also passes up to 64 characters of real preceding text before the cursor to the engine layer.
- **Caution**: its README asks the user to extract `nlrgpt2_nnlm.bin` from a WeChat input method that they have installed, then import it. That source carries a licensing risk, and we must not follow this in our process or docs.
- **What it means for us**: this is exactly tier 3 (local language model) that decision 0022 defers. The trigger condition is unchanged: after tier 1 ships, mis-ordering beyond "this candidate has appeared in the context before" is still common. BambooIME shows the cost and the effect limits of this kind of approach, which can serve as a reference for evaluation.

### 5. Custom phrases

- **How BambooIME does it**: a phrase = content + code + weight; import and export use TAB-separated text (`content<TAB>code<TAB>weight`). When the full code is typed, the phrase ranks first, even with no other candidates. When only the first two letters are typed and there are no candidates, phrases starting with them are listed, up to 9, with full matches first. Turning off the switch returns input exactly to how it was.
- **What it means for us**: decision 0008's vocabulary covers voice only. On the pinyin side we could consider a "phrase backend" that connects to the Gateway through the engine protocol, without changing the frontend.

### 6. Scheme data operations: incremental sync, backup, detect and repair

- **How BambooIME does it**: `SchemeSyncPlanner` compares the remote snapshot with the local snapshot by sha and size, and sorts files into four classes: added, modified, unchanged, and no longer on the remote. Incremental mode writes only the changed files; overwrite mode backs up first and then rewrites everything. Files "no longer on the remote" are not deleted by default. Before an overwrite, the whole directory is backed up as `.backup-<timestamp>`, and a backup is made again before any restore. Sync history keeps up to 30 entries. The two snapshots must use the same sha algorithm to be compared. There is also "scheme detect and repair": if `default.yaml` is missing it is generated from `*.schema.yaml`; missing and invalid entries in `schema_list` are repaired; BOM and missing dictionaries are checked; and a per-file preview is shown before writing.
- **What it means for us**: this maps to the data-fetch flow in `backends/wanxiang/scripts/prepare-rime-data.sh`, and to the one-click script in `pinshuo-mini`. We could add validation, backup and rollback; the Wanxiang data checksum is already pinned in the Containerfile, so what is missing is "incremental update of data already on disk".

### 7. External keyboard layout and input context

- With an external keyboard, the input method gives up screen space, the candidate bar follows the cursor, each candidate carries a number from 1 to 9, and the status bar is draggable with its position remembered. This maps to our candidate card and floating toolbar.
- Input context: it passes the text before the cursor to the engine layer for reordering, which is the same kind of thing as decision 0022. Our privacy constraints are stricter (secure input fields are dropped entirely, and it is off by default); we should keep that.

## Not recommended for borrowing

- Screenshots, photo text recognition, handwriting pad, Wenqu poetry lookup, foreign-language learning, typing practice: these are Android-specific or feature sprawl, and they drift from the positioning of "pinyin and voice share one session, with replaceable backends".
- Extracting and importing the WeChat input method NNLM model: licensing risk.
- Doubao's "no-key experimental mode": depends on an undisclosed way of use, so neither compliance nor stability is reliable.

## Suggested order of follow-up

1. Feasibility assessment of the revert ledger: first check each frontend's surrounding-text read, write and delete abilities, then write a decision record. It depends on no model, and it closes the gap left by decision 0030.
2. Map out the exit for final voice text, then attach punctuation completion and AI polishing as optional features, registering them in `features.md` first.
3. Incremental sync and backup of scheme data: add sha comparison, backup and restore to `prepare-rime-data.sh`.
4. Custom phrases and long-sentence reordering: the benefit depends on real-device data, consistent with the trigger conditions of decision 0022. Collect data on whether mis-ordering remains common before deciding.

## Open questions

- Whether each frontend (IBus, fcitx5, TSF) can reliably delete text before the cursor, and whether this is consistent under Wayland.
- Where in the Gateway voice post-processing should sit so that it does not slow candidate return, and does not break the constraint that logs contain no recognized text.
- Where the data for the "phrase backend" should live, and how its import and export format can be shared with the vocabulary (0008).
