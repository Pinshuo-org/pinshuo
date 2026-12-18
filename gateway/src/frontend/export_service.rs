//! gRPC implementation of `ExportService` (decision 0049, `protocol/ingest/ingest.proto`): the collection service pulls decision events through it.
//!
//! Business errors go in the error branch of the response (`ExportError`); gRPC status is not used for business errors.
//! Events hold the user's input record: they are not logged and do not appear in error messages; logs only count events, at the caller.

use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::ingest::{
    export_service_server::ExportService, pull_response, ExportError, ExportErrorCode, PullRequest, PullResponse,
};
use tonic::{Request, Response, Status};

use crate::export::{ExportBuffer, MAX_PULL_EVENTS, MAX_PULL_WAIT_MS};

pub(crate) struct ExportServiceImpl {
    buffer: Arc<ExportBuffer>,
}

impl ExportServiceImpl {
    pub fn new(buffer: Arc<ExportBuffer>) -> Self {
        Self { buffer }
    }
}

fn invalid(message: String) -> PullResponse {
    PullResponse {
        outcome: Some(pull_response::Outcome::Error(ExportError {
            code: ExportErrorCode::InvalidRequest as i32,
            message,
        })),
    }
}

#[tonic::async_trait]
impl ExportService for ExportServiceImpl {
    async fn pull(&self, request: Request<PullRequest>) -> Result<Response<PullResponse>, Status> {
        let request = request.into_inner();
        if request.max_events == 0 || request.max_events > MAX_PULL_EVENTS {
            return Ok(Response::new(invalid(format!(
                "max_events must be between 1 and {MAX_PULL_EVENTS}, got {}",
                request.max_events
            ))));
        }
        if request.wait_ms > MAX_PULL_WAIT_MS {
            return Ok(Response::new(invalid(format!(
                "wait_ms must not exceed {MAX_PULL_WAIT_MS}, got {}",
                request.wait_ms
            ))));
        }
        let result = self
            .buffer
            .pull(
                &request.boot_id,
                request.after_seq,
                request.max_events,
                Duration::from_millis(u64::from(request.wait_ms)),
            )
            .await;
        Ok(Response::new(PullResponse {
            outcome: Some(pull_response::Outcome::Result(result)),
        }))
    }
}
