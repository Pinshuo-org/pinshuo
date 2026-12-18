//! `ExportService` 的 gRPC 实现(决策 0049,`protocol/ingest/ingest.proto`):收集服务经它拉取决策事件。
//!
//! 业务错误放在响应的 error 分支里(`ExportError`),gRPC 状态不用于业务错误。
//! 事件里是用户的输入记录:不写日志,也不进错误信息;日志只在调用方记条数。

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
                "max_events 必须在 1 到 {MAX_PULL_EVENTS} 之间,收到 {}",
                request.max_events
            ))));
        }
        if request.wait_ms > MAX_PULL_WAIT_MS {
            return Ok(Response::new(invalid(format!(
                "wait_ms 不能超过 {MAX_PULL_WAIT_MS},收到 {}",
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
