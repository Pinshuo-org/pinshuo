//! gRPC service layer: connects `Engine` to `EngineService` and runs fault injection before each RPC.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::Capability;
use pinshuo_proto::engine::engine_service_server::EngineService;
use pinshuo_proto::engine::{
    pinyin_key_response, pinyin_select_response, pinyin_reset_response,
    speech_ack_response, speech_cancel_response, speech_level_response, speech_poll_response,
    speech_press_response, speech_release_response, set_vocabulary_response, GetCapabilitiesRequest,
    GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse, PinyinKeyRequest,
    PinyinKeyResponse, PinyinCandidatesRequest, PinyinCandidatesResponse, pinyin_candidates_response, PinyinResetRequest, PinyinResetResponse, PinyinSelectRequest,
    PinyinSelectResponse, SpeechAckRequest, SpeechAckResponse, SpeechCancelRequest,
    SpeechCancelResponse, SpeechLevelRequest, SpeechLevelResponse, SpeechLevelResult, SpeechPollRequest, SpeechPollResponse, SpeechPressRequest,
    SpeechPressResponse, SpeechReleaseRequest, SpeechReleaseResponse, SetVocabularyRequest,
    SetVocabularyResponse, SetVocabularyResult,
};
use tonic::{Request, Response, Status};

use crate::config::Faults;
use crate::engine::Engine;

/// Fault injection point. Called once when each RPC arrives: counts the call, waits for the fixed delay, and decides whether to fail after N calls.
pub struct Gate {
    calls: AtomicU64,
    delay: Duration,
    fail_after_calls: Option<u64>,
}

impl Gate {
    pub fn new(faults: &Faults) -> Self {
        Self {
            calls: AtomicU64::new(0),
            delay: faults.delay,
            fail_after_calls: faults.fail_after_calls,
        }
    }

    /// Returns the sequence number of this call (starting at 1), for tests and log checks.
    pub async fn enter(&self) -> Result<u64, Status> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if let Some(limit) = self.fail_after_calls {
            if n > limit {
                return Err(Status::unavailable(format!(
                    "injected fault: call {n} is past the configured limit of {limit} calls"
                )));
            }
        }
        Ok(n)
    }
}

pub struct Service {
    engine: Arc<Engine>,
    gate: Gate,
}

impl Service {
    pub fn new(engine: Arc<Engine>, faults: &Faults) -> Self {
        Self {
            engine,
            gate: Gate::new(faults),
        }
    }

    /// An undeclared capability returns gRPC UNIMPLEMENTED (a protocol-level failure, not a business error).
    fn require(&self, capability: Capability) -> Result<(), Status> {
        if self.engine.declares(capability) {
            Ok(())
        } else {
            Err(Status::unimplemented("backend does not declare this capability"))
        }
    }
}

#[tonic::async_trait]
impl EngineService for Service {
    async fn get_capabilities(
        &self,
        _request: Request<GetCapabilitiesRequest>,
    ) -> Result<Response<GetCapabilitiesResponse>, Status> {
        self.gate.enter().await?;
        Ok(Response::new(self.engine.capabilities()))
    }

    async fn get_health(
        &self,
        _request: Request<GetHealthRequest>,
    ) -> Result<Response<GetHealthResponse>, Status> {
        self.gate.enter().await?;
        Ok(Response::new(self.engine.health()))
    }

    async fn pinyin_key(
        &self,
        request: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Pinyin)?;
        let req = request.into_inner();
        let mut reply = self
            .engine
            .pinyin_key(&req.session_id, req.key.as_ref(), req.candidate_page_size);
        // Batch keys (only processed when key-batch is declared; a backend that does not declare it ignores more_keys): press them in order and return only the last result.
        if self.engine.key_batch() {
            if !req.more_keys.is_empty() {
                self.engine.note_batch();
            }
            for more in &req.more_keys {
                if reply.is_err() {
                    break;
                }
                reply = self
                    .engine
                    .pinyin_key(&req.session_id, Some(more), req.candidate_page_size);
            }
        }
        let outcome = match reply {
            Ok(result) => pinyin_key_response::Outcome::Result(result),
            Err(e) => pinyin_key_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(PinyinKeyResponse {
            outcome: Some(outcome),
        }))
    }

    async fn pinyin_select(
        &self,
        request: Request<PinyinSelectRequest>,
    ) -> Result<Response<PinyinSelectResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Pinyin)?;
        let req = request.into_inner();
        let outcome = match self.engine.pinyin_select(
            &req.session_id,
            req.snapshot,
            req.index,
            req.select_key,
        ) {
            Ok(result) => pinyin_select_response::Outcome::Result(result),
            Err(e) => pinyin_select_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(PinyinSelectResponse {
            outcome: Some(outcome),
        }))
    }

    async fn pinyin_reset(
        &self,
        request: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Pinyin)?;
        let req = request.into_inner();
        let outcome = match self.engine.pinyin_reset(&req.session_id) {
            Ok(()) => pinyin_reset_response::Outcome::Result(()),
            Err(e) => pinyin_reset_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(PinyinResetResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_press(
        &self,
        request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Speech)?;
        let req = request.into_inner();
        let outcome = match self.engine.speech_press(&req.session_id, &req.utterance_id) {
            Ok(()) => speech_press_response::Outcome::Result(()),
            Err(e) => speech_press_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(SpeechPressResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_release(
        &self,
        request: Request<SpeechReleaseRequest>,
    ) -> Result<Response<SpeechReleaseResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Speech)?;
        let req = request.into_inner();
        let outcome = match self.engine.speech_release(&req.session_id) {
            Ok(()) => speech_release_response::Outcome::Result(()),
            Err(e) => speech_release_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(SpeechReleaseResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_poll(
        &self,
        request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Speech)?;
        let req = request.into_inner();
        let outcome = match self.engine.speech_poll(&req.session_id) {
            Ok(result) => speech_poll_response::Outcome::Result(result),
            Err(e) => speech_poll_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(SpeechPollResponse {
            outcome: Some(outcome),
        }))
    }

    type SpeechAudioStream = pinshuo_proto::NoSpeechAudio;

    async fn speech_audio(
        &self,
        _: tonic::Request<tonic::Streaming<pinshuo_proto::engine::SpeechAudioIn>>,
    ) -> Result<tonic::Response<Self::SpeechAudioStream>, tonic::Status> {
        pinshuo_proto::speech_audio_unimplemented()
    }

    async fn speech_level(
        &self,
        request: Request<SpeechLevelRequest>,
    ) -> Result<Response<SpeechLevelResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Speech)?;
        if !self.engine.speech_level_declared() {
            return Err(Status::unimplemented("backend does not declare input level"));
        }
        let req = request.into_inner();
        let outcome = match self.engine.speech_level(&req.session_id) {
            Ok(level) => speech_level_response::Outcome::Result(SpeechLevelResult { level }),
            Err(e) => speech_level_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(SpeechLevelResponse {
            outcome: Some(outcome),
        }))
    }

    async fn pinyin_candidates(
        &self,
        request: Request<PinyinCandidatesRequest>,
    ) -> Result<Response<PinyinCandidatesResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Pinyin)?;
        if !self.engine.supports_candidate_depth() {
            return Err(Status::unimplemented("backend does not declare candidate depth"));
        }
        let req = request.into_inner();
        let outcome = match self
            .engine
            .pinyin_candidates(&req.session_id, req.snapshot, req.pages)
        {
            Ok(list) => pinyin_candidates_response::Outcome::Candidates(list),
            Err(e) => pinyin_candidates_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(PinyinCandidatesResponse {
            outcome: Some(outcome),
        }))
    }

    async fn set_vocabulary(
        &self,
        request: Request<SetVocabularyRequest>,
    ) -> Result<Response<SetVocabularyResponse>, Status> {
        self.gate.enter().await?;
        let Some(accepted) = self.engine.set_vocabulary(request.into_inner().phrases) else {
            return Err(Status::unimplemented("backend does not declare vocabulary"));
        };
        Ok(Response::new(SetVocabularyResponse {
            outcome: Some(set_vocabulary_response::Outcome::Result(
                SetVocabularyResult { accepted },
            )),
        }))
    }

    async fn speech_ack(
        &self,
        request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Speech)?;
        let req = request.into_inner();
        let outcome = match self.engine.speech_ack(&req.session_id) {
            Ok(()) => speech_ack_response::Outcome::Result(()),
            Err(e) => speech_ack_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(SpeechAckResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_cancel(
        &self,
        request: Request<SpeechCancelRequest>,
    ) -> Result<Response<SpeechCancelResponse>, Status> {
        self.gate.enter().await?;
        self.require(Capability::Speech)?;
        let req = request.into_inner();
        let outcome = match self.engine.speech_cancel(&req.session_id) {
            Ok(()) => speech_cancel_response::Outcome::Result(()),
            Err(e) => speech_cancel_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(SpeechCancelResponse {
            outcome: Some(outcome),
        }))
    }
}
