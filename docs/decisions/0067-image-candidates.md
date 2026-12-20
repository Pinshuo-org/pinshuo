# 0067 Image candidates: pictures from the person's own gallery appear as candidates, and choosing one pastes the picture into the field

Status: Proposed (2026-12-20). Nothing is implemented. It replaces item F ("Clipboard image or file handling: No. Pinshuo handles text") of `docs/research/clipboard.md` section 4, which was a research verdict, not a decision. The rules of that note's section 5 (off by default, read on request, sensitive fields, no text in logs) stay and apply here.

## Context

The owner wants to send pictures from the input method. After pinyin input, a picture can be a candidate: either by a fixed prefix and a number (`#` then `3`), or because the typed words match a keyword of the picture. Choosing it puts the picture into the application's input field. Any field that accepts a paste event can then take the upload. The work needs a gallery to manage and a settings page.

What exists (read 2026-12-20):

- The client contract is text only: `PinyinResult.commit_text`, `CandidatePage.texts` (`protocol/client/client.proto`). "The frontend needs only one commit exit" is a stated rule of that file. The fcitx5, IBus and TSF shells commit with `commitString` and its equivalents.
- Candidate sources other than the backends already exist inside the Gateway: the personal lexicon (ADR 0037, `gateway/src/lexicon.rs`). The per-application profile (ADR 0022, `app_id`) exists. The settings page reads and writes files directly (ADR 0043), and the command line writes the same files (ADR 0038).
- The commit ledger and the Backspace retraction (ADR 0062, ADR 0037) assume that what was committed is text the frontend inserted.

### What was measured

Two measurements, both on one machine (KDE Plasma 6.8.4 on Wayland, fcitx5 5.1.25, Chrome 159, Firefox 162, `wl-clipboard` 2.3.0), with synthetic images and no real application, no chat and no user data. Scripts are not in the repository (scratch directory of the session).

1. **Clipboard and paste.** The image was written to the clipboard by another process and Ctrl+V was injected from the kernel level (`ydotool`). Targets were my own windows: Chrome (Wayland and X11 modes), Firefox, and a Qt `QTextEdit`.
   - `image/png` alone: all four targets received the picture and could decode it (64x48).
   - `image/gif` alone: Qt received it; **Chrome and Firefox received nothing** (the paste event carried no data).
   - `text/uri-list` with a `file://` path to a GIF: Chrome and Firefox received the file, `image/gif`, 279 bytes (unchanged).
   - Clearing the clipboard 0, 50 and 300 ms after the key press did not stop the paste (Chrome Wayland, Qt). The application reads the clipboard when the key event arrives; the gap was not measured below the delay of the key injection.
   - `wl-copy` did not take the focus. A Qt process without a window or focus that called `QClipboard::setMimeData` **did not become the owner**; the old text stayed (plus a `application/x-kde-onlyReplaceEmpty` marker, so Klipper reacted). KWin offers `ext_data_control_manager_v1` (version 1) and not the older wlr protocol.
2. **fcitx5 `forwardKey`.** An addon that calls `InputContext::forwardKey(Ctrl+V)` on the focused context was loaded into a separate fcitx5, started by a nested virtual KWin (the same KWin 6.8.4, isolated home, private bus; the running desktop was not touched). The clipboard held the PNG.
   - Qt window: the picture was pasted.
   - Chrome and Firefox windows: the page got `keydown v` and `keyup v` with **`ctrlKey = false`**, and no paste event. Forwarding `Control_L` as its own key first (with 40 ms between the calls) gave `Control` down and up, then `v` without Ctrl: the modifier is not held while the next key arrives.
   - The virtual KWin has no physical keyboard. I did not check whether a session with a real keyboard behaves differently. **[not verified]**

So: writing the picture works with `wl-copy`; GIF needs a file entry; and the step "make the application paste" is the weak one on Wayland.

## Decision

1. **Scope.** The pictures come from a gallery the person keeps on this machine. No online picture store, no sync between devices, no reading of the clipboard (clipboard note, item E and F stay out). Static PNG, JPEG, WebP and animated GIF; others are refused at import.
2. **Off by default.** A setting `images` (default false) turns the whole feature on. With it off nothing is read, listed or offered.
3. **Two ways to a picture candidate**, both decided inside the Gateway, not in a backend:
   - **Prefix and number.** The configurable prefix (default `#`) starts a picture list; the number picks the picture (the list is ordered by recent use, then name). The composition is not sent to the pinyin backends while the prefix mode is active.
   - **Keyword.** When the typed text or the committed candidate matches a keyword of a picture, up to N picture candidates (default 2) are appended after the text candidates, never before them. They do not change the order of the text candidates.
   - Neither applies in a sensitive field (`INPUT_FIELD_KIND_SENSITIVE`) or when the application's profile says no.
4. **Protocol (client only; the engine contract does not change, so `pinshuo-ime-adapters` is not affected).** All new fields use new numbers; old numbers are not reused:
   - `CandidatePage` gets a field parallel to `texts` (same length rule as `sources`: a length mismatch means absent) that says, per candidate, whether it is text or a picture and carries the picture id. `texts` carries the picture's name, so a window that cannot draw pictures (the IBus and TSF native windows, the classic fcitx5 window) still shows a readable entry.
   - `PinyinResult` gets `commit_image` (a picture id and nothing else) next to `commit_text`. A result has one of the two. The frontend resolves the id to a file in the gallery directory on its own host.
   - `protocol/ui` gets a thumbnail path per candidate for the candidate card.
   - The freeze-list tests in `crates/pinshuo-proto/tests/` are updated in the same change.
5. **Delivery into the field is a separate step with three parts, and each part is chosen per application.**
   1. **Put the picture on the system clipboard.** PNG as `image/png`. A GIF as a `text/uri-list` file entry (plus `image/gif`); `image/gif` alone is not enough (measurement 1). On Wayland the writer is a process that can own the clipboard without focus: `wl-copy`, or our own client of `ext-data-control`. Not a plain Qt clipboard call.
   2. **Make the application paste.** `forwardKey(Ctrl+V)` is **not** accepted as the only way: it worked in Qt and failed in Chrome and Firefox (measurement 2). The candidates, in the order to try, are: (a) key injection through the desktop's remote-input permission (the `RemoteDesktop` portal; it asks the person, and can keep a token): **it pasted a PNG into a Qt window, Chrome (Wayland and X11 modes) and Firefox when tried, with Ctrl held on the `v` key in all of them**; (b) `forwardKey` where the per-application profile says it was verified (Qt only so far); (c) `/dev/uinput`, only where the person has granted it; (d) **fallback: leave the picture on the clipboard and show a notice "copied, press Ctrl+V"**. (d) must always work and is the first thing built.
   3. **Restore the previous clipboard.** After a delay (default 500 ms, a setting), and only if the clipboard still holds our picture. The previous content is kept in memory only, and only if it is text.
   - Klipper (and other clipboard managers) will see the picture. That is a privacy point to show on the settings page. Asking such managers to skip it (the password-manager hint) is an option, not tested. **[not verified]**
6. **Per-application rules.** The profile of ADR 0022 gains: picture on or off, the paste key (Ctrl+V, Ctrl+Shift+V for terminals, none), and which of 5.2 (a) to (d) to use. Unknown applications use (d). Terminals default to off.
7. **Gallery.** A directory `$XDG_DATA_HOME/pinshuo/images/` (the same rule as the vocabulary directory in ADR 0043; Windows needs the environment variable) with an index file: id, file name, title, keywords, tags, content hash, size, created. The Gateway re-reads it by modification time and mounts it read-only; the frontend reads the files on the host. On import: limit the size per picture (default 8 MiB) and the pixel count, reject files whose type does not match their content, drop metadata, make a thumbnail, de-duplicate by hash. First version: a local Gateway only.
   - Command line `pinshuo image add|list|edit|rm` over `pinshuo-config`, the same library the panel uses, so both write identical files (ADR 0038, 0043).
   - Settings page "Images" (ADR 0043 pattern): the switch, the prefix, keyword matching on or off, how many picture candidates and where, the paste method and the restore delay, the per-application list, and the gallery (thumbnail grid, filter, rename, keywords, delete, sort by use). No file dialog in the first version (no new QML module, ADR 0043); import is by the command line or a pasted path.
8. **Privacy.** A picture title, keyword, file name or content never goes into a log, a decision event, the records center or `applied.json`. The picture-use counter lives in the gallery index. No network access in this feature.
9. **Undo.** A picture commit is not recorded in the commit ledger and does not arm the Backspace retraction (ADR 0062, 0037): the application did the paste and the frontend cannot take it back.
10. **Frontend order.** fcitx5 first, because the candidate card and the clipboard writer exist for it. IBus follows after its field-kind reporting is audited (the same gate as the clipboard note, item 3). TSF uses `OleSetClipboard` with PNG and a registered format and `SendInput` for the paste, and cannot be compiled on the Linux development machine, so it ships without compile verification as before.

## Steps

Each step is its own change with its own tests.

- Step 0: this record.
- Step 1: the clipboard writer and the notice fallback (5.1 and 5.2 (d)) on fcitx5, with a fixed test picture and no gallery. This answers "does it reach the real applications", with the owner's test chats.
  **Done in code (2026-12-20), not yet tried by hand in a real session.** `frontends/core/src/image_paste.rs`: PNG and GIF accepted by content, 8 MiB limit, `wl-copy` or `xclip`, notice through `notify-send` (a plain desktop notice, not the UI helper's card: `ui.proto` `Notice` carries only a capability status, and a free-text notice needs a protocol change that belongs to step 3). Trigger: Ctrl+Alt+I in the pinyin plugin (`frontends/fcitx5/core/src/pinyin.rs`), taken only when the environment variable `PINSHUO_IMAGE_TEST_FILE` names the picture; with it unset the key goes to the application. A sensitive field is refused without a notice. No restore of the previous clipboard yet (item 5.3). **Portal injection added (2026-12-20):** `frontends/core/src/portal_paste.rs` (Linux only, `zbus` with the `tokio` feature, one worker thread with its own D-Bus connection). After a successful clipboard write, `image_paste` waits 80 ms and asks the worker to press Ctrl+V; if the keys were pressed no notice is shown, otherwise the "copied, press Ctrl+V" notice is the fallback. The first picture of a process only starts the worker (the permission dialog opens) and goes by the notice; later pictures are pasted while the grant is held. A refused, unanswered (120 s) or impossible grant ends in `Unavailable` for the rest of the process, so the person is not asked again; a failure while pressing returns to `Idle`, so the next picture asks anew. The sequence releases Alt first, because the trigger (Ctrl+Alt+I) is still held, then presses Ctrl and V. `PINSHUO_IMAGE_PORTAL=0` turns the portal off (the harness sets it, so tests never open a dialog). Tests: 4 unit tests in `portal_paste` plus 2 in `image_paste` (a pressed paste replaces the notice; nothing is pressed after a failed write, in a sensitive field or without a display), and an ignored `live` test for a person to run. **Not tried against the real portal yet:** the one attempt (2026-12-20) was unattended, nobody answered the dialog, and the code ended in `Unavailable` after 120 s as designed. Whether the synthetic Alt release works while the trigger is physically held is therefore unmeasured. Tests: 10 unit tests in `image_paste`, and three harness scenarios `image-trigger`, `image-off`, `image-sensitive` (fake `wl-copy` and `notify-send` in `PATH`; the sensitive scenario uses `CapabilityFlag::Sensitive` because fcitx5 never hands keys to the engine in a password field, and was checked to fail when the core's own check is removed). The `log` scenario fails on a machine with an X11 display because the harness reads "x11" in fcitx5's own log as the pinyin letter x; that is the host, not this change.
- Step 2: gallery directory, index, thumbnails and `pinshuo image`.
- Step 3: protocol fields, Gateway source with the prefix mode, frontend commit path, candidate card thumbnails.
- Step 4: settings page, per-application rules, keyword mode, ordering by use.
- Step 5: try (b) and (c) of 5.2; per-application defaults from what is found.
- Step 6: IBus, then TSF.

## Consequences

- The first release cannot promise "choose and it is sent" in every application. It can promise "the picture is on the clipboard and in many applications pasted for you". The per-application list is the honest form of that.
- The protocol and the candidate card change, so the three frontends and the helper process must be rebuilt together; the backends do not.
- A picture that is a candidate cannot be used with a window that cannot draw it, but it still shows by its name.
- The feature stores pictures the person chose; it keeps no history of what was sent.

## Not verified

- `forwardKey(Ctrl+V)` in a session with a real keyboard, and in applications other than my test windows (Telegram, WeChat, Slack, Discord, VS Code, terminals).
- The `RemoteDesktop` portal flow, beyond the tests so far. Done (2026-12-20, run by the owner at the desk, one consent): portal version 2; `Start` returned 0 with the keyboard granted (`devices = 1`); Ctrl+V injected through `NotifyKeyboardKeycode` (keycodes 29 and 47) pasted the PNG into a Qt window, Chrome in Wayland mode, Chrome in X11 mode and Firefox, each time 64x48 and with `ctrlKey = true` on the `v` event. An unattended run raised the dialog and nobody answered it, so the dialog appears and needs a person. Still open: whether `persist_mode` with a restore token skips the dialog on later runs; Telegram, WeChat, Slack, VS Code and terminals; which desktops offer the portal (GNOME and others); the `libei` route as an alternative. The probe only sends keys while its own test window is the active window
- Whether Klipper stores pictures in its history and whether the password-manager hint keeps them out.
- IBus and Windows (TSF) behaviour; GNOME; X11 sessions.
- Real applications' acceptance of a pasted image or GIF: chat boxes may turn it into an attachment, a sticker or a file, or refuse it.
- Gallery size and the speed of thumbnail drawing with thousands of pictures.
