//! Frontend gRPC service (`pinshuo.client.v1.ClientService`): the entry point between native frontends and the Gateway.
//!
//! Implements: opening, closing and isolating sessions; pinyin keystrokes, paging, candidate selection and reset; capability queries; capability-state pushes on SessionEvents
//! (G2); and push-to-talk speech, drafts, final results and cancel, merged with pinyin on commit (G3, see `speech.rs`).
//!
//! Entry points:
//! - [`FrontendListener::bind`]: binds to the configured listen address (loopback TCP or Unix socket).
//!   If the address is in use, the path already exists, or the parent directory is missing, it returns [`FrontendError`] directly and does not pick another address.
//! - [`FrontendListener::serve`]: hands the listener to [`crate::Gateway`] and returns [`FrontendServer`].
//! - [`FrontendServer::shutdown`]: releases all sessions (pinyin compositions are reset on the backend), ends the event streams and stops the service.
//!
//! For design notes and the mapping to `protocol/client/client.proto`, see the file headers of each submodule.
//! Logs and error messages contain only status, error codes and session ids, never recognized text or pinyin content.

mod admin;
mod context;
mod dictation;
mod decision_log;
mod error;
mod finalize;
mod events;
mod export_service;
mod images;
mod lane_health;
mod lexicon_correct;
mod lexicon_replay;
mod pinyin;
mod pinyin_merge;
mod pinyin_multi;
mod service;
mod session;
mod speech;
mod speech_align;
mod speech_corpus;
mod speech_fill;
mod speech_history;
mod speech_merge;
mod speech_multi;
pub(crate) mod speech_phonetic;
mod taps;
mod transport;

pub(crate) use context::MIN_BONUS;
pub(crate) use pinyin_merge::FusionStrategy;
pub(crate) use pinyin_multi::{is_pinyin_letter, letters};
pub use error::FrontendError;
pub use finalize::{FinalizeRequest, Finalized, TranslationCounts, VoiceFinalizer};
pub use lexicon_replay::{replay_selections, ReplayEntry, ReplayLane, ReplayRanks};
pub use speech_corpus::{evaluate_file, EvalReport};
pub use transport::{FrontendListener, FrontendServer};
