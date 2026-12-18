//! Two paths for the personal pinyin lexicon (decision 0041):
//! - [`Remote`](crate::remote::Remote): handed to the running Gateway through the management service; changes take effect immediately, with no need to stop the Gateway;
//! - [`FileStore`]: when the Gateway is not running (or the lexicon is not enabled), edits `lexicon.jsonl` directly, taking the file lock (decision 0038).
//!
//! Both paths share the same interface, so the command output is written only once.

use pinshuo_config::lexicon::{Added, Lexicon, Row};
use pinshuo_config::ConfigError;
use pinshuo_proto::admin::{
    lexicon_clear_response, lexicon_list_response, lexicon_remove_response,
    lexicon_upsert_response, AdminError, AdminErrorCode, LexiconClearRequest, LexiconListRequest,
    LexiconRemoveRequest, LexiconUpsertRequest,
};

use crate::remote::Remote;

pub enum StoreError {
    /// This path does not work; falling back to the file is possible: the Gateway has the lexicon disabled, or it is too old and has no management service.
    Fallback(&'static str),
    Failed(String),
}

impl From<ConfigError> for StoreError {
    fn from(e: ConfigError) -> Self {
        StoreError::Failed(e.to_string())
    }
}

pub trait LexiconStore {
    /// All entries, and whether the lexicon was saved to the file.
    fn list(&self) -> Result<(Vec<Row>, bool), StoreError>;
    fn add(&self, letters: &str, text: &str, count: u32) -> Result<Added, StoreError>;
    /// How many entries were removed; 0 if none matched.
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

/// gRPC failure: if the management service does not exist (old Gateway), falling back to the file is possible; any other failure is a real failure.
fn status(s: tonic::Status) -> StoreError {
    if s.code() == tonic::Code::Unimplemented {
        StoreError::Fallback("this Gateway has no management service yet")
    } else {
        StoreError::Failed(format!("Gateway management interface failed: {}", s.code()))
    }
}

fn admin_error(e: AdminError) -> StoreError {
    if e.code == AdminErrorCode::LexiconDisabled as i32 {
        StoreError::Fallback("the Gateway has not enabled the personal pinyin lexicon (lexicon = false)")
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
            None => Err(StoreError::Failed("the Gateway's reply is empty".into())),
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
                // The Gateway does not report the time before the change; the command line does not need it either.
                last_used: 0,
            }),
            Some(lexicon_upsert_response::Outcome::Error(e)) => Err(admin_error(e)),
            None => Err(StoreError::Failed("the Gateway's reply is empty".into())),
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
            None => Err(StoreError::Failed("the Gateway's reply is empty".into())),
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
            None => Err(StoreError::Failed("the Gateway's reply is empty".into())),
        }
    }
}
