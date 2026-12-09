//! 把各个 RPC 的 oneof 响应统一成 [`Reply`],检查代码只处理成功、业务错误和传输失败三种。

use std::future::Future;
use std::time::Duration;

use pinshuo_proto::engine::*;
use tonic::{Code, Response, Status};

/// 一次调用的结果。
#[derive(Debug)]
pub enum Reply<T> {
    Ok(T),
    /// 响应的 error 分支(业务错误)。
    Business(ErrorCode),
    /// gRPC UNIMPLEMENTED。
    Unimplemented,
    /// 其他传输和协议层失败,或响应里什么都没有。
    Failed(String),
}

impl<T> Reply<T> {
    pub fn ok(self) -> Option<T> {
        match self {
            Reply::Ok(v) => Some(v),
            _ => None,
        }
    }

    /// 给人看的一句话,不含任何内容数据。
    pub fn describe(&self) -> String {
        match self {
            Reply::Ok(_) => "成功".to_string(),
            Reply::Business(code) => format!("业务错误 {}", code.as_str_name()),
            Reply::Unimplemented => "gRPC UNIMPLEMENTED".to_string(),
            Reply::Failed(detail) => detail.clone(),
        }
    }

    pub fn is_business(&self, code: ErrorCode) -> bool {
        matches!(self, Reply::Business(c) if *c == code)
    }
}

/// 响应消息的 oneof 拆成 `Result<成功值, 错误>`。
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

/// 传输层失败的一句话:状态码加截短的状态消息(例如解码失败)。消息不含内容数据,给排查用。
pub fn describe_status(status: &Status) -> String {
    let message: String = status.message().chars().take(120).collect();
    if message.is_empty() {
        format!("gRPC {:?}", status.code())
    } else {
        format!("gRPC {:?}:{}", status.code(), message)
    }
}

/// 等待一次调用,最多 `limit`。
pub async fn call<R: Split>(
    limit: Duration,
    call: impl Future<Output = Result<Response<R>, Status>>,
) -> Reply<R::Ok> {
    match tokio::time::timeout(limit, call).await {
        Err(_) => Reply::Failed(format!("超过 {} 毫秒没有应答", limit.as_millis())),
        Ok(Err(status)) if status.code() == Code::Unimplemented => Reply::Unimplemented,
        Ok(Err(status)) => Reply::Failed(describe_status(&status)),
        Ok(Ok(response)) => match response.into_inner().split() {
            None => Reply::Failed("响应里没有结果也没有错误".to_string()),
            Some(Ok(value)) => Reply::Ok(value),
            Some(Err(error)) => match ErrorCode::try_from(error.code) {
                Ok(ErrorCode::Unspecified) | Err(_) => {
                    Reply::Failed(format!("响应返回了无效的错误码 {}", error.code))
                }
                Ok(code) => Reply::Business(code),
            },
        },
    }
}
