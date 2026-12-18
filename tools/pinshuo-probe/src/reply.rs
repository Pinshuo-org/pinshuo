//! Normalizes each RPC's oneof response into [`Reply`], so the check code only handles three cases: success, business error and transport failure.

use std::future::Future;
use std::time::Duration;

use pinshuo_proto::engine::*;
use tonic::{Code, Response, Status};

/// The result of one call.
#[derive(Debug)]
pub enum Reply<T> {
    Ok(T),
    /// The error branch of the response (business error).
    Business(ErrorCode),
    /// gRPC UNIMPLEMENTED。
    Unimplemented,
    /// Other transport and protocol-layer failures, or a response with neither a result nor an error.
    Failed(String),
}

impl<T> Reply<T> {
    pub fn ok(self) -> Option<T> {
        match self {
            Reply::Ok(v) => Some(v),
            _ => None,
        }
    }

    /// A one-line description for humans, containing no content data.
    pub fn describe(&self) -> String {
        match self {
            Reply::Ok(_) => "ok".to_string(),
            Reply::Business(code) => format!("business error {}", code.as_str_name()),
            Reply::Unimplemented => "gRPC UNIMPLEMENTED".to_string(),
            Reply::Failed(detail) => detail.clone(),
        }
    }

    pub fn is_business(&self, code: ErrorCode) -> bool {
        matches!(self, Reply::Business(c) if *c == code)
    }
}

/// Splits the response message's oneof into `Result<success value, error>`.
pub trait Split {
    type Ok;
    fn split(self) -> Option<Result<Self::Ok, EngineError>>;
}

macro_rules! impl_split {
    ($response:ty, $module:ident, $ok:ty) => {
        impl Split for $response {
            type Ok = $ok;
            fn split(self) -> Option<Result<$ok, EngineError>> {
                match self.outcome? {
                    $module::Outcome::Result(v) => Some(Ok(v)),
                    $module::Outcome::Error(e) => Some(Err(e)),
                }
            }
        }
    };
}

impl_split!(PinyinKeyResponse, pinyin_key_response, PinyinResult);
impl_split!(PinyinSelectResponse, pinyin_select_response, PinyinResult);
impl_split!(PinyinResetResponse, pinyin_reset_response, ());
impl_split!(SpeechPressResponse, speech_press_response, ());
impl_split!(SpeechReleaseResponse, speech_release_response, ());
impl_split!(SpeechPollResponse, speech_poll_response, SpeechPollResult);
impl_split!(SpeechAckResponse, speech_ack_response, ());
impl_split!(SpeechCancelResponse, speech_cancel_response, ());
impl_split!(SpeechLevelResponse, speech_level_response, SpeechLevelResult);
impl_split!(SetVocabularyResponse, set_vocabulary_response, SetVocabularyResult);

impl Split for PinyinCandidatesResponse {
    type Ok = CandidateList;
    fn split(self) -> Option<Result<CandidateList, EngineError>> {
        match self.outcome? {
            pinyin_candidates_response::Outcome::Candidates(v) => Some(Ok(v)),
            pinyin_candidates_response::Outcome::Error(e) => Some(Err(e)),
        }
    }
}

/// One line for a transport-layer failure: the status code plus a shortened status message (e.g. decode failure). The message contains no content data; it is for troubleshooting.
pub fn describe_status(status: &Status) -> String {
    let message: String = status.message().chars().take(120).collect();
    if message.is_empty() {
        format!("gRPC {:?}", status.code())
    } else {
        format!("gRPC {:?}:{}", status.code(), message)
    }
}

/// Waits for one call, at most `limit`.
pub async fn call<R: Split>(
    limit: Duration,
    call: impl Future<Output = Result<Response<R>, Status>>,
) -> Reply<R::Ok> {
    match tokio::time::timeout(limit, call).await {
        Err(_) => Reply::Failed(format!("no reply within {} ms", limit.as_millis())),
        Ok(Err(status)) if status.code() == Code::Unimplemented => Reply::Unimplemented,
        Ok(Err(status)) => Reply::Failed(describe_status(&status)),
        Ok(Ok(response)) => match response.into_inner().split() {
            None => Reply::Failed("response has neither a result nor an error".to_string()),
            Some(Ok(value)) => Reply::Ok(value),
            Some(Err(error)) => match ErrorCode::try_from(error.code) {
                Ok(ErrorCode::Unspecified) | Err(_) => {
                    Reply::Failed(format!("response returned an invalid error code {}", error.code))
                }
                Ok(code) => Reply::Business(code),
            },
        },
    }
}
