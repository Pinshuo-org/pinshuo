# Settings

Generated from `pinshuo config list --json`; consistent with the table in `crates/pinshuo-config/src/settings.rs`. Regenerate this file when the table changes.

| Setting | Default | Valid values | Environment variable | Description |
| --- | --- | --- | --- | --- |
| `voice-key` | `Alt_R` | one word with no whitespace | `PINSHUO_VOICE_KEY` | Key held down to talk (X11 key names, such as Alt_R, Shift_R, Pause) |
| `voice-key-mode` | `hold` | one of hold, toggle | — | What the voice key does: hold records while it is held; toggle records continuously from one tap to the next (Ctrl with the voice key always does) (hold, toggle) |
| `voice-idle-timeout` | `30` | one of off, 10, 15, 30, 60, 120, 300 | — | Seconds of silence after which continuous recording ends by itself (off, 10, 15, 30, 60, 120, 300) |
| `voice-stop-keys` | `Return` | none, or up to 9 X11 key names separated by commas, e.g. Return,space,F9 | — | Keys besides the voice key that end continuous recording: comma-separated X11 key names (e.g. Return, space, F9), up to 9; none for the voice key only; Return includes the keypad's Enter (decision 0081) |
| `voice-size` | `small` | one of small, medium, large | `PINSHUO_VOICE_SIZE` | Size of the voice panel |
| `voice-position` | `upper-middle` | one of upper-middle, middle, lower-middle | `PINSHUO_VOICE_POSITION` | Position of the voice panel on the screen |
| `voice-screen` | `(empty)` | comma-separated screen numbers or output names (one line) | `PINSHUO_VOICE_SCREENS` | Which screen the voice panel goes on: comma-separated; a number is the screen's position (starting from 1), other values are output names, and the first connected one is used; empty = primary screen |
| `voice-suffix-enabled` | `off` | one of on, off | — | Append a bracketed suffix when voice text is committed (on, off) |
| `voice-suffix-text` | `(empty)` | single line of text | — | Content of the voice suffix; no brackets needed; empty = no suffix is appended |
| `voice-suffix-blacklist` | `(empty)` | comma-separated program identifiers (one line), case-insensitive | — | Programs that get no voice suffix: comma-separated program identifiers (such as qq, case-insensitive); empty = every program gets the suffix |
| `voice-commit-option-suffix` | `on` | one of on, off | — | Offer the voice suffix as a switch after the commit button of the voice choice card (on, off); shown only when there is suffix text (decision 0090) |
| `voice-commit-option-translate` | `on` | one of on, off | — | Offer translation as a switch after the commit button of the voice choice card (on, off); shown only when the Gateway can translate (decision 0090) |
| `voice-sound-start` | `on` | one of on, off | — | Prompt sound when recording starts (on, off) |
| `voice-sound-done` | `on` | one of on, off | — | Prompt sound when recording ends (on, off) |
| `voice-sound-style` | `woodblock` | one of woodblock, sine, drop, bell, bubble, marimba, tick, glass, soft-fifth | — | Timbre of the prompt sound |
| `voice-sound-fork` | `tick` | one of tick, woodblock, drop, marimba, bubble, off | — | Sound while the pointer moves across the forks of the voice choice card, or off |
| `voice-sound-volume` | `medium` | one of low, medium, high | — | Volume of the prompt sound |
| `toolbar` | `on` | one of on, off | — | Floating toolbar (on, off) |
| `symbol-width` | `half` | one of half, full | — | Width of symbols: half = half-width, full = full-width |
| `punctuation` | `english` | one of english, chinese | — | Punctuation style: english = English punctuation, chinese = Chinese punctuation |
| `mode-switch-key` | `shift` | one of shift, off | — | Key that switches between Chinese and English mode when tapped on its own: shift, or off |
| `candidate-ui` | `custom` | one of custom, system | — | Pinyin candidate window: custom = Pinshuo's own candidate card; system = only the input method framework's own window |
| `candidate-theme` | `system` | system, a built-in theme (dai, indigo, amber, rouge, moss), or the id of a custom theme file <id>.json in the themes folder of the config directory | — | Colour theme of the candidate card, the toolbar and the settings panel: system follows the OS, or a built-in or custom theme id (custom themes are <id>.json files in the themes folder of the config directory, picked up without a restart; decision 0073) |
| `candidate-scheme` | `auto` | one of auto, light, dark | — | Light or dark candidate card: auto follows the system |
| `speech-engines` | `(empty)` | list of engine ids separated by commas, plus signs or whitespace; ids contain only letters, digits, _ and - | `PINSHUO_SPEECH_ENGINES` | Preferred speech recognition engines, such as doubao,sensevoice; empty = all engines in the Gateway config |
| `speech-engines-continuous` | `(empty)` | list of engine ids separated by commas, plus signs or whitespace; ids contain only letters, digits, _ and - | `PINSHUO_SPEECH_ENGINES_CONTINUOUS` | Speech engines for continuous (tap to record) dictation only; empty means the same as speech-engines (decision 0080) |
| `pinyin-engines` | `(empty)` | list of engine ids separated by commas, plus signs or whitespace; ids contain only letters, digits, _ and - | `PINSHUO_PINYIN_ENGINES` | Preferred pinyin backends, such as doubao,wanxiang; empty = all pinyin backends in the Gateway config |
| `pinyin-fusion` | `coverage-majority` | one of coverage-majority, rrf, anchor, majority, weighted | — | How the candidates of several pinyin engines are fused: coverage-majority (whole sentences and engine agreement first), rrf (rank fusion only), anchor (the main engine's order, others fill in), majority (most engines agreeing first), weighted (rank fusion with the weights of pinyin-fusion-weights); read when a composition starts, acts only with two or more pinyin backends (decision 0072) |
| `pinyin-fusion-weights` | `(empty)` | engine=number pairs such as wanxiang=2,doubao=1 (number from 0.1 to 10; each engine once) | — | Engine weights for the weighted strategy, e.g. wanxiang=2,doubao=1 (0.1 to 10; an engine not listed weighs 1; empty means all equal); read when a composition starts and used only by pinyin-fusion = weighted (decision 0072) |
| `pinyin-lexicon` | `on` | one of on, off | — | Personal pinyin lexicon in candidate ordering (on, off): off stops it being read, written to and applied, including injection and sentence correction; absent defers to `lexicon` in gateway.toml; acts only with two or more pinyin backends (decisions 0037, 0042, 0072) |
| `pinyin-lexicon-inject` | `full` | one of off, full, prefix | — | Lexicon words the engines did not give: off adds none, full adds words that consume the whole pre-edit, prefix also adds words that consume a prefix; absent defers to `lexicon_inject` in gateway.toml (decisions 0037, 0072) |
| `pinyin-lexicon-correct` | `on` | one of on, off | — | In-sentence correction from the lexicon (on, off): a whole-sentence candidate gets a version in the lexicon's spelling; needs the lexicon on; absent defers to `lexicon_correct` in gateway.toml (decisions 0044, 0072) |
| `pinyin-context-rerank` | `on` | one of on, off | — | Input-context reranking (on, off): candidates that appeared just before the cursor move up a little; absent defers to `context_rerank` in gateway.toml (decisions 0022, 0072) |
| `engine-restart-times` | `(empty)` | local time HH:MM, comma-separated, up to 4 (such as 04:00,16:30) | — | Times of the scheduled restart of upstream engines, local time HH:MM, comma-separated, up to 4, such as 04:00; empty = no scheduled restart (decision 0051) |
| `engine-restart-engines` | `(empty)` | list of engine ids separated by commas, plus signs or whitespace; ids contain only letters, digits, _ and - | — | Engine ids taking part in the scheduled restart, such as wanxiang,sensevoice; empty = all engines attached to a supervisor (decision 0051) |
| `voice-postprocess` | `off` | one of on, off | — | Override the Gateway inline voice post-processing master switch (on, off); absent defers to `gateway.toml` (decisions 0060, 0064) |
| `voice-postprocess-spacing` | `on` | one of on, off | — | Override the Chinese/English spacing rule in voice post-processing (on, off); absent defers to `gateway.toml` (decisions 0060, 0064) |
| `voice-postprocess-numbers` | `on` | one of on, off | — | Override the narrow year/percent rule in voice post-processing (on, off); absent defers to `gateway.toml` (decisions 0060, 0064) |
| `voice-postprocess-fillers` | `off` | one of on, off | — | Override the edge fillers rule in voice post-processing (on, off); absent defers to `gateway.toml` (decisions 0060, 0064) |
| `voice-translate` | `off` | off, or one direction <source>-<target> such as zh-en (languages: zh, en) | — | Translate every voice text before it is committed: off, or one direction from voice-translate-directions (e.g. zh-en, en-zh); the toolbar button writes it, so it survives a restart (decision 0066) |
| `voice-translate-directions` | `zh-en,en-zh` | comma-separated directions <source>-<target> such as zh-en,en-zh (languages: zh, en); at least one | — | The directions the toolbar button cycles through, comma-separated <source>-<target> (languages: zh, en); the order is the cycling order (decision 0066) |
| `voice-translate-enabled` | `off` | one of on, off | — | Override the voice translation switch (on, off); absent defers to gateway.toml. On sends the text of every translated utterance to the online service named in voice-translate-provider (decisions 0066, 0068, 0069) |
| `voice-translate-provider` | `(empty)` | one of azure, google | — | Online service that translates voice text (azure, google); absent defers to gateway.toml, and there is no default: naming the service is the consent that the text goes there (decisions 0068, 0069) |
| `voice-translate-azure-endpoint` | `(empty)` | single-line text | — | Azure Translator only: the base address of the resource instead of the built-in one, e.g. https://api.translator.azure.cn (http:// or https://); absent defers to gateway.toml (decision 0069) |
| `voice-translate-google-endpoint` | `(empty)` | single-line text | — | Google endpoint only: the URL of the translate_a/single endpoint instead of the built-in one (http:// or https://); absent defers to gateway.toml. Each service has its own address (decision 0069) |
| `voice-translate-azure-region` | `(empty)` | a word without whitespace | — | Azure Translator only: the region of the resource, e.g. westus2; absent defers to gateway.toml or PINSHUO_TRANSLATE_AZURE_REGION (decision 0069) |
| `voice-translate-azure-key` | `(empty)` | single-line text | — | Azure Translator only: the subscription key. A secret: the file is written readable by its owner only, the settings page shows it as a password field, the Gateway reads it on every call and never logs it; absent defers to the key file of gateway.toml or PINSHUO_TRANSLATE_AZURE_KEY (decision 0069) |
| `otel-enabled` | `on` | one of on, off | — | Gateway metrics over OpenTelemetry (on, off); on sends only where otel-endpoint or the OTEL_* variables name a destination, off sends nothing (decision 0087) |
| `otel-endpoint` | `(empty)` | single-line text | — | OTLP/HTTP base address the Gateway sends its metrics to, without /v1/metrics (http:// only), e.g. http://host:5080/api/default; absent defers to OTEL_EXPORTER_OTLP_ENDPOINT; used within about ten seconds (decision 0087) |
| `otel-headers` | `(empty)` | single-line text | — | Headers for otel-endpoint as Name=value pairs separated by commas, %20 for a space, e.g. Authorization=Basic%20<token>. A secret: the file is written readable by its owner only (decision 0087) |
| `audio-input-device` | `default` | a word without whitespace | — | The microphone for voice input: default (follow the system) or a source name from `pactl list short sources`; used from the next recording (decision 0083) |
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
- `voice-key-mode` is read on each press of the voice key.
- `voice-idle-timeout` is read when continuous recording is switched on.
- `voice-stop-keys` is read on each key press while continuous recording is on.
- Voice panel size, position, screen, prompt sounds, and candidate card colours: the UI helper process re-reads them each time the panel or card appears.
- `voice-suffix-enabled` and `voice-suffix-text` are re-read before each voice commit. When the switch is `on` and the text is not empty, `（content）` is appended. Turning the switch off keeps the text; to clear the text, use `pinshuo config unset voice-suffix-text`. `voice-suffix-blacklist` is likewise re-read before each commit: when the identifier of the current program (Wayland's app_id, or X11's WM_CLASS) matches an entry in the list exactly (case-insensitive), no suffix is appended, the recognised text is still committed, and this overrides both the switch and the "tail" button. Only the fcitx5 frontend can get the program identifier; the list has no effect on IBus or Windows. To clear it, use `pinshuo config unset voice-suffix-blacklist`. The "tail" button on the floating toolbar can temporarily override the switch (the `voice-suffix-override` file in the runtime directory, `on` or `off`, cleared at logout); the command line does not manage it. To go back to following the setting, delete that file or click the button again on the toolbar.
- `speech-engines`, `speech-engines-continuous`: re-read each time voice input starts.
- `voice-postprocess*` and `tap-*`: read by the Gateway from `settings_dir` (refreshed on the 5-second `WatchStatus` tick and before each utterance/tap edge); absent files defer to `gateway.toml`, and `tap-*` never turns on a tap whose underlying socket/directory is not configured in `gateway.toml`.
- A non-empty environment variable takes precedence over the file (it is fixed when the process starts), so editing the file shows no change then. The `env` field of `pinshuo config get` tells you whether the variable can be set; it cannot read the environment of the frontend process.

## File format

Each setting is one file in the config directory: the file name is the setting name, and the content is the canonical form plus a newline (lists are joined with commas). The frontend reads leniently: a missing file, an empty file or unrecognised content all fall back to the default. The command line writes strictly and does not write invalid values. So do not write these files by hand; use `pinshuo config set`.
