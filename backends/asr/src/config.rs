//! Backend configuration. Invalid values are reported as errors, never silently replaced with defaults.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Config {
    /// Engine id, written into the capability declaration, e.g. "sensevoice" or "azure".
    pub engine_id: String,
    /// Unix socket of the recognition service (absolute path).
    pub socket: PathBuf,
    /// Command of the input-level reader (program plus arguments; its standard output is raw mono s16le audio). When `None`, the capability declaration has no `feature.pinshuo.dev/speech-level`.
    pub level_command: Option<Vec<OsString>>,
    /// The recognition service accepts a vocabulary (method `vocabulary.set`). When true, the capability declaration includes `feature.pinshuo.dev/vocabulary`.
    pub vocabulary: bool,
    /// Speech priority (`param.pinshuo.dev/speech-priority`); a smaller number wins. `None` declares nothing. One program running several engines,
    /// gives each engine a different rank, so it is passed on the command line (`--speech-priority`) and not hard-coded in the program.
    pub speech_priority: Option<u32>,
    /// Audio is pushed by the Gateway (decision 0045, feature `feature.pinshuo.dev/audio-input`): the backend hands the audio to the recognition service through `speech.audio`,
    /// and the service no longer records the microphone itself. When true, `level_command` must not be set as well (the Gateway computes the level).
    pub audio_input: bool,
    /// Upper bound on how long to wait after release for the Gateway's audio to reach the service; past it, release proceeds without waiting.
    pub audio_drain_max: Duration,
    /// Upper bound for one request and reply with the service.
    pub io_timeout: Duration,
    /// How long an utterance is kept when no further call arrives. After that, a new press may replace it (so the engine is not held forever if the Gateway exits abnormally).
    pub stale_after: Duration,
}

impl Config {
    pub fn new(engine_id: impl Into<String>, socket: impl Into<PathBuf>) -> Self {
        Self {
            engine_id: engine_id.into(),
            socket: socket.into(),
            level_command: None,
            vocabulary: false,
            speech_priority: None,
            audio_input: false,
            audio_drain_max: Duration::from_secs(3),
            io_timeout: Duration::from_secs(5),
            stale_after: Duration::from_secs(120),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let id = self.engine_id.trim();
        if id.is_empty()
            || id.len() > 32
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "engine_id must be 1 to 32 letters, digits, -, or _, got: {}",
                self.engine_id
            ));
        }
        if !self.socket.is_absolute() {
            return Err("the recognition service socket must be an absolute path".to_string());
        }
        if self.audio_input && self.level_command.is_some() {
            return Err("audio input is captured and leveled by the Gateway, so level_command cannot be set at the same time".to_string());
        }
        if self.audio_input && self.audio_drain_max.is_zero() {
            return Err("audio_drain_max must be greater than 0".to_string());
        }
        if self.io_timeout.is_zero() {
            return Err("io_timeout must be greater than 0".to_string());
        }
        if self.stale_after.is_zero() {
            return Err("stale_after must be greater than 0".to_string());
        }
        Ok(())
    }
}
