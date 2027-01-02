//! gRPC implementation of `ClientService`: each RPC maps to a session (session.rs), pinyin (pinyin.rs) or the event stream (events.rs).
//!
//! Conventions:
//! - Business errors go in the error branch of the response (`ClientError`); gRPC status is not used for business errors.
//!   Unknown or closed sessions, missing fields and unavailable capabilities are all `ClientError`, not gRPC transport errors.
//! - The speech RPCs (SpeechPress, SpeechRelease, SpeechCancel) are the G3 implementation (see `speech.rs`); their business errors also go in the error branch.
//! - The transport layer puts the connection id into the request extensions (`ConnId`); it is recorded when a session is opened.

use std::sync::Arc;

use pinshuo_proto::client::{
    self as pb, client_service_server::ClientService, close_session_response,
    open_session_response, pinyin_key_response, pinyin_page_response, pinyin_reset_response,
    pinyin_select_response, speech_cancel_response, speech_outcome_response, speech_press_response, speech_release_response,
    PageDirection,
};
use pinshuo_proto::CLIENT_PROTOCOL_VERSION;
use tonic::{Request, Response, Status, Streaming};

use super::error::Failure;
use super::events::{self, EventStream, PinyinEventStream};
use super::pinyin;
use super::session::{self, ConnId, Core, Session};
use super::speech;
use super::taps;

pub(crate) struct ClientServiceImpl {
    core: Arc<Core>,
}

impl ClientServiceImpl {
    pub fn new(core: Arc<Core>) -> Self {
        Self { core }
    }

    /// Looks up a session by id. An empty id is a request error; not found is UNKNOWN_SESSION.
    fn session(&self, session_id: &str) -> Result<Arc<Session>, Failure> {
        if session_id.is_empty() {
            return Err(Failure::invalid_request("session id is empty"));
        }
        self.core
            .get(session_id)
            .ok_or_else(Failure::unknown_session)
    }

    /// Opens a session. The frontend id is only validated (non-empty, at most 64 bytes) and not stored: it does not affect any later behavior.
    fn open(&self, frontend_id: &str, conn: ConnId) -> Result<String, Failure> {
        if frontend_id.is_empty() || frontend_id.len() > 64 {
            return Err(Failure::invalid_request("frontend id is empty or longer than 64 bytes"));
        }
        let id = session::new_session_id()?;
        self.core.insert(Session::new(id.clone(), conn));
        Ok(id)
    }

    /// Closes a session: first removes it from the session table (any later lookup fails), then releases its backend claims.
    async fn close(&self, session_id: &str) -> Result<(), Failure> {
        let session = self.session(session_id)?;
        let removed = self
            .core
            .remove(&session.id)
            .ok_or_else(Failure::unknown_session)?;
        session::release(&self.core, &removed).await;
        Ok(())
    }
}

/// Takes the connection id out of the request extensions. The transport layer always sets it; if it is missing, returns an internal error rather than guessing.
fn connection_of<T>(request: &Request<T>) -> Result<ConnId, Failure> {
    request
        .extensions()
        .get::<ConnId>()
        .copied()
        .ok_or_else(|| Failure::internal("connection info missing, session not opened"))
}

#[tonic::async_trait]
impl ClientService for ClientServiceImpl {
    type SessionEventsStream = EventStream;
    type PinyinEventsStream = PinyinEventStream;
    type WatchStatusStream = events::StatusStream;

    async fn open_session(
        &self,
        request: Request<pb::OpenSessionRequest>,
    ) -> Result<Response<pb::OpenSessionResponse>, Status> {
        let outcome = match connection_of(&request) {
            Ok(conn) => match self.open(&request.into_inner().frontend_id, conn) {
                Ok(session_id) => open_session_response::Outcome::Result(pb::OpenSessionResult {
                    session_id,
                    protocol_version: CLIENT_PROTOCOL_VERSION,
                }),
                Err(failure) => open_session_response::Outcome::Error(failure.to_proto()),
            },
            Err(failure) => open_session_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::OpenSessionResponse {
            outcome: Some(outcome),
        }))
    }

    async fn close_session(
        &self,
        request: Request<pb::CloseSessionRequest>,
    ) -> Result<Response<pb::CloseSessionResponse>, Status> {
        let outcome = match self.close(&request.into_inner().session_id).await {
            Ok(()) => close_session_response::Outcome::Result(()),
            Err(failure) => close_session_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::CloseSessionResponse {
            outcome: Some(outcome),
        }))
    }

    async fn get_capabilities(
        &self,
        _request: Request<pb::GetCapabilitiesRequest>,
    ) -> Result<Response<pb::GetCapabilitiesResponse>, Status> {
        let snapshot = self.core.gateway.snapshot();
        let capabilities = snapshot
            .capabilities
            .iter()
            .map(|status| status.to_client_proto())
            .collect();
        let backends = snapshot
            .backends
            .iter()
            .map(|backend| backend.to_client_proto())
            .collect();
        Ok(Response::new(pb::GetCapabilitiesResponse {
            protocol_version: CLIENT_PROTOCOL_VERSION,
            capabilities,
            backends,
        }))
    }

    async fn watch_status(
        &self,
        _request: Request<pb::WatchStatusRequest>,
    ) -> Result<Response<Self::WatchStatusStream>, Status> {
        Ok(Response::new(events::watch_status(&self.core)))
    }

    async fn pinyin_key(
        &self,
        request: Request<pb::PinyinKeyRequest>,
    ) -> Result<Response<pb::PinyinKeyResponse>, Status> {
        let req = request.into_inner();
        let outcome = match self.session(&req.session_id) {
            Ok(session) => pinyin::key(&self.core, &session, req.key, req.context, req.pinyin_engines).await,
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(result) => pinyin_key_response::Outcome::Result(result),
            Err(failure) => pinyin_key_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::PinyinKeyResponse {
            outcome: Some(outcome),
        }))
    }

    async fn pinyin_page(
        &self,
        request: Request<pb::PinyinPageRequest>,
    ) -> Result<Response<pb::PinyinPageResponse>, Status> {
        let req = request.into_inner();
        let direction =
            PageDirection::try_from(req.direction).unwrap_or(PageDirection::Unspecified);
        let outcome = match self.session(&req.session_id) {
            Ok(session) => pinyin::page(&self.core, &session, direction).await,
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(page) => pinyin_page_response::Outcome::Page(page),
            Err(failure) => pinyin_page_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::PinyinPageResponse {
            outcome: Some(outcome),
        }))
    }

    async fn pinyin_select(
        &self,
        request: Request<pb::PinyinSelectRequest>,
    ) -> Result<Response<pb::PinyinSelectResponse>, Status> {
        let req = request.into_inner();
        let outcome = match self.session(&req.session_id) {
            Ok(session) => {
                pinyin::select(&self.core, &session, req.index_in_page, req.snapshot).await
            }
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(result) => pinyin_select_response::Outcome::Result(result),
            Err(failure) => pinyin_select_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::PinyinSelectResponse {
            outcome: Some(outcome),
        }))
    }

    async fn pinyin_reset(
        &self,
        request: Request<pb::PinyinResetRequest>,
    ) -> Result<Response<pb::PinyinResetResponse>, Status> {
        let req = request.into_inner();
        let outcome = match self.session(&req.session_id) {
            Ok(session) => pinyin::reset(&self.core, &session, req.retract_last_commit).await,
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(()) => pinyin_reset_response::Outcome::Result(()),
            Err(failure) => pinyin_reset_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::PinyinResetResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_press(
        &self,
        request: Request<pb::SpeechPressRequest>,
    ) -> Result<Response<pb::SpeechPressResponse>, Status> {
        let req = request.into_inner();
        let outcome = match self.session(&req.session_id) {
            Ok(session) if req.continuous => super::dictation::start(&self.core, &session, &req.speech_engines, req.field_kind, &req.translate).await,
            Ok(session) => speech::press(&self.core, &session, &req.speech_engines, req.field_kind, &req.translate, req.client_audio, &req.client_engines).await,
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(()) => speech_press_response::Outcome::Result(()),
            Err(failure) => speech_press_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::SpeechPressResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_audio_upload(
        &self,
        request: Request<Streaming<pb::SpeechAudioUploadRequest>>,
    ) -> Result<Response<pb::SpeechAudioUploadResponse>, Status> {
        let mut inbound = request.into_inner();
        let mut received_bytes = 0u64;
        while let Some(message) = inbound.message().await? {
            if message.pcm.len() % 2 != 0 {
                return Err(Status::invalid_argument("pcm must hold whole 16-bit samples"));
            }
            let Ok(session) = self.session(&message.session_id) else {
                break;
            };
            let state = session.state.lock().await;
            if state.speech.as_ref().and_then(|segment| segment.audio.as_ref()).is_some_and(|audio| audio.push_client(&message.pcm)) {
                received_bytes += message.pcm.len() as u64;
            }
        }
        Ok(Response::new(pb::SpeechAudioUploadResponse { received_bytes }))
    }

    async fn speech_client_result(
        &self,
        request: Request<pb::SpeechClientResultRequest>,
    ) -> Result<Response<pb::SpeechClientResultResponse>, Status> {
        let req = request.into_inner();
        if let Ok(session) = self.session(&req.session_id) {
            speech::client_result(&self.core, &session, &req.engine_id, &req.text, req.failed).await;
        }
        Ok(Response::new(pb::SpeechClientResultResponse {}))
    }

    async fn speech_release(
        &self,
        request: Request<pb::SpeechReleaseRequest>,
    ) -> Result<Response<pb::SpeechReleaseResponse>, Status> {
        let req = request.into_inner();
        let outcome = match self.session(&req.session_id) {
            Ok(session) => speech::release(&self.core, &session).await,
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(()) => speech_release_response::Outcome::Result(()),
            Err(failure) => speech_release_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::SpeechReleaseResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_choose(
        &self,
        request: Request<pb::SpeechChooseRequest>,
    ) -> Result<Response<pb::SpeechChooseResponse>, Status> {
        let req = request.into_inner();
        let outcome = match self.session(&req.session_id) {
            Ok(session) => speech::choose(&self.core, &session, &req).await,
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(()) => pb::speech_choose_response::Outcome::Result(()),
            Err(failure) => pb::speech_choose_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::SpeechChooseResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_reopen_choice(
        &self,
        request: Request<pb::SpeechReopenChoiceRequest>,
    ) -> Result<Response<pb::SpeechReopenChoiceResponse>, Status> {
        let req = request.into_inner();
        let outcome = match self.session(&req.session_id) {
            Ok(session) => speech::reopen_choice(&self.core, &session).await,
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(()) => pb::speech_reopen_choice_response::Outcome::Result(()),
            Err(failure) => pb::speech_reopen_choice_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::SpeechReopenChoiceResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_cancel(
        &self,
        request: Request<pb::SpeechCancelRequest>,
    ) -> Result<Response<pb::SpeechCancelResponse>, Status> {
        let req = request.into_inner();
        let outcome = match self.session(&req.session_id) {
            Ok(session) => speech::cancel(&self.core, &session).await,
            Err(failure) => Err(failure),
        };
        let outcome = match outcome {
            Ok(()) => speech_cancel_response::Outcome::Result(()),
            Err(failure) => speech_cancel_response::Outcome::Error(failure.to_proto()),
        };
        Ok(Response::new(pb::SpeechCancelResponse {
            outcome: Some(outcome),
        }))
    }

    /// Counts one outcome the frontend reports (decision 0064 step 8). The session id is informational only: the report is a count, so it is taken even when the session has just been closed, which is
    /// the usual case for a text that settled because focus left (the report races the close).
    async fn speech_outcome(
        &self,
        request: Request<pb::SpeechOutcomeRequest>,
    ) -> Result<Response<pb::SpeechOutcomeResponse>, Status> {
        let req = request.into_inner();
        match pb::SpeechOutcomeKind::try_from(req.kind) {
            Ok(pb::SpeechOutcomeKind::Settled) => taps::emit(&self.core, &taps::Edge::Settled),
            Ok(pb::SpeechOutcomeKind::Undone) => {
                taps::emit(&self.core, &taps::Edge::Undone { target: Some(req.decision_seq).filter(|seq| *seq != 0) })
            }
            Ok(pb::SpeechOutcomeKind::PinyinSettled) => taps::emit(&self.core, &taps::Edge::PinyinSettled),
            _ => {} // unspecified, or a kind a newer frontend knows: nothing to count, and not an error
        }
        Ok(Response::new(pb::SpeechOutcomeResponse { outcome: Some(speech_outcome_response::Outcome::Result(())) }))
    }

    async fn session_events(
        &self,
        request: Request<pb::SessionEventsRequest>,
    ) -> Result<Response<Self::SessionEventsStream>, Status> {
        let req = request.into_inner();
        let stream = match self.session(&req.session_id) {
            Ok(session) => match events::attach(&self.core, &session).await {
                Ok(stream) => stream,
                Err(failure) => events::rejected(failure),
            },
            Err(failure) => events::rejected(failure),
        };
        Ok(Response::new(stream))
    }

    async fn pinyin_events(
        &self,
        request: Request<pb::PinyinEventsRequest>,
    ) -> Result<Response<Self::PinyinEventsStream>, Status> {
        let req = request.into_inner();
        let stream = match self.session(&req.session_id) {
            Ok(session) => match events::attach_pinyin(&self.core, &session).await {
                Ok(stream) => stream,
                Err(failure) => events::rejected_pinyin(failure),
            },
            Err(failure) => events::rejected_pinyin(failure),
        };
        Ok(Response::new(stream))
    }
}
