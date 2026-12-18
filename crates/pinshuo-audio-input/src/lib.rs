//! Shared parts for engine backends that receive audio pushed by the Gateway (pinshuo decision 0045, optional feature `feature.pinshuo.dev/audio-input`).
//!
//! - [`serve`]: validates and dispatches `SpeechAudio` streams; a backend only implements [`AudioStreamHandler`].
//! - [`Assembler`]: de-duplicates and reorders by byte offset, and only emits contiguous audio.
//! - [`AudioInput`]: writes the assembled audio into the virtual microphone (`pacat` writing to the PulseAudio null-sink) at real-time speed,
//!   and asks the Gateway to resend when needed (used by Sogou and Doubao).
//!
//! Audio stays in memory only: it is never written to disk or logged.

mod serve;
mod virtual_mic;

pub use serve::{serve, AudioStreamHandler, ReplayTx, SpeechAudioStream};
pub use virtual_mic::*;
