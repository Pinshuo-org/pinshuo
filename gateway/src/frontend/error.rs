//! Errors of the frontend service: two kinds.
//!
//! - [`FrontendError`]: transport-layer errors at startup and at runtime (bind failure, service ended abnormally). Corresponds to exit code 1 of the Gateway process.
//! - [`Failure`]: business errors, i.e. `ClientError` in `client.proto`. They go into the error branch of the response,
//!   and never become gRPC status. `invalidates` means that after this failure the session's pinyin composition is no longer trustworthy and must be discarded.

use std::io;
use std::path::PathBuf;

use pinshuo_proto::client as pb;
use pinshuo_proto::client::ClientErrorCode;

/// Errors of the frontend listener and service. The message only states the address and the cause.
#[derive(Debug, thiserror::Error)]
pub enum FrontendError {
    /// The listen address is already in use (the port is taken by another process).
    #[error("listen address {address} is already in use")]
    AddressInUse { address: String },

    /// The Unix socket path already exists and is not a leftover socket. The Gateway does not overwrite or delete it; the operator must handle it.
    #[error("unix socket path already exists, not overwriting: {}", path.display())]
    SocketPathExists { path: PathBuf },

    /// The parent directory of the Unix socket path does not exist.
    #[error("parent directory of unix socket path does not exist: {}", path.display())]
    SocketParentMissing { path: PathBuf },

    /// Other bind failures.
    #[error("failed to listen on {address}: {source}")]
    Bind {
        address: String,
        #[source]
        source: io::Error,
    },

    /// Transport error while the service was running.
    #[error("frontend service failed while running: {0}")]
    Serve(#[from] tonic::transport::Error),

    /// The service task ended abnormally (for example, a panic).
    #[error("frontend service task ended abnormally: {0}")]
    Join(#[from] tokio::task::JoinError),
}

/// Business failure: corresponds to `ClientError`. `message` is a fixed short explanation and contains no recognized text or pinyin content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Failure {
    pub code: ClientErrorCode,
    pub message: &'static str,
    /// True: the session's pinyin composition is not trustworthy (the backend may still hold it); it must be discarded, and the backend reset before the next use.
    pub invalidates: bool,
}

impl Failure {
    pub const fn new(code: ClientErrorCode, message: &'static str, invalidates: bool) -> Self {
        Self {
            code,
            message,
            invalidates,
        }
    }

    /// Capability unavailable: backend unavailable, degraded to unavailable, call timed out, or disconnected. The frontend should hand the keystroke back to the application.
    pub const fn unavailable() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "pinyin capability unavailable, keystroke handed back to the app",
            true,
        )
    }

    /// Composition discarded (backend disconnected, changed generation, or became unavailable). Used for the `composition_lost` event of PinyinEvents, telling the frontend to clear the pre-edit.
    pub const fn composition_lost() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "pinyin composition discarded, please clear the pre-edit",
            false,
        )
    }

    pub const fn unknown_session() -> Self {
        Self::new(ClientErrorCode::UnknownSession, "session does not exist or is closed", false)
    }

    pub const fn invalid_request(message: &'static str) -> Self {
        Self::new(ClientErrorCode::InvalidRequest, message, false)
    }

    pub const fn stale_candidates() -> Self {
        Self::new(
            ClientErrorCode::StaleCandidates,
            "candidate expired or there are no candidates now",
            false,
        )
    }

    pub const fn invalid_candidate() -> Self {
        Self::new(
            ClientErrorCode::InvalidCandidate,
            "candidate index is outside the current page",
            false,
        )
    }

    pub const fn internal(message: &'static str) -> Self {
        Self::new(ClientErrorCode::Internal, message, true)
    }

    // -- Speech (G3). A speech failure does not discard the pinyin composition, so invalidates is always false.

    /// Speech capability unavailable: backend unavailable, timed out, or disconnected. Pinyin is not affected.
    pub const fn speech_unavailable() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "speech capability unavailable, pinyin still works",
            false,
        )
    }

    /// The speech session no longer exists on the backend side (after a backend restart or disconnect). The session remains usable and can be pressed again.
    pub const fn speech_lost() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "Voice session was lost, please press and hold again",
            false,
        )
    }

    /// Timed out waiting for the final result after release.
    pub const fn speech_timeout() -> Self {
        Self::new(
            ClientErrorCode::CapabilityUnavailable,
            "speech recognition timed out, no final result received",
            false,
        )
    }

    /// Speech in the same session is still in progress; both pinyin requests and repeated presses return this.
    pub const fn speech_in_progress() -> Self {
        Self::new(
            ClientErrorCode::SpeechInProgress,
            "speech still in progress, please release or cancel first",
            false,
        )
    }

    /// Speech cannot start while the pinyin composition is non-empty. The composition is not discarded; the frontend should choose a candidate or reset first.
    pub const fn pinyin_composing() -> Self {
        Self::new(
            ClientErrorCode::PinyinComposing,
            "pinyin composition is not empty, cannot start speech; choose a candidate or reset first",
            false,
        )
    }

    /// Release while no speech is in progress.
    pub const fn not_in_speech() -> Self {
        Self::new(ClientErrorCode::NotInSpeech, "no speech in progress", false)
    }

    /// There is no previous choice to reopen (`SpeechReopenChoice`).
    pub const fn no_previous_choice() -> Self {
        Self::new(
            ClientErrorCode::NoPreviousChoice,
            "no previous choice to reopen",
            false,
        )
    }

    /// Voice is refused in a password or other sensitive input field (decision 0037 addendum). Nothing was started: no audio captured, no engine pressed, nothing recorded.
    pub const fn speech_not_allowed() -> Self {
        Self::new(
            ClientErrorCode::SpeechNotAllowed,
            "voice is not supported in this input field",
            false,
        )
    }

    /// The engine is occupied by another session. The two sessions do not discard each other's composition or speech.
    pub const fn engine_busy() -> Self {
        Self::new(
            ClientErrorCode::EngineBusy,
            "engine is occupied by another session, please try again later",
            false,
        )
    }

    /// Speech requires the event stream to be opened first: results are delivered only via SessionEvents, and without a stream there is nowhere to send them.
    pub const fn speech_needs_event_stream() -> Self {
        Self::new(
            ClientErrorCode::InvalidRequest,
            "Voice needs the SessionEvents event stream to be opened first",
            false,
        )
    }

    /// Convert to a protocol message.
    pub fn to_proto(self) -> pb::ClientError {
        pb::ClientError {
            code: self.code as i32,
            message: self.message.to_string(),
        }
    }
}
