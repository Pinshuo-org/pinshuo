//! Pinshuo Wanxiang backend (`pinshuo-backend-wanxiang`).
//!
//! Drives the Wanxiang pinyin scheme with librime, serves `EngineService` per `protocol/engine/engine.proto`, and declares pinyin capability only.
//! Voice-related RPCs always return gRPC UNIMPLEMENTED.
//!
//! Layers:
//! - [`ime`]: the input-method engine abstraction [`Ime`]. The real implementation [`rime::RimeIme`] calls librime through a C shim;
//!   [`mock::MockIme`] is a deterministic test double.
//! - [`engine`]: protocol-layer session state: the `session_id` to librime session mapping, candidate snapshots, and result code translation.
//! - [`service`], [`server`]: the gRPC service and listen address.
//!
//! Privacy: pinyin, preedit, candidates and committed text are not written to logs. Logs record only counts, states and fixed messages.

pub mod engine;
pub mod error;
pub mod ime;
pub mod keymap;
pub mod mock;
pub mod rime;
pub mod server;
pub mod service;
pub mod software;

pub use engine::{Engine, EngineConfig, Health};
pub use error::WanxiangError;
pub use ime::{Ime, ImeContext};
pub use server::{start, ListenAddr, WanxiangServer};
pub use software::SoftwareInfo;
