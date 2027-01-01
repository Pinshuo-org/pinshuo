//! Gateway configuration: TOML parsing, field validation and defaults.
//!
//! Rules:
//! - Missing required items (`gateway.listen`, and each backend's `id` and `address`) are an error.
//! - Tuning items (timeouts, intervals, retries) that are omitted use the defaults defined here, and are all listed in `deploy/gateway.example.toml`.
//! - Invalid values (address format, range, duplicate id, no backend) always produce a clear error; they never silently fall back to a default or another transport.
//! - Unknown fields are an error, so a misspelled field name is not silently ignored.

use std::collections::HashSet;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::status::{Hosting, Location};

/// Default timeout of a single request (milliseconds).
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 500;
/// Default timeout for establishing a connection (milliseconds).
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 1000;
/// Default health-check interval (milliseconds).
pub const DEFAULT_HEALTH_INTERVAL_MS: u64 = 1000;
/// Default wait before the first reconnect (milliseconds); it doubles each time afterwards.
pub const DEFAULT_RETRY_INITIAL_MS: u64 = 200;
/// Default upper limit of the reconnect wait (milliseconds).
pub const DEFAULT_RETRY_MAX_MS: u64 = 5000;
/// Default upper limit for waiting for the final result after the voice key is released (milliseconds). When exceeded, this voice segment ends and the frontend is told (G3).
pub const DEFAULT_SPEECH_FINAL_TIMEOUT_MS: u64 = 10_000;
/// Multi-engine voice: default time to wait for the remaining engines after the first final result.
pub const DEFAULT_SPEECH_STRAGGLER_WAIT_MS: u64 = 4_000;

/// Default timeout for probing each backend during auto-registration (milliseconds); connecting and reading the declaration each count once.
pub const DEFAULT_DISCOVER_TIMEOUT_MS: u64 = 2_000;

/// Default interval of the periodic rescan for auto-registration (milliseconds). 0 turns off the periodic rescan (decision 0035).
pub const DEFAULT_DISCOVER_INTERVAL_MS: u64 = 5_000;

/// Upper limit for any duration config item (milliseconds): one hour.
pub const MAX_DURATION_MS: u64 = 3_600_000;

/// Maximum length of a backend identifier.
const MAX_ID_LEN: usize = 32;

/// Full Gateway configuration. Corresponds to the TOML `[gateway]` table and several `[[backend]]` tables.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayConfig {
    pub gateway: GatewaySection,
    #[serde(default)]
    pub backend: Vec<BackendConfig>,
}

/// The `[gateway]` table.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewaySection {
    /// Frontend listen address. G1 only registers and validates it, without listening; used from G2 on.
    #[serde(deserialize_with = "de_listen_address")]
    pub listen: ListenAddress,
    /// Allows `listen` to be a non-loopback TCP address such as `tcp:0.0.0.0:50151` (default off, and then only loopback is accepted).
    /// For a Gateway inside a container whose port the runtime publishes to the host: a container runtime on Windows or macOS (Docker Desktop, Podman machine)
    /// cannot publish a port that the process bound to the container's own loopback. Publish it on the host's `127.0.0.1` only (`-p 127.0.0.1:50151:50151`);
    /// the Gateway has no authentication, so never publish it on a LAN address. Decision 0055.
    #[serde(default)]
    pub listen_any_interface: bool,
    /// Upper limit (milliseconds) for waiting for the engine to give the final result after the voice key is released. When exceeded, this voice segment ends and the frontend gets a clear error (used from G3 on).
    #[serde(default = "default_speech_final_timeout_ms")]
    pub speech_final_timeout_ms: u64,
    /// Voice engines used at the same time (backend ids, in priority order). Default empty: voice is provided by the only backend that declares voice capability;
    /// two backends both declaring it is a conflict (the original behavior).
    /// - One item: only that backend's voice is used, and other backends' voice declarations are not checked (used to pick one among several voice backends).
    /// - Two or more items: multi-engine voice. Each voice segment is recognized by every engine at the same time; identical results are merged on commit, and different ones let the user choose
    ///   (decision 0007). The first item is the preferred one for automatic selection.
    #[serde(default)]
    pub speech_engines: Vec<String>,
    /// Pinyin backends used at the same time (backend ids, in priority order; decision 0009). Default empty: pinyin is provided by the only backend that declares pinyin capability.
    /// - One item: only that backend's pinyin is used (used to pick one among several pinyin backends).
    /// - Two or more items: multi-backend pinyin. Every keystroke goes to every backend at once, candidates are fused by rank (RRF), and the first item anchors on the first backend that has candidates.
    #[serde(default)]
    pub pinyin_engines: Vec<String>,
    /// Auto-registration (decision 0029): a directory. At Gateway startup it scans for `<backend id>.sock` inside it, connects to each socket and reads its declaration,
    /// and registers the backends that answer (the file name is the backend id, the address is that socket), so `[[backend]]` need not be written one by one.
    /// When `speech_engines` and `pinyin_engines` are not written, they are generated from the declared capabilities and priority (`param.pinshuo.dev/*-priority`).
    /// - `[[backend]]` may still be written; for the same id it takes precedence (used to change timeouts, hosting and address), and at least one does not need to be written.
    /// - If `speech_engines` or `pinyin_engines` is written, the written list takes precedence and nothing is generated.
    /// - After startup, rescan periodically every `discover_interval_ms` (decision 0035): newly appearing sockets are probed and registered; sockets that do not answer are retried next time.
    ///   Registered backends are not removed or repositioned; after a socket disappears the backend stays registered and shows as unavailable. Sockets that do not answer (no backend listening) are skipped.
    /// Off if not written; behavior is then exactly as before. Must be an absolute path.
    #[serde(default)]
    pub discover: Option<String>,
    /// Declared hosting mode of auto-registered backends, for the tray display. If not written, it is unknown.
    #[serde(default)]
    pub discover_hosting: Option<Hosting>,
    /// Timeout (milliseconds) for probing each backend during auto-registration. Connecting and reading the declaration each count once.
    #[serde(default = "default_discover_timeout_ms")]
    pub discover_timeout_ms: u64,
    /// Interval (milliseconds) between periodic rescans of the `discover` directory after startup; default 5000. After each scan finishes it waits this long before scanning again, so scans never overlap.
    /// Set to 0 to turn off periodic rescans: scan only once at startup; sockets that appear later are not registered (same as decision 0029).
    /// This value has no effect when `discover` is not written.
    #[serde(default = "default_discover_interval_ms")]
    pub discover_interval_ms: u64,
    /// Multi-pinyin backends: within one keystroke, how long (milliseconds) to wait for the secondary backends. The first backend (the anchor) waits until its own request timeout;
    /// other backends that have not answered after this time are not used in this composition, and are added back when the next composition starts. Default 150.
    #[serde(default = "default_pinyin_lane_wait_ms")]
    pub pinyin_lane_wait_ms: u64,
    /// Slow-path eviction for multi-pinyin backends (decision 0021, item 10): a secondary backend that misses this many times in a row (timeout or error) is evicted from the queue,
    /// and is not asked again during its cooldown. 0 turns eviction off (only decision 0009's "drop out for this composition" remains). Default 3.
    #[serde(default = "default_pinyin_evict_after_misses")]
    pub pinyin_evict_after_misses: u32,
    /// Cooldown (milliseconds) after the first eviction; when the cooldown expires a probe request is sent, and if it fails the cooldown doubles, up to `pinyin_evict_cooldown_max_ms`. Default 5000.
    #[serde(default = "default_pinyin_evict_cooldown_ms")]
    pub pinyin_evict_cooldown_ms: u64,
    /// Upper limit (milliseconds) of the eviction cooldown. Default 60000.
    #[serde(default = "default_pinyin_evict_cooldown_max_ms")]
    pub pinyin_evict_cooldown_max_ms: u64,
    /// Deep read for multi-pinyin backends (decision 0018): after a keystroke pause, the number of candidate pages requested from backends that declare the deep-read capability, merged lane by lane in the background starting from page 2 of the candidates.
    /// Less than 2 turns deep read off. Default 5. The fused result keeps only the first 3 pages; reading deeper only gives candidates agreed by more engines a chance to rise.
    #[serde(default = "default_pinyin_depth_pages")]
    pub pinyin_depth_pages: u32,
    /// Deep read for multi-pinyin backends: how long (milliseconds) to pause after the last keystroke before starting the deep read. Deep reads occupy the engine, so wait until the user stops. Default 200.
    #[serde(default = "default_pinyin_settle_delay_ms")]
    pub pinyin_settle_delay_ms: u64,
    /// Deep read for multi-pinyin backends: the longest time (milliseconds) to wait for one backend's deep read. A path that has not answered by then keeps its previous (shallower) candidates. Default 800.
    #[serde(default = "default_pinyin_depth_wait_ms")]
    pub pinyin_depth_wait_ms: u64,
    /// Countdown (milliseconds) of the choice card when multi-engine results disagree. When omitted, it floats between 3 and 10 seconds depending on the size of the difference;
    /// (1 character 3 seconds, growing logarithmically, 10 seconds for 32 characters or more). Set to 0 for no countdown: wait for the user to choose indefinitely.
    #[serde(default)]
    pub speech_choice_wait_ms: Option<u64>,
    /// Multi-engine voice: after one engine has given a final result, how long (milliseconds) to wait for the other engines that have not yet produced a result. A path that has not produced one by then
    /// is recorded as failed and the rest are summarized as usual, so one stuck engine does not drag the choice card out to `speech_final_timeout_ms`.
    /// Default 4000; set to 0 to wait until all engines have results or the overall timeout.
    #[serde(default = "default_speech_straggler_wait_ms")]
    pub speech_straggler_wait_ms: u64,
    /// File of multi-engine selection records (the "selection rate" bar in the UI). If not written: `$XDG_DATA_HOME/pinshuo/speech-history.jsonl`
    /// (if that is not set, `$HOME/.local/share/pinshuo/...` is used); write `"off"` to turn it off, neither read nor write.
    /// The file only has counts and categories, no recognized text; only the last 90 days are counted.
    #[serde(default)]
    pub speech_history: Option<String>,
    /// Capture command for voice audio (decision 0045): "program args...". Standard output is raw 16 kHz, s16le, mono audio; which microphone is read is decided by the command itself.
    /// It is only started when a voice backend that declares `audio-input` is present: one child process per voice segment, ended on release or cancel.
    /// Default is `parec --raw --format=s16le --rate=16000 --channels=1 --latency-msec=20` (reads the microphone via `PULSE_SERVER` or the default PulseAudio or PipeWire socket).
    /// If the command fails to start, the engine declaring `audio-input` is unavailable for this segment; the Gateway never lets it read a different microphone.
    #[serde(default = "default_speech_audio_command")]
    pub speech_audio_command: Vec<String>,
    /// Upper limit of seconds of audio cached in memory per voice segment (decision 0045). Backend retries can take back the audio since the press; beyond the limit the earliest is dropped. Default 60, range 1 to 600.
    #[serde(default = "default_speech_audio_max_secs")]
    pub speech_audio_max_secs: u32,
    /// Milliseconds at the start of each captured voice segment that are replaced by silence, so the "start recording" prompt sound (played by the UI helper once the voice panel shows, at most 200 ms long)
    /// is not recognised or retained. Offsets and timing are unchanged; only the samples are zeroed. Default 300, range 0 to 1000; 0 turns it off (needed when the start sound is off and the first words must be kept).
    #[serde(default = "default_speech_audio_lead_in_ms")]
    pub speech_audio_lead_in_ms: u32,
    /// Continuous dictation (decision 0078): a sentence ends after this many milliseconds of quiet. Default 900, range 300 to 5000. A shorter pause gives text sooner and cuts sentences apart more often.
    #[serde(default = "default_speech_dictation_pause_ms")]
    pub speech_dictation_pause_ms: u64,
    /// Audio retention directory (decision 0056), **off by default**: not written, an empty string or `"off"` all keep nothing. When a directory is written, the audio the Gateway itself captured for each released
    /// utterance (only for engines that declare `audio-input`, see `speech_audio_command`) is encoded with `speech_audio_retain_command` and stored as `<dir>/<yyyy-mm-dd>/<utterance_id>.opus`
    /// (directory 0700, files 0600, local only, never sent out, never logged). Writing it is the user's consent to keep their own voice on this machine. To clear it, delete the directory.
    #[serde(default)]
    pub speech_audio_retain_dir: Option<String>,
    /// Encoder for retained audio (decision 0056): "program args...". It reads raw 16 kHz s16le mono audio from standard input and writes the file named by the argument `{output}`.
    /// Default is `opusenc` at 8 kbit/s speech mode, about 1 KB per second of speech (the raw audio is 32 KB per second). Not started unless `speech_audio_retain_dir` is written.
    #[serde(default = "default_speech_audio_retain_command")]
    pub speech_audio_retain_command: Vec<String>,
    /// Retained audio older than this many days is deleted (decision 0056). Default 30, range 1 to 3650.
    #[serde(default = "default_speech_audio_retain_days")]
    pub speech_audio_retain_days: u32,
    /// Upper limit of the retained audio's total size in MiB (decision 0056); the oldest files are deleted first when over it. Default 256, range 1 to 1048576.
    #[serde(default = "default_speech_audio_retain_max_mb")]
    pub speech_audio_retain_max_mb: u32,
    /// Days to keep the audio of utterances a person confirmed on the choice card (decision 0091); not written, they are kept like the rest. Range 1 to 3650.
    /// The size limit above still holds, and takes unconfirmed audio first.
    #[serde(default)]
    pub speech_audio_retain_confirmed_days: Option<u32>,
    /// Evaluation corpus file (decision 0032), **off by default**: not written, an empty string or `"off"` all record nothing. Only when a path is written are the segments confirmed by the user on the choice card recorded,
    /// each engine's own recognized text and the final committed text, one line per time, written only to this local file (permission 0600), not to logs, not sent out.
    /// This is the exception to "records have no recognized text" (decision 0007, item 8), used to replay the merge and voting algorithms offline;
    /// replay: `pinshuo-gateway --eval-corpus <file>`. To clear it, delete the file.
    #[serde(default)]
    pub speech_corpus: Option<String>,
    /// Unix socket of the voiceprint service (decision 0092, `backends/voiceprint`). Not written: off. When set, the audio of each multi-engine
    /// utterance the Gateway holds is handed to that local service, and what it says about the forks joins the choice card as one more opinion.
    #[serde(default)]
    pub speech_voiceprint_socket: Option<std::path::PathBuf>,
    /// Vocabulary directory (decision 0008): inside it, `voice-terms/*.txt` (`correct spelling | misrecognized spelling`) and `hotwords/*.txt` (`word pinyin`).
    /// If not written: `$XDG_DATA_HOME/pinshuo/vocabulary`; if that does not exist but the Taijie input method's `…/taijie-ime/vocabulary` does, that one is read;
    /// write `"off"` to turn the vocabulary off (no replacement, nothing sent). Edits take effect on the next voice segment without a restart.
    #[serde(default)]
    pub vocabulary_dir: Option<String>,
    /// After a recognition result comes out, misrecognized spellings are replaced with correct spellings from the vocabulary, and results containing terms are moved up on the choice card.
    /// Replacement is local only and is not submitted to engines. Setting it to false turns off just this item; the vocabulary is still sent to backends that declare vocabulary capability.
    #[serde(default = "default_voice_correction")]
    pub voice_correction: bool,
    /// After exact replacement, fragments of the recognition result that "sound like a hotword" are changed into the hotword by pronunciation (decision 0036): misrecognized spellings do not need to be written in the vocabulary.
    /// Default false: the threshold is narrow (2 characters accept only same-sound matches; 3 or more characters allow at most half near-sounds), but it is not yet validated with real speech data, so it stays off.
    /// Effective only when `voice_correction = true`; changes are made locally only, not submitted to engines.
    #[serde(default)]
    pub voice_fuzzy_correction: bool,
    /// Voice post-processing (ADR 0060), **default false**: after vocabulary replacement, the final voice text passes through local rules before it is committed (`SpeechFinal`).
    /// The rules are the three switches below. Text is only processed in memory; logs record the status, rule counts and timing, never the text.
    /// Off restores exactly today's text. The choice card, the decision log and the evaluation corpus keep the text from before this step.
    #[serde(default)]
    pub voice_postprocess: bool,
    /// Sub-switch of `voice_postprocess`: one space between Chinese and adjacent English letters (`用Pinshuo` → `用 Pinshuo`). Existing spaces are never removed. Default true.
    #[serde(default = "default_voice_postprocess_rule")]
    pub voice_postprocess_spacing: bool,
    /// Sub-switch of `voice_postprocess`: narrow number forms, `二零二六年` → `2026年` and `百分之五十` → `50%`. Default true.
    #[serde(default = "default_voice_postprocess_rule")]
    pub voice_postprocess_numbers: bool,
    /// Sub-switch of `voice_postprocess`: removes 嗯, 呃, 额 only at the edges of an utterance and only when set off by punctuation or a space. Default FALSE (owner decision, 2026-12-19): it is the rule most likely to delete a meaningful word and has not been tested on real speech.
    #[serde(default)]
    pub voice_postprocess_fillers: bool,
    /// Voice translation (ADR 0066, online services since ADR 0068), **default false**: the final voice text may be translated by an online service before it is committed, in the direction the frontend
    /// sends with the press. Needs `voice_translate_provider`. **Turning it on sends the text of every translated utterance to that service.** Off restores exactly today's text and nothing is called.
    /// The choice card, the decision log and the evaluation corpus keep the source text.
    #[serde(default)]
    pub voice_translate: bool,
    /// Which online service translates (ADR 0068): `azure` (Azure AI Translator, needs a key) or `google` (the free web endpoint, no key, unofficial: no contract, may be rate limited or blocked).
    /// No default: naming the service is the person's consent that the text goes there. Required when `voice_translate` is true.
    #[serde(default)]
    pub voice_translate_provider: Option<TranslateProvider>,
    /// The address of the service, instead of the built-in one: for Azure the base URL of the Translator resource (regional or sovereign clouds, such as `https://api.translator.azure.cn`),
    /// for Google the URL of the `translate_a/single` endpoint. `http://` is accepted (a proxy, a test); the default is `https://`. Written without a path for Azure.
    #[serde(default)]
    pub voice_translate_endpoint: Option<String>,
    /// Azure only: the file that holds the subscription key (one line; read again on every call, so a key put in place later or replaced is used without restarting the Gateway). The key is never
    /// in this file and never logged. Without it the environment variable `PINSHUO_TRANSLATE_AZURE_KEY` is used. No key means every translation is skipped.
    #[serde(default)]
    pub voice_translate_azure_key_file: Option<String>,
    /// Azure only: the region of the resource (`westus2`), sent as `Ocp-Apim-Subscription-Region`. Needed for a regional or multi-service key; a global Translator resource does not need it.
    /// Without it the environment variable `PINSHUO_TRANSLATE_AZURE_REGION` is used.
    #[serde(default)]
    pub voice_translate_azure_region: Option<String>,
    /// Input-context reranking (decision 0022): on the first keystroke of a composition, the frontend sends the program identifier and the text before the cursor; the Gateway uses it to
    /// move candidates that "appeared here just now" a little higher among the fused candidates. Reranking happens locally only and is not forwarded to any backend. Default true; false drops what it receives.
    #[serde(default = "default_voice_correction")]
    pub context_rerank: bool,
    /// App profile directory (decision 0022): inside it, `<program identifier>.txt` with one word per line; candidates matching in that program are moved up.
    /// If not written: `$XDG_DATA_HOME/pinshuo/context/apps`; write `"off"` to not read app profiles (the signal from the text before the cursor still works).
    #[serde(default)]
    pub context_dir: Option<String>,
    /// Master switch for the personal pinyin lexicon (decision 0037). **Default true** (decision 0042): the lexicon only learns and applies in the fusion path of multi-pinyin backends;
    /// with a single backend it neither learns nor changes candidates, so without a second pinyin backend nothing is written to the lexicon file; with a second backend, learned words are recorded automatically to a local file.
    /// Write `false` to turn it off: the Gateway does not read, write or apply the lexicon, and behavior is exactly as if the feature did not exist.
    #[serde(default = "default_lexicon")]
    pub lexicon: bool,
    /// Lexicon file. If not written: `$XDG_DATA_HOME/pinshuo/lexicon.jsonl` (or `$HOME/.local/share/pinshuo/...` if that is not set);
    /// write `"off"` to keep it in memory only, not on disk. Directory 0700, file 0600.
    #[serde(default)]
    pub lexicon_path: Option<String>,
    /// Decision event export (decision 0049), **off by default**: if not written, no export service is bound and no events are buffered. Writing an address turns it on,
    /// and counts as user consent to collect everything in the decision events (pinyin letters, candidates and selected text, each engine's recognized voice text).
    /// Same form as `listen`: `unix:/absolute/path` or `tcp:127.0.0.1:port`; it must not be the same as `listen`.
    /// The Gateway only provides a pull service (`protocol/ingest/ingest.proto`) and never connects to any downstream; events first go into a bounded in-memory buffer.
    #[serde(default, deserialize_with = "de_optional_listen_address")]
    pub export_listen: Option<ListenAddress>,
    /// Maximum number of events the export buffer holds. When full, the oldest are overwritten. Default 5000, range 100 to 1000000.
    #[serde(default = "default_export_buffer_events")]
    pub export_buffer_events: u32,
    /// Memory upper limit used by the export buffer (bytes, counted by encoded event length). Default 16 MiB, range 1 MiB to 1 GiB.
    #[serde(default = "default_export_buffer_bytes")]
    pub export_buffer_bytes: u64,
    /// Settings directory (decision 0051): the Gateway only reads `engine-restart-times` and `engine-restart-engines` in it, and at the scheduled times makes the supervisor in the engine container
    /// restart the engine process. Orchestration mounts the user's config directory read-only at `/settings`. Not written or `"off"`: no scheduled restarts (manual restarts in the management service are not affected).
    /// Requires `discover` to be written as well: the control socket `<id>.ctl` is placed in the directory that auto-registration scans. Triggers by local time; the container needs `/etc/localtime` (`--tz=local`).
    #[serde(default)]
    pub settings_dir: Option<String>,
    /// Maximum number of lexicon entries; when full, the lowest-scoring entry is evicted. Default 5000.
    #[serde(default = "default_lexicon_capacity")]
    pub lexicon_capacity: u32,
    /// Half-life of the score (days): `score = count × 0.5^(days since last use / half-life)`. Default 30.
    #[serde(default = "default_lexicon_half_life_days")]
    pub lexicon_half_life_days: u32,
    /// Maximum word length (characters) to learn. Longer candidates are not stored; long sentences accumulate across several word selections. Default 8.
    #[serde(default = "default_lexicon_max_chars")]
    pub lexicon_max_chars: u32,
    /// The personal score must be at least this for a lexicon word to be able to replace the top candidate (roughly: chosen this many times recently). Default 5.0.
    #[serde(default = "default_lexicon_first_threshold")]
    pub lexicon_first_threshold: f64,
    /// Injects lexicon words that the engine did not give: `"off"` injects none; `"full"` only injects those consuming the whole preedit; `"prefix"` also injects those consuming only a prefix
    /// (selected, committed, and the remaining letters replayed to the backends). Default `"full"`.
    #[serde(default)]
    pub lexicon_inject: InjectMode,
    /// In-sentence correction (decision 0044): within a whole-sentence candidate, a span whose reading (letters) matches a lexicon entry but whose spelling differs is replaced with the lexicon spelling, as a new candidate
    /// placed after the original candidate; when the lexicon score is not lower than the top-position threshold, it replaces the original candidate. `false` turns it off. Default `true`.
    #[serde(default = "default_lexicon_correct")]
    pub lexicon_correct: bool,
    /// Pinyin backends that learn by themselves (backend ids). The candidates they give only get a reduced personal bonus, so the engine and the Gateway do not both boost the same word.
    /// A backend may also declare the optional feature `feature.pinshuo.dev/self-learning` itself. Default empty: backends not configured here are treated as "not learning".
    #[serde(default)]
    pub lexicon_self_learning: Vec<String>,
    /// Personal bonus factor for self-learning backends, 0 to 1; 0 adds nothing. Default 0.
    #[serde(default)]
    pub lexicon_self_learning_factor: f64,
}

/// Lexicon injection mode (decision 0037).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InjectMode {
    /// Do not inject.
    Off,
    /// Only inject words that consume the whole preedit.
    #[default]
    Full,
    /// Also inject words that consume only a prefix.
    Prefix,
}

impl InjectMode {
    /// The mode named by a word of the `pinyin-lexicon-inject` file (case ignored); `None` for anything else.
    pub(crate) fn from_word(word: &str) -> Option<Self> {
        match word.to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "full" => Some(Self::Full),
            "prefix" => Some(Self::Prefix),
            _ => None,
        }
    }
}

/// The pinyin candidate pipeline settings in force when a composition starts (decision 0072): the fusion strategy and the switches of the shaping steps after it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PinyinShaping {
    /// S1: how the engines' lists are fused.
    pub strategy: crate::frontend::FusionStrategy,
    /// S1: the engine weights of the `weighted` strategy, `(engine id, weight)`; an engine not listed weighs 1. Read (and kept) only with that strategy.
    pub weights: Vec<(String, f64)>,
    /// S2 to S4, personal lexicon master: off means it is not read, written to or applied.
    pub lexicon: bool,
    /// S2: which lexicon words are added that the engines did not give.
    pub inject: InjectMode,
    /// S4: in-sentence correction from the lexicon.
    pub correct: bool,
    /// S3: the input-context signal.
    pub context: bool,
}

pub(crate) const VOICE_POSTPROCESS_FILE: &str = "voice-postprocess";
pub(crate) const VOICE_POSTPROCESS_SPACING_FILE: &str = "voice-postprocess-spacing";
pub(crate) const VOICE_POSTPROCESS_NUMBERS_FILE: &str = "voice-postprocess-numbers";
pub(crate) const VOICE_POSTPROCESS_FILLERS_FILE: &str = "voice-postprocess-fillers";
pub(crate) const VOICE_TRANSLATE_ENABLED_FILE: &str = "voice-translate-enabled";
pub(crate) const VOICE_TRANSLATE_PROVIDER_FILE: &str = "voice-translate-provider";
pub(crate) const VOICE_TRANSLATE_AZURE_ENDPOINT_FILE: &str = "voice-translate-azure-endpoint";
pub(crate) const VOICE_TRANSLATE_GOOGLE_ENDPOINT_FILE: &str = "voice-translate-google-endpoint";
pub(crate) const VOICE_TRANSLATE_AZURE_REGION_FILE: &str = "voice-translate-azure-region";
pub(crate) const VOICE_TRANSLATE_AZURE_KEY_FILE: &str = "voice-translate-azure-key";
pub(crate) const PINYIN_FUSION_FILE: &str = "pinyin-fusion";
pub(crate) const PINYIN_FUSION_WEIGHTS_FILE: &str = "pinyin-fusion-weights";
pub(crate) const PINYIN_LEXICON_FILE: &str = "pinyin-lexicon";
pub(crate) const PINYIN_LEXICON_INJECT_FILE: &str = "pinyin-lexicon-inject";
pub(crate) const PINYIN_LEXICON_CORRECT_FILE: &str = "pinyin-lexicon-correct";
pub(crate) const PINYIN_CONTEXT_RERANK_FILE: &str = "pinyin-context-rerank";
pub(crate) const AUDIO_INPUT_DEVICE_FILE: &str = "audio-input-device";
pub(crate) const TAP_DECISION_LOG_FILE: &str = "tap-decision-log";
pub(crate) const TAP_AUDIO_RETENTION_FILE: &str = "tap-audio-retention";
pub(crate) const TAP_EVAL_CORPUS_FILE: &str = "tap-eval-corpus";
pub(crate) const TAP_OUTCOME_STATS_FILE: &str = "tap-outcome-stats";

impl GatewaySection {
    /// Settings directory path when configured and not `"off"` (decisions 0051, 0064).
    pub(crate) fn settings_dir_path(&self) -> Option<&std::path::Path> {
        self.settings_dir
            .as_deref()
            .filter(|dir| !dir.is_empty() && *dir != "off")
            .map(std::path::Path::new)
    }

    /// Reads an `on`/`off` toggle override file from `settings_dir`. Missing, unreadable, or unrecognized returns `None` (defer to `gateway.toml`).
    fn read_toggle(&self, key: &str) -> Option<bool> {
        let dir = self.settings_dir_path()?;
        let text = std::fs::read_to_string(dir.join(key)).ok()?;
        match text.split_whitespace().next()? {
            word if word.eq_ignore_ascii_case("on") => Some(true),
            word if word.eq_ignore_ascii_case("off") => Some(false),
            _ => None,
        }
    }

    /// The first line of a file in `settings_dir`, trimmed. `None` when there is no settings directory, no file, an unreadable one or an empty one (defer to `gateway.toml`).
    fn read_line(&self, key: &str) -> Option<String> {
        let dir = self.settings_dir_path()?;
        let text = std::fs::read_to_string(dir.join(key)).ok()?;
        let line = text.lines().next().unwrap_or("").trim();
        (!line.is_empty()).then(|| line.to_string())
    }

    /// The microphone chosen on the settings page (decision 0083), read for each recording. `None` follows the system default: no file, `default`, or not a single word.
    pub(crate) fn audio_input_device_now(&self) -> Option<String> {
        self.read_line(AUDIO_INPUT_DEVICE_FILE)
            .filter(|name| name != "default" && !name.contains(char::is_whitespace))
    }

    /// The translation settings in force now (decision 0069): the files the settings page writes into `settings_dir` win over `[gateway]`, and an absent or unreadable file defers to it. Read on every call,
    /// so a change on the page is used for the next utterance and no restart is needed. `None` when translation is off or no service is named: the switch alone never decides where the text goes.
    pub(crate) fn translate_now(&self) -> Option<TranslateNow> {
        if !self.read_toggle(VOICE_TRANSLATE_ENABLED_FILE).unwrap_or(self.voice_translate) {
            return None;
        }
        let provider = self
            .read_line(VOICE_TRANSLATE_PROVIDER_FILE)
            .and_then(|word| TranslateProvider::from_name(&word))
            .or(self.voice_translate_provider)?;
        // Each service has its own address: Azure's base URL is not Google's endpoint. The one `voice_translate_endpoint` of gateway.toml belongs to the service gateway.toml names, so it is not
        // carried over to another service the page has chosen.
        let endpoint_file = match provider {
            TranslateProvider::Azure => VOICE_TRANSLATE_AZURE_ENDPOINT_FILE,
            TranslateProvider::Google => VOICE_TRANSLATE_GOOGLE_ENDPOINT_FILE,
        };
        let endpoint = self
            .read_line(endpoint_file)
            .filter(|e| is_http_address(e))
            .or_else(|| self.voice_translate_endpoint.clone().filter(|_| self.voice_translate_provider == Some(provider)));
        let azure_region = self.read_line(VOICE_TRANSLATE_AZURE_REGION_FILE).or_else(|| self.voice_translate_azure_region.clone());
        let azure_key = self.read_line(VOICE_TRANSLATE_AZURE_KEY_FILE);
        Some(TranslateNow { provider, endpoint, azure_region, azure_key })
    }

    /// The pinyin candidate settings in force now (decision 0072): the files the settings page and `pinshuo config` write into `settings_dir` win over `[gateway]`, and a missing, empty or
    /// invalid file defers to it (for the fusion strategy, to the built-in default). Read when a composition starts and kept for its whole lifecycle, so one composition never mixes two rules.
    /// A file never opens or closes the lexicon: with `lexicon = false` in `gateway.toml` the lexicon is not open and `on` here changes nothing.
    pub(crate) fn pinyin_shaping_now(&self) -> PinyinShaping {
        let strategy = self
            .read_line(PINYIN_FUSION_FILE)
            .and_then(|word| crate::frontend::FusionStrategy::from_id(&word.to_ascii_lowercase()))
            .unwrap_or_default();
        PinyinShaping {
            strategy,
            // Only the weighted strategy reads the weights file. Lenient: the valid pairs are kept, the rest dropped (a file with none is the same as no file).
            weights: if strategy == crate::frontend::FusionStrategy::Weighted {
                self.read_line(PINYIN_FUSION_WEIGHTS_FILE).map(|line| pinshuo_config::settings::parse_weights(&line).0).unwrap_or_default()
            } else {
                Vec::new()
            },
            lexicon: self.pinyin_lexicon_now(),
            inject: self
                .read_line(PINYIN_LEXICON_INJECT_FILE)
                .and_then(|word| InjectMode::from_word(&word))
                .unwrap_or(self.lexicon_inject),
            correct: self.read_toggle(PINYIN_LEXICON_CORRECT_FILE).unwrap_or(self.lexicon_correct),
            context: self.pinyin_context_rerank_now(),
        }
    }

    /// Whether the personal lexicon is on right now: the `pinyin-lexicon` file, else `lexicon` of `[gateway]`. Learning asks this too, so switching it off stops writing at once.
    pub(crate) fn pinyin_lexicon_now(&self) -> bool {
        self.read_toggle(PINYIN_LEXICON_FILE).unwrap_or(self.lexicon)
    }

    /// Whether the input-context signal is on: the `pinyin-context-rerank` file, else `context_rerank` of `[gateway]`.
    pub(crate) fn pinyin_context_rerank_now(&self) -> bool {
        self.read_toggle(PINYIN_CONTEXT_RERANK_FILE).unwrap_or(self.context_rerank)
    }

    /// The voice post-processing rules to run, or `None` when disabled (ADR 0060, 0064).
    /// Override files in `settings_dir` (`voice-postprocess*`) win over `gateway.toml` when present.
    pub(crate) fn voice_postprocess_options(&self) -> Option<crate::postprocess::Options> {
        let enabled = self
            .read_toggle(VOICE_POSTPROCESS_FILE)
            .unwrap_or(self.voice_postprocess);
        enabled.then(|| crate::postprocess::Options {
            spacing: self
                .read_toggle(VOICE_POSTPROCESS_SPACING_FILE)
                .unwrap_or(self.voice_postprocess_spacing),
            numbers: self
                .read_toggle(VOICE_POSTPROCESS_NUMBERS_FILE)
                .unwrap_or(self.voice_postprocess_numbers),
            fillers: self
                .read_toggle(VOICE_POSTPROCESS_FILLERS_FILE)
                .unwrap_or(self.voice_postprocess_fillers),
        })
    }

    /// Whether a Gateway-side voice tap is active: requires the underlying resource to be configured in `gateway.toml`,
    /// then lets an override file in `settings_dir` turn it off (or back on).
    pub(crate) fn tap_enabled(&self, key: &str, configured: bool) -> bool {
        configured && self.read_toggle(key).unwrap_or(true)
    }

    /// Snapshot of Gateway-side voice lifecycle hook configuration and active state (decision 0064).
    pub(crate) fn lifecycle_hooks_status(
        &self,
        export_configured: bool,
        audio_retention_configured: bool,
        eval_corpus_configured: bool,
        outcomes: (u64, u64, u64, u64),
        translation: Option<crate::frontend::TranslationCounts>,
    ) -> pinshuo_proto::client::LifecycleHooksStatus {
        let opts = self.voice_postprocess_options();
        let configured_translation = self.translate_now().is_some();
        let spacing = self
            .read_toggle(VOICE_POSTPROCESS_SPACING_FILE)
            .unwrap_or(self.voice_postprocess_spacing);
        let numbers = self
            .read_toggle(VOICE_POSTPROCESS_NUMBERS_FILE)
            .unwrap_or(self.voice_postprocess_numbers);
        let fillers = self
            .read_toggle(VOICE_POSTPROCESS_FILLERS_FILE)
            .unwrap_or(self.voice_postprocess_fillers);
        pinshuo_proto::client::LifecycleHooksStatus {
            export_configured,
            audio_retention_configured,
            eval_corpus_configured,
            voice_postprocess_enabled: opts.is_some(),
            voice_postprocess_spacing: spacing,
            voice_postprocess_numbers: numbers,
            voice_postprocess_fillers: fillers,
            decision_log_enabled: self.tap_enabled(TAP_DECISION_LOG_FILE, export_configured),
            audio_retention_enabled: self
                .tap_enabled(TAP_AUDIO_RETENTION_FILE, audio_retention_configured),
            eval_corpus_enabled: self.tap_enabled(TAP_EVAL_CORPUS_FILE, eval_corpus_configured),
            settings_dir_configured: self.settings_dir_path().is_some(),
            outcome_stats_enabled: self.tap_enabled(TAP_OUTCOME_STATS_FILE, true),
            voice_settled_total: outcomes.0,
            voice_undone_total: outcomes.1,
            pinyin_settled_total: outcomes.2,
            pinyin_undone_total: outcomes.3,
            voice_translate_configured: configured_translation,
            voice_translate_active: translation.is_some() && configured_translation,
            voice_translated_total: translation.map_or(0, |c| c.applied),
            voice_translate_skipped_total: translation.map_or(0, |c| c.skipped),
            voice_translate_timed_out_total: translation.map_or(0, |c| c.timed_out),
            voice_translate_failed_total: translation.map_or(0, |c| c.failed),
        }
    }

    /// Upper limit to wait for the final result after release.
    pub fn speech_final_timeout(&self) -> Duration {
        Duration::from_millis(self.speech_final_timeout_ms)
    }

    /// Time to wait for the other engines after one engine has given a result. None: no separate limit; wait until the overall timeout.
    pub fn speech_straggler_wait(&self) -> Option<Duration> {
        (self.speech_straggler_wait_ms > 0)
            .then(|| Duration::from_millis(self.speech_straggler_wait_ms))
    }

    /// Wait time for secondary backends among multi-pinyin backends.
    pub fn pinyin_lane_wait(&self) -> Duration {
        Duration::from_millis(self.pinyin_lane_wait_ms)
    }

    /// Slow-path eviction parameters (decision 0021).
    pub fn pinyin_evict_cooldown(&self) -> Duration {
        Duration::from_millis(self.pinyin_evict_cooldown_ms)
    }

    pub fn pinyin_evict_cooldown_max(&self) -> Duration {
        Duration::from_millis(self.pinyin_evict_cooldown_max_ms.max(self.pinyin_evict_cooldown_ms))
    }

    /// Pause before deep read.
    pub fn pinyin_settle_delay(&self) -> Duration {
        Duration::from_millis(self.pinyin_settle_delay_ms)
    }

    /// Longest time to wait for one backend's deep read.
    pub fn pinyin_depth_wait(&self) -> Duration {
        Duration::from_millis(self.pinyin_depth_wait_ms)
    }
}

/// One `[[backend]]` registration entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendConfig {
    /// Backend identifier, unique within the config.
    pub id: String,
    /// Backend address: `unix:/absolute/path` or `tcp:host:port`.
    #[serde(deserialize_with = "de_backend_address")]
    pub address: BackendAddress,
    /// Declared hosting mode: `container` or `process`. If not written, it is unknown and the tray shows "unknown". The Gateway does not probe.
    #[serde(default)]
    pub hosting: Option<Hosting>,
    /// Declared location: `local` or `remote`. If not written, `unix:` and loopback `tcp:` are inferred as local; others are unknown.
    #[serde(default)]
    pub location: Option<Location>,
    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_health_interval_ms")]
    pub health_interval_ms: u64,
    #[serde(default = "default_retry_initial_ms")]
    pub retry_initial_ms: u64,
    #[serde(default = "default_retry_max_ms")]
    pub retry_max_ms: u64,
}

/// Deserialization of an address field: first takes the string, then validates it with the same parsing rules. Error messages go into the config error unchanged.
fn de_listen_address<'de, D>(deserializer: D) -> Result<ListenAddress, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    // Whether a non-loopback address is allowed depends on another key, so it is checked in `validate_with`.
    ListenAddress::parse_any_interface(text).map_err(serde::de::Error::custom)
}

fn de_optional_listen_address<'de, D>(deserializer: D) -> Result<Option<ListenAddress>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<String>::deserialize(deserializer)? {
        None => Ok(None),
        Some(text) => ListenAddress::try_from(text).map(Some).map_err(serde::de::Error::custom),
    }
}

/// The online service that translates voice text (ADR 0068).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TranslateProvider {
    /// Azure AI Translator (`/translate?api-version=3.0`), with a subscription key.
    Azure,
    /// The free Google web endpoint (`translate_a/single?client=gtx`), no key, unofficial.
    Google,
}

/// The translation settings in force at one moment (decision 0069), see [`GatewaySection::translate_now`]. Not `Debug`: it holds the key.
#[derive(Clone)]
pub(crate) struct TranslateNow {
    pub(crate) provider: TranslateProvider,
    /// Replaces the built-in address of the service.
    pub(crate) endpoint: Option<String>,
    /// Azure only; `None` defers to the environment variable.
    pub(crate) azure_region: Option<String>,
    /// Azure only, from the settings page; `None` defers to `voice_translate_azure_key_file` and then to the environment variable.
    pub(crate) azure_key: Option<String>,
}

/// An `http://` or `https://` address with something after the scheme.
fn is_http_address(text: &str) -> bool {
    (text.starts_with("https://") || text.starts_with("http://")) && text.len() >= 9
}

impl TranslateProvider {
    /// The service with this name (case-insensitive), as the settings page writes it.
    pub(crate) fn from_name(word: &str) -> Option<Self> {
        [Self::Azure, Self::Google].into_iter().find(|p| p.name().eq_ignore_ascii_case(word.trim()))
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Azure => "azure",
            Self::Google => "google",
        }
    }
}

fn de_backend_address<'de, D>(deserializer: D) -> Result<BackendAddress, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    BackendAddress::try_from(text).map_err(serde::de::Error::custom)
}

fn default_request_timeout_ms() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_MS
}

fn default_connect_timeout_ms() -> u64 {
    DEFAULT_CONNECT_TIMEOUT_MS
}

fn default_health_interval_ms() -> u64 {
    DEFAULT_HEALTH_INTERVAL_MS
}

fn default_retry_initial_ms() -> u64 {
    DEFAULT_RETRY_INITIAL_MS
}

fn default_retry_max_ms() -> u64 {
    DEFAULT_RETRY_MAX_MS
}

fn default_discover_timeout_ms() -> u64 {
    DEFAULT_DISCOVER_TIMEOUT_MS
}

fn default_discover_interval_ms() -> u64 {
    DEFAULT_DISCOVER_INTERVAL_MS
}

/// Default audio capture command. 16 kHz mono s16le is the format of the engine protocol's `AUDIO_FORMAT_PCM_S16LE_16K_MONO`.
pub const DEFAULT_SPEECH_AUDIO_COMMAND: &[&str] = &[
    "parec",
    "--raw",
    "--format=s16le",
    "--rate=16000",
    "--channels=1",
    "--latency-msec=20",
];

/// Default encoder for retained audio (decision 0056): Opus in speech mode at 8 kbit/s with 60 ms frames, the smallest setting that stays clear enough to judge pronunciation.
/// `{output}` is replaced with the file to write.
pub const DEFAULT_SPEECH_AUDIO_RETAIN_COMMAND: &[&str] = &[
    "opusenc",
    "--quiet",
    "--speech",
    "--bitrate",
    "8",
    "--framesize",
    "60",
    "--raw",
    "--raw-rate",
    "16000",
    "--raw-chan",
    "1",
    "--raw-bits",
    "16",
    "-",
    "{output}",
];
pub const DEFAULT_SPEECH_AUDIO_RETAIN_DAYS: u32 = 30;
pub const MAX_SPEECH_AUDIO_RETAIN_DAYS: u32 = 3650;
pub const DEFAULT_SPEECH_AUDIO_RETAIN_MAX_MB: u32 = 256;
pub const MAX_SPEECH_AUDIO_RETAIN_MAX_MB: u32 = 1_048_576;

fn default_speech_audio_retain_command() -> Vec<String> {
    DEFAULT_SPEECH_AUDIO_RETAIN_COMMAND.iter().map(|s| s.to_string()).collect()
}

fn default_speech_audio_retain_days() -> u32 {
    DEFAULT_SPEECH_AUDIO_RETAIN_DAYS
}

fn default_speech_audio_retain_max_mb() -> u32 {
    DEFAULT_SPEECH_AUDIO_RETAIN_MAX_MB
}

/// Default and upper limit for the audio cache seconds.
pub const DEFAULT_SPEECH_AUDIO_MAX_SECS: u32 = 60;
pub const MAX_SPEECH_AUDIO_MAX_SECS: u32 = 600;

fn default_speech_audio_command() -> Vec<String> {
    DEFAULT_SPEECH_AUDIO_COMMAND.iter().map(|s| s.to_string()).collect()
}

fn default_speech_audio_max_secs() -> u32 {
    DEFAULT_SPEECH_AUDIO_MAX_SECS
}

/// Default and upper limit (milliseconds) of the silenced start of a captured segment.
pub const DEFAULT_SPEECH_AUDIO_LEAD_IN_MS: u32 = 300;
pub const MAX_SPEECH_AUDIO_LEAD_IN_MS: u32 = 1000;

fn default_speech_audio_lead_in_ms() -> u32 {
    DEFAULT_SPEECH_AUDIO_LEAD_IN_MS
}

fn default_speech_dictation_pause_ms() -> u64 {
    900
}

fn default_speech_straggler_wait_ms() -> u64 {
    DEFAULT_SPEECH_STRAGGLER_WAIT_MS
}

fn default_pinyin_lane_wait_ms() -> u64 {
    150
}

fn default_pinyin_evict_after_misses() -> u32 {
    3
}

fn default_pinyin_evict_cooldown_ms() -> u64 {
    5000
}

fn default_pinyin_evict_cooldown_max_ms() -> u64 {
    60_000
}

fn default_pinyin_depth_pages() -> u32 {
    5
}

fn default_pinyin_settle_delay_ms() -> u64 {
    200
}

fn default_pinyin_depth_wait_ms() -> u64 {
    800
}

fn default_voice_correction() -> bool {
    true
}

/// Default for the voice post-processing sub-switches `spacing` and `numbers` (ADR 0060): on, so turning `voice_postprocess` on enables them. `fillers` is off by default (plain `#[serde(default)]`).
fn default_voice_postprocess_rule() -> bool {
    true
}

fn default_lexicon() -> bool {
    true
}

fn default_lexicon_correct() -> bool {
    true
}

/// Range of values for the export buffer (decision 0049).
pub const MIN_EXPORT_BUFFER_EVENTS: u32 = 100;
pub const MAX_EXPORT_BUFFER_EVENTS: u32 = 1_000_000;
pub const MIN_EXPORT_BUFFER_BYTES: u64 = 1 << 20;
pub const MAX_EXPORT_BUFFER_BYTES: u64 = 1 << 30;

fn default_export_buffer_events() -> u32 {
    5000
}

fn default_export_buffer_bytes() -> u64 {
    16 << 20
}

fn default_lexicon_capacity() -> u32 {
    5000
}

fn default_lexicon_half_life_days() -> u32 {
    30
}

fn default_lexicon_max_chars() -> u32 {
    8
}

fn default_lexicon_first_threshold() -> f64 {
    5.0
}

fn default_speech_final_timeout_ms() -> u64 {
    DEFAULT_SPEECH_FINAL_TIMEOUT_MS
}

impl BackendConfig {
    /// Backend auto-registered: the address is its socket; tuning items use defaults.
    pub(crate) fn discovered(id: String, socket: PathBuf, hosting: Option<Hosting>) -> Self {
        Self {
            id,
            address: BackendAddress::Unix(socket),
            hosting,
            location: None,
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            connect_timeout_ms: DEFAULT_CONNECT_TIMEOUT_MS,
            health_interval_ms: DEFAULT_HEALTH_INTERVAL_MS,
            retry_initial_ms: DEFAULT_RETRY_INITIAL_MS,
            retry_max_ms: DEFAULT_RETRY_MAX_MS,
        }
    }

    /// Hosting mode: only the declaration is looked at; not declared means unknown.
    pub fn hosting(&self) -> Hosting {
        self.hosting.unwrap_or_default()
    }

    /// Location: the declaration takes precedence; if not declared, unix sockets and loopback addresses are inferred as local; the rest (including container service names) are unknown.
    pub fn location(&self) -> Location {
        self.location
            .unwrap_or_else(|| self.address.inferred_location())
    }

    pub fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }

    pub fn connect_timeout(&self) -> Duration {
        Duration::from_millis(self.connect_timeout_ms)
    }

    pub fn health_interval(&self) -> Duration {
        Duration::from_millis(self.health_interval_ms)
    }

    pub fn retry_initial(&self) -> Duration {
        Duration::from_millis(self.retry_initial_ms)
    }

    pub fn retry_max(&self) -> Duration {
        Duration::from_millis(self.retry_max_ms)
    }
}

/// Frontend listen address. Only accepts `unix:/absolute/path` and `tcp:127.0.0.1:port` (a loopback address, port not 0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListenAddress {
    Unix(PathBuf),
    Tcp(SocketAddr),
}

/// Backend address. `unix:/absolute/path`, or `tcp:host:port`. The host may be a container service name, not limited to a loopback address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendAddress {
    Unix(PathBuf),
    Tcp { host: String, port: u16 },
}

impl BackendAddress {
    /// Location that can be determined from the address alone: a unix socket is always on this machine; a tcp host that is a loopback address or `localhost` is also on this machine.
    /// Others (container service names, LAN addresses, domain names) may be a same-machine container or a remote one, so we do not guess and return unknown.
    pub fn inferred_location(&self) -> Location {
        match self {
            BackendAddress::Unix(_) => Location::Local,
            BackendAddress::Tcp { host, .. } => {
                let loopback = host.eq_ignore_ascii_case("localhost")
                    || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
                if loopback {
                    Location::Local
                } else {
                    Location::Unknown
                }
            }
        }
    }
}

impl ListenAddress {
    /// True for a TCP address that is not loopback (it needs `gateway.listen_any_interface`).
    pub fn is_non_loopback(&self) -> bool {
        matches!(self, ListenAddress::Tcp(addr) if !addr.ip().is_loopback())
    }

    /// Parses like `try_from`, but also accepts a non-loopback TCP address; the caller must check `is_non_loopback` against `listen_any_interface`.
    fn parse_any_interface(text: String) -> Result<Self, String> {
        Self::parse(text, true)
    }

    fn parse(text: String, allow_non_loopback: bool) -> Result<Self, String> {
        if let Some(path) = text.strip_prefix("unix:") {
            return Ok(ListenAddress::Unix(absolute_unix_path(path, &text)?));
        }
        if let Some(sock) = text.strip_prefix("tcp:") {
            let addr: SocketAddr = sock.parse().map_err(|_| {
                format!("invalid listen address, tcp must be written as tcp:127.0.0.1:port, got: {text}")
            })?;
            if !allow_non_loopback && !addr.ip().is_loopback() {
                return Err(format!("listen address may only be a loopback address, got {}: {text}", addr.ip()));
            }
            if addr.port() == 0 {
                return Err(format!("listen port must not be 0: {text}"));
            }
            return Ok(ListenAddress::Tcp(addr));
        }
        Err(format!(
            "invalid listen address, only accepts unix:/absolute/path or tcp:127.0.0.1:port, got: {text}"
        ))
    }
}

impl TryFrom<String> for ListenAddress {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(text, false)
    }
}

impl TryFrom<String> for BackendAddress {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if let Some(path) = text.strip_prefix("unix:") {
            return Ok(BackendAddress::Unix(absolute_unix_path(path, &text)?));
        }
        if let Some(sock) = text.strip_prefix("tcp:") {
            let invalid = || {
                format!("invalid backend address, tcp must be written as tcp:host:port (IPv6 is written as tcp:[address]:port), got: {text}")
            };
            let (host, port) = sock.rsplit_once(':').ok_or_else(invalid)?;
            let host = match host.strip_prefix('[') {
                Some(inner) => inner.strip_suffix(']').ok_or_else(invalid)?,
                None => host,
            };
            if host.is_empty() {
                return Err(invalid());
            }
            let port: u16 = port.parse().map_err(|_| invalid())?;
            if port == 0 {
                return Err(format!("backend port must not be 0: {text}"));
            }
            return Ok(BackendAddress::Tcp {
                host: host.to_string(),
                port,
            });
        }
        Err(format!(
            "invalid backend address, only accepts unix:/absolute/path or tcp:host:port, got: {text}"
        ))
    }
}

fn absolute_unix_path(path: &str, text: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("unix address must be an absolute path (unix:/path): {text}"))
    }
}

impl fmt::Display for BackendAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendAddress::Unix(path) => write!(f, "unix:{}", path.display()),
            BackendAddress::Tcp { host, port } if host.contains(':') => {
                write!(f, "tcp:[{host}]:{port}")
            }
            BackendAddress::Tcp { host, port } => write!(f, "tcp:{host}:{port}"),
        }
    }
}

/// Config error. The message only states the reason and the config item; it contains no recognized text or pinyin content.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config file: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("config item {field} is invalid: {message}")]
    Invalid { field: String, message: String },
    #[error("duplicate backend id: {0}")]
    DuplicateBackend(String),
    #[error("at least one backend must be registered (requires a [[backend]] table)")]
    NoBackends,
}

impl GatewayConfig {
    /// Reads and validates the config file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml_str(&text)
    }

    /// Parses and validates TOML text.
    pub fn from_toml_str(text: &str) -> Result<Self, ConfigError> {
        let config: GatewayConfig = toml::from_str(text)?;
        config.validate_with(false)?;
        Ok(config)
    }

    /// Validation. When `after_discovery` is true, this is the second pass after auto-registration: the registry is complete by then, so backend references and "at least one backend" are checked against the full table.
    pub(crate) fn validate_with(&self, after_discovery: bool) -> Result<(), ConfigError> {
        let discovering = self.gateway.discover.is_some() && !after_discovery;
        if self.gateway.listen.is_non_loopback() && !self.gateway.listen_any_interface {
            return Err(invalid(
                "gateway.listen".to_string(),
                "a non-loopback TCP address needs listen_any_interface = true (only for a container whose port is published on the host's 127.0.0.1)".to_string(),
            ));
        }
        if let Some(dir) = &self.gateway.discover {
            if !Path::new(dir).is_absolute() {
                return Err(invalid(
                    "gateway.discover".to_string(),
                    format!("must be an absolute path, got {dir:?}"),
                ));
            }
        }
        check_duration("gateway", "discover_timeout_ms", self.gateway.discover_timeout_ms)?;
        // 0 turns off the periodic rescan (decision 0035); other values are bound by the upper limit like the other duration items.
        if self.gateway.discover_interval_ms != 0 {
            check_duration(
                "gateway",
                "discover_interval_ms",
                self.gateway.discover_interval_ms,
            )?;
        }
        if self.backend.is_empty() && !discovering {
            return Err(ConfigError::NoBackends);
        }
        check_duration(
            "gateway",
            "speech_final_timeout_ms",
            self.gateway.speech_final_timeout_ms,
        )?;
        if let Some(wait) = self.gateway.speech_choice_wait_ms {
            if wait > MAX_DURATION_MS {
                return Err(invalid(
                    "gateway.speech_choice_wait_ms".to_string(),
                    format!("must be between 0 and {MAX_DURATION_MS} milliseconds, got {wait}"),
                ));
            }
        }
        if !(1..=MAX_SPEECH_AUDIO_MAX_SECS).contains(&self.gateway.speech_audio_max_secs) {
            return Err(invalid(
                "gateway.speech_audio_max_secs".to_string(),
                format!(
                    "must be between 1 and {MAX_SPEECH_AUDIO_MAX_SECS}, got {}",
                    self.gateway.speech_audio_max_secs
                ),
            ));
        }
        if self.gateway.speech_audio_lead_in_ms > MAX_SPEECH_AUDIO_LEAD_IN_MS {
            return Err(invalid(
                "gateway.speech_audio_lead_in_ms".to_string(),
                format!(
                    "must be between 0 and {MAX_SPEECH_AUDIO_LEAD_IN_MS}, got {}",
                    self.gateway.speech_audio_lead_in_ms
                ),
            ));
        }
        if !(300..=5000).contains(&self.gateway.speech_dictation_pause_ms) {
            return Err(invalid(
                "gateway.speech_dictation_pause_ms".to_string(),
                format!("must be between 300 and 5000, got {}", self.gateway.speech_dictation_pause_ms),
            ));
        }
        if self.gateway.speech_audio_command.first().map_or(true, |program| program.is_empty()) {
            return Err(invalid(
                "gateway.speech_audio_command".to_string(),
                "must not be empty, the first item is the program".to_string(),
            ));
        }
        if !(1..=MAX_SPEECH_AUDIO_RETAIN_DAYS).contains(&self.gateway.speech_audio_retain_days) {
            return Err(invalid(
                "gateway.speech_audio_retain_days".to_string(),
                format!(
                    "must be between 1 and {MAX_SPEECH_AUDIO_RETAIN_DAYS}, got {}",
                    self.gateway.speech_audio_retain_days
                ),
            ));
        }
        if !(1..=MAX_SPEECH_AUDIO_RETAIN_MAX_MB).contains(&self.gateway.speech_audio_retain_max_mb) {
            return Err(invalid(
                "gateway.speech_audio_retain_max_mb".to_string(),
                format!(
                    "must be between 1 and {MAX_SPEECH_AUDIO_RETAIN_MAX_MB}, got {}",
                    self.gateway.speech_audio_retain_max_mb
                ),
            ));
        }
        if let Some(days) = self.gateway.speech_audio_retain_confirmed_days.filter(|days| !(1..=MAX_SPEECH_AUDIO_RETAIN_DAYS).contains(days)) {
            return Err(invalid(
                "gateway.speech_audio_retain_confirmed_days".to_string(),
                format!("must be between 1 and {MAX_SPEECH_AUDIO_RETAIN_DAYS}, got {days}"),
            ));
        }
        let retain = &self.gateway.speech_audio_retain_command;
        if retain.first().map_or(true, |program| program.is_empty()) {
            return Err(invalid(
                "gateway.speech_audio_retain_command".to_string(),
                "must not be empty, the first item is the program".to_string(),
            ));
        }
        if !retain.iter().any(|arg| arg.contains("{output}")) {
            return Err(invalid(
                "gateway.speech_audio_retain_command".to_string(),
                "must contain the placeholder {output}, replaced with the file to write".to_string(),
            ));
        }
        if self.gateway.speech_straggler_wait_ms > MAX_DURATION_MS {
            return Err(invalid(
                "gateway.speech_straggler_wait_ms".to_string(),
                format!(
                    "must be between 0 and {MAX_DURATION_MS} milliseconds, got {}",
                    self.gateway.speech_straggler_wait_ms
                ),
            ));
        }
        let mut seen = HashSet::new();
        for (index, backend) in self.backend.iter().enumerate() {
            let label = format!("backend[{index}]");
            if !valid_id(&backend.id) {
                return Err(invalid(
                    format!("{label}.id"),
                    format!(
                        "backend identifier must be 1 to {MAX_ID_LEN} letters, digits, hyphens or underscores, got {:?}",
                        backend.id
                    ),
                ));
            }
            if !seen.insert(backend.id.as_str()) {
                return Err(ConfigError::DuplicateBackend(backend.id.clone()));
            }
            if backend.location == Some(Location::Remote)
                && backend.address.inferred_location() == Location::Local
            {
                return Err(invalid(
                    format!("{label}.location"),
                    format!(
                        "address {} is on this machine and cannot be declared as remote; for a remote backend use tcp:host:port",
                        backend.address
                    ),
                ));
            }
            check_duration(&label, "request_timeout_ms", backend.request_timeout_ms)?;
            check_duration(&label, "connect_timeout_ms", backend.connect_timeout_ms)?;
            check_duration(&label, "health_interval_ms", backend.health_interval_ms)?;
            check_duration(&label, "retry_initial_ms", backend.retry_initial_ms)?;
            check_duration(&label, "retry_max_ms", backend.retry_max_ms)?;
            if backend.retry_initial_ms > backend.retry_max_ms {
                return Err(invalid(
                    format!("{label}.retry_initial_ms"),
                    format!(
                        "must not be greater than retry_max_ms({} > {})",
                        backend.retry_initial_ms, backend.retry_max_ms
                    ),
                ));
            }
        }
        for (field, list) in [
            ("gateway.speech_engines", &self.gateway.speech_engines),
            ("gateway.pinyin_engines", &self.gateway.pinyin_engines),
        ] {
            let mut engines = HashSet::new();
            for id in list {
                if !discovering && !self.backend.iter().any(|backend| &backend.id == id) {
                    return Err(invalid(
                        field.to_string(),
                        format!("references a backend that is not registered: {id:?}"),
                    ));
                }
                if !engines.insert(id.as_str()) {
                    return Err(invalid(
                        field.to_string(),
                        format!("backend {id:?} appears more than once"),
                    ));
                }
            }
        }
        check_duration("gateway", "pinyin_lane_wait_ms", self.gateway.pinyin_lane_wait_ms)?;
        check_duration("gateway", "pinyin_evict_cooldown_ms", self.gateway.pinyin_evict_cooldown_ms)?;
        check_duration("gateway", "pinyin_evict_cooldown_max_ms", self.gateway.pinyin_evict_cooldown_max_ms)?;
        check_duration("gateway", "pinyin_settle_delay_ms", self.gateway.pinyin_settle_delay_ms)?;
        check_duration("gateway", "pinyin_depth_wait_ms", self.gateway.pinyin_depth_wait_ms)?;
        if self.gateway.pinyin_depth_pages > 20 {
            return Err(invalid(
                "gateway.pinyin_depth_pages".to_string(),
                format!("must be between 0 and 20, got {}", self.gateway.pinyin_depth_pages),
            ));
        }
        self.validate_lexicon()?;
        self.validate_export()?;
        if self.gateway.voice_translate && self.gateway.voice_translate_provider.is_none() {
            return Err(invalid(
                "gateway.voice_translate_provider".to_string(),
                "voice_translate = true needs the online service that translates, \"azure\" or \"google\" (the text is sent there)".to_string(),
            ));
        }
        if let Some(endpoint) = &self.gateway.voice_translate_endpoint {
            if !is_http_address(endpoint) {
                return Err(invalid("gateway.voice_translate_endpoint".to_string(), format!("must be an http:// or https:// address, got {endpoint:?}")));
            }
        }
        Ok(())
    }
}

impl GatewayConfig {
    /// Range of values and address of the export buffer (decision 0049). The buffer size is also checked when turned off.
    fn validate_export(&self) -> Result<(), ConfigError> {
        let g = &self.gateway;
        if !(MIN_EXPORT_BUFFER_EVENTS..=MAX_EXPORT_BUFFER_EVENTS).contains(&g.export_buffer_events) {
            return Err(invalid(
                "gateway.export_buffer_events".to_string(),
                format!(
                    "must be between {MIN_EXPORT_BUFFER_EVENTS} and {MAX_EXPORT_BUFFER_EVENTS}, got {}",
                    g.export_buffer_events
                ),
            ));
        }
        if !(MIN_EXPORT_BUFFER_BYTES..=MAX_EXPORT_BUFFER_BYTES).contains(&g.export_buffer_bytes) {
            return Err(invalid(
                "gateway.export_buffer_bytes".to_string(),
                format!(
                    "must be between {MIN_EXPORT_BUFFER_BYTES} and {MAX_EXPORT_BUFFER_BYTES} bytes, got {}",
                    g.export_buffer_bytes
                ),
            ));
        }
        if g.export_listen.as_ref() == Some(&g.listen) {
            return Err(invalid(
                "gateway.export_listen".to_string(),
                "must not be the same as listen: the export service listens separately".to_string(),
            ));
        }
        Ok(())
    }

    /// Range of values for the personal lexicon (decision 0037). Checked even when off: a wrong value should not wait until it is turned on to be noticed.
    fn validate_lexicon(&self) -> Result<(), ConfigError> {
        let g = &self.gateway;
        let range = |field: &str, ok: bool, message: &str| -> Result<(), ConfigError> {
            if ok {
                Ok(())
            } else {
                Err(invalid(format!("gateway.{field}"), message.to_string()))
            }
        };
        range(
            "lexicon_capacity",
            (1..=100_000).contains(&g.lexicon_capacity),
            &format!("must be between 1 and 100000, got {}", g.lexicon_capacity),
        )?;
        range(
            "lexicon_half_life_days",
            (1..=3650).contains(&g.lexicon_half_life_days),
            &format!("must be between 1 and 3650 days, got {}", g.lexicon_half_life_days),
        )?;
        range(
            "lexicon_max_chars",
            (2..=32).contains(&g.lexicon_max_chars),
            &format!("must be between 2 and 32 characters (single characters are not learned), got {}", g.lexicon_max_chars),
        )?;
        range(
            "lexicon_first_threshold",
            g.lexicon_first_threshold.is_finite() && g.lexicon_first_threshold > 0.0,
            &format!("must be a number greater than 0, got {}", g.lexicon_first_threshold),
        )?;
        range(
            "lexicon_self_learning_factor",
            (0.0..=1.0).contains(&g.lexicon_self_learning_factor),
            &format!("must be between 0 and 1, got {}", g.lexicon_self_learning_factor),
        )?;
        let mut seen = HashSet::new();
        for id in &g.lexicon_self_learning {
            if !valid_id(id) {
                return Err(invalid(
                    "gateway.lexicon_self_learning".to_string(),
                    format!("backend identifier must be 1 to {MAX_ID_LEN} letters, digits, hyphens or underscores, got {id:?}"),
                ));
            }
            if !seen.insert(id.as_str()) {
                return Err(invalid(
                    "gateway.lexicon_self_learning".to_string(),
                    format!("backend {id:?} appears more than once"),
                ));
            }
        }
        Ok(())
    }
}

fn invalid(field: String, message: String) -> ConfigError {
    ConfigError::Invalid { field, message }
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn check_duration(label: &str, name: &str, value: u64) -> Result<(), ConfigError> {
    if value == 0 || value > MAX_DURATION_MS {
        return Err(invalid(
            format!("{label}.{name}"),
            format!("must be between 1 and {MAX_DURATION_MS} milliseconds, got {value}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
[gateway]
listen = "unix:/tmp/pinshuo-test.sock"
__EXTRA__
[[backend]]
id = "a"
address = "unix:/tmp/a.sock"
"#;

    fn parse(extra: &str) -> Result<GatewayConfig, ConfigError> {
        GatewayConfig::from_toml_str(&BASE.replace("__EXTRA__", extra))
    }

    #[test]
    fn lexicon_defaults() {
        let g = parse("").unwrap().gateway;
        assert!(g.lexicon, "the lexicon is on by default (decision 0042): it only learns in the fusion path of multi-pinyin backends");
        assert_eq!(g.lexicon_path, None);
        assert_eq!(g.lexicon_capacity, 5000);
        assert_eq!(g.lexicon_half_life_days, 30);
        assert_eq!(g.lexicon_max_chars, 8);
        assert_eq!(g.lexicon_first_threshold, 5.0);
        assert_eq!(g.lexicon_inject, InjectMode::Full);
        assert!(g.lexicon_self_learning.is_empty());
        assert_eq!(g.lexicon_self_learning_factor, 0.0);
    }

    #[test]
    fn lifecycle_hook_override_files_override_toml_without_enabling_unconfigured_taps() {
        assert_eq!(VOICE_POSTPROCESS_FILE, pinshuo_config::settings::VOICE_POSTPROCESS.key);
        assert_eq!(VOICE_POSTPROCESS_SPACING_FILE, pinshuo_config::settings::VOICE_POSTPROCESS_SPACING.key);
        assert_eq!(VOICE_POSTPROCESS_NUMBERS_FILE, pinshuo_config::settings::VOICE_POSTPROCESS_NUMBERS.key);
        assert_eq!(VOICE_POSTPROCESS_FILLERS_FILE, pinshuo_config::settings::VOICE_POSTPROCESS_FILLERS.key);
        assert_eq!(TAP_DECISION_LOG_FILE, pinshuo_config::settings::TAP_DECISION_LOG.key);
        assert_eq!(TAP_AUDIO_RETENTION_FILE, pinshuo_config::settings::TAP_AUDIO_RETENTION.key);
        assert_eq!(TAP_EVAL_CORPUS_FILE, pinshuo_config::settings::TAP_EVAL_CORPUS.key);
        assert_eq!(TAP_OUTCOME_STATS_FILE, pinshuo_config::settings::TAP_OUTCOME_STATS.key);
        let dir = tempfile::tempdir().unwrap();
        let cfg = parse(&format!(
            "settings_dir = \"{}\"\nvoice_postprocess = false\nvoice_postprocess_spacing = true\nvoice_postprocess_fillers = false",
            dir.path().display()
        ))
        .unwrap()
        .gateway;
        // Absent files defer to gateway.toml.
        assert_eq!(cfg.voice_postprocess_options(), None);
        assert!(cfg.tap_enabled(pinshuo_config::settings::TAP_DECISION_LOG.key, true));
        assert!(!cfg.tap_enabled(pinshuo_config::settings::TAP_EVAL_CORPUS.key, false));

        std::fs::write(dir.path().join("voice-postprocess"), "on\n").unwrap();
        std::fs::write(dir.path().join("voice-postprocess-spacing"), "off\n").unwrap();
        std::fs::write(dir.path().join("voice-postprocess-fillers"), "ON\n").unwrap();
        std::fs::write(dir.path().join("tap-decision-log"), "off\n").unwrap();
        std::fs::write(dir.path().join("tap-eval-corpus"), "on\n").unwrap();

        let opts = cfg.voice_postprocess_options().unwrap();
        assert!(!opts.spacing && opts.numbers && opts.fillers);
        assert!(!cfg.tap_enabled(pinshuo_config::settings::TAP_DECISION_LOG.key, true));
        assert!(!cfg.tap_enabled(pinshuo_config::settings::TAP_EVAL_CORPUS.key, false), "unconfigured resource stays off even if file says on");

        assert!(cfg.tap_enabled(pinshuo_config::settings::TAP_OUTCOME_STATS.key, true), "the outcome counters are on until a file says off");
        std::fs::write(dir.path().join("tap-outcome-stats"), "off\n").unwrap();
        assert!(!cfg.tap_enabled(pinshuo_config::settings::TAP_OUTCOME_STATS.key, true));
        std::fs::remove_file(dir.path().join("tap-outcome-stats")).unwrap();

        let status = cfg.lifecycle_hooks_status(true, true, false, (7, 2, 0, 0), None);
        assert!(status.outcome_stats_enabled && status.voice_settled_total == 7 && status.voice_undone_total == 2);
        assert!(status.settings_dir_configured);
        assert!(status.voice_postprocess_enabled && !status.voice_postprocess_spacing && status.voice_postprocess_numbers && status.voice_postprocess_fillers);
        assert!(!status.decision_log_enabled && status.audio_retention_enabled && !status.eval_corpus_enabled);
        assert!(status.export_configured && status.audio_retention_configured && !status.eval_corpus_configured);
    }

    #[test]
    fn voice_translation_is_off_by_default_and_needs_a_provider_when_on() {
        let g = parse("").unwrap().gateway;
        assert!(!g.voice_translate);
        assert_eq!(g.voice_translate_provider, None);
        // Off with a provider written is fine (it waits for the switch); on without one is not.
        let waiting = parse("voice_translate_provider = \"google\"").unwrap().gateway;
        assert!(!waiting.voice_translate);
        assert_eq!(waiting.voice_translate_provider, Some(TranslateProvider::Google));
        let on = parse("voice_translate = true\nvoice_translate_provider = \"azure\"\nvoice_translate_azure_region = \"westus2\"\nvoice_translate_azure_key_file = \"/etc/pinshuo/translate/azure.key\"").unwrap().gateway;
        assert!(on.voice_translate);
        assert_eq!((on.voice_translate_provider, on.voice_translate_azure_region.as_deref()), (Some(TranslateProvider::Azure), Some("westus2")));
        let error = parse("voice_translate = true").unwrap_err().to_string();
        assert!(error.contains("voice_translate_provider"), "{error}");
        assert!(parse("voice_translate_provider = \"deepl\"").is_err(), "only the named services exist");
        assert!(parse("voice_translate_endpoint = \"relative/path\"").is_err(), "the endpoint is a URL");
        assert!(parse("voice_translate_endpoint = \"http://127.0.0.1:8080\"").is_ok());
        assert!(parse("voice_translate_service = \"unix:/run/pinshuo/translate.sock\"").is_err(), "the local model container is gone (ADR 0068)");
    }

    #[test]
    fn the_translation_settings_files_win_over_toml_and_are_read_on_every_call() {
        use pinshuo_config::settings as keys;
        assert_eq!(VOICE_TRANSLATE_ENABLED_FILE, keys::VOICE_TRANSLATE_ENABLED.key);
        assert_eq!(VOICE_TRANSLATE_PROVIDER_FILE, keys::VOICE_TRANSLATE_PROVIDER.key);
        assert_eq!(VOICE_TRANSLATE_AZURE_ENDPOINT_FILE, keys::VOICE_TRANSLATE_AZURE_ENDPOINT.key);
        assert_eq!(VOICE_TRANSLATE_GOOGLE_ENDPOINT_FILE, keys::VOICE_TRANSLATE_GOOGLE_ENDPOINT.key);
        assert_eq!(VOICE_TRANSLATE_AZURE_REGION_FILE, keys::VOICE_TRANSLATE_AZURE_REGION.key);
        assert_eq!(VOICE_TRANSLATE_AZURE_KEY_FILE, keys::VOICE_TRANSLATE_AZURE_KEY.key);
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        let g = parse(&format!("settings_dir = \"{}\"", dir.path().display())).unwrap().gateway;
        assert!(g.translate_now().is_none(), "nothing in gateway.toml and nothing on the page: off");
        // The switch alone is not consent: a service has to be named.
        put("voice-translate-enabled", "on\n");
        assert!(g.translate_now().is_none(), "on without a named service translates nothing");
        put("voice-translate-provider", "Azure\n");
        put("voice-translate-azure-key", "  secret-key  \nignored\n");
        put("voice-translate-azure-region", "westus2\n");
        put("voice-translate-azure-endpoint", "https://api.translator.azure.cn\n");
        put("voice-translate-google-endpoint", "http://127.0.0.1:9/translate_a/single\n");
        let now = g.translate_now().unwrap();
        assert_eq!(now.provider, TranslateProvider::Azure);
        assert_eq!(now.azure_key.as_deref(), Some("secret-key"));
        assert_eq!((now.azure_region.as_deref(), now.endpoint.as_deref()), (Some("westus2"), Some("https://api.translator.azure.cn")));
        // Changing a file changes the next call, and a bad word or address defers instead of guessing.
        put("voice-translate-provider", "google\n");
        put("voice-translate-google-endpoint", "not a url\n");
        let now = g.translate_now().unwrap();
        assert_eq!((now.provider, now.endpoint), (TranslateProvider::Google, None));
        put("voice-translate-provider", "deepl\n");
        assert!(g.translate_now().is_none(), "an unknown word is ignored, and toml names no service");
        put("voice-translate-enabled", "off\n");
        put("voice-translate-provider", "azure\n");
        assert!(g.translate_now().is_none(), "off on the page switches it off");
        // The page overrides toml in both directions; an absent file defers to toml.
        let toml = parse(&format!("settings_dir = \"{}\"\nvoice_translate = true\nvoice_translate_provider = \"google\"\nvoice_translate_azure_region = \"fromtoml\"", dir.path().display())).unwrap().gateway;
        assert!(toml.translate_now().is_none(), "the page says off, toml says on: the page wins");
        std::fs::remove_file(dir.path().join("voice-translate-enabled")).unwrap();
        std::fs::remove_file(dir.path().join("voice-translate-provider")).unwrap();
        std::fs::remove_file(dir.path().join("voice-translate-azure-region")).unwrap();
        let now = toml.translate_now().unwrap();
        assert_eq!((now.provider, now.azure_region.as_deref()), (TranslateProvider::Google, Some("fromtoml")));
        assert!(toml.lifecycle_hooks_status(false, false, false, (0, 0, 0, 0), None).voice_translate_configured);
        // The one `voice_translate_endpoint` of gateway.toml belongs to the service gateway.toml names: choosing the other service on the page does not carry it over, and each service has its own file.
        let both = parse(&format!("settings_dir = \"{}\"\nvoice_translate = true\nvoice_translate_provider = \"azure\"\nvoice_translate_endpoint = \"https://api.translator.azure.cn\"", dir.path().display())).unwrap().gateway;
        assert_eq!(both.translate_now().unwrap().endpoint.as_deref(), Some("https://api.translator.azure.cn"));
        put("voice-translate-provider", "google\n");
        assert_eq!(both.translate_now().unwrap().endpoint, None, "Azure's address is not Google's");
        put("voice-translate-google-endpoint", "http://127.0.0.1:9/translate_a/single\n");
        put("voice-translate-azure-endpoint", "https://azure.example\n");
        assert_eq!(both.translate_now().unwrap().endpoint.as_deref(), Some("http://127.0.0.1:9/translate_a/single"));
        put("voice-translate-provider", "azure\n");
        assert_eq!(both.translate_now().unwrap().endpoint.as_deref(), Some("https://azure.example"), "the page's Azure address wins over gateway.toml");
        // No settings directory: only toml.
        let alone = parse("voice_translate = true\nvoice_translate_provider = \"azure\"").unwrap().gateway;
        assert_eq!(alone.translate_now().unwrap().provider, TranslateProvider::Azure);
    }

    #[test]
    fn the_pinyin_shaping_file_names_and_strategies_are_those_of_the_shared_settings_table() {
        use pinshuo_config::settings as table;
        assert_eq!(PINYIN_FUSION_FILE, table::PINYIN_FUSION.key);
        assert_eq!(PINYIN_FUSION_WEIGHTS_FILE, table::PINYIN_FUSION_WEIGHTS.key);
        assert_eq!(PINYIN_LEXICON_FILE, table::PINYIN_LEXICON.key);
        assert_eq!(PINYIN_LEXICON_INJECT_FILE, table::PINYIN_LEXICON_INJECT.key);
        assert_eq!(PINYIN_LEXICON_CORRECT_FILE, table::PINYIN_LEXICON_CORRECT.key);
        assert_eq!(PINYIN_CONTEXT_RERANK_FILE, table::PINYIN_CONTEXT_RERANK.key);
        // The strategies the command line and the page offer are exactly the ones the Gateway has, in the same order, and the first is the default.
        let have: Vec<&str> = crate::frontend::FusionStrategy::ALL.iter().map(|s| s.id()).collect();
        assert_eq!(have, table::PINYIN_FUSION_STRATEGIES);
        assert_eq!(crate::frontend::FusionStrategy::default().id(), table::PINYIN_FUSION_STRATEGIES[0]);
        let pinshuo_config::settings::Kind::Choice { default, .. } = table::PINYIN_FUSION.kind else { panic!("not a choice") };
        assert_eq!(default, crate::frontend::FusionStrategy::default().id());
        // The inject words of the file are the words of `InjectMode`.
        for word in ["off", "full", "prefix"] {
            assert!(InjectMode::from_word(word).is_some(), "{word}");
            assert!(InjectMode::from_word(&word.to_uppercase()).is_some(), "{word}");
        }
        assert_eq!(InjectMode::from_word("everything"), None);
    }

    #[test]
    fn the_pinyin_shaping_files_win_over_gateway_toml_and_a_missing_or_bad_one_defers() {
        // Decision 0072, F9.
        let dir = tempfile::tempdir().unwrap();
        let toml = format!("settings_dir = \"{}\"\nlexicon_inject = \"prefix\"\ncontext_rerank = false", dir.path().display());
        let g = parse(&toml).unwrap().gateway;
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        let no_dir = parse("").unwrap().gateway;

        // No files: gateway.toml decides, and the strategy is the built-in default.
        let base = g.pinyin_shaping_now();
        assert_eq!(base.strategy, crate::frontend::FusionStrategy::default());
        assert!(base.lexicon && base.correct, "the lexicon and its correction default to on");
        assert_eq!(base.inject, InjectMode::Prefix, "from gateway.toml");
        assert!(!base.context, "from gateway.toml");
        assert_eq!(no_dir.pinyin_shaping_now(), PinyinShaping { strategy: Default::default(), weights: Vec::new(), lexicon: true, inject: InjectMode::Full, correct: true, context: true });

        // Valid files win, whatever the case, and each one only moves its own field.
        write(PINYIN_FUSION_FILE, "Anchor\n");
        write(PINYIN_LEXICON_FILE, "off\n");
        write(PINYIN_LEXICON_INJECT_FILE, "OFF\n");
        write(PINYIN_LEXICON_CORRECT_FILE, "off\n");
        write(PINYIN_CONTEXT_RERANK_FILE, "on\n");
        let shaped = g.pinyin_shaping_now();
        assert_eq!(shaped, PinyinShaping { strategy: crate::frontend::FusionStrategy::Anchor, weights: Vec::new(), lexicon: false, inject: InjectMode::Off, correct: false, context: true });
        assert!(!g.pinyin_lexicon_now() && g.pinyin_context_rerank_now());

        // An empty, unknown or garbled file defers (the strategy to the default), and does not change the other fields.
        write(PINYIN_FUSION_FILE, "no-such-strategy\n");
        write(PINYIN_LEXICON_FILE, "\n");
        write(PINYIN_LEXICON_INJECT_FILE, "everything\n");
        write(PINYIN_LEXICON_CORRECT_FILE, "maybe\n");
        write(PINYIN_CONTEXT_RERANK_FILE, "");
        assert_eq!(g.pinyin_shaping_now(), base);
        std::fs::remove_file(dir.path().join(PINYIN_FUSION_FILE)).unwrap();
        assert_eq!(g.pinyin_shaping_now(), base);

        // The weights file is read only with the weighted strategy; the valid pairs are kept, and a file with none valid is no weights.
        write(PINYIN_FUSION_WEIGHTS_FILE, "wanxiang=2, doubao=zz, rime-frost=0.5\n");
        assert_eq!(g.pinyin_shaping_now().weights, Vec::<(String, f64)>::new(), "not read while the strategy is not weighted");
        write(PINYIN_FUSION_FILE, "weighted\n");
        let weighted = g.pinyin_shaping_now();
        assert_eq!(weighted.strategy, crate::frontend::FusionStrategy::Weighted);
        assert_eq!(weighted.weights, vec![("wanxiang".to_string(), 2.0), ("rime-frost".to_string(), 0.5)]);
        write(PINYIN_FUSION_WEIGHTS_FILE, "nonsense\n");
        assert!(g.pinyin_shaping_now().weights.is_empty());
        std::fs::remove_file(dir.path().join(PINYIN_FUSION_WEIGHTS_FILE)).unwrap();
        assert!(g.pinyin_shaping_now().weights.is_empty());
        std::fs::remove_file(dir.path().join(PINYIN_FUSION_FILE)).unwrap();

        // gateway.toml can be the one that turns things off, and a file turns them back on.
        let off = parse(&format!("settings_dir = \"{}\"\nlexicon = false\nlexicon_correct = false", dir.path().display())).unwrap().gateway;
        let was = off.pinyin_shaping_now();
        assert!(!was.lexicon && !was.correct);
        write(PINYIN_LEXICON_FILE, "on\n");
        write(PINYIN_LEXICON_CORRECT_FILE, "on\n");
        let now = off.pinyin_shaping_now();
        assert!(now.lexicon && now.correct);
    }

    #[test]
    fn the_status_says_whether_translation_is_configured_and_wired_and_carries_the_counts() {
        let off = parse("").unwrap().gateway.lifecycle_hooks_status(false, false, false, (0, 0, 0, 0), None);
        assert!(!off.voice_translate_configured && !off.voice_translate_active);
        let on = parse("voice_translate = true\nvoice_translate_provider = \"google\"").unwrap().gateway;
        let counts = crate::frontend::TranslationCounts { applied: 5, skipped: 1, timed_out: 2, failed: 3 };
        let wired = on.lifecycle_hooks_status(false, false, false, (0, 0, 0, 0), Some(counts));
        assert!(wired.voice_translate_configured && wired.voice_translate_active);
        assert_eq!((wired.voice_translated_total, wired.voice_translate_skipped_total, wired.voice_translate_timed_out_total, wired.voice_translate_failed_total), (5, 1, 2, 3));
        let unwired = on.lifecycle_hooks_status(false, false, false, (0, 0, 0, 0), None);
        assert!(unwired.voice_translate_configured && !unwired.voice_translate_active, "configured, but this process has no translation step");
    }

    #[test]
    fn audio_retention_is_off_by_default_with_a_small_encoder() {
        let g = parse("").unwrap().gateway;
        assert_eq!(g.speech_audio_retain_dir, None);
        assert_eq!((g.speech_audio_retain_days, g.speech_audio_retain_max_mb), (30, 256));
        assert_eq!(g.speech_audio_retain_command[0], "opusenc");
        assert!(g.speech_audio_retain_command.iter().any(|arg| arg == "{output}"));
        let on = parse("speech_audio_retain_dir = \"/var/lib/pinshuo/audio\"\nspeech_audio_retain_days = 7\nspeech_audio_retain_max_mb = 64").unwrap().gateway;
        assert_eq!(on.speech_audio_retain_dir.as_deref(), Some("/var/lib/pinshuo/audio"));
        assert_eq!((on.speech_audio_retain_days, on.speech_audio_retain_max_mb), (7, 64));
    }

    #[test]
    fn audio_retention_settings_are_validated() {
        for bad in [
            "speech_audio_retain_days = 0",
            "speech_audio_retain_days = 3651",
            "speech_audio_retain_max_mb = 0",
            "speech_audio_retain_max_mb = 1048577",
            "speech_audio_retain_command = []",
            "speech_audio_retain_command = [\"opusenc\", \"-\", \"out.opus\"]",
        ] {
            assert!(parse(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn export_is_off_by_default() {
        let g = parse("").unwrap().gateway;
        assert_eq!(g.export_listen, None);
        assert_eq!((g.export_buffer_events, g.export_buffer_bytes), (5000, 16 << 20));
    }

    #[test]
    fn export_values_are_read() {
        let g = parse(
            r#"export_listen = "unix:/tmp/pinshuo-export.sock"
export_buffer_events = 200
export_buffer_bytes = 2097152"#,
        )
        .unwrap()
        .gateway;
        assert_eq!(g.export_listen, Some(ListenAddress::Unix("/tmp/pinshuo-export.sock".into())));
        assert_eq!((g.export_buffer_events, g.export_buffer_bytes), (200, 2 << 20));
    }

    #[test]
    fn a_non_loopback_listen_address_needs_the_opt_in() {
        let text = |extra: &str| {
            format!("[gateway]\nlisten = \"tcp:0.0.0.0:50151\"\n{extra}\n[[backend]]\nid = \"a\"\naddress = \"unix:/tmp/a.sock\"\n")
        };
        match GatewayConfig::from_toml_str(&text("")) {
            Err(ConfigError::Invalid { field, .. }) => assert_eq!(field, "gateway.listen"),
            other => panic!("a non-loopback listen address without the opt-in should be invalid, got {other:?}"),
        }
        let g = GatewayConfig::from_toml_str(&text("listen_any_interface = true")).unwrap().gateway;
        assert!(g.listen.is_non_loopback());
        // The opt-in covers `listen` only: the export service stays loopback-only.
        assert!(GatewayConfig::from_toml_str(&text("listen_any_interface = true\nexport_listen = \"tcp:0.0.0.0:9\"")).is_err());
        // A loopback address never needs it, and the default is off.
        let g = parse("").unwrap().gateway;
        assert!(!g.listen_any_interface && !g.listen.is_non_loopback());
    }

    #[test]
    fn export_invalid_values_are_rejected() {
        for (extra, field) in [
            ("export_buffer_events = 99", "export_buffer_events"),
            ("export_buffer_events = 1000001", "export_buffer_events"),
            ("export_buffer_bytes = 1048575", "export_buffer_bytes"),
            ("export_buffer_bytes = 1073741825", "export_buffer_bytes"),
            // Same as the frontend listen (in the test fixture, listen is unix:/tmp/pinshuo-test.sock).
            (r#"export_listen = "unix:/tmp/pinshuo-test.sock""#, "export_listen"),
        ] {
            match parse(extra) {
                Err(ConfigError::Invalid { field: got, .. }) => assert_eq!(got, format!("gateway.{field}"), "{extra}"),
                other => panic!("{extra} should be invalid, got {other:?}"),
            }
        }
        assert!(parse(r#"export_listen = "http://x""#).is_err());
        assert!(parse(r#"export_listen = "tcp:0.0.0.0:9""#).is_err());
    }

    #[test]
    fn lexicon_can_be_switched_off() {
        assert!(!parse("lexicon = false").unwrap().gateway.lexicon);
    }

    #[test]
    fn lexicon_values_are_read() {
        let g = parse(
            r#"lexicon = true
lexicon_path = "/tmp/x/lexicon.jsonl"
lexicon_capacity = 100
lexicon_half_life_days = 7
lexicon_max_chars = 6
lexicon_first_threshold = 3.5
lexicon_inject = "prefix"
lexicon_self_learning = ["wanxiang", "rime-frost"]
lexicon_self_learning_factor = 0.25"#,
        )
        .unwrap()
        .gateway;
        assert!(g.lexicon);
        assert_eq!(g.lexicon_path.as_deref(), Some("/tmp/x/lexicon.jsonl"));
        assert_eq!((g.lexicon_capacity, g.lexicon_half_life_days, g.lexicon_max_chars), (100, 7, 6));
        assert_eq!(g.lexicon_first_threshold, 3.5);
        assert_eq!(g.lexicon_inject, InjectMode::Prefix);
        assert_eq!(g.lexicon_self_learning, ["wanxiang", "rime-frost"]);
        assert_eq!(g.lexicon_self_learning_factor, 0.25);
        assert_eq!(parse(r#"lexicon_inject = "off""#).unwrap().gateway.lexicon_inject, InjectMode::Off);
    }

    #[test]
    fn lexicon_invalid_values_are_rejected() {
        for (extra, field) in [
            ("lexicon_capacity = 0", "lexicon_capacity"),
            ("lexicon_capacity = 100001", "lexicon_capacity"),
            ("lexicon_half_life_days = 0", "lexicon_half_life_days"),
            ("lexicon_half_life_days = 4000", "lexicon_half_life_days"),
            ("lexicon_max_chars = 1", "lexicon_max_chars"),
            ("lexicon_max_chars = 33", "lexicon_max_chars"),
            ("lexicon_first_threshold = 0.0", "lexicon_first_threshold"),
            ("lexicon_first_threshold = -1.0", "lexicon_first_threshold"),
            ("lexicon_self_learning_factor = 1.5", "lexicon_self_learning_factor"),
            ("lexicon_self_learning_factor = -0.1", "lexicon_self_learning_factor"),
            (r#"lexicon_self_learning = ["bad id"]"#, "lexicon_self_learning"),
            (r#"lexicon_self_learning = ["a", "a"]"#, "lexicon_self_learning"),
        ] {
            match parse(extra) {
                Err(ConfigError::Invalid { field: got, .. }) => {
                    assert_eq!(got, format!("gateway.{field}"), "{extra}");
                }
                other => panic!("{extra} should be rejected, got {other:?}"),
            }
        }
        // An unknown injection mode is a parse error, not a silent fall back to the default.
        assert!(parse(r#"lexicon_inject = "everything""#).is_err());
    }

    #[test]
    fn lexicon_path_off_keeps_it_in_memory() {
        let g = parse(r#"lexicon = true
lexicon_path = "off""#)
            .unwrap()
            .gateway;
        assert_eq!(g.lexicon_path.as_deref(), Some("off"));
        assert_eq!(crate::lexicon::path_from_setting(g.lexicon_path.as_deref()), None);
    }
}
