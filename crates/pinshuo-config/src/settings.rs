//! Setting table, reading and writing. Each setting corresponds to one file in the config directory (the format is described in the table at the top of `frontends/ui/src/settings.rs`).
//!
//! - Reading: lenient, matching the frontend. A missing file, an empty file, or unrecognized content all fall back to the default; only [`Source`] says which case applies.
//! - Writing: strict. Values outside the valid range are rejected and no file is written; what gets written is always the canonical form plus a newline.
//! - Default values are not written to a file: `unset` deletes the file, which has the same effect as the default.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::ConfigError;
use crate::paths;
use crate::themes;
use crate::translate;

/// Kind of values a setting takes.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    /// Pick one of a few fixed words. `ignore_case`: case is ignored when reading the file (the frontend ignores case for these).
    Choice {
        choices: &'static [&'static str],
        default: &'static str,
        ignore_case: bool,
    },
    /// A word without whitespace, such as an X11 key name. No file means the default value.
    Word { default: &'static str },
    /// Free text separated by commas, such as screen preferences. No file means empty.
    Text,
    /// Single-line text. Internal spaces and punctuation are kept.
    Line,
    /// A list of program identifiers: one line of comma-separated text (canonical form same as `Text`), matched case-insensitively.
    Apps,
    /// A list of engine IDs (separated by commas, plus signs, or whitespace; an ID contains only ASCII letters, digits, `_` and `-`). An empty list means no preference; the Gateway uses all engines.
    /// `speech`: speech engine; the old name `local` is treated as `sensevoice`.
    Engines { speech: bool },
    /// The word `off` or one translation direction `<source>-<target>` such as `zh-en` (decision 0066, [`crate::translate`]). Default `off`. Case and surrounding space are ignored when reading; writing keeps the canonical lower case.
    /// Whether the value is in the list of directions is not checked here: [`Store::set`] checks it on write, and a reader treats a value that is not in the list as `off`.
    Direction,
    /// A list of translation directions: comma-separated `<source>-<target>` (separators when reading also plus signs and whitespace). The default is [`crate::translate::DEFAULT_DIRECTIONS`].
    /// Reading keeps the valid entries and drops the rest; writing rejects anything that is not a direction, a repeated entry is merged, and the list cannot be empty.
    Directions,
    /// A list of per-engine weights: `<engine>=<number>` separated by commas, plus signs or whitespace, e.g. `wanxiang=2,doubao=1` (decision 0072). The number is in `MIN_WEIGHT..=MAX_WEIGHT`;
    /// an engine not listed weighs 1. Empty means all engines weigh the same. Writing rejects anything else and a repeated engine; reading keeps the valid entries (the first of a repeated engine).
    Weights,
    /// A list of fixed times in the day: comma-separated `HH:MM` (local time), up to [`MAX_TIMES`]; the canonical form is ascending, de-duplicated and zero-padded. Empty means off.
    Times,
    /// A list of key names (decision 0081): comma- or whitespace-separated X11 key names, at most [`MAX_STOP_KEYS`], de-duplicated, order kept; `Enter` is written as `Return`.
    /// `none` means no key. No file (or an empty one) is the default, `Return`.
    Keys,
    /// A colour theme (decision 0073): `system`, or the id of a built-in theme or of a file `<id>.json` in the theme folder of the config directory ([`crate::themes`]). Default `system`.
    /// [`Setting::normalize`] checks only the form of the id; [`Store::set`] also checks that the theme exists, and [`Store::get`] reads a theme that no longer exists as the default.
    Theme,
}

/// The range of one engine weight in `Kind::Weights`.
pub const MIN_WEIGHT: f64 = 0.1;
pub const MAX_WEIGHT: f64 = 10.0;

/// Maximum number of times for `Kind::Times`. The Gateway also truncates to this number when reading (`gateway/src/restart.rs`).
pub const MAX_TIMES: usize = 4;

/// Maximum number of keys for `Kind::Keys`. The voice key always ends a continuous recording and is not listed, so there are ten stop keys in all (decision 0081).
pub const MAX_STOP_KEYS: usize = 9;

/// One setting.
#[derive(Debug, Clone, Copy)]
pub struct Setting {
    /// Name on the command line, also the file name in the config directory.
    pub key: &'static str,
    /// Environment variable (when non-empty the frontend prefers it and no file is written). Documentation only; this library does not read it.
    pub env: Option<&'static str>,
    pub kind: Kind,
    /// One-line description.
    pub summary: &'static str,
}

const ON_OFF: &[&str] = &["on", "off"];
/// The online translation services (decision 0068); a choice has to name one, there is no default.
const TRANSLATE_PROVIDERS: &[&str] = &["azure", "google"];

/// How a plain tap of the voice key behaves (decision 0078). Ctrl with the voice key always records continuously.
pub const VOICE_KEY_MODE: Setting = Setting {
    key: "voice-key-mode",
    env: None,
    kind: Kind::Choice {
        choices: &["hold", "toggle"],
        default: "hold",
        ignore_case: true,
    },
    summary: "What the voice key does: hold records while it is held; toggle records continuously from one tap to the next (Ctrl with the voice key always does) (hold, toggle)",
};

/// Continuous recording (decision 0079): seconds without anybody speaking after which it ends by itself, or `off`.
pub const VOICE_IDLE_TIMEOUT: Setting = Setting {
    key: "voice-idle-timeout",
    env: None,
    kind: Kind::Choice {
        choices: &["off", "10", "15", "30", "60", "120", "300"],
        default: "30",
        ignore_case: true,
    },
    summary: "Seconds of silence after which continuous recording ends by itself (off, 10, 15, 30, 60, 120, 300)",
};

/// The keys besides the voice key that end continuous recording (decision 0081).
pub const VOICE_STOP_KEYS: Setting = Setting {
    key: "voice-stop-keys",
    env: None,
    kind: Kind::Keys,
    summary: "Keys besides the voice key that end continuous recording: comma-separated X11 key names (e.g. Return, space, F9), up to 9; none for the voice key only; Return includes the keypad's Enter (decision 0081)",
};

pub const VOICE_SUFFIX_ENABLED: Setting = Setting {
    key: "voice-suffix-enabled",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "Append a bracketed suffix when a voice result is committed (on, off)",
};

pub const VOICE_SUFFIX_TEXT: Setting = Setting {
    key: "voice-suffix-text",
    env: None,
    kind: Kind::Line,
    summary: "Voice suffix content; no brackets needed. Leave empty to append nothing",
};

pub const VOICE_SUFFIX_BLACKLIST: Setting = Setting {
    key: "voice-suffix-blacklist",
    env: None,
    kind: Kind::Apps,
    summary: "Programs that do not get the voice suffix: comma-separated program identifiers (e.g. qq, case-insensitive); empty means all programs get it",
};

pub const VOICE_COMMIT_OPTION_SUFFIX: Setting = Setting {
    key: "voice-commit-option-suffix",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Offer the voice suffix as a switch after the commit button of the voice choice card (on, off); shown only when there is suffix text (decision 0090)",
};

pub const VOICE_COMMIT_OPTION_TRANSLATE: Setting = Setting {
    key: "voice-commit-option-translate",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Offer translation as a switch after the commit button of the voice choice card (on, off); shown only when the Gateway can translate (decision 0090)",
};

pub const ENGINE_RESTART_TIMES: Setting = Setting {
    key: "engine-restart-times",
    env: None,
    kind: Kind::Times,
    summary: "Times at which upstream engines restart on a schedule: local time HH:MM, comma-separated, up to 4, e.g. 04:00; empty means no scheduled restart (decision 0051)",
};

pub const ENGINE_RESTART_ENGINES: Setting = Setting {
    key: "engine-restart-engines",
    env: None,
    kind: Kind::Engines { speech: false },
    summary: "Engine IDs taking part in scheduled restarts, e.g. wanxiang,sensevoice; empty means all engines attached to a supervisor (decision 0051)",
};

pub const VOICE_POSTPROCESS: Setting = Setting {
    key: "voice-postprocess",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "Override the Gateway inline voice post-processing master switch (on, off); absent defers to gateway.toml (decisions 0060, 0064)",
};

pub const VOICE_POSTPROCESS_SPACING: Setting = Setting {
    key: "voice-postprocess-spacing",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Override the Chinese/English spacing rule in voice post-processing (on, off); absent defers to gateway.toml (decisions 0060, 0064)",
};

pub const VOICE_POSTPROCESS_NUMBERS: Setting = Setting {
    key: "voice-postprocess-numbers",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Override the narrow year/percent rule in voice post-processing (on, off); absent defers to gateway.toml (decisions 0060, 0064)",
};

pub const VOICE_POSTPROCESS_FILLERS: Setting = Setting {
    key: "voice-postprocess-fillers",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "Override the edge fillers rule in voice post-processing (on, off); absent defers to gateway.toml (decisions 0060, 0064)",
};

pub const VOICE_TRANSLATE: Setting = Setting {
    key: "voice-translate",
    env: None,
    kind: Kind::Direction,
    summary: "Translate every voice text before it is committed: off, or one direction from voice-translate-directions (e.g. zh-en, en-zh); the toolbar button writes it, so it survives a restart (decision 0066)",
};

pub const VOICE_TRANSLATE_DIRECTIONS: Setting = Setting {
    key: "voice-translate-directions",
    env: None,
    kind: Kind::Directions,
    summary: "The directions the toolbar button cycles through, comma-separated <source>-<target> (languages: zh, en); the order is the cycling order (decision 0066)",
};

pub const VOICE_TRANSLATE_ENABLED: Setting = Setting {
    key: "voice-translate-enabled",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "Override the voice translation switch (on, off); absent defers to gateway.toml. On sends the text of every translated utterance to the online service named in voice-translate-provider (decisions 0066, 0068, 0069)",
};

pub const VOICE_TRANSLATE_PROVIDER: Setting = Setting {
    key: "voice-translate-provider",
    env: None,
    kind: Kind::Choice {
        choices: TRANSLATE_PROVIDERS,
        default: "",
        ignore_case: true,
    },
    summary: "Online service that translates voice text (azure, google); absent defers to gateway.toml, and there is no default: naming the service is the consent that the text goes there (decisions 0068, 0069)",
};

pub const VOICE_TRANSLATE_AZURE_ENDPOINT: Setting = Setting {
    key: "voice-translate-azure-endpoint",
    env: None,
    kind: Kind::Line,
    summary: "Azure Translator only: the base address of the resource instead of the built-in one, e.g. https://api.translator.azure.cn (http:// or https://); absent defers to gateway.toml (decision 0069)",
};

pub const VOICE_TRANSLATE_GOOGLE_ENDPOINT: Setting = Setting {
    key: "voice-translate-google-endpoint",
    env: None,
    kind: Kind::Line,
    summary: "Google endpoint only: the URL of the translate_a/single endpoint instead of the built-in one (http:// or https://); absent defers to gateway.toml. Each service has its own address (decision 0069)",
};

pub const VOICE_TRANSLATE_AZURE_REGION: Setting = Setting {
    key: "voice-translate-azure-region",
    env: None,
    kind: Kind::Word { default: "" },
    summary: "Azure Translator only: the region of the resource, e.g. westus2; absent defers to gateway.toml or PINSHUO_TRANSLATE_AZURE_REGION (decision 0069)",
};

/// The value of [`AUDIO_INPUT_DEVICE`] that follows the system default microphone.
pub const AUDIO_INPUT_DEFAULT: &str = "default";

/// The microphone the Gateway records from (decision 0083): [`AUDIO_INPUT_DEFAULT`], or a PulseAudio source name.
pub const AUDIO_INPUT_DEVICE: Setting = Setting {
    key: "audio-input-device",
    env: None,
    kind: Kind::Word { default: AUDIO_INPUT_DEFAULT },
    summary: "The microphone for voice input: default (follow the system) or a source name from `pactl list short sources`; used from the next recording (decision 0083)",
};

pub const VOICE_TRANSLATE_AZURE_KEY: Setting = Setting {
    key: "voice-translate-azure-key",
    env: None,
    kind: Kind::Line,
    summary: "Azure Translator only: the subscription key. A secret: the file is written readable by its owner only, the settings page shows it as a password field, the Gateway reads it on every call and never logs it; absent defers to the key file of gateway.toml or PINSHUO_TRANSLATE_AZURE_KEY (decision 0069)",
};

pub const OTEL_ENABLED: Setting = Setting {
    key: "otel-enabled",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Gateway metrics over OpenTelemetry (on, off); on sends only where otel-endpoint or the OTEL_* variables name a destination, off sends nothing (decision 0087)",
};

pub const OTEL_ENDPOINT: Setting = Setting {
    key: "otel-endpoint",
    env: None,
    kind: Kind::Line,
    summary: "OTLP/HTTP base address the Gateway sends its metrics to, without /v1/metrics (http:// only), e.g. http://host:5080/api/default; absent defers to OTEL_EXPORTER_OTLP_ENDPOINT; used within about ten seconds (decision 0087)",
};

pub const OTEL_HEADERS: Setting = Setting {
    key: "otel-headers",
    env: None,
    kind: Kind::Line,
    summary: "Headers for otel-endpoint as Name=value pairs separated by commas, %20 for a space, e.g. Authorization=Basic%20<token>. A secret: the file is written readable by its owner only (decision 0087)",
};

/// The built-in pinyin fusion strategies (decision 0072), in the order they are listed to the user; the first is the default. `gateway/src/frontend/pinyin_merge.rs`
/// (`FusionStrategy::ALL`) must have the same names in the same order: a Gateway test checks it.
pub const PINYIN_FUSION_STRATEGIES: &[&str] = &["coverage-majority", "rrf", "anchor", "majority", "weighted"];
/// How the personal lexicon adds words the engines did not give (decision 0037): none, only whole-pre-edit words, or also prefix words.
const LEXICON_INJECT_MODES: &[&str] = &["off", "full", "prefix"];

pub const PINYIN_FUSION: Setting = Setting {
    key: "pinyin-fusion",
    env: None,
    kind: Kind::Choice {
        choices: PINYIN_FUSION_STRATEGIES,
        default: "coverage-majority",
        ignore_case: true,
    },
    summary: "How the candidates of several pinyin engines are fused: coverage-majority (whole sentences and engine agreement first), rrf (rank fusion only), anchor (the main engine's order, others fill in), majority (most engines agreeing first), weighted (rank fusion with the weights of pinyin-fusion-weights); read when a composition starts, acts only with two or more pinyin backends (decision 0072)",
};

pub const PINYIN_FUSION_WEIGHTS: Setting = Setting {
    key: "pinyin-fusion-weights",
    env: None,
    kind: Kind::Weights,
    summary: "Engine weights for the weighted strategy, e.g. wanxiang=2,doubao=1 (0.1 to 10; an engine not listed weighs 1; empty means all equal); read when a composition starts and used only by pinyin-fusion = weighted (decision 0072)",
};

pub const PINYIN_LEXICON: Setting = Setting {
    key: "pinyin-lexicon",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Personal pinyin lexicon in candidate ordering (on, off): off stops it being read, written to and applied, including injection and sentence correction; absent defers to `lexicon` in gateway.toml; acts only with two or more pinyin backends (decisions 0037, 0042, 0072)",
};

pub const PINYIN_LEXICON_INJECT: Setting = Setting {
    key: "pinyin-lexicon-inject",
    env: None,
    kind: Kind::Choice {
        choices: LEXICON_INJECT_MODES,
        default: "full",
        ignore_case: true,
    },
    summary: "Lexicon words the engines did not give: off adds none, full adds words that consume the whole pre-edit, prefix also adds words that consume a prefix; absent defers to `lexicon_inject` in gateway.toml (decisions 0037, 0072)",
};

pub const PINYIN_LEXICON_CORRECT: Setting = Setting {
    key: "pinyin-lexicon-correct",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "In-sentence correction from the lexicon (on, off): a whole-sentence candidate gets a version in the lexicon's spelling; needs the lexicon on; absent defers to `lexicon_correct` in gateway.toml (decisions 0044, 0072)",
};

pub const PINYIN_CONTEXT_RERANK: Setting = Setting {
    key: "pinyin-context-rerank",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Input-context reranking (on, off): candidates that appeared just before the cursor move up a little; absent defers to `context_rerank` in gateway.toml (decisions 0022, 0072)",
};

pub const TAP_DECISION_LOG: Setting = Setting {
    key: "tap-decision-log",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "Override the decision-log voice tap (on, off); requires export_listen in gateway.toml, absent defers to gateway.toml (decisions 0049, 0064)",
};

pub const TAP_AUDIO_RETENTION: Setting = Setting {
    key: "tap-audio-retention",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "Override the audio-retention voice tap (on, off); requires speech_audio_retain_dir in gateway.toml, absent defers to gateway.toml (decisions 0056, 0064)",
};

pub const TAP_EVAL_CORPUS: Setting = Setting {
    key: "tap-eval-corpus",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "Override the eval-corpus voice tap (on, off); requires speech_corpus in gateway.toml, absent defers to gateway.toml (decisions 0032, 0064)",
};

pub const TAP_OUTCOME_STATS: Setting = Setting {
    key: "tap-outcome-stats",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Override the outcome-statistics voice tap (on, off); counts settled and undone voice inputs in the Gateway's memory, no text, on unless turned off here (decision 0064 step 8)",
};

pub const IMAGES: Setting = Setting {
    key: "images",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "off",
        ignore_case: true,
    },
    summary: "Offer pictures from the gallery while typing pinyin (on, off); off means nothing of the gallery is read or offered (decision 0067)",
};

/// The characters that may start a picture list (decision 0067, item 3). Symbols the pinyin composition itself does not use; the apostrophe and the letters are not among them.
pub const IMAGES_PREFIXES: &[&str] = &["#", "@", "/", "\\", "~"];

pub const IMAGES_PREFIX: Setting = Setting {
    key: "images-prefix",
    env: None,
    kind: Kind::Choice {
        choices: IMAGES_PREFIXES,
        default: "#",
        ignore_case: false,
    },
    summary: "The key that starts the picture list, followed by a picture's number, e.g. #3 (decision 0067)",
};

pub const IMAGES_KEYWORDS: Setting = Setting {
    key: "images-keywords",
    env: None,
    kind: Kind::Choice {
        choices: ON_OFF,
        default: "on",
        ignore_case: true,
    },
    summary: "Offer a picture when what is typed matches one of its keywords, by characters or by pinyin (on, off); needs images on (decision 0067)",
};

pub const IMAGES_MAX: Setting = Setting {
    key: "images-max",
    env: None,
    kind: Kind::Choice {
        choices: &["1", "2", "3", "4", "5"],
        default: "2",
        ignore_case: false,
    },
    summary: "How many pictures at most are added after the text candidates when a keyword matches (decision 0067)",
};

/// How long (in ms) to wait after an automatic paste before restoring the previous clipboard text; `0` turns restore off (decision 0067, item 5.3).
pub const IMAGES_RESTORE_MS: Setting = Setting {
    key: "images-restore-ms",
    env: None,
    kind: Kind::Choice {
        choices: &["0", "300", "500", "1000", "2000"],
        default: "500",
        ignore_case: false,
    },
    summary: "Delay in milliseconds before restoring previous clipboard text after an automatic image paste; 0 disables restore (decision 0067)",
};

/// All settings, in the grouping of the settings panel.
pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "voice-key",
        env: Some("PINSHUO_VOICE_KEY"),
        kind: Kind::Word { default: "Alt_R" },
        summary: "Push-to-talk key (X11 key name, e.g. Alt_R, Shift_R, Pause)",
    },
    VOICE_KEY_MODE,
    VOICE_IDLE_TIMEOUT,
    VOICE_STOP_KEYS,
    Setting {
        key: "voice-size",
        env: Some("PINSHUO_VOICE_SIZE"),
        kind: Kind::Choice {
            choices: &["small", "medium", "large", "xlarge"],
            default: "small",
            ignore_case: true,
        },
        summary: "Size of the voice panel",
    },
    Setting {
        key: "voice-position",
        env: Some("PINSHUO_VOICE_POSITION"),
        kind: Kind::Choice {
            choices: &["upper-middle", "middle", "lower-middle"],
            default: "upper-middle",
            ignore_case: false,
        },
        summary: "Position of the voice panel on screen",
    },
    Setting {
        key: "voice-screen",
        env: Some("PINSHUO_VOICE_SCREENS"),
        kind: Kind::Text,
        summary: "Which screen the voice panel goes on: comma-separated; a number is the screen's index (starting from 1), anything else is an output name, and the first one connected is used; empty means the primary screen",
    },
    VOICE_SUFFIX_ENABLED,
    VOICE_SUFFIX_TEXT,
    VOICE_SUFFIX_BLACKLIST,
    VOICE_COMMIT_OPTION_SUFFIX,
    VOICE_COMMIT_OPTION_TRANSLATE,
    Setting {
        key: "voice-sound-start",
        env: None,
        kind: Kind::Choice {
            choices: ON_OFF,
            default: "on",
            ignore_case: true,
        },
        summary: "Sound played when recording starts (on, off)",
    },
    Setting {
        key: "voice-sound-done",
        env: None,
        kind: Kind::Choice {
            choices: ON_OFF,
            default: "on",
            ignore_case: true,
        },
        summary: "Sound played when recording ends (on, off)",
    },
    Setting {
        key: "voice-sound-style",
        env: None,
        kind: Kind::Choice {
            choices: &[
                "woodblock",
                "sine",
                "drop",
                "bell",
                "bubble",
                "marimba",
                "tick",
                "glass",
                "soft-fifth",
            ],
            default: "woodblock",
            ignore_case: false,
        },
        summary: "Timbre of the notification sound",
    },
    Setting {
        key: "voice-sound-fork",
        env: None,
        kind: Kind::Choice {
            choices: &["tick", "woodblock", "drop", "marimba", "bubble", "off"],
            default: "tick",
            ignore_case: false,
        },
        summary: "Sound while the pointer moves across the forks of the voice choice card, or off",
    },
    Setting {
        key: "voice-fork-frame",
        env: None,
        kind: Kind::Choice {
            choices: &["blink", "slow", "fast", "steady", "off"],
            default: "blink",
            ignore_case: false,
        },
        summary: "Frame around the fork column under the pointer: blinking (blink, slow, fast), steady, or off",
    },
    Setting {
        key: "voice-fork-frame-color",
        env: None,
        kind: Kind::Choice {
            choices: &["yellow", "green", "blue", "red", "white"],
            default: "yellow",
            ignore_case: false,
        },
        summary: "Color of the frame around the fork column under the pointer",
    },
    Setting {
        key: "voice-fork-homophone",
        env: None,
        kind: Kind::Choice {
            choices: ON_OFF,
            default: "off",
            ignore_case: true,
        },
        summary: "Clicking a homophone reading on the voice choice card also picks it at the other unpicked places (on, off)",
    },
    Setting {
        key: "voice-fork-prechain",
        env: None,
        kind: Kind::Choice {
            choices: ON_OFF,
            default: "on",
            ignore_case: true,
        },
        summary: "The voice choice card chains the forks it is sure of in advance, with one card in ten left as a comparison (on, off)",
    },
    Setting {
        key: "voice-sound-volume",
        env: None,
        kind: Kind::Choice {
            choices: &["low", "medium", "high"],
            default: "medium",
            ignore_case: false,
        },
        summary: "Volume of the notification sound",
    },
    Setting {
        key: "toolbar",
        env: None,
        kind: Kind::Choice {
            choices: ON_OFF,
            default: "on",
            ignore_case: true,
        },
        summary: "Floating toolbar (on, off)",
    },
    Setting {
        key: "symbol-width",
        env: None,
        kind: Kind::Choice {
            choices: &["half", "full"],
            default: "half",
            ignore_case: true,
        },
        summary: "Symbol width: half (half-width) or full (full-width)",
    },
    Setting {
        key: "punctuation",
        env: None,
        kind: Kind::Choice {
            choices: &["english", "chinese"],
            default: "english",
            ignore_case: true,
        },
        summary: "Punctuation style: english (English punctuation) or chinese (Chinese punctuation)",
    },
    Setting {
        key: "mode-switch-key",
        env: None,
        kind: Kind::Choice {
            choices: &["shift", "off"],
            default: "shift",
            ignore_case: true,
        },
        summary: "Key that switches between Chinese and English mode when tapped on its own: shift, or off",
    },
    Setting {
        key: "candidate-ui",
        env: None,
        kind: Kind::Choice {
            choices: &["custom", "system"],
            default: "custom",
            ignore_case: false,
        },
        summary: "Pinyin candidate window: custom uses Pinshuo's own candidate card; system uses only the one built into the IME framework",
    },
    Setting {
        key: "candidate-theme",
        env: None,
        kind: Kind::Theme,
        summary: "Colour theme of the candidate card, the toolbar and the settings panel: system follows the OS, or a built-in or custom theme id (custom themes are <id>.json files in the themes folder of the config directory, picked up without a restart; decision 0073)",
    },
    Setting {
        key: "candidate-scheme",
        env: None,
        kind: Kind::Choice {
            choices: &["auto", "light", "dark"],
            default: "auto",
            ignore_case: false,
        },
        summary: "Light or dark mode of the candidate card: auto follows the system",
    },
    Setting {
        key: "speech-engines",
        env: Some("PINSHUO_SPEECH_ENGINES"),
        kind: Kind::Engines { speech: true },
        summary: "Preference for speech recognition engines, e.g. doubao,sensevoice; empty means all engines configured in the Gateway",
    },
    Setting {
        key: "speech-engines-continuous",
        env: Some("PINSHUO_SPEECH_ENGINES_CONTINUOUS"),
        kind: Kind::Engines { speech: true },
        summary: "Speech engines for continuous (tap to record) dictation only; empty means the same as speech-engines (decision 0080)",
    },
    Setting {
        key: "pinyin-engines",
        env: Some("PINSHUO_PINYIN_ENGINES"),
        kind: Kind::Engines { speech: false },
        summary: "Preference for pinyin backends, e.g. doubao,wanxiang; empty means all pinyin backends configured in the Gateway",
    },
    PINYIN_FUSION,
    PINYIN_FUSION_WEIGHTS,
    PINYIN_LEXICON,
    PINYIN_LEXICON_INJECT,
    PINYIN_LEXICON_CORRECT,
    PINYIN_CONTEXT_RERANK,
    ENGINE_RESTART_TIMES,
    ENGINE_RESTART_ENGINES,
    VOICE_POSTPROCESS,
    VOICE_POSTPROCESS_SPACING,
    VOICE_POSTPROCESS_NUMBERS,
    VOICE_POSTPROCESS_FILLERS,
    VOICE_TRANSLATE,
    VOICE_TRANSLATE_DIRECTIONS,
    VOICE_TRANSLATE_ENABLED,
    VOICE_TRANSLATE_PROVIDER,
    VOICE_TRANSLATE_AZURE_ENDPOINT,
    VOICE_TRANSLATE_GOOGLE_ENDPOINT,
    VOICE_TRANSLATE_AZURE_REGION,
    VOICE_TRANSLATE_AZURE_KEY,
    OTEL_ENABLED,
    OTEL_ENDPOINT,
    OTEL_HEADERS,
    AUDIO_INPUT_DEVICE,
    TAP_DECISION_LOG,
    TAP_AUDIO_RETENTION,
    TAP_EVAL_CORPUS,
    TAP_OUTCOME_STATS,
    IMAGES,
    IMAGES_PREFIX,
    IMAGES_KEYWORDS,
    IMAGES_MAX,
    IMAGES_RESTORE_MS,
];

/// Finds a setting by name.
pub fn find(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

/// Where the effective value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The file has a valid value.
    File,
    /// No file, or the file is empty.
    Default,
    /// The file has content that is not recognized; the frontend uses the default.
    InvalidFile,
}

/// The current value of a setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effective {
    /// Effective value (canonical form; lists are joined with commas, and an empty list is an empty string).
    pub value: String,
    pub source: Source,
}

/// Separator for engine IDs, matching the frontend's `speech_engines`/`pinyin_engines`.
fn is_engine_separator(c: char) -> bool {
    c == ',' || c == '+' || c.is_whitespace()
}

fn valid_engine_id(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Splits an engine list: returns valid IDs (de-duplicated, order kept) and the invalid words that were dropped.
fn split_engines(text: &str, speech: bool) -> (Vec<String>, Vec<String>) {
    let mut ids: Vec<String> = Vec::new();
    let mut bad = Vec::new();
    for token in text.split(is_engine_separator).filter(|t| !t.is_empty()) {
        if !valid_engine_id(token) {
            bad.push(token.to_string());
            continue;
        }
        let id = if speech && token == "local" {
            "sensevoice"
        } else {
            token
        };
        if !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_string());
        }
    }
    (ids, bad)
}

fn first_word(text: &str) -> Option<&str> {
    text.split_whitespace().next()
}

impl Setting {
    /// Whether the value is a secret (an API key): the command line does not echo it back after `set`, and takes it from standard input when asked (decision 0069).
    pub fn is_secret(&self) -> bool {
        self.key == VOICE_TRANSLATE_AZURE_KEY.key || self.key == OTEL_HEADERS.key
    }

    /// Text of the default value (for lists and free text the default is an empty string).
    pub fn default_value(&self) -> &'static str {
        match self.kind {
            Kind::Choice { default, .. } | Kind::Word { default } => default,
            Kind::Text | Kind::Apps | Kind::Line | Kind::Engines { .. } | Kind::Times | Kind::Weights => "",
            Kind::Keys => "Return",
            Kind::Direction => translate::OFF,
            Kind::Directions => translate::DEFAULT_DIRECTIONS,
            Kind::Theme => themes::SYSTEM,
        }
    }

    /// Description of valid forms, used in error messages and by `config list`.
    pub fn expected(&self) -> String {
        match self.kind {
            Kind::Choice { choices, .. } => format!("one of {}", choices.join(", ")),
            Kind::Word { .. } => "a word without whitespace".to_string(),
            Kind::Text => "comma-separated screen numbers or output names (one line)".to_string(),
            Kind::Apps => "comma-separated program identifiers (one line), case-insensitive".to_string(),
            Kind::Line => "single-line text".to_string(),
            Kind::Engines { .. } => {
                "engine ID list, separated by commas, plus signs or whitespace; IDs contain only letters, digits, _ and -".to_string()
            }
            Kind::Direction => format!(
                "off, or one direction <source>-<target> such as zh-en (languages: {})",
                translate::LANGUAGES.iter().map(|l| l.code).collect::<Vec<_>>().join(", ")
            ),
            Kind::Directions => format!(
                "comma-separated directions <source>-<target> such as zh-en,en-zh (languages: {}); at least one",
                translate::LANGUAGES.iter().map(|l| l.code).collect::<Vec<_>>().join(", ")
            ),
            Kind::Weights => format!("engine=number pairs such as wanxiang=2,doubao=1 (number from {MIN_WEIGHT} to {MAX_WEIGHT}; each engine once)"),
            Kind::Times => format!("local time HH:MM, comma-separated, up to {MAX_TIMES} (e.g. 04:00,16:30)"),
            Kind::Keys => format!("none, or up to {MAX_STOP_KEYS} X11 key names separated by commas, e.g. Return,space,F9"),
            Kind::Theme => format!(
                "{}, a built-in theme ({}), or the id of a custom theme file <id>.json in the {} folder of the config directory",
                themes::SYSTEM,
                themes::BUILTIN_IDS.join(", "),
                themes::DIR_NAME
            ),
        }
    }

    /// File contents → current value. `None` means no file.
    pub fn effective(&self, file_text: Option<&str>) -> Effective {
        let default = |source| Effective {
            value: self.default_value().to_string(),
            source,
        };
        let Some(text) = file_text else {
            return default(Source::Default);
        };
        match self.kind {
            Kind::Choice {
                choices,
                ignore_case,
                ..
            } => match first_word(text) {
                None => default(Source::Default),
                Some(word) => {
                    let hit = choices.iter().find(|c| {
                        if ignore_case {
                            c.eq_ignore_ascii_case(word)
                        } else {
                            **c == word
                        }
                    });
                    match hit {
                        Some(c) => Effective {
                            value: (*c).to_string(),
                            source: Source::File,
                        },
                        None => default(Source::InvalidFile),
                    }
                }
            },
            Kind::Word { .. } => match first_word(text) {
                None => default(Source::Default),
                Some(word) => Effective {
                    value: word.to_string(),
                    source: Source::File,
                },
            },
            Kind::Theme => match first_word(text) {
                None => default(Source::Default),
                Some(word) if word == themes::SYSTEM || themes::valid_id(word) => Effective {
                    value: word.to_string(),
                    source: Source::File,
                },
                Some(_) => default(Source::InvalidFile),
            },
            Kind::Line => match text.trim() {
                "" => default(Source::Default),
                line if line.contains(char::is_control) => default(Source::InvalidFile),
                line => Effective {
                    value: line.to_owned(),
                    source: Source::File,
                },
            },
            Kind::Text | Kind::Apps => {
                let value = normalize_text(text);
                if value.is_empty() {
                    default(Source::Default)
                } else {
                    Effective {
                        value,
                        source: Source::File,
                    }
                }
            }
            Kind::Direction => match first_word(text) {
                None => default(Source::Default),
                Some(word) if word.eq_ignore_ascii_case(translate::OFF) => Effective { value: translate::OFF.to_string(), source: Source::File },
                Some(word) => match translate::parse_direction(word) {
                    Some(direction) => Effective { value: direction.code(), source: Source::File },
                    None => default(Source::InvalidFile),
                },
            },
            Kind::Directions => {
                let (found, bad) = translate::parse_directions(text);
                if found.is_empty() {
                    default(if bad.is_empty() { Source::Default } else { Source::InvalidFile })
                } else {
                    Effective { value: translate::join(&found), source: Source::File }
                }
            }
            Kind::Times => {
                let (times, bad) = split_times(text);
                // Lenient on read: recognized times are used; only if none are recognized is the default used (and the file is marked bad).
                if times.is_empty() {
                    default(if bad.is_empty() {
                        Source::Default
                    } else {
                        Source::InvalidFile
                    })
                } else {
                    Effective {
                        value: times.join(","),
                        source: Source::File,
                    }
                }
            }
            Kind::Keys => {
                if first_word(text).is_some_and(|word| word.eq_ignore_ascii_case(NO_KEYS)) {
                    return Effective { value: NO_KEYS.to_string(), source: Source::File };
                }
                let (keys, bad) = split_keys(text);
                if keys.is_empty() {
                    default(if bad.is_empty() { Source::Default } else { Source::InvalidFile })
                } else {
                    Effective { value: keys.join(","), source: Source::File }
                }
            }
            Kind::Weights => {
                let (weights, bad) = parse_weights(text);
                if weights.is_empty() {
                    default(if bad.is_empty() { Source::Default } else { Source::InvalidFile })
                } else {
                    Effective { value: join_weights(&weights), source: Source::File }
                }
            }
            Kind::Engines { speech } => {
                let (ids, bad) = split_engines(text, speech);
                if ids.is_empty() {
                    default(if bad.is_empty() {
                        Source::Default
                    } else {
                        Source::InvalidFile
                    })
                } else {
                    Effective {
                        value: ids.join(","),
                        source: Source::File,
                    }
                }
            }
        }
    }

    /// Validates the user's value and returns the canonical form to write to the file (without the newline).
    pub fn normalize(&self, input: &str) -> Result<String, ConfigError> {
        let bad = |this: &Setting| ConfigError::InvalidValue {
            key: this.key,
            value: input.to_string(),
            expected: this.expected(),
        };
        match self.kind {
            Kind::Choice {
                choices,
                ignore_case,
                ..
            } => {
                let word = input.trim();
                choices
                    .iter()
                    .find(|c| {
                        if ignore_case {
                            c.eq_ignore_ascii_case(word)
                        } else {
                            **c == word
                        }
                    })
                    .map(|c| (*c).to_string())
                    .ok_or_else(|| bad(self))
            }
            Kind::Theme => {
                let word = input.trim();
                if word == themes::SYSTEM || themes::valid_id(word) {
                    Ok(word.to_string())
                } else {
                    Err(bad(self))
                }
            }
            Kind::Word { .. } => {
                let word = input.trim();
                if word.is_empty() || word.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    Err(bad(self))
                } else {
                    Ok(word.to_string())
                }
            }
            Kind::Line => {
                if input.contains(char::is_control) || input.trim().is_empty() {
                    return Err(bad(self));
                }
                Ok(input.trim().to_owned())
            }
            Kind::Text | Kind::Apps => {
                if input.contains(['\n', '\r']) {
                    return Err(bad(self));
                }
                let value = normalize_text(input);
                if value.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(value)
                }
            }
            Kind::Direction => {
                let word = input.trim();
                if word.eq_ignore_ascii_case(translate::OFF) {
                    Ok(translate::OFF.to_string())
                } else {
                    translate::parse_direction(word).map(|d| d.code()).ok_or_else(|| bad(self))
                }
            }
            Kind::Directions => {
                let (found, invalid) = translate::parse_directions(input);
                if found.is_empty() || !invalid.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(translate::join(&found))
                }
            }
            Kind::Times => {
                let (times, invalid) = split_times(input);
                if times.is_empty() || !invalid.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(times.join(","))
                }
            }
            Kind::Keys => {
                if input.trim().eq_ignore_ascii_case(NO_KEYS) {
                    return Ok(NO_KEYS.to_string());
                }
                let (keys, invalid) = split_keys(input);
                if keys.is_empty() || !invalid.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(keys.join(","))
                }
            }
            Kind::Weights => {
                let (weights, invalid) = parse_weights(input);
                if weights.is_empty() || !invalid.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(join_weights(&weights))
                }
            }
            Kind::Engines { speech } => {
                let (ids, invalid) = split_engines(input, speech);
                if ids.is_empty() || !invalid.is_empty() {
                    Err(bad(self))
                } else {
                    Ok(ids.join(","))
                }
            }
        }
    }
}

/// The value of `Kind::Keys` that means no key.
pub const NO_KEYS: &str = "none";

/// Key list: returns the key names (de-duplicated, order kept, `Enter` written as `Return`) and the invalid items. A name is ASCII letters, digits and `_`, as X11 key names are;
/// keys beyond [`MAX_STOP_KEYS`] count as invalid. Whether a name is a real key is only known to the frontend, which ignores one it cannot resolve.
fn split_keys(text: &str) -> (Vec<String>, Vec<String>) {
    let mut keys: Vec<String> = Vec::new();
    let mut invalid = Vec::new();
    for item in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|i| !i.is_empty()) {
        if !item.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || item.eq_ignore_ascii_case(NO_KEYS) {
            invalid.push(item.to_string());
            continue;
        }
        let name = if item.eq_ignore_ascii_case("enter") { "Return" } else { item };
        if keys.iter().any(|seen| seen == name) {
            continue;
        }
        if keys.len() < MAX_STOP_KEYS {
            keys.push(name.to_string());
        } else {
            invalid.push(item.to_string());
        }
    }
    (keys, invalid)
}

/// Splits a weights list: returns the valid `(engine, weight)` pairs (the first of a repeated engine, order kept) and the invalid items (a repeat counts as invalid).
/// An item is `<engine>=<number>`; the engine is an ID, the number is finite and in `MIN_WEIGHT..=MAX_WEIGHT`.
pub fn parse_weights(text: &str) -> (Vec<(String, f64)>, Vec<String>) {
    let mut pairs: Vec<(String, f64)> = Vec::new();
    let mut invalid = Vec::new();
    for item in text.split(is_engine_separator).filter(|t| !t.is_empty()) {
        let parsed = item.split_once('=').and_then(|(id, number)| {
            let weight: f64 = number.parse().ok()?;
            (valid_engine_id(id) && weight.is_finite() && (MIN_WEIGHT..=MAX_WEIGHT).contains(&weight)).then(|| (id.to_string(), weight))
        });
        match parsed {
            Some((id, _)) if pairs.iter().any(|(seen, _)| *seen == id) => invalid.push(item.to_string()),
            Some(pair) => pairs.push(pair),
            None => invalid.push(item.to_string()),
        }
    }
    (pairs, invalid)
}

/// The canonical text of a weights list: `engine=number` joined by commas, the number in its shortest form (`2`, `0.5`).
pub fn join_weights(weights: &[(String, f64)]) -> String {
    weights.iter().map(|(id, weight)| format!("{id}={weight}")).collect::<Vec<_>>().join(",")
}

/// Time list: comma- or whitespace-separated `H:MM` / `HH:MM`. Returns (the ascending, de-duplicated list in canonical `HH:MM` form, and the invalid items).
/// Valid times beyond [`MAX_TIMES`] count as invalid (rejected on write; on read the Gateway only takes the first few).
fn split_times(text: &str) -> (Vec<String>, Vec<String>) {
    let mut minutes: Vec<u16> = Vec::new();
    let mut invalid = Vec::new();
    for item in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|i| !i.is_empty())
    {
        let parsed = item.split_once(':').and_then(|(hour, minute)| {
            if hour.is_empty() || hour.len() > 2 || minute.len() != 2 {
                return None;
            }
            let (hour, minute) = (hour.parse::<u16>().ok()?, minute.parse::<u16>().ok()?);
            (hour < 24 && minute < 60).then_some(hour * 60 + minute)
        });
        match parsed {
            Some(value) => minutes.push(value),
            None => invalid.push(item.to_string()),
        }
    }
    minutes.sort_unstable();
    minutes.dedup();
    if minutes.len() > MAX_TIMES {
        invalid.extend(
            minutes
                .split_off(MAX_TIMES)
                .iter()
                .map(|m| format!("{:02}:{:02}", m / 60, m % 60)),
        );
    }
    let times = minutes
        .iter()
        .map(|m| format!("{:02}:{:02}", m / 60, m % 60))
        .collect();
    (times, invalid)
}

/// Comma-separated free text: trims the ends, drops empty items, and joins with commas.
fn normalize_text(text: &str) -> String {
    text.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// A settings file in the config directory.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Uses the config directory from the process environment (see [`paths::config_dir`]).
    pub fn from_env() -> Result<Self, ConfigError> {
        paths::config_dir()
            .map(Self::new)
            .ok_or(ConfigError::NoDirectory {
                what: "config directory",
                hint: "set XDG_CONFIG_HOME or HOME (APPDATA on Windows), or specify with --config-dir",
            })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, setting: &Setting) -> PathBuf {
        self.dir.join(setting.key)
    }

    /// File contents; returns `None` if there is no file. Invalid UTF-8 is read with replacement characters (settings files are text).
    pub fn read_raw(&self, setting: &Setting) -> Result<Option<String>, ConfigError> {
        match fs::read(self.path(setting)) {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(ConfigError::Io {
                path: self.path(setting),
                source,
            }),
        }
    }

    /// Current value.
    pub fn get(&self, setting: &Setting) -> Result<Effective, ConfigError> {
        let found = setting.effective(self.read_raw(setting)?.as_deref());
        // A theme whose file was removed (or no longer parses) reads as the default, as the UI helper treats it (decision 0073).
        if matches!(setting.kind, Kind::Theme) && found.source == Source::File && !themes::Catalog::new(Some(&self.dir)).accepts(&found.value) {
            return Ok(Effective { value: setting.default_value().to_string(), source: Source::InvalidFile });
        }
        Ok(found)
    }

    /// The theme catalog of this config directory: built-in themes plus the files in its theme folder (decision 0073).
    pub fn themes(&self) -> themes::Catalog {
        themes::Catalog::new(Some(&self.dir))
    }

    /// Validates, writes, and returns the canonical form written.
    pub fn set(&self, setting: &Setting, input: &str) -> Result<String, ConfigError> {
        let value = setting.normalize(input)?;
        // The address of a translation service is a URL the Gateway will call: the page and the command line refuse anything else (decision 0069).
        if (setting.key == VOICE_TRANSLATE_AZURE_ENDPOINT.key || setting.key == VOICE_TRANSLATE_GOOGLE_ENDPOINT.key) && !(value.starts_with("https://") || value.starts_with("http://")) {
            return Err(ConfigError::InvalidValue { key: setting.key, value: input.to_string(), expected: "an address starting with http:// or https://".to_string() });
        }
        // The exporter has no TLS (decision 0087).
        if setting.key == OTEL_ENDPOINT.key && !value.starts_with("http://") {
            return Err(ConfigError::InvalidValue { key: setting.key, value: input.to_string(), expected: "an address starting with http://".to_string() });
        }
        // The current direction is `off` or one entry of the list (decision 0066 item 2).
        if setting.key == VOICE_TRANSLATE.key && value != translate::OFF {
            let list = self.get(&VOICE_TRANSLATE_DIRECTIONS)?.value;
            if !list.split(',').any(|entry| entry == value) {
                return Err(ConfigError::InvalidValue {
                    key: setting.key,
                    value: input.to_string(),
                    expected: format!("off, or one of the directions in voice-translate-directions ({list})"),
                });
            }
        }
        // A theme must exist when it is chosen (decision 0073); it may disappear later, and then reads as the default.
        if matches!(setting.kind, Kind::Theme) {
            let catalog = self.themes();
            if !catalog.accepts(&value) {
                let ids: Vec<&str> = std::iter::once(themes::SYSTEM).chain(catalog.themes().iter().map(|t| t.id.as_str())).collect();
                return Err(ConfigError::InvalidValue { key: setting.key, value: input.to_string(), expected: format!("one of {}", ids.join(", ")) });
            }
        }
        if setting.is_secret() {
            crate::write_atomic_private(&self.path(setting), &format!("{value}\n"))?;
        } else {
            crate::write_atomic(&self.path(setting), &format!("{value}\n"))?;
        }
        Ok(value)
    }

    /// The direction voice translation is set to, or `None` for off. A `voice-translate` that is not in `voice-translate-directions` (the list was shortened after the choice was written) counts as off:
    /// what the frontend and the Gateway read is this, never the raw value (decision 0066 item 2).
    pub fn translate_direction(&self) -> Result<Option<translate::Direction>, ConfigError> {
        let current = self.get(&VOICE_TRANSLATE)?.value;
        let Some(direction) = translate::parse_direction(&current) else {
            return Ok(None);
        };
        let (list, _) = translate::parse_directions(&self.get(&VOICE_TRANSLATE_DIRECTIONS)?.value);
        Ok(list.contains(&direction).then_some(direction))
    }

    /// Deletes the file, returning to the default. Returns `true` if there was a file.
    pub fn unset(&self, setting: &Setting) -> Result<bool, ConfigError> {
        match fs::remove_file(self.path(setting)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(ConfigError::Io {
                path: self.path(setting),
                source,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(key: &str) -> &'static Setting {
        find(key).unwrap()
    }

    #[test]
    fn stop_keys_are_a_short_list_of_key_names() {
        let keys = VOICE_STOP_KEYS;
        assert_eq!(keys.effective(None).value, "Return");
        assert_eq!(keys.effective(Some("\n")).value, "Return");
        assert_eq!(keys.effective(Some("none\n")).value, "none");
        assert_eq!(keys.normalize("Enter, space F9,space").unwrap(), "Return,space,F9");
        assert_eq!(keys.normalize("None").unwrap(), "none");
        for bad in ["", "Ctrl+Return", "Return,none", "F1,F2,F3,F4,F5,F6,F7,F8,F9,F10"] {
            assert!(keys.normalize(bad).is_err(), "{bad}");
        }
        assert_eq!(keys.normalize("F1,F2,F3,F4,F5,F6,F7,F8,F9").unwrap().split(',').count(), MAX_STOP_KEYS);
        // A hand-written file with too many keys keeps the first ones.
        assert_eq!(keys.effective(Some("F1 F2 F3 F4 F5 F6 F7 F8 F9 F10")).value.split(',').count(), MAX_STOP_KEYS);
    }

    #[test]
    fn keys_are_unique_and_defaults_are_legal() {
        for (i, a) in SETTINGS.iter().enumerate() {
            for b in &SETTINGS[i + 1..] {
                assert_ne!(a.key, b.key);
            }
            if let Kind::Choice {
                choices, default, ..
            } = a.kind
            {
                // An empty default is "not chosen": it is never written and the reader falls back to gateway.toml.
                assert!(default.is_empty() || choices.contains(&default), "the default of {} is not one of the choices", a.key);
            }
        }
    }

    #[test]
    fn the_theme_setting_takes_builtin_and_custom_ids_that_exist() {
        // Decision 0073: built-in ids always, a custom id only while its file is in the theme folder.
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let theme = s("candidate-theme");
        assert_eq!(store.get(theme).unwrap().value, "system");
        assert_eq!(store.set(theme, " amber ").unwrap(), "amber");
        assert!(store.set(theme, "nord").is_err(), "no such file yet");
        assert!(store.set(theme, "Nord").is_err() && store.set(theme, "").is_err() && store.set(theme, "a b").is_err());
        let folder = crate::themes::themes_dir(dir.path());
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("nord.json"), r##"{"name": "北极", "dark": {"surface": "#2e3440", "text": "#eceff4", "accent": "#88c0d0"}, "light": {"surface": "#eceff4", "text": "#2e3440", "accent": "#5e81ac"}}"##).unwrap();
        assert_eq!(store.set(theme, "nord").unwrap(), "nord");
        assert_eq!((store.get(theme).unwrap().value.as_str(), store.get(theme).unwrap().source), ("nord", Source::File));
        std::fs::remove_file(folder.join("nord.json")).unwrap();
        let gone = store.get(theme).unwrap();
        assert_eq!((gone.value.as_str(), gone.source), ("system", Source::InvalidFile), "a removed theme reads as the default");
        let err = store.set(theme, "nord").unwrap_err().to_string();
        assert!(err.contains("dai") && err.contains("system"), "{err}");
        assert!(theme.expected().contains("themes folder"));
    }

    #[test]
    fn the_pinyin_shaping_settings_round_trip_and_refuse_bad_values() {
        // Decision 0072, F9: five settings, each with a default, a canonical written form and a refusal of anything outside its choices.
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let defaults = [
            (&PINYIN_FUSION, "coverage-majority", "rrf"),
            (&PINYIN_LEXICON, "on", "off"),
            (&PINYIN_LEXICON_INJECT, "full", "prefix"),
            (&PINYIN_LEXICON_CORRECT, "on", "off"),
            (&PINYIN_CONTEXT_RERANK, "on", "off"),
        ];
        for (setting, default, other) in defaults {
            assert!(find(setting.key).is_some(), "{} is in the table", setting.key);
            let first = store.get(setting).unwrap();
            assert_eq!((first.value.as_str(), first.source), (default, Source::Default), "{}", setting.key);
            assert!(store.set(setting, "no-such-value").is_err(), "{}", setting.key);
            assert!(store.set(setting, "").is_err(), "{}", setting.key);
            assert_eq!(store.get(setting).unwrap().source, Source::Default, "a refused value writes nothing: {}", setting.key);
            let shouted = other.to_uppercase();
            assert_eq!(store.set(setting, &format!(" {shouted} ")).unwrap(), other, "{}", setting.key);
            let now = store.get(setting).unwrap();
            assert_eq!((now.value.as_str(), now.source), (other, Source::File), "{}", setting.key);
            assert!(store.unset(setting).unwrap());
            assert_eq!(store.get(setting).unwrap().source, Source::Default, "{}", setting.key);
        }
        // Every strategy name in the list is accepted, and the first is the default.
        assert_eq!(PINYIN_FUSION_STRATEGIES[0], "coverage-majority");
        for name in PINYIN_FUSION_STRATEGIES {
            assert_eq!(store.set(&PINYIN_FUSION, name).unwrap(), *name);
        }
    }

    #[test]
    fn the_fusion_weights_are_engine_number_pairs_in_a_range() {
        // Decision 0072: `engine=number`, the number in 0.1..=10, each engine once; reading is lenient, writing strict.
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        assert!(find("pinyin-fusion-weights").is_some());
        let first = store.get(&PINYIN_FUSION_WEIGHTS).unwrap();
        assert_eq!((first.value.as_str(), first.source), ("", Source::Default));
        for bad in ["", "wanxiang", "wanxiang=", "wanxiang=x", "wanxiang=0", "wanxiang=0.05", "wanxiang=11", "wanxiang=NaN", "wanxiang=inf", "=2", "wan xiang=2", "wanxiang=1,wanxiang=2", "wanxiang=2,doubao"] {
            assert!(store.set(&PINYIN_FUSION_WEIGHTS, bad).is_err(), "{bad:?}");
        }
        assert_eq!(store.get(&PINYIN_FUSION_WEIGHTS).unwrap().source, Source::Default, "a refused value writes nothing");
        assert_eq!(store.set(&PINYIN_FUSION_WEIGHTS, " wanxiang=2.0 + doubao=0.50  rime-frost=10 ").unwrap(), "wanxiang=2,doubao=0.5,rime-frost=10");
        let now = store.get(&PINYIN_FUSION_WEIGHTS).unwrap();
        assert_eq!((now.value.as_str(), now.source), ("wanxiang=2,doubao=0.5,rime-frost=10", Source::File));
        // Lenient on read: the valid entries stay, the first of a repeated engine wins, and a file with nothing valid is the default.
        let (pairs, bad) = parse_weights("a=2,b=zz,a=3,c=0.5");
        assert_eq!(pairs, vec![("a".to_string(), 2.0), ("c".to_string(), 0.5)]);
        assert_eq!(bad, vec!["b=zz".to_string(), "a=3".to_string()]);
        assert_eq!(PINYIN_FUSION_WEIGHTS.effective(Some("zz")).source, Source::InvalidFile);
        assert!(store.unset(&PINYIN_FUSION_WEIGHTS).unwrap());
    }

    #[test]
    fn the_translation_service_settings_defer_when_absent_and_the_key_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        // Absent: every one of them is the default and says so, which is how the Gateway knows to defer to gateway.toml.
        for setting in [&VOICE_TRANSLATE_ENABLED, &VOICE_TRANSLATE_PROVIDER, &VOICE_TRANSLATE_AZURE_ENDPOINT, &VOICE_TRANSLATE_GOOGLE_ENDPOINT, &VOICE_TRANSLATE_AZURE_REGION, &VOICE_TRANSLATE_AZURE_KEY] {
            assert_eq!(store.get(setting).unwrap().source, Source::Default, "{}", setting.key);
        }
        assert_eq!(store.get(&VOICE_TRANSLATE_PROVIDER).unwrap().value, "", "there is no default service");
        assert!(store.set(&VOICE_TRANSLATE_PROVIDER, "deepl").is_err(), "only the named services exist");
        assert!(store.set(&VOICE_TRANSLATE_PROVIDER, "").is_err(), "not choosing is deleting the file, not writing an empty one");
        assert_eq!(store.set(&VOICE_TRANSLATE_PROVIDER, " Azure ").unwrap(), "azure");
        assert_eq!(store.set(&VOICE_TRANSLATE_ENABLED, "ON").unwrap(), "on");
        assert!(store.set(&VOICE_TRANSLATE_AZURE_ENDPOINT, "ftp://example.com").is_err(), "the page and the command line refuse the same addresses");
        assert!(store.set(&VOICE_TRANSLATE_GOOGLE_ENDPOINT, "example.com/translate").is_err());
        assert_eq!(store.set(&VOICE_TRANSLATE_AZURE_ENDPOINT, " https://api.translator.azure.cn ").unwrap(), "https://api.translator.azure.cn");
        assert_eq!(store.set(&VOICE_TRANSLATE_GOOGLE_ENDPOINT, "http://127.0.0.1:8080/translate_a/single").unwrap(), "http://127.0.0.1:8080/translate_a/single");
        assert_eq!(store.get(&VOICE_TRANSLATE_AZURE_ENDPOINT).unwrap().value, "https://api.translator.azure.cn", "each service keeps its own address");
        assert_eq!(store.set(&VOICE_TRANSLATE_AZURE_REGION, "westus2").unwrap(), "westus2");
        assert!(store.set(&VOICE_TRANSLATE_AZURE_REGION, "west us").is_err());
        // The key is one line, kept as typed (inside), and the page can read it back.
        assert_eq!(store.set(&VOICE_TRANSLATE_AZURE_KEY, "  k3y 123  ").unwrap(), "k3y 123");
        assert!(store.set(&VOICE_TRANSLATE_AZURE_KEY, "a\nb").is_err());
        assert_eq!(store.get(&VOICE_TRANSLATE_AZURE_KEY).unwrap().value, "k3y 123");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |name: &str| std::fs::metadata(dir.path().join(name)).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode("voice-translate-azure-key"), 0o600, "a secret is readable by its owner only");
            store.set(&VOICE_TRANSLATE_AZURE_KEY, "second").unwrap();
            assert_eq!(mode("voice-translate-azure-key"), 0o600, "also when it is replaced");
            assert_ne!(mode("voice-translate-provider"), 0o600, "the other files are as before");
        }
        assert!(store.unset(&VOICE_TRANSLATE_AZURE_KEY).unwrap());
        assert_eq!(store.get(&VOICE_TRANSLATE_AZURE_KEY).unwrap().source, Source::Default);
    }

    #[test]
    fn the_translation_direction_is_off_or_one_direction() {
        let d = s("voice-translate");
        assert_eq!(d.effective(None), Effective { value: "off".into(), source: Source::Default });
        assert_eq!(d.effective(Some(" ZH-EN \n")).value, "zh-en");
        assert_eq!(d.effective(Some("OFF")).value, "off");
        let junk = d.effective(Some("fr-en"));
        assert_eq!((junk.value.as_str(), junk.source), ("off", Source::InvalidFile));
        assert_eq!(d.normalize(" En-ZH ").unwrap(), "en-zh");
        assert_eq!(d.normalize("Off").unwrap(), "off");
        for bad in ["", "zh", "zh-zh", "fr-en", "zh-en,en-zh", "on"] {
            assert!(d.normalize(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn the_direction_list_reads_loosely_and_writes_strictly() {
        let l = s("voice-translate-directions");
        assert_eq!(l.effective(None), Effective { value: "zh-en,en-zh".into(), source: Source::Default });
        assert_eq!(l.effective(Some("en-zh\n")).value, "en-zh");
        assert_eq!(l.effective(Some("EN-ZH, fr-en, en-zh zh-en")).value, "en-zh,zh-en", "valid entries kept, repeats merged, the rest dropped");
        let junk = l.effective(Some("fr-en"));
        assert_eq!((junk.value.as_str(), junk.source), ("zh-en,en-zh", Source::InvalidFile));
        assert_eq!(l.normalize("en-zh, zh-en").unwrap(), "en-zh,zh-en");
        assert_eq!(l.normalize("zh-en, zh-en").unwrap(), "zh-en");
        for bad in ["", "off", "zh-en,fr-en", "zh-zh"] {
            assert!(l.normalize(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn the_current_direction_must_be_in_the_list_and_counts_as_off_when_it_is_not_any_more() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        assert_eq!(store.translate_direction().unwrap(), None, "off by default");
        assert_eq!(store.set(&VOICE_TRANSLATE, "zh-en").unwrap(), "zh-en", "the default list holds both directions");
        assert_eq!(store.translate_direction().unwrap().unwrap().code(), "zh-en");
        store.set(&VOICE_TRANSLATE_DIRECTIONS, "en-zh").unwrap();
        assert_eq!(store.translate_direction().unwrap(), None, "zh-en was shortened out of the list");
        assert!(store.set(&VOICE_TRANSLATE, "zh-en").is_err(), "a direction that is not in the list cannot be chosen");
        assert_eq!(store.get(&VOICE_TRANSLATE).unwrap().value, "zh-en", "the failed write changed nothing");
        assert_eq!(store.set(&VOICE_TRANSLATE, "off").unwrap(), "off");
        assert_eq!(store.set(&VOICE_TRANSLATE, "en-zh").unwrap(), "en-zh");
        assert_eq!(store.translate_direction().unwrap().unwrap().code(), "en-zh");
        // A file the person edited by hand is read as loosely as the settings are.
        std::fs::write(dir.path().join("voice-translate"), "EN-ZH\n").unwrap();
        assert_eq!(store.translate_direction().unwrap().unwrap().code(), "en-zh");
        std::fs::write(dir.path().join("voice-translate"), "garbage\n").unwrap();
        assert_eq!(store.translate_direction().unwrap(), None);
    }

    #[test]
    fn choice_reads_leniently_and_writes_strictly() {
        let w = s("symbol-width");
        assert_eq!(w.effective(None).source, Source::Default);
        assert_eq!(w.effective(None).value, "half");
        assert_eq!(w.effective(Some("  FULL extra\n")).value, "full");
        assert_eq!(w.effective(Some("   \n")).source, Source::Default);
        let junk = w.effective(Some("wide"));
        assert_eq!(
            (junk.value.as_str(), junk.source),
            ("half", Source::InvalidFile)
        );
        assert_eq!(w.normalize(" Full ").unwrap(), "full");
        assert!(w.normalize("wide").is_err());
        assert!(w.normalize("").is_err());
        // candidate-ui is case-sensitive, matching the frontend.
        let ui = s("candidate-ui");
        assert_eq!(ui.effective(Some("System")).source, Source::InvalidFile);
        assert!(ui.normalize("System").is_err());
        assert_eq!(ui.normalize("system").unwrap(), "system");
    }

    #[test]
    fn engines_parse_like_the_frontend() {
        let sp = s("speech-engines");
        assert_eq!(
            sp.normalize("doubao + local, doubao").unwrap(),
            "doubao,sensevoice"
        );
        assert_eq!(s("pinyin-engines").normalize("local").unwrap(), "local");
        assert!(sp.normalize("").is_err(), "to clear, use unset");
        assert!(sp.normalize("a,b/c").is_err());
        assert_eq!(sp.effective(Some("a b,,a")).value, "a,b");
        assert_eq!(sp.effective(Some("a/b")).source, Source::InvalidFile);
        assert_eq!(sp.effective(None).value, "");
    }

    #[test]
    fn word_and_text_rules() {
        let k = s("voice-key");
        assert_eq!(k.effective(None).value, "Alt_R");
        assert_eq!(k.effective(Some(" Pause x")).value, "Pause");
        assert!(k.normalize("Alt R").is_err());
        assert!(k.normalize("").is_err());
        let scr = s("voice-screen");
        assert_eq!(scr.normalize(" HDMI-A-1 ,, 2 ").unwrap(), "HDMI-A-1,2");
        assert!(scr.normalize("a\nb").is_err());
        assert_eq!(scr.effective(None).value, "");
    }

    #[test]
    fn voice_suffix_blacklist_is_a_normalized_comma_list() {
        let list = s("voice-suffix-blacklist");
        assert_eq!(list.effective(None).value, "");
        assert_eq!(list.normalize(" qq , Telegram,,").unwrap(), "qq,Telegram");
        assert_eq!(list.effective(Some("qq, wechat\n")).value, "qq,wechat");
        assert!(list.normalize("  ").is_err());
        assert!(list.normalize("a\nb").is_err());
    }

    #[test]
    fn voice_suffix_keeps_punctuation_and_internal_spaces() {
        let suffix = s("voice-suffix-text");
        assert_eq!(s("voice-suffix-enabled").effective(None).value, "off");
        assert_eq!(suffix.effective(None).value, "");
        assert_eq!(suffix.effective(Some("　 \n")).value, "");
        let text = "Voice,  拼说";
        assert_eq!(suffix.normalize(&format!(" {text} ")).unwrap(), text);
        assert_eq!(suffix.effective(Some(&format!("{text}\n"))).value, text);
        for bad in ["a\nb", "a\rb", "a\0b"] {
            assert!(suffix.normalize(bad).is_err());
            assert_eq!(suffix.effective(Some(bad)).source, Source::InvalidFile);
        }
    }

    #[test]
    fn restart_times_are_a_normalized_sorted_list() {
        let times = s("engine-restart-times");
        assert_eq!(times.normalize("4:00").unwrap(), "04:00");
        assert_eq!(
            times.normalize("16:30, 04:00 ,04:00").unwrap(),
            "04:00,16:30"
        );
        for bad in [
            "",
            "24:00",
            "12:60",
            "12:5",
            "noon",
            "04:00,xx",
            "01:00,02:00,03:00,04:00,05:00",
        ] {
            assert!(times.normalize(bad).is_err(), "{bad:?}");
        }
        // Lenient on read: recognized values are used; if none are recognized, the default is used.
        assert_eq!(
            times.effective(Some("16:30,xx,4:00\n")).value,
            "04:00,16:30"
        );
        assert_eq!(times.effective(Some("xx\n")).value, "");
        assert_eq!(times.effective(Some("xx\n")).source, Source::InvalidFile);
        assert_eq!(times.effective(None).source, Source::Default);
    }

    #[test]
    fn restart_engines_use_the_engine_list_rules() {
        let engines = s("engine-restart-engines");
        assert_eq!(
            engines.normalize("wanxiang + sensevoice").unwrap(),
            "wanxiang,sensevoice"
        );
        assert!(engines.normalize("bad!").is_err());
        assert_eq!(engines.effective(None).value, "");
    }

    #[test]
    fn store_round_trip_and_unset() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::new(d.path().join("nested/pinshuo"));
        let w = s("punctuation");
        assert_eq!(store.get(w).unwrap().source, Source::Default);
        assert_eq!(store.set(w, "Chinese").unwrap(), "chinese");
        assert_eq!(
            std::fs::read_to_string(store.dir().join("punctuation")).unwrap(),
            "chinese\n"
        );
        assert_eq!(store.get(w).unwrap().value, "chinese");
        assert!(store.set(w, "klingon").is_err());
        assert_eq!(store.get(w).unwrap().value, "chinese", "a rejected value does not change the file");
        assert!(store.unset(w).unwrap());
        assert!(!store.unset(w).unwrap());
        assert_eq!(store.get(w).unwrap().source, Source::Default);
        // No temporary file is left behind.
        let left: Vec<_> = std::fs::read_dir(store.dir()).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// The value tables agree with pinshuo-symbols' parsing and output: the words on both sides must not be defined separately.
    #[test]
    fn symbol_settings_agree_with_the_symbols_crate() {
        use pinshuo_symbols::{PunctStyle, SymbolWidth};
        for word in ["half", "full"] {
            assert_eq!(SymbolWidth::parse(word).word(), word);
            assert!(s("symbol-width").normalize(word).is_ok());
        }
        for word in ["english", "chinese"] {
            assert_eq!(PunctStyle::parse(word).word(), word);
            assert!(s("punctuation").normalize(word).is_ok());
        }
        assert_eq!(s("symbol-width").key, pinshuo_symbols::SYMBOL_WIDTH_FILE);
        assert_eq!(s("punctuation").key, pinshuo_symbols::PUNCTUATION_FILE);
    }
}
