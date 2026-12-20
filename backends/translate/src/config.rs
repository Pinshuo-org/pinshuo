//! Configuration of the adapter. Values that are not valid are errors, never replaced silently.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// The instruction `Flow::translate` writes starts like this; it is the one instruction the container declares (`feature.pinshuo.dev/translation`).
pub const TRANSLATE_PREFIX: &str = "Translate the text into ";

#[derive(Debug, Clone)]
pub struct Config {
    /// Engine id, written into the declaration (the Gateway's backend id is the same).
    pub engine_id: String,
    /// Where `llama-server` listens (loopback).
    pub llama: SocketAddr,
    /// The model file, when the adapter is the one that starts the server. A missing file is reported as a missing dependency, not as a failure.
    pub model: Option<PathBuf>,
    /// The longest text accepted, in characters. The Gateway sends at most 175; above this the answer is `REFUSED` at once.
    pub max_chars: usize,
    /// The longest instruction accepted, in bytes.
    pub max_instruction_bytes: usize,
    /// Deadline when the request has none (`deadline_ms` 0).
    pub default_deadline: Duration,
    /// A deadline above this is refused (the container does not hold a request for longer than a person would wait).
    pub max_deadline: Duration,
    /// A deadline below this is refused: no model answers faster, so waiting for it would only be a timeout.
    pub min_deadline: Duration,
    /// How long after start a refused connection to the model server is reported as "starting" and not as "failed".
    pub startup_grace: Duration,
}

impl Config {
    pub fn new(engine_id: impl Into<String>, llama: SocketAddr) -> Self {
        Self {
            engine_id: engine_id.into(),
            llama,
            model: None,
            max_chars: 400,
            max_instruction_bytes: 1000,
            default_deadline: Duration::from_millis(2000),
            max_deadline: Duration::from_millis(10_000),
            min_deadline: Duration::from_millis(100),
            startup_grace: Duration::from_secs(120),
        }
    }
}
