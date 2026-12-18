//! gRPC implementation of `AdminService` (decision 0041, `protocol/admin/admin.proto`): admin tools use it to change the running Gateway.
//!
//! The first batch covers only the personal pinyin lexicon (decision 0037). Conventions:
//! - Business errors go in the error branch of the response (`AdminError`); gRPC status is not used for business errors.
//! - When the lexicon is off (`[gateway] lexicon = false`), every RPC returns `LEXICON_DISABLED`.
//! - Letters and text in the lexicon are the user's input record: they are not logged and do not appear in error messages.

use std::sync::Arc;

use pinshuo_proto::admin::{
    admin_service_server::AdminService, lexicon_clear_response, lexicon_list_response,
    lexicon_remove_response, lexicon_upsert_response, AdminError, AdminErrorCode, EngineEntries,
    EngineEntry, EngineListRequest, EngineListResponse, EngineRestartRequest, EngineRestartResponse,
    EngineRestarted, LexiconClearRequest, LexiconClearResponse, LexiconEntries, LexiconEntry,
    LexiconListRequest, LexiconListResponse, LexiconRemoveRequest, LexiconRemoveResponse, LexiconRemoved,
    LexiconUpsertRequest, LexiconUpsertResponse, LexiconUpserted, engine_list_response,
    engine_restart_response,
};
use tonic::{Request, Response, Status};

use crate::gateway::Gateway;
use crate::lexicon::Lexicon;
use crate::restart::{self, ControlError};
use std::time::Duration;

pub(crate) struct AdminServiceImpl {
    lexicon: Option<Arc<Lexicon>>,
    gateway: Arc<Gateway>,
}

impl AdminServiceImpl {
    pub fn new(lexicon: Option<Arc<Lexicon>>, gateway: Arc<Gateway>) -> Self {
        Self { lexicon, gateway }
    }

    fn lexicon(&self) -> Result<&Arc<Lexicon>, AdminError> {
        self.lexicon.as_ref().ok_or_else(|| {
            error(
                AdminErrorCode::LexiconDisabled,
                "The Gateway has the personal pinyin lexicon turned off ([gateway] lexicon = false in the config; remove it or set it to true and restart)",
            )
        })
    }
}

fn error(code: AdminErrorCode, message: &str) -> AdminError {
    AdminError {
        code: code as i32,
        message: message.to_string(),
    }
}

#[tonic::async_trait]
impl AdminService for AdminServiceImpl {
    async fn lexicon_list(
        &self,
        _request: Request<LexiconListRequest>,
    ) -> Result<Response<LexiconListResponse>, Status> {
        let outcome = match self.lexicon() {
            Ok(lexicon) => lexicon_list_response::Outcome::Result(LexiconEntries {
                entries: lexicon
                    .snapshot()
                    .into_iter()
                    .map(|(letters, text, count, last_used)| LexiconEntry {
                        letters,
                        text,
                        count,
                        last_used,
                    })
                    .collect(),
                persisted: lexicon.is_persisted(),
            }),
            Err(e) => lexicon_list_response::Outcome::Error(e),
        };
        Ok(Response::new(LexiconListResponse { outcome: Some(outcome) }))
    }

    async fn lexicon_upsert(
        &self,
        request: Request<LexiconUpsertRequest>,
    ) -> Result<Response<LexiconUpsertResponse>, Status> {
        let request = request.into_inner();
        let outcome = match self.lexicon() {
            Ok(lexicon) => match lexicon.upsert(&request.letters, &request.text, request.count) {
                Ok(done) => lexicon_upsert_response::Outcome::Result(LexiconUpserted {
                    letters: done.letters,
                    created: done.previous.is_none(),
                    previous_count: done.previous.map_or(0, |(count, _)| count),
                }),
                Err(reason) => lexicon_upsert_response::Outcome::Error(error(
                    AdminErrorCode::InvalidRequest,
                    &reason.to_string(),
                )),
            },
            Err(e) => lexicon_upsert_response::Outcome::Error(e),
        };
        Ok(Response::new(LexiconUpsertResponse { outcome: Some(outcome) }))
    }

    async fn lexicon_remove(
        &self,
        request: Request<LexiconRemoveRequest>,
    ) -> Result<Response<LexiconRemoveResponse>, Status> {
        let request = request.into_inner();
        let outcome = match self.lexicon() {
            Ok(lexicon) => {
                // If a pinyin is given, compare it in the lexicon's written form (after normalization); content that is not letters matches nothing.
                let letters = request.letters.as_deref().map(crate::frontend::letters);
                if request.text.is_empty() || letters.as_deref() == Some("") {
                    lexicon_remove_response::Outcome::Error(error(
                        AdminErrorCode::InvalidRequest,
                        "text and pinyin must not be empty",
                    ))
                } else {
                    let removed = lexicon.forget_entry(&request.text, letters.as_deref());
                    if removed == 0 {
                        lexicon_remove_response::Outcome::Error(error(
                            AdminErrorCode::NotFound,
                            "this word is not in the lexicon",
                        ))
                    } else {
                        lexicon_remove_response::Outcome::Result(LexiconRemoved {
                            removed: removed as u32,
                        })
                    }
                }
            }
            Err(e) => lexicon_remove_response::Outcome::Error(e),
        };
        Ok(Response::new(LexiconRemoveResponse { outcome: Some(outcome) }))
    }

    async fn lexicon_clear(
        &self,
        _request: Request<LexiconClearRequest>,
    ) -> Result<Response<LexiconClearResponse>, Status> {
        let outcome = match self.lexicon() {
            Ok(lexicon) => lexicon_clear_response::Outcome::Result(LexiconRemoved {
                removed: lexicon.clear() as u32,
            }),
            Err(e) => lexicon_clear_response::Outcome::Error(e),
        };
        Ok(Response::new(LexiconClearResponse { outcome: Some(outcome) }))
    }

    async fn engine_list(
        &self,
        _request: Request<EngineListRequest>,
    ) -> Result<Response<EngineListResponse>, Status> {
        let dir = self.gateway.control_dir();
        let registered = self.gateway.registered_ids();
        let mut ids = registered.clone();
        if let Some(dir) = dir.as_ref() {
            ids.extend(restart::supervised_ids(dir));
        }
        ids.sort();
        ids.dedup();
        let mut engines = Vec::with_capacity(ids.len());
        for id in ids {
            let (mut supervised, mut restarts, mut uptime_s) = (false, 0, 0);
            if let Some(dir) = dir.as_ref() {
                if let Ok(status) =
                    restart::control(&restart::control_path(dir, &id), "status", Duration::from_secs(1)).await
                {
                    supervised = true;
                    restarts = status_field(&status, "restarts");
                    uptime_s = status_field(&status, "uptime_s");
                }
            }
            engines.push(EngineEntry {
                registered: registered.contains(&id),
                healthy: self.gateway.engine_healthy(&id),
                supervised,
                restarts,
                uptime_s,
                id,
            });
        }
        Ok(Response::new(EngineListResponse {
            outcome: Some(engine_list_response::Outcome::Result(EngineEntries { engines })),
        }))
    }

    async fn engine_restart(
        &self,
        request: Request<EngineRestartRequest>,
    ) -> Result<Response<EngineRestartResponse>, Status> {
        let id = request.into_inner().id;
        let outcome = match self.gateway.control_dir() {
            _ if !restart::valid_id(&id) => engine_restart_response::Outcome::Error(error(
                AdminErrorCode::InvalidRequest,
                "engine id may only contain letters, digits, _ and -",
            )),
            None => engine_restart_response::Outcome::Error(error(
                AdminErrorCode::EngineUnsupervised,
                "Gateway auto-registration is not enabled (no discover setting), so the engine control socket cannot be found",
            )),
            Some(dir) => match restart::restart_engine(&dir, &id).await {
                Ok(detail) => {
                    eprintln!("admin service: engine {id} restarted");
                    engine_restart_response::Outcome::Result(EngineRestarted {
                        restarts: status_field(&detail, "count"),
                    })
                }
                Err(ControlError::Unsupervised) => {
                    let known = self.gateway.registered_ids().contains(&id);
                    if known {
                        engine_restart_response::Outcome::Error(error(
                            AdminErrorCode::EngineUnsupervised,
                            "this engine is not attached to a supervisor (old image, or the container is not running)",
                        ))
                    } else {
                        engine_restart_response::Outcome::Error(error(
                            AdminErrorCode::EngineNotFound,
                            "no such engine",
                        ))
                    }
                }
                Err(ControlError::Failed(reason)) => engine_restart_response::Outcome::Error(error(
                    AdminErrorCode::RestartFailed,
                    &format!("restart failed: {reason}"),
                )),
            },
        };
        Ok(Response::new(EngineRestartResponse { outcome: Some(outcome) }))
    }
}

/// The `key=number` pairs in the supervisor's reply; a missing or non-numeric value is 0.
fn status_field(text: &str, key: &str) -> u64 {
    text.split_whitespace()
        .find_map(|part| part.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
        .unwrap_or(0)
}
