//! 个人拼音词库的两条路(决策 0041):
//! - [`Remote`](crate::remote::Remote):经管理服务交给运行中的 Gateway,改动立刻生效,不用停 Gateway;
//! - [`FileStore`]:Gateway 没在运行(或没开词库)时直接改 `lexicon.jsonl`,要拿文件锁(决策 0038)。
//!
//! 两条路给同样的接口,命令的输出只写一份。

use pinshuo_config::lexicon::{Added, Lexicon, Row};
use pinshuo_config::ConfigError;
use pinshuo_proto::admin::{
    lexicon_clear_response, lexicon_list_response, lexicon_remove_response,
    lexicon_upsert_response, AdminError, AdminErrorCode, LexiconClearRequest, LexiconListRequest,
    LexiconRemoveRequest, LexiconUpsertRequest,
};

use crate::remote::Remote;

pub enum StoreError {
    /// 这条路走不通,可以改走文件:Gateway 没开词库,或太旧、没有管理服务。
    Fallback(&'static str),
    Failed(String),
}

impl From<ConfigError> for StoreError {
    fn from(e: ConfigError) -> Self {
        StoreError::Failed(e.to_string())
    }
}

pub trait LexiconStore {
    /// 全部条目,和词库有没有存到文件。
    fn list(&self) -> Result<(Vec<Row>, bool), StoreError>;
    fn add(&self, letters: &str, text: &str, count: u32) -> Result<Added, StoreError>;
    /// 删了几条;没有匹配的是 0。
    fn remove(&self, text: &str, letters: Option<&str>) -> Result<usize, StoreError>;
    fn clear(&self) -> Result<usize, StoreError>;
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub struct FileStore(pub Lexicon);

impl LexiconStore for FileStore {
    fn list(&self) -> Result<(Vec<Row>, bool), StoreError> {
        Ok((self.0.list()?, true))
    }
    fn add(&self, letters: &str, text: &str, count: u32) -> Result<Added, StoreError> {
        Ok(self.0.add(letters, text, count, now())?)
    }
    fn remove(&self, text: &str, letters: Option<&str>) -> Result<usize, StoreError> {
        Ok(self.0.remove(text, letters)?)
    }
    fn clear(&self) -> Result<usize, StoreError> {
        Ok(self.0.clear()?)
    }
}

/// gRPC 失败:管理服务不存在(旧 Gateway)可以改走文件,其余是真失败。
fn status(s: tonic::Status) -> StoreError {
    if s.code() == tonic::Code::Unimplemented {
        StoreError::Fallback("这个 Gateway 还没有管理服务")
    } else {
        StoreError::Failed(format!("Gateway 管理接口失败:{}", s.code()))
    }
}

fn admin_error(e: AdminError) -> StoreError {
    if e.code == AdminErrorCode::LexiconDisabled as i32 {
        StoreError::Fallback("Gateway 没有开个人拼音词库(lexicon = false)")
    } else {
        StoreError::Failed(e.message)
    }
}

impl LexiconStore for Remote {
    fn list(&self) -> Result<(Vec<Row>, bool), StoreError> {
        let mut client = self.client.clone();
        let response = self
            .rt
            .block_on(client.lexicon_list(LexiconListRequest {}))
            .map_err(status)?
            .into_inner();
        match response.outcome {
            Some(lexicon_list_response::Outcome::Result(entries)) => Ok((
                entries
                    .entries
                    .into_iter()
                    .map(|e| Row {
                        letters: e.letters,
                        text: e.text,
                        count: e.count,
                        last_used: e.last_used,
                    })
                    .collect(),
                entries.persisted,
            )),
            Some(lexicon_list_response::Outcome::Error(e)) => Err(admin_error(e)),
            None => Err(StoreError::Failed("Gateway 的应答是空的".into())),
        }
    }

    fn add(&self, letters: &str, text: &str, count: u32) -> Result<Added, StoreError> {
        let mut client = self.client.clone();
        let response = self
            .rt
            .block_on(client.lexicon_upsert(LexiconUpsertRequest {
                letters: letters.to_string(),
                text: text.to_string(),
                count,
            }))
            .map_err(status)?
            .into_inner();
        match response.outcome {
            Some(lexicon_upsert_response::Outcome::Result(done)) if done.created => {
                Ok(Added::Created)
            }
            Some(lexicon_upsert_response::Outcome::Result(done)) => Ok(Added::Updated {
                count: done.previous_count,
                // Gateway 不回报改之前的时间,命令行也用不到。
                last_used: 0,
            }),
            Some(lexicon_upsert_response::Outcome::Error(e)) => Err(admin_error(e)),
            None => Err(StoreError::Failed("Gateway 的应答是空的".into())),
        }
    }

    fn remove(&self, text: &str, letters: Option<&str>) -> Result<usize, StoreError> {
        let mut client = self.client.clone();
        let response = self
            .rt
            .block_on(client.lexicon_remove(LexiconRemoveRequest {
                text: text.to_string(),
                letters: letters.map(str::to_string),
            }))
            .map_err(status)?
            .into_inner();
        match response.outcome {
            Some(lexicon_remove_response::Outcome::Result(done)) => Ok(done.removed as usize),
            Some(lexicon_remove_response::Outcome::Error(e))
                if e.code == AdminErrorCode::NotFound as i32 =>
            {
                Ok(0)
            }
            Some(lexicon_remove_response::Outcome::Error(e)) => Err(admin_error(e)),
            None => Err(StoreError::Failed("Gateway 的应答是空的".into())),
        }
    }

    fn clear(&self) -> Result<usize, StoreError> {
        let mut client = self.client.clone();
        let response = self
            .rt
            .block_on(client.lexicon_clear(LexiconClearRequest {}))
            .map_err(status)?
            .into_inner();
        match response.outcome {
            Some(lexicon_clear_response::Outcome::Result(done)) => Ok(done.removed as usize),
            Some(lexicon_clear_response::Outcome::Error(e)) => Err(admin_error(e)),
            None => Err(StoreError::Failed("Gateway 的应答是空的".into())),
        }
    }
}
