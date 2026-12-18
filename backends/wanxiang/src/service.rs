//! gRPC service layer: connects [`Engine`] to `EngineService`.
//!
//! Only pinyin-related RPCs are implemented. Voice and vocabulary return gRPC UNIMPLEMENTED: they are absent from the capability declaration,
//! so the Gateway never calls them (a protocol-level failure, not a business error).
//! librime calls are synchronous and can take tens of milliseconds (Wanxiang uses Lua), so they run in `spawn_blocking` and do not block the async runtime.

use std::sync::Arc;

use pinshuo_proto::engine::engine_service_server::EngineService;
use pinshuo_proto::engine::{
    pinyin_key_response, pinyin_reset_response, pinyin_select_response, GetCapabilitiesRequest,
    GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse, PinyinKeyRequest,
    PinyinKeyResponse, PinyinResetRequest, PinyinResetResponse, PinyinSelectRequest,
    PinyinSelectResponse, SetVocabularyRequest, SetVocabularyResponse, SpeechAckRequest,
    SpeechAckResponse, SpeechCancelRequest, SpeechCancelResponse, SpeechLevelRequest,
    SpeechLevelResponse, SpeechPollRequest, SpeechPollResponse, SpeechPressRequest,
    SpeechPressResponse, SpeechReleaseRequest, SpeechReleaseResponse,
};
use tonic::{Request, Response, Status};

use crate::engine::Engine;

pub struct Service {
    engine: Arc<Engine>,
}

impl Service {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }
}

fn not_speech() -> Status {
    Status::unimplemented("The Wanxiang backend only provides pinyin")
}

/// Runs a block of synchronous code on a blocking thread. A thread that ends abnormally counts as an internal error.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, Status> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| Status::internal("backend internal error"))
}

#[tonic::async_trait]
impl EngineService for Service {
    async fn get_capabilities(
        &self,
        _request: Request<GetCapabilitiesRequest>,
    ) -> Result<Response<GetCapabilitiesResponse>, Status> {
        Ok(Response::new(self.engine.capabilities()))
    }

    async fn get_health(
        &self,
        _request: Request<GetHealthRequest>,
    ) -> Result<Response<GetHealthResponse>, Status> {
        Ok(Response::new(self.engine.health()))
    }

    async fn pinyin_key(
        &self,
        request: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        let req = request.into_inner();
        let engine = self.engine.clone();
        let result = blocking(move || {
            engine.pinyin_key(&req.session_id, req.key.as_ref(), req.candidate_page_size)
        })
        .await?;
        let outcome = match result {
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
        let req = request.into_inner();
        let engine = self.engine.clone();
        let result = blocking(move || {
            engine.pinyin_select(&req.session_id, req.snapshot, req.index, req.select_key)
        })
        .await?;
        let outcome = match result {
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
        let req = request.into_inner();
        let engine = self.engine.clone();
        let result = blocking(move || engine.pinyin_reset(&req.session_id)).await?;
        let outcome = match result {
            Ok(()) => pinyin_reset_response::Outcome::Result(()),
            Err(e) => pinyin_reset_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(PinyinResetResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_press(
        &self,
        _request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        Err(not_speech())
    }

    async fn speech_release(
        &self,
        _request: Request<SpeechReleaseRequest>,
    ) -> Result<Response<SpeechReleaseResponse>, Status> {
        Err(not_speech())
    }

    async fn speech_poll(
        &self,
        _request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, Status> {
        Err(not_speech())
    }

    async fn speech_ack(
        &self,
        _request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, Status> {
        Err(not_speech())
    }

    async fn speech_cancel(
        &self,
        _request: Request<SpeechCancelRequest>,
    ) -> Result<Response<SpeechCancelResponse>, Status> {
        Err(not_speech())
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
        _request: Request<SpeechLevelRequest>,
    ) -> Result<Response<SpeechLevelResponse>, Status> {
        Err(not_speech())
    }

    async fn pinyin_candidates(
        &self,
        request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, Status> {
        if !self.engine.supports_candidate_depth() {
            return Err(Status::unimplemented("backend does not declare the deep-read capability"));
        }
        let req = request.into_inner();
        let engine = self.engine.clone();
        let result =
            blocking(move || engine.pinyin_candidates(&req.session_id, req.snapshot, req.pages))
                .await?;
        let outcome = match result {
            Ok(list) => pinshuo_proto::engine::pinyin_candidates_response::Outcome::Candidates(list),
            Err(e) => pinshuo_proto::engine::pinyin_candidates_response::Outcome::Error(e.into()),
        };
        Ok(Response::new(pinshuo_proto::engine::PinyinCandidatesResponse {
            outcome: Some(outcome),
        }))
    }

    async fn set_vocabulary(
        &self,
        _request: Request<SetVocabularyRequest>,
    ) -> Result<Response<SetVocabularyResponse>, Status> {
        Err(Status::unimplemented("the Wanxiang backend does not declare the vocabulary capability"))
    }
}
