//! Pinshuo speech adapter backend (backends/asr).
//!
//! The speech recognition services of the taijie-ime family (iFlytek, local SenseVoice, Azure, Qwen3-ASR, Fun-ASR; Doubao has the same interface)
//! each open a Unix socket in the user's runtime directory and speak the same JSON-line interface: `status`, `speech.press`, `speech.release`,
//! `speech.poll`, `speech.ack`, `speech.cancel` (see `doubao-input-service/doubao-input-service/references/socket-api.md`).
//! This backend exposes one of these services, as a speech-only backend, through `protocol/engine/engine.proto`. One service per process,
//! told apart by `--engine-id`; each is registered as one entry in the Gateway configuration.
//!
//! Convention with the service: a session belongs to its connection, so each utterance opens its own connection, kept until it is confirmed, cancelled or fails; a dropped connection counts as a cancel.

mod audio;
pub mod config;
pub mod level;
pub mod listen;
pub mod remote;
pub mod service;

pub use config::Config;
pub use service::Service;
