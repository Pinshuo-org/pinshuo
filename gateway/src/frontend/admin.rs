//! `AdminService` 的 gRPC 实现(决策 0041,`protocol/admin/admin.proto`):管理工具经它改运行中的 Gateway。
//!
//! 第一批只有个人拼音词库(决策 0037)。约定:
//! - 业务错误放在响应的 error 分支里(`AdminError`),gRPC 状态不用于业务错误。
//! - 词库没开(`[gateway] lexicon = false`)时,每个 RPC 返回 `LEXICON_DISABLED`。
//! - 词库里的字母和文字是用户的输入记录:不写日志,也不进错误信息。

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
                "Gateway 关了个人拼音词库(配置里写了 [gateway] lexicon = false;删掉它或改成 true 再重启)",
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
                // 给了拼音就按词库里的写法(规范化后)比较;写了不是字母的内容,一条也匹配不上。
                let letters = request.letters.as_deref().map(crate::frontend::letters);
                if request.text.is_empty() || letters.as_deref() == Some("") {
                    lexicon_remove_response::Outcome::Error(error(
                        AdminErrorCode::InvalidRequest,
                        "文字和拼音不能为空",
                    ))
                } else {
                    let removed = lexicon.forget_entry(&request.text, letters.as_deref());
                    if removed == 0 {
                        lexicon_remove_response::Outcome::Error(error(
                            AdminErrorCode::NotFound,
                            "词库里没有这个词",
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
                "引擎 id 只能含字母、数字、_、-",
            )),
            None => engine_restart_response::Outcome::Error(error(
                AdminErrorCode::EngineUnsupervised,
                "Gateway 没开自动登记(没写 discover),找不到引擎的控制 socket",
            )),
            Some(dir) => match restart::restart_engine(&dir, &id).await {
                Ok(detail) => {
                    eprintln!("管理服务:引擎 {id} 已重启");
                    engine_restart_response::Outcome::Result(EngineRestarted {
                        restarts: status_field(&detail, "count"),
                    })
                }
                Err(ControlError::Unsupervised) => {
                    let known = self.gateway.registered_ids().contains(&id);
                    if known {
                        engine_restart_response::Outcome::Error(error(
                            AdminErrorCode::EngineUnsupervised,
                            "这个引擎没有接入监督程序(旧镜像,或容器没在运行)",
                        ))
                    } else {
                        engine_restart_response::Outcome::Error(error(
                            AdminErrorCode::EngineNotFound,
                            "没有这个引擎",
                        ))
                    }
                }
                Err(ControlError::Failed(reason)) => engine_restart_response::Outcome::Error(error(
                    AdminErrorCode::RestartFailed,
                    &format!("重启失败:{reason}"),
                )),
            },
        };
        Ok(Response::new(EngineRestartResponse { outcome: Some(outcome) }))
    }
}

/// 监督程序回复里的 `键=数字`;没有或不是数字是 0。
fn status_field(text: &str, key: &str) -> u64 {
    text.split_whitespace()
        .find_map(|part| part.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
        .unwrap_or(0)
}
