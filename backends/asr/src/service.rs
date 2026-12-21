//! Engine service: exposes one recognition service's socket interface as an `EngineService`, with speech capability only.
//!
//! - One connection to the service per utterance (the service tells sessions apart by connection). The connection closes on confirm, cancel, failure or no speech; closing means cancel.
//! - Only one utterance at a time (the service itself allows only one). Another `session_id` pressed while occupied returns ENGINE_HELD_BY_SPEECH.
//!   If the occupation exceeds `stale_after` with no further calls, it is treated as abandoned and a new press may replace it (the old connection is closed first).
//! - Each operation runs to completion in its own task, so it does not stop halfway even if the gRPC call is cancelled by the peer (consistent with the Doubao backend).
//! - The service's `recognition_failed`, `engine_unavailable` and similar reasons are returned only as fixed descriptions; the details the service gives are not forwarded;
//!   recognized text is passed only in memory and never logged.
//! - Pinyin-related RPCs return gRPC UNIMPLEMENTED: the capability declaration has no pinyin, so the Gateway will not route them here.

use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Instant;

use pinshuo_proto::engine::engine_service_server::EngineService;
use pinshuo_proto::engine::speech_poll_result::State as PollState;
use pinshuo_proto::engine::{
    speech_ack_response, speech_cancel_response, speech_level_response, speech_poll_response,
    set_vocabulary_response, speech_press_response, speech_release_response, EngineError, ErrorCode,
    GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse,
    HealthReason, HealthState, PinyinKeyRequest, PinyinKeyResponse, PinyinResetRequest,
    PinyinResetResponse, PinyinSelectRequest, PinyinSelectResponse, SpeechAckRequest,
    SpeechAckResponse, SpeechCancelRequest, SpeechCancelResponse, SpeechDraft, SpeechFinal,
    SpeechLevelRequest, SpeechLevelResponse, SpeechLevelResult, SpeechNoSpeech, SpeechPending,
    SpeechPollRequest, SpeechPollResponse, SpeechPollResult, SpeechPressRequest,
    SpeechPressResponse, SpeechReleaseRequest, SpeechReleaseResponse, SetVocabularyRequest,
    SetVocabularyResponse, SetVocabularyResult,
};
use pinshuo_proto::{feature, label, Capability};
use serde_json::Value;
use tokio::sync::Mutex;
use tonic::{Request, Response, Status};

use crate::audio::AudioLink;
use crate::config::Config;
use crate::level::LevelMeter;
use crate::remote::{Broken, Conn, Reply};

/// One business refusal: an error code plus a fixed description.
#[derive(Debug, Clone, Copy)]
struct Rejection {
    code: ErrorCode,
    message: &'static str,
}

impl Rejection {
    const fn new(code: ErrorCode, message: &'static str) -> Self {
        Self { code, message }
    }
    const fn unknown_session() -> Self {
        Self::new(ErrorCode::UnknownSession, "speech session does not exist, or belongs to another session")
    }
    const fn unavailable() -> Self {
        Self::new(ErrorCode::EngineUnavailable, "recognition service not ready or unreachable")
    }
}

impl From<Rejection> for EngineError {
    fn from(r: Rejection) -> Self {
        EngineError {
            code: r.code as i32,
            message: r.message.to_string(),
        }
    }
}

/// An utterance in progress.
struct Active {
    session_id: String,
    /// The `utterance_id` of the press (decision 0070), echoed in every poll result; empty when the caller sent none.
    utterance_id: String,
    /// Session id given by the service.
    remote: u64,
    conn: Conn,
    released: bool,
    /// The service already reported no speech on release (a tap); the next poll returns it.
    no_speech: bool,
    meter: Option<LevelMeter>,
    /// In audio-input mode, the audio channel of this utterance (decision 0045).
    audio: Option<Arc<AudioLink>>,
    touched: Instant,
}

struct Inner {
    config: Config,
    active: Mutex<Option<Active>>,
    /// Audio channel of the current utterance (weak reference: the channel ends when `Active` is dropped). The `SpeechAudio` stream finds it here.
    audio: StdMutex<Weak<AudioLink>>,
    /// Reads this container's resource usage for the health check (decision 0026).
    resources: pinshuo_resources::ResourceReader,
}

#[derive(Clone)]
pub struct Service {
    inner: Arc<Inner>,
}

impl Service {
    pub fn new(config: Config) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                active: Mutex::new(None),
                audio: StdMutex::new(Weak::new()),
                resources: pinshuo_resources::ResourceReader::from_env(),
            }),
        })
    }

    /// The `session_id` of the speech session holding the recognition service (from press until confirm or cancel). An abandoned one (past `stale_after`
    /// with no further calls) does not count. A backend sharing one engine between pinyin and speech uses this to return an occupancy conflict to pinyin requests.
    pub async fn speech_holder(&self) -> Option<String> {
        let slot = self.inner.active.lock().await;
        slot.as_ref()
            .filter(|active| active.touched.elapsed() < self.inner.config.stale_after)
            .map(|active| active.session_id.clone())
    }

    pub(crate) fn audio_link(&self) -> Option<Arc<AudioLink>> {
        self.inner
            .audio
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade()
    }

    /// Run one operation to completion in its own task.
    async fn detached<T, F, Fut>(&self, op: F) -> Result<T, Rejection>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Inner>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, Rejection>> + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        match tokio::spawn(op(inner)).await {
            Ok(result) => result,
            Err(_) => Err(Rejection::unavailable()),
        }
    }
}

fn broken(_why: Broken) -> Rejection {
    Rejection::unavailable()
}

/// Map the service's refusal reasons to protocol error codes.
fn refusal(reason: &str) -> Rejection {
    match reason {
        "pinyin_busy" => Rejection::new(ErrorCode::EngineHeldByPinyin, "engine is held by a pinyin session"),
        "speech_busy" => {
            Rejection::new(ErrorCode::EngineHeldBySpeech, "recognition service is held by another utterance")
        }
        "unknown_session" => Rejection::unknown_session(),
        "final_not_ready" => Rejection::new(ErrorCode::FinalNotReady, "no final result yet"),
        "recognition_failed" => Rejection::new(ErrorCode::EngineUnavailable, "recognition failed"),
        _ => Rejection::unavailable(),
    }
}

impl Inner {
    /// Check that the session belongs to the caller and refresh its activity time.
    fn require<'a>(
        slot: &'a mut Option<Active>,
        session_id: &str,
    ) -> Result<&'a mut Active, Rejection> {
        match slot {
            Some(active) if active.session_id == session_id => {
                active.touched = Instant::now();
                Ok(active)
            }
            _ => Err(Rejection::unknown_session()),
        }
    }

    /// Hand the whole vocabulary table to the recognition service (unrelated to any speech session; uses its own connection). The service replies `accepted` (the number of entries it adopted);
    /// if the service lacks this method or refuses, its details are not forwarded; only a fixed description is returned.
    async fn set_vocabulary(&self, phrases: Vec<String>) -> Result<u32, Rejection> {
        let sent = phrases.len() as u32;
        let mut conn = Conn::open(&self.config.socket, self.config.io_timeout)
            .await
            .map_err(broken)?;
        let params = serde_json::json!({ "phrases": phrases });
        match conn
            .call_with("vocabulary.set", None, Some(params))
            .await
            .map_err(broken)?
        {
            Reply::Ok(result) => Ok(result
                .get("accepted")
                .and_then(Value::as_u64)
                .map_or(sent, |n| n.min(u64::from(u32::MAX)) as u32)),
            Reply::Refused(_) => Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "recognition service did not adopt this vocabulary",
            )),
        }
    }

    async fn press(&self, session_id: &str, utterance_id: &str) -> Result<(), Rejection> {
        if session_id.is_empty() {
            return Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "session_id must not be empty",
            ));
        }
        let mut slot = self.active.lock().await;
        if let Some(active) = slot.as_ref() {
            let abandoned = active.touched.elapsed() >= self.config.stale_after;
            if active.session_id != session_id && !abandoned {
                return Err(Rejection::new(
                    ErrorCode::EngineHeldBySpeech,
                    "recognition service is held by another utterance",
                ));
            }
        }
        // Same session pressed again, or the old session abandoned: close the old connection (the service treats a closed connection as cancel).
        *slot = None;
        let mut conn = Conn::open(&self.config.socket, self.config.io_timeout)
            .await
            .map_err(broken)?;
        let remote = match conn.call("speech.press", None).await.map_err(broken)? {
            Reply::Ok(result) => result
                .get("session")
                .and_then(Value::as_u64)
                .ok_or_else(Rejection::unavailable)?,
            Reply::Refused(reason) => return Err(refusal(&reason)),
        };
        let meter = self
            .config
            .level_command
            .as_deref()
            .and_then(LevelMeter::spawn);
        // Audio input: open a separate connection just for audio; if it cannot be opened the press does not count (the session connection closes together with `conn`, and the service treats that as cancel).
        let audio = if self.config.audio_input {
            let audio_conn = Conn::open(&self.config.socket, self.config.io_timeout)
                .await
                .map_err(broken)?;
            let link = AudioLink::start(session_id.to_string(), remote, audio_conn);
            *self.audio.lock().unwrap_or_else(|p| p.into_inner()) = Arc::downgrade(&link);
            Some(link)
        } else {
            None
        };
        *slot = Some(Active {
            session_id: session_id.to_string(),
            utterance_id: utterance_id.to_string(),
            remote,
            conn,
            released: false,
            no_speech: false,
            meter,
            audio,
            touched: Instant::now(),
        });
        Ok(())
    }

    async fn release(&self, session_id: &str) -> Result<(), Rejection> {
        let mut slot = self.active.lock().await;
        let active = Self::require(&mut slot, session_id)?;
        if active.released {
            return Ok(());
        }
        let remote = active.remote;
        // When the Gateway pushes the audio, the service stops recording and recognizes as soon as it receives release, so first wait until all audio has been sent to the service.
        if let Some(link) = active.audio.clone() {
            if link.was_opened() {
                link.wait_done(self.config.audio_drain_max).await;
            }
            link.stop(self.config.io_timeout).await;
        }
        let result = active.conn.call("speech.release", Some(remote)).await;
        match result {
            Ok(Reply::Ok(result)) => {
                let active = slot.as_mut().expect("held above");
                active.released = true;
                active.meter = None;
                // Tap: the service reported no speech already at release.
                active.no_speech = result.get("kind").and_then(Value::as_str) == Some("no_speech");
                Ok(())
            }
            Ok(Reply::Refused(reason)) => {
                *slot = None;
                Err(refusal(&reason))
            }
            Err(why) => {
                *slot = None;
                Err(broken(why))
            }
        }
    }

    /// A poll whose result carries the press's `utterance_id` (decision 0070).
    async fn poll(&self, session_id: &str) -> Result<SpeechPollResult, Rejection> {
        let utterance_id = {
            let slot = self.active.lock().await;
            slot.as_ref()
                .filter(|active| active.session_id == session_id)
                .map(|active| active.utterance_id.clone())
                .unwrap_or_default()
        };
        let mut result = self.poll_state(session_id).await?;
        result.utterance_id = utterance_id;
        Ok(result)
    }

    async fn poll_state(&self, session_id: &str) -> Result<SpeechPollResult, Rejection> {
        let mut slot = self.active.lock().await;
        let active = Self::require(&mut slot, session_id)?;
        if active.no_speech {
            *slot = None;
            return Ok(state(PollState::NoSpeech(SpeechNoSpeech {})));
        }
        let remote = active.remote;
        match active.conn.call("speech.poll", Some(remote)).await {
            Ok(Reply::Ok(result)) => {
                let text = || {
                    result
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                match result.get("kind").and_then(Value::as_str) {
                    Some("pending") => Ok(state(PollState::Pending(SpeechPending {}))),
                    Some("draft") => Ok(state(PollState::Draft(SpeechDraft { text: text() }))),
                    Some("final") => {
                        Ok(state(PollState::FinalResult(SpeechFinal { text: text() })))
                    }
                    Some("no_speech") => {
                        *slot = None;
                        Ok(state(PollState::NoSpeech(SpeechNoSpeech {})))
                    }
                    _ => {
                        *slot = None;
                        Err(Rejection::unavailable())
                    }
                }
            }
            Ok(Reply::Refused(reason)) => {
                // The service has already ended this utterance (recognition failed, session lost): end it here too.
                *slot = None;
                Err(refusal(&reason))
            }
            Err(why) => {
                *slot = None;
                Err(broken(why))
            }
        }
    }

    async fn ack(&self, session_id: &str) -> Result<(), Rejection> {
        let mut slot = self.active.lock().await;
        let active = Self::require(&mut slot, session_id)?;
        let remote = active.remote;
        match active.conn.call("speech.ack", Some(remote)).await {
            Ok(Reply::Ok(_)) => {
                *slot = None;
                Ok(())
            }
            // No final result yet: the session is kept and the caller retries later.
            Ok(Reply::Refused(reason)) if reason == "final_not_ready" => Err(refusal(&reason)),
            Ok(Reply::Refused(reason)) => {
                *slot = None;
                Err(refusal(&reason))
            }
            Err(why) => {
                *slot = None;
                Err(broken(why))
            }
        }
    }

    async fn cancel(&self, session_id: &str) -> Result<(), Rejection> {
        let mut slot = self.active.lock().await;
        let active = Self::require(&mut slot, session_id)?;
        let remote = active.remote;
        // Best-effort cancel; the connection is closed whether or not it succeeds (the service also treats closing the connection as cancel).
        let _ = active.conn.call("speech.cancel", Some(remote)).await;
        *slot = None;
        Ok(())
    }

    async fn level(&self, session_id: &str) -> Result<f32, Rejection> {
        let mut slot = self.active.lock().await;
        let active = match slot.as_mut() {
            Some(active) if active.session_id == session_id && !active.released => active,
            _ => return Err(Rejection::unknown_session()),
        };
        match &active.meter {
            Some(meter) => Ok(meter.level()),
            None => Err(Rejection::unavailable()),
        }
    }

    /// Ask the service for its status once and map it to a health state. A new connection is opened each time, so the speech session's connection is not used.
    async fn health(&self) -> GetHealthResponse {
        let usage = self.resources.read();
        let health = move |state: HealthState, reason: HealthReason, detail: &str| GetHealthResponse {
            state: state as i32,
            reason: reason as i32,
            detail: detail.to_string(),
            resources: Some(usage.clone()),
        };
        let mut conn = match Conn::open(&self.config.socket, self.config.io_timeout).await {
            Ok(conn) => conn,
            Err(_) => {
                return health(
                    HealthState::Unavailable,
                    HealthReason::DependencyMissing,
                    "recognition service is not running (cannot connect to its socket)",
                )
            }
        };
        match conn.call("status", None).await {
            Ok(Reply::Ok(result)) => match result.get("state").and_then(Value::as_str) {
                Some("ready") => health(HealthState::Ready, HealthReason::None, ""),
                Some("starting") => health(
                    HealthState::Unavailable,
                    HealthReason::Starting,
                    "recognition service is starting",
                ),
                Some(_) => health(
                    HealthState::Unavailable,
                    HealthReason::Failed,
                    "recognition service reports unavailable; see the service's own status for details",
                ),
                None => health(
                    HealthState::Unavailable,
                    HealthReason::Other,
                    "recognition service status reply is invalid",
                ),
            },
            _ => health(
                HealthState::Unavailable,
                HealthReason::Failed,
                "recognition service did not answer the status request",
            ),
        }
    }
}

fn state(state: PollState) -> SpeechPollResult {
    SpeechPollResult { state: Some(state), utterance_id: String::new() }
}

fn no_pinyin<T>() -> Result<T, Status> {
    Err(Status::unimplemented("this backend has speech capability only"))
}

#[tonic::async_trait]
impl EngineService for Service {
    async fn get_capabilities(
        &self,
        _request: Request<GetCapabilitiesRequest>,
    ) -> Result<Response<GetCapabilitiesResponse>, Status> {
        let mut declaration = GetCapabilitiesResponse::new(self.inner.config.engine_id.clone())
            .with_engine_version(env!("CARGO_PKG_VERSION"))
            .with_label(label::KIND, "asr")
            .with_capability(Capability::Speech)
            .with_feature_if(self.inner.config.level_command.is_some(), feature::SPEECH_LEVEL)
            .with_feature_if(self.inner.config.audio_input, feature::AUDIO_INPUT)
            .with_feature_if(self.inner.config.vocabulary, feature::VOCABULARY)
            .with_feature(feature::UTTERANCE_ID)
            .with_feature(feature::RESOURCE_USAGE);
        if let Some(priority) = self.inner.config.speech_priority {
            declaration = declaration.with_priority(Capability::Speech, priority);
        }
        Ok(Response::new(declaration))
    }

    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, Status> {
        Err(Status::unimplemented("backend did not declare pinyin candidates capability"))
    }

    async fn set_vocabulary(
        &self,
        request: Request<SetVocabularyRequest>,
    ) -> Result<Response<SetVocabularyResponse>, Status> {
        if !self.inner.config.vocabulary {
            return Err(Status::unimplemented("backend did not declare vocabulary capability"));
        }
        let phrases = request.into_inner().phrases;
        let outcome = match self
            .detached(move |i| async move { i.set_vocabulary(phrases).await })
            .await
        {
            Ok(accepted) => set_vocabulary_response::Outcome::Result(SetVocabularyResult { accepted }),
            Err(r) => set_vocabulary_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SetVocabularyResponse {
            outcome: Some(outcome),
        }))
    }

    async fn get_health(
        &self,
        _request: Request<GetHealthRequest>,
    ) -> Result<Response<GetHealthResponse>, Status> {
        Ok(Response::new(self.inner.health().await))
    }

    async fn pinyin_key(
        &self,
        _: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        no_pinyin()
    }

    async fn pinyin_select(
        &self,
        _: Request<PinyinSelectRequest>,
    ) -> Result<Response<PinyinSelectResponse>, Status> {
        no_pinyin()
    }

    async fn pinyin_reset(
        &self,
        _: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        no_pinyin()
    }

    async fn speech_press(
        &self,
        request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        let request = request.into_inner();
        let (id, utterance) = (request.session_id, request.utterance_id);
        let outcome = match self
            .detached(move |i| async move { i.press(&id, &utterance).await })
            .await
        {
            Ok(()) => speech_press_response::Outcome::Result(()),
            Err(r) => speech_press_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechPressResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_release(
        &self,
        request: Request<SpeechReleaseRequest>,
    ) -> Result<Response<SpeechReleaseResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.release(&id).await })
            .await
        {
            Ok(()) => speech_release_response::Outcome::Result(()),
            Err(r) => speech_release_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechReleaseResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_poll(
        &self,
        request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.poll(&id).await })
            .await
        {
            Ok(result) => speech_poll_response::Outcome::Result(result),
            Err(r) => speech_poll_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechPollResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_ack(
        &self,
        request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.ack(&id).await })
            .await
        {
            Ok(()) => speech_ack_response::Outcome::Result(()),
            Err(r) => speech_ack_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechAckResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_cancel(
        &self,
        request: Request<SpeechCancelRequest>,
    ) -> Result<Response<SpeechCancelResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.cancel(&id).await })
            .await
        {
            Ok(()) => speech_cancel_response::Outcome::Result(()),
            Err(r) => speech_cancel_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechCancelResponse {
            outcome: Some(outcome),
        }))
    }

    type SpeechAudioStream = pinshuo_audio_input::SpeechAudioStream;

    /// Audio pushed by the Gateway (decision 0045). Only a backend with audio input enabled declares and accepts it; validation is in the shared crate's `serve`.
    async fn speech_audio(
        &self,
        request: tonic::Request<tonic::Streaming<pinshuo_proto::engine::SpeechAudioIn>>,
    ) -> Result<tonic::Response<Self::SpeechAudioStream>, tonic::Status> {
        if !self.inner.config.audio_input {
            return Err(Status::unimplemented("backend did not declare audio input"));
        }
        Ok(pinshuo_audio_input::serve(
            Arc::new(self.clone()),
            request.into_inner(),
        ))
    }

    async fn speech_level(
        &self,
        request: Request<SpeechLevelRequest>,
    ) -> Result<Response<SpeechLevelResponse>, Status> {
        // No level declared (no --level-command, e.g. audio is pushed by the Gateway, which computes the level) is UNIMPLEMENTED, consistent with features.md.
        if self.inner.config.level_command.is_none() {
            return Err(Status::unimplemented("backend did not declare input level"));
        }
        let id = request.into_inner().session_id;
        let outcome = match self.inner.level(&id).await {
            Ok(level) => speech_level_response::Outcome::Result(SpeechLevelResult { level }),
            Err(r) => speech_level_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechLevelResponse {
            outcome: Some(outcome),
        }))
    }
}
