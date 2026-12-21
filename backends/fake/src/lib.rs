//! Pinshuo fake backend (`pinshuo-backend-fake`).
//!
//! Implements `EngineService` from `protocol/engine/engine.proto`: deterministic pinyin and speech,
//! with injectable latency, failures and disconnects. Used by Gateway, probe tools, container end-to-end tests and fcitx5 tests.
//!
//! Library API: [`start`] starts the service on the current tokio runtime and returns a [`FakeServer`] handle.
//! Command line: `pinshuo-backend-fake` (see `src/main.rs` and `README.md`).

pub mod config;
pub mod engine;
pub mod error;
pub mod lexicon;
pub mod server;
pub mod service;

pub use config::{FakeConfig, FakeResources, Faults, HealthConfig, HealthState, SpeechConfig, UtteranceEcho};
pub use error::FakeError;
pub use server::{start, FakeServer, ListenAddr};
