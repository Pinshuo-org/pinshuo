//! Pinshuo Gateway core (library).
//!
//! G1 does backend registration, capability discovery, health checks, timeouts and degradation. G2 adds the frontend gRPC service on top (`frontend` module),
//! and the G3 speech sessions use the handles here directly as well.
//!
//! Main entry points:
//! - [`GatewayConfig`]: reads and validates the TOML configuration.
//! - [`Gateway::start`]: registers backends, starts background tasks, and returns a handle.
//! - [`Gateway::snapshot`] and [`Gateway::subscribe`]: query capability states and routes, and subscribe to changes.
//! - [`Gateway::backend_for`]: gets the client handle for a capability's backend; [`BackendHandle::call`] calls with a timeout.
//! - [`FrontendListener::bind`] and [`FrontendListener::serve`]: bind the frontend address and serve ClientService;
//!   [`FrontendServer::shutdown`] releases all sessions and stops the service.
//!
//! Logs and error messages contain only status, address, capability name and error code, never recognized text or pinyin content.

mod audio;
mod backend;
mod config;
mod discovery;
mod error;
mod export;
mod frontend;
mod gateway;
mod lexicon;
mod postprocess;
mod resources;
mod retain;
mod restart;
mod route;
mod status;
mod telemetry;
mod traffic;
mod vad;
mod translate;
mod translate_online;
mod vocabulary;
mod vocabulary_fuzzy;
mod voiceprint;
#[cfg(test)]
mod vocabulary_replay;

pub use config::{
    BackendAddress, BackendConfig, ConfigError, GatewayConfig, GatewaySection, InjectMode, ListenAddress,
    DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_DISCOVER_TIMEOUT_MS, DEFAULT_HEALTH_INTERVAL_MS, DEFAULT_REQUEST_TIMEOUT_MS,
    DEFAULT_RETRY_INITIAL_MS, DEFAULT_RETRY_MAX_MS, DEFAULT_SPEECH_FINAL_TIMEOUT_MS,
};
pub use discovery::DiscoveryReport;
pub use telemetry::Telemetry;
pub use error::{CallError, GatewayError};
pub use frontend::{
    evaluate_file as evaluate_speech_corpus, replay_selections, EvalReport, FrontendError, FrontendListener,
    FinalizeRequest, Finalized, FrontendServer, ReplayEntry, ReplayLane, ReplayRanks, TranslationCounts, VoiceFinalizer,
};
pub use gateway::{BackendHandle, Gateway};
pub use translate::Translator;
pub use lexicon::{run_offline as lexicon_offline, OfflineAction, OfflineError};
pub use status::{
    BackendStatus, Capability, CapabilityStatus, Hosting, Location, ServiceState, Snapshot,
    StatusReason,
};
