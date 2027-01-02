# Research: Pinshuo against mainstream input methods, what is missing

Research date: 2026-12-19. Status: research note, not a decision. Before acting on any row below, write a decision record (`docs/decisions/`), numbered after the highest existing one.

## Scope and method

- Question: which things that users expect from a mainstream Chinese input method (Sogou, WeType, iFlytek, system pinyin, Rime-based ones) does Pinshuo not offer yet, and which of them to do first.
- "Mainstream" here is the common expectation, not a feature-by-feature check against any product's current version. No product was installed or queried for this note.
- Pinshuo's side was checked by reading code and docs in this repository: `frontends/core`, `frontends/ui/src/settings.rs`, `crates/pinshuo-symbols`, `backends/wanxiang/src/rime.rs`, `deploy/`, `frontends/tsf/`, plus the Wanxiang data directory on the development machine (`~/.local/share/pinshuo/wanxiang`, a copy of what the container mounts). The Pinshuo backend image does not contain Wanxiang data (the install script downloads it), so the development machine's copy is the only data read, and it may differ from what a fresh install downloads.
- Nothing was built or run. "Missing" below means "not found in code or docs", not "tested and failing".

## Inventory

Status values: **Done** (found in code, with a test or a documented setting), **Engine only** (the Rime scheme can do it, Pinshuo has no way to turn it on or off), **Not found**.

| Area | Mainstream expectation | Pinshuo today | Status |
| --- | --- | --- | --- |
| Install | Download, run, type | Linux: one script (`deploy/pinshuo-install.sh`) that needs Podman or Docker. Windows: the installer registers the text service only; Gateway and backend must be started by hand (`README.md`, `frontends/tsf/README.md`) | Linux done, **Windows not found** |
| Full pinyin, candidates, paging by digit keys | Yes | Yes, with multi-backend fusion (decisions 0009, 0018, 0021) | Done |
| Self-learning personal lexicon | Yes | Gateway lexicon (0037, 0042), Rime userdb in the backend | Done |
| Full/half width, Chinese/English punctuation | Toolbar toggles | Toolbar buttons and the `symbol-width` and `punctuation` files (`crates/pinshuo-symbols`) | Done |
| Candidate skin | Themes, light and dark | Five built-in colour themes plus custom theme files in `<config>/themes/`, each light and dark (`candidate-theme`, `candidate-scheme`; decision 0073) | Done |
| Settings panel | Yes | Yes (`frontends/ui`, decisions 0025, 0039, 0043) | Done |
| Voice input | Yes | Linux, multi-engine (decisions 0007, 0027, 0028, 0032, 0045). Windows: in the code since decision 0094, run on real Windows with synthetic audio (2027-01-02, Notepad and Edge) | Linux done |
| Double pinyin | Choice of Xiaohe, Microsoft, Sogou, ... | The data directory has `double_pinyin_*.schema.yaml`, and the backend can be started with another `--schema`. But the frontend's panel input and segmentation assume full pinyin (`frontends/core/src/syllables.rs`, decision 0046), and there is no setting | **Engine only**, and the frontend would break it |
| Fuzzy pinyin (z/zh, an/ang, ...) | Settings checkboxes | Possible with a Rime `speller/algebra` patch in `wanxiang.custom.yaml`; no setting, no UI. Whether the Wanxiang scheme already ships a usable switch was not checked | **Engine only** |
| Emoji and symbol input | Yes | `wanxiang.schema.yaml` defines an `emoji` switch and the `/sym`, `/emoji` lookups. The backend does not call `set_option` (the function table entry is left unused, `backends/wanxiang/src/rime.rs`), so the state is whatever the scheme's `reset` says. No way to toggle it | **Engine only** |
| Custom phrases (shortcut text) | Yes | `custom_phrase.txt` exists in the data directory, so Rime supports it; no UI, and it is not documented for users | **Engine only** |
| Chinese/English mode switch (Shift tap) | Yes | No `ascii_mode` handling in the frontends. Users switch the whole input method instead. The scheme has `ascii_mode` and `english_chinese` switches, unused | **Not found** |
| Simplified/Traditional switch | Yes | Not found in code or docs (the data directory has an `opencc/` folder) | **Not found** |
| Undo the last commit and choose again | Voice apps and IMEs offer "recall" | Voice re-selection only inserts new text; the old text stays (decision 0030, item 5). Idea and design in `bambooime.md` | **Not found** |
| Voice post-processing (punctuation, correction) | iFlytek and WeType add punctuation automatically | Hotword correction and lexicon sentence correction exist (0008, 0036, 0044); no automatic punctuation | **Not found** |
| Clipboard history | Common | Not found | **Not found** |
| Cross-device lexicon sync | Cloud lexicon | Not found. Local first by design | **Not found** |
| macOS | Yes | `frontends/macos` is "planned" in `AGENTS.md` | **Not found** |
| Wayland candidate card | Works everywhere | X11 and KDE Wayland only; other compositors draw no card | Partial |
| Mobile | Yes | Not planned | **Not found** |

## What stands out

1. **The Windows edition is not installable by an ordinary user.** The installer is complete as a package (signing hook, silent mode, clean uninstall), but without a running Gateway and pinyin backend there are no candidates. The only Windows deployment in the repository is `deploy/windows/compose.yaml`: Docker Desktop plus nine containers, most of them private adapter backends. For the public edition that is far from "download and type". The sibling project pinshuo-mini has the same gap (its README tells the user to start a TCP deployment separately).
2. **Several "missing" features are one switch away at the engine level.** Emoji, custom phrases, fuzzy pinyin and double pinyin live in the Wanxiang data. What is missing is a small, honest settings surface in Pinshuo: the backend never calls `set_option`, and the frontend's pinyin segmentation is full-pinyin only. That is a cheaper path than building features, but double pinyin needs a frontend decision first, because panel input and click-to-edit chunks rely on the syllable table.
3. **Pinshuo's differentiators are not in this table.** Multi-backend fusion, multi-engine voice voting, the records centre and engine comparison have no counterpart in mainstream input methods. They do not need to be matched.
4. **Two ideas already researched are not started:** the commit ledger with continuous undo, and a single exit for final voice text with post-processing (`bambooime.md`, points 1 to 3). Both depend on whether IBus, fcitx5 and TSF can read surrounding text and delete N characters before the cursor, which has not been checked.

## Priorities

| Priority | Item | Why now | First step |
| --- | --- | --- | --- |
| P0 | One-click Windows install | Without it the Windows edition cannot be adopted; everything else on Windows waits for it | Decision 0055 (containers stay; the installer sets them up) |
| P0 | Settings surface for engine-level switches: emoji, fuzzy pinyin, custom phrases, Chinese/English mode | The engine already does them; the gap is in Pinshuo's settings and a `set_option` path | Decision: how switches are declared (a new engine feature per decision 0023) and where they are stored (a settings file, like `symbol-width`) |
| P1 | Double pinyin | Popular, but touches the frontend's segmentation | Decision first: whether panel input supports double pinyin, or is turned off for it |
| P1 | Commit ledger and undo; voice post-processing | Voice is the product's reason to exist, and these are the visible rough edges | Check surrounding-text and delete support in IBus, fcitx5 and TSF |
| P2 | macOS, other Wayland compositors, lexicon sync, clipboard | High cost or a policy question (privacy for sync) | Decide after P0 and P1 |

## Not checked

- Current feature sets of the mainstream products.
- Whether a fresh install downloads the same Wanxiang data as the development machine's copy (custom files such as `wanxiang.custom.yaml` and `custom_phrase.txt` there may be local edits).
- Whether the Wanxiang scheme already offers fuzzy-pinyin switches.
- Paging keys beyond digits, and candidate-count settings.
