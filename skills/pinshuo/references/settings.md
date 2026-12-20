# Settings

Generated from `pinshuo config list --json`; consistent with the table in `crates/pinshuo-config/src/settings.rs`. Regenerate this file when the table changes.

| Setting | Default | Valid values | Environment variable | Description |
| --- | --- | --- | --- | --- |
| `voice-key` | `Alt_R` | one word with no whitespace | `PINSHUO_VOICE_KEY` | Key held down to talk (X11 key names, such as Alt_R, Shift_R, Pause) |
| `voice-size` | `small` | one of small, medium, large | `PINSHUO_VOICE_SIZE` | Size of the voice panel |
| `voice-position` | `upper-middle` | one of upper-middle, middle, lower-middle | `PINSHUO_VOICE_POSITION` | Position of the voice panel on the screen |
| `voice-screen` | `(empty)` | comma-separated screen numbers or output names (one line) | `PINSHUO_VOICE_SCREENS` | Which screen the voice panel goes on: comma-separated; a number is the screen's position (starting from 1), other values are output names, and the first connected one is used; empty = primary screen |
| `voice-suffix-enabled` | `off` | one of on, off | — | Append a bracketed suffix when voice text is committed (on, off) |
| `voice-suffix-text` | `(empty)` | single line of text | — | Content of the voice suffix; no brackets needed; empty = no suffix is appended |
| `voice-suffix-blacklist` | `(empty)` | comma-separated program identifiers (one line), case-insensitive | — | Programs that get no voice suffix: comma-separated program identifiers (such as qq, case-insensitive); empty = every program gets the suffix |
| `voice-sound-start` | `on` | one of on, off | — | Prompt sound when recording starts (on, off) |
| `voice-sound-done` | `on` | one of on, off | — | Prompt sound when recording ends (on, off) |
| `voice-sound-style` | `woodblock` | one of woodblock, sine, drop, bell, bubble, marimba, tick, glass, soft-fifth | — | Timbre of the prompt sound |
| `voice-sound-volume` | `medium` | one of low, medium, high | — | Volume of the prompt sound |
| `toolbar` | `on` | one of on, off | — | Floating toolbar (on, off) |
| `symbol-width` | `half` | one of half, full | — | Width of symbols: half = half-width, full = full-width |
| `punctuation` | `english` | one of english, chinese | — | Punctuation style: english = English punctuation, chinese = Chinese punctuation |
| `pinyin-input` | `classic` | one of classic, panel | — | Pinyin input mode: classic = synchronised key by key, with the pre-edit inside the application; panel = panel input (local echo, automatic segmentation, click-to-edit characters; needs the candidate card) |
| `candidate-ui` | `custom` | one of custom, system | — | Pinyin candidate window: custom = Pinshuo's own candidate card; system = only the input method framework's own window |
| `candidate-theme` | `system` | one of system, dai, indigo, amber, rouge, moss | — | Colour theme of the candidate card: system follows the system, or one of the five palettes |
| `candidate-scheme` | `auto` | one of auto, light, dark | — | Light or dark candidate card: auto follows the system |
| `speech-engines` | `(empty)` | list of engine ids separated by commas, plus signs or whitespace; ids contain only letters, digits, _ and - | `PINSHUO_SPEECH_ENGINES` | Preferred speech recognition engines, such as doubao,sensevoice; empty = all engines in the Gateway config |
| `pinyin-engines` | `(empty)` | list of engine ids separated by commas, plus signs or whitespace; ids contain only letters, digits, _ and - | `PINSHUO_PINYIN_ENGINES` | Preferred pinyin backends, such as doubao,wanxiang; empty = all pinyin backends in the Gateway config |
| `engine-restart-times` | `(empty)` | local time HH:MM, comma-separated, up to 4 (such as 04:00,16:30) | — | Times of the scheduled restart of upstream engines, local time HH:MM, comma-separated, up to 4, such as 04:00; empty = no scheduled restart (decision 0051) |
| `engine-restart-engines` | `(empty)` | list of engine ids separated by commas, plus signs or whitespace; ids contain only letters, digits, _ and - | — | Engine ids taking part in the scheduled restart, such as wanxiang,sensevoice; empty = all engines attached to a supervisor (decision 0051) |
| `voice-postprocess` | `off` | one of on, off | — | Override the Gateway inline voice post-processing master switch (on, off); absent defers to `gateway.toml` (decisions 0060, 0064) |
| `voice-postprocess-spacing` | `on` | one of on, off | — | Override the Chinese/English spacing rule in voice post-processing (on, off); absent defers to `gateway.toml` (decisions 0060, 0064) |
| `voice-postprocess-numbers` | `on` | one of on, off | — | Override the narrow year/percent rule in voice post-processing (on, off); absent defers to `gateway.toml` (decisions 0060, 0064) |
| `voice-postprocess-fillers` | `off` | one of on, off | — | Override the edge fillers rule in voice post-processing (on, off); absent defers to `gateway.toml` (decisions 0060, 0064) |
| `voice-translate` | `off` | off, or one direction <source>-<target> such as zh-en (languages: zh, en) | — | Translate every voice text before it is committed: off, or one direction from voice-translate-directions (e.g. zh-en, en-zh); the toolbar button writes it, so it survives a restart (decision 0066) |
| `voice-translate-directions` | `zh-en,en-zh` | comma-separated directions <source>-<target> such as zh-en,en-zh (languages: zh, en); at least one | — | The directions the toolbar button cycles through, comma-separated <source>-<target> (languages: zh, en); the order is the cycling order (decision 0066) |
| `tap-decision-log` | `off` | one of on, off | — | Override the decision-log voice tap (on, off); requires `export_listen` in `gateway.toml`, absent defers to `gateway.toml` (decisions 0049, 0064) |
| `tap-audio-retention` | `off` | one of on, off | — | Override the audio-retention voice tap (on, off); requires `speech_audio_retain_dir` in `gateway.toml`, absent defers to `gateway.toml` (decisions 0056, 0064) |
| `tap-eval-corpus` | `off` | one of on, off | — | Override the eval-corpus voice tap (on, off); requires `speech_corpus` in `gateway.toml`, absent defers to `gateway.toml` (decisions 0032, 0064) |
| `tap-outcome-stats` | `on` | one of on, off | — | Override the outcome-statistics voice tap (on, off); counts settled and undone voice inputs in the Gateway's memory, no text, on unless turned off here (decision 0064 step 8) |
| `images` | `off` | one of on, off | — | Offer pictures from the gallery while typing pinyin (on, off); off = nothing of the gallery is read or offered (decision 0067) |
| `images-prefix` | `#` | one of #, @, /, \, ~ | — | The key that starts the picture list, followed by a picture's number, such as #3 (decision 0067) |
| `images-keywords` | `on` | one of on, off | — | Offer a picture when what is typed matches one of its keywords, by characters or by pinyin; needs `images` on (decision 0067) |
| `images-max` | `2` | one of 1, 2, 3, 4, 5 | — | How many pictures at most are added after the text candidates when a keyword matches (decision 0067) |

## When changes take effect

- Candidate window style, symbol width, punctuation and the pinyin engine preference: the frontend re-reads them on every keystroke, or at the start of each composition; they take effect on the next keystroke or composition.
- Voice key `voice-key`: the frontend re-reads it at most once a second; it takes effect on the next keystroke, with no restart.
- Voice panel size, position, screen, prompt sounds, and candidate card colours: the UI helper process re-reads them each time the panel or card appears.
- `voice-suffix-enabled` and `voice-suffix-text` are re-read before each voice commit. When the switch is `on` and the text is not empty, `（content）` is appended. Turning the switch off keeps the text; to clear the text, use `pinshuo config unset voice-suffix-text`. `voice-suffix-blacklist` is likewise re-read before each commit: when the identifier of the current program (Wayland's app_id, or X11's WM_CLASS) matches an entry in the list exactly (case-insensitive), no suffix is appended, the recognised text is still committed, and this overrides both the switch and the "tail" button. Only the fcitx5 frontend can get the program identifier; the list has no effect on IBus or Windows. To clear it, use `pinshuo config unset voice-suffix-blacklist`. The "tail" button on the floating toolbar can temporarily override the switch (the `voice-suffix-override` file in the runtime directory, `on` or `off`, cleared at logout); the command line does not manage it. To go back to following the setting, delete that file or click the button again on the toolbar.
- `speech-engines`: re-read each time the voice key is pressed.
- `voice-postprocess*` and `tap-*`: read by the Gateway from `settings_dir` (refreshed on the 5-second `WatchStatus` tick and before each utterance/tap edge); absent files defer to `gateway.toml`, and `tap-*` never turns on a tap whose underlying socket/directory is not configured in `gateway.toml`.
- A non-empty environment variable takes precedence over the file (it is fixed when the process starts), so editing the file shows no change then. The `env` field of `pinshuo config get` tells you whether the variable can be set; it cannot read the environment of the frontend process.

## File format

Each setting is one file in the config directory: the file name is the setting name, and the content is the canonical form plus a newline (lists are joined with commas). The frontend reads leniently: a missing file, an empty file or unrecognised content all fall back to the default. The command line writes strictly and does not write invalid values. So do not write these files by hand; use `pinshuo config set`.
