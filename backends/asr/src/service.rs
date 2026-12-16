//! 引擎服务:把一个识别服务的 socket 接口按 `EngineService` 暴露,只有语音能力。
//!
//! - 一段语音一条到服务的连接(服务按连接区分会话)。连接在确认、取消、失败、无语音时关闭;关闭即取消。
//! - 同一时间只有一段语音(服务本身也只允许一段)。别的 `session_id` 在占用期间按下,返回 ENGINE_HELD_BY_SPEECH。
//!   占用超过 `stale_after` 且没有任何后续调用,视为遗弃,新的按下可以顶替(先关掉旧连接)。
//! - 每个操作都在独立任务里跑完,即使 gRPC 调用被对端取消也不会停在半途(与豆包后端一致)。
//! - 服务的 `recognition_failed`、`engine_unavailable` 等原因只作为固定说明返回,不转发服务给的细节;
//!   识别文字只在内存里传递,不写日志。
//! - 拼音相关 RPC 返回 gRPC UNIMPLEMENTED:能力声明里没有拼音,Gateway 不会路由过来。

use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Instant;

use pinshuo_proto::engine::engine_service_server::EngineService;
use pinshuo_proto::engine::speech_poll_result::State as PollState;
use pinshuo_proto::engine::{
    speech_ack_response, speech_cancel_response, speech_level_response, speech_poll_response,
    set_vocabulary_response, speech_press_response, speech_release_response, EngineError, ErrorCode,
    GetCapabilitiesRequest, GetCapabilitiesResponse, GetHealthRequest, GetHealthResponse,
    HealthReason, HealthState, PinyinKeyRequest, PinyinKeyResponse, PinyinResetRequest,
    PinyinResetResponse, PinyinSelectRequest, PinyinSelectResponse, SpeechAckRequest,
    SpeechAckResponse, SpeechCancelRequest, SpeechCancelResponse, SpeechDraft, SpeechFinal,
    SpeechLevelRequest, SpeechLevelResponse, SpeechLevelResult, SpeechNoSpeech, SpeechPending,
    SpeechPollRequest, SpeechPollResponse, SpeechPollResult, SpeechPressRequest,
    SpeechPressResponse, SpeechReleaseRequest, SpeechReleaseResponse, SetVocabularyRequest,
    SetVocabularyResponse, SetVocabularyResult,
};
use pinshuo_proto::{feature, label, Capability};
use serde_json::Value;
use tokio::sync::Mutex;
use tonic::{Request, Response, Status};

use crate::audio::AudioLink;
use crate::config::Config;
use crate::level::LevelMeter;
use crate::remote::{Broken, Conn, Reply};

/// 一次业务拒绝:错误码加固定说明。
#[derive(Debug, Clone, Copy)]
struct Rejection {
    code: ErrorCode,
    message: &'static str,
}

impl Rejection {
    const fn new(code: ErrorCode, message: &'static str) -> Self {
        Self { code, message }
    }
    const fn unknown_session() -> Self {
        Self::new(ErrorCode::UnknownSession, "语音会话不存在,或属于别的会话")
    }
    const fn unavailable() -> Self {
        Self::new(ErrorCode::EngineUnavailable, "识别服务未就绪或不可达")
    }
}

impl From<Rejection> for EngineError {
    fn from(r: Rejection) -> Self {
        EngineError {
            code: r.code as i32,
            message: r.message.to_string(),
        }
    }
}

/// 进行中的一段语音。
struct Active {
    session_id: String,
    /// 服务给的会话号。
    remote: u64,
    conn: Conn,
    released: bool,
    /// 松开时服务就直接报了无语音(轻触),下一次轮询返回它。
    no_speech: bool,
    meter: Option<LevelMeter>,
    /// 音频输入模式下,这段语音的音频通道(决策 0045)。
    audio: Option<Arc<AudioLink>>,
    touched: Instant,
}

struct Inner {
    config: Config,
    active: Mutex<Option<Active>>,
    /// 当前语音的音频通道(弱引用:`Active` 丢弃时通道随之结束)。`SpeechAudio` 流从这里找到它。
    audio: StdMutex<Weak<AudioLink>>,
    /// 读本容器的资源占用,填进健康检查(决策 0026)。
    resources: pinshuo_resources::ResourceReader,
}

#[derive(Clone)]
pub struct Service {
    inner: Arc<Inner>,
}

impl Service {
    pub fn new(config: Config) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                active: Mutex::new(None),
                audio: StdMutex::new(Weak::new()),
                resources: pinshuo_resources::ResourceReader::from_env(),
            }),
        })
    }

    /// 正占着识别服务的语音会话(按下之后、确认或取消之前)的 `session_id`。已被遗弃的(超过 `stale_after`
    /// 没有后续调用)不算。拼音和语音共用一个引擎的后端用它给拼音请求返回占用冲突。
    pub async fn speech_holder(&self) -> Option<String> {
        let slot = self.inner.active.lock().await;
        slot.as_ref()
            .filter(|active| active.touched.elapsed() < self.inner.config.stale_after)
            .map(|active| active.session_id.clone())
    }

    pub(crate) fn audio_link(&self) -> Option<Arc<AudioLink>> {
        self.inner
            .audio
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade()
    }

    /// 在独立任务里跑完一个操作。
    async fn detached<T, F, Fut>(&self, op: F) -> Result<T, Rejection>
    where
        T: Send + 'static,
        F: FnOnce(Arc<Inner>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, Rejection>> + Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        match tokio::spawn(op(inner)).await {
            Ok(result) => result,
            Err(_) => Err(Rejection::unavailable()),
        }
    }
}

fn broken(_why: Broken) -> Rejection {
    Rejection::unavailable()
}

/// 服务拒绝的原因映射到协议错误码。
fn refusal(reason: &str) -> Rejection {
    match reason {
        "pinyin_busy" => Rejection::new(ErrorCode::EngineHeldByPinyin, "引擎正被拼音会话占用"),
        "speech_busy" => {
            Rejection::new(ErrorCode::EngineHeldBySpeech, "识别服务正被另一段语音占用")
        }
        "unknown_session" => Rejection::unknown_session(),
        "final_not_ready" => Rejection::new(ErrorCode::FinalNotReady, "还没有最终结果"),
        "recognition_failed" => Rejection::new(ErrorCode::EngineUnavailable, "识别失败"),
        _ => Rejection::unavailable(),
    }
}

impl Inner {
    /// 检查会话属于调用方,并刷新活动时间。
    fn require<'a>(
        slot: &'a mut Option<Active>,
        session_id: &str,
    ) -> Result<&'a mut Active, Rejection> {
        match slot {
            Some(active) if active.session_id == session_id => {
                active.touched = Instant::now();
                Ok(active)
            }
            _ => Err(Rejection::unknown_session()),
        }
    }

    /// 把词表整表交给识别服务(与语音会话无关,另开一条连接)。服务回 `accepted`(采用的条数);
    /// 服务没有这个方法或拒绝时,不转发它给的细节,只返回固定说明。
    async fn set_vocabulary(&self, phrases: Vec<String>) -> Result<u32, Rejection> {
        let sent = phrases.len() as u32;
        let mut conn = Conn::open(&self.config.socket, self.config.io_timeout)
            .await
            .map_err(broken)?;
        let params = serde_json::json!({ "phrases": phrases });
        match conn
            .call_with("vocabulary.set", None, Some(params))
            .await
            .map_err(broken)?
        {
            Reply::Ok(result) => Ok(result
                .get("accepted")
                .and_then(Value::as_u64)
                .map_or(sent, |n| n.min(u64::from(u32::MAX)) as u32)),
            Reply::Refused(_) => Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "识别服务没有采用这份词表",
            )),
        }
    }

    async fn press(&self, session_id: &str) -> Result<(), Rejection> {
        if session_id.is_empty() {
            return Err(Rejection::new(
                ErrorCode::InvalidRequest,
                "session_id 不能为空",
            ));
        }
        let mut slot = self.active.lock().await;
        if let Some(active) = slot.as_ref() {
            let abandoned = active.touched.elapsed() >= self.config.stale_after;
            if active.session_id != session_id && !abandoned {
                return Err(Rejection::new(
                    ErrorCode::EngineHeldBySpeech,
                    "识别服务正被另一段语音占用",
                ));
            }
        }
        // 同一会话重复按下、或旧会话已被遗弃:关掉旧连接(服务把连接关闭当作取消)。
        *slot = None;
        let mut conn = Conn::open(&self.config.socket, self.config.io_timeout)
            .await
            .map_err(broken)?;
        let remote = match conn.call("speech.press", None).await.map_err(broken)? {
            Reply::Ok(result) => result
                .get("session")
                .and_then(Value::as_u64)
                .ok_or_else(Rejection::unavailable)?,
            Reply::Refused(reason) => return Err(refusal(&reason)),
        };
        let meter = self
            .config
            .level_command
            .as_deref()
            .and_then(LevelMeter::spawn);
        // 音频输入:另开一条连接专送音频;开不了就算没按成(会话那条连接随 `conn` 一起关闭,服务当作取消)。
        let audio = if self.config.audio_input {
            let audio_conn = Conn::open(&self.config.socket, self.config.io_timeout)
                .await
                .map_err(broken)?;
            let link = AudioLink::start(session_id.to_string(), remote, audio_conn);
            *self.audio.lock().unwrap_or_else(|p| p.into_inner()) = Arc::downgrade(&link);
            Some(link)
        } else {
            None
        };
        *slot = Some(Active {
            session_id: session_id.to_string(),
            remote,
            conn,
            released: false,
            no_speech: false,
            meter,
            audio,
            touched: Instant::now(),
        });
        Ok(())
    }

    async fn release(&self, session_id: &str) -> Result<(), Rejection> {
        let mut slot = self.active.lock().await;
        let active = Self::require(&mut slot, session_id)?;
        if active.released {
            return Ok(());
        }
        let remote = active.remote;
        // 音频由 Gateway 推来时,服务一收到松开就停止录音并识别,所以先等音频全部送进服务。
        if let Some(link) = active.audio.clone() {
            if link.was_opened() {
                link.wait_done(self.config.audio_drain_max).await;
            }
            link.stop(self.config.io_timeout).await;
        }
        let result = active.conn.call("speech.release", Some(remote)).await;
        match result {
            Ok(Reply::Ok(result)) => {
                let active = slot.as_mut().expect("held above");
                active.released = true;
                active.meter = None;
                // 轻触:服务在松开时就报告了无语音。
                active.no_speech = result.get("kind").and_then(Value::as_str) == Some("no_speech");
                Ok(())
            }
            Ok(Reply::Refused(reason)) => {
                *slot = None;
                Err(refusal(&reason))
            }
            Err(why) => {
                *slot = None;
                Err(broken(why))
            }
        }
    }

    async fn poll(&self, session_id: &str) -> Result<SpeechPollResult, Rejection> {
        let mut slot = self.active.lock().await;
        let active = Self::require(&mut slot, session_id)?;
        if active.no_speech {
            *slot = None;
            return Ok(state(PollState::NoSpeech(SpeechNoSpeech {})));
        }
        let remote = active.remote;
        match active.conn.call("speech.poll", Some(remote)).await {
            Ok(Reply::Ok(result)) => {
                let text = || {
                    result
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                };
                match result.get("kind").and_then(Value::as_str) {
                    Some("pending") => Ok(state(PollState::Pending(SpeechPending {}))),
                    Some("draft") => Ok(state(PollState::Draft(SpeechDraft { text: text() }))),
                    Some("final") => {
                        Ok(state(PollState::FinalResult(SpeechFinal { text: text() })))
                    }
                    Some("no_speech") => {
                        *slot = None;
                        Ok(state(PollState::NoSpeech(SpeechNoSpeech {})))
                    }
                    _ => {
                        *slot = None;
                        Err(Rejection::unavailable())
                    }
                }
            }
            Ok(Reply::Refused(reason)) => {
                // 服务已经结束了这段语音(识别失败、会话丢失):这里同样结束。
                *slot = None;
                Err(refusal(&reason))
            }
            Err(why) => {
                *slot = None;
                Err(broken(why))
            }
        }
    }

    async fn ack(&self, session_id: &str) -> Result<(), Rejection> {
        let mut slot = self.active.lock().await;
        let active = Self::require(&mut slot, session_id)?;
        let remote = active.remote;
        match active.conn.call("speech.ack", Some(remote)).await {
            Ok(Reply::Ok(_)) => {
                *slot = None;
                Ok(())
            }
            // 还没有最终结果:会话保留,调用方稍后再试。
            Ok(Reply::Refused(reason)) if reason == "final_not_ready" => Err(refusal(&reason)),
            Ok(Reply::Refused(reason)) => {
                *slot = None;
                Err(refusal(&reason))
            }
            Err(why) => {
                *slot = None;
                Err(broken(why))
            }
        }
    }

    async fn cancel(&self, session_id: &str) -> Result<(), Rejection> {
        let mut slot = self.active.lock().await;
        let active = Self::require(&mut slot, session_id)?;
        let remote = active.remote;
        // 尽力取消;不管成败都关闭连接(服务把连接关闭也当作取消)。
        let _ = active.conn.call("speech.cancel", Some(remote)).await;
        *slot = None;
        Ok(())
    }

    async fn level(&self, session_id: &str) -> Result<f32, Rejection> {
        let mut slot = self.active.lock().await;
        let active = match slot.as_mut() {
            Some(active) if active.session_id == session_id && !active.released => active,
            _ => return Err(Rejection::unknown_session()),
        };
        match &active.meter {
            Some(meter) => Ok(meter.level()),
            None => Err(Rejection::unavailable()),
        }
    }

    /// 向服务问一次状态,映射成健康状态。每次新开连接,不占用语音会话的连接。
    async fn health(&self) -> GetHealthResponse {
        let usage = self.resources.read();
        let health = move |state: HealthState, reason: HealthReason, detail: &str| GetHealthResponse {
            state: state as i32,
            reason: reason as i32,
            detail: detail.to_string(),
            resources: Some(usage.clone()),
        };
        let mut conn = match Conn::open(&self.config.socket, self.config.io_timeout).await {
            Ok(conn) => conn,
            Err(_) => {
                return health(
                    HealthState::Unavailable,
                    HealthReason::DependencyMissing,
                    "识别服务没有运行(连不上它的 socket)",
                )
            }
        };
        match conn.call("status", None).await {
            Ok(Reply::Ok(result)) => match result.get("state").and_then(Value::as_str) {
                Some("ready") => health(HealthState::Ready, HealthReason::None, ""),
                Some("starting") => health(
                    HealthState::Unavailable,
                    HealthReason::Starting,
                    "识别服务启动中",
                ),
                Some(_) => health(
                    HealthState::Unavailable,
                    HealthReason::Failed,
                    "识别服务报告不可用,详情见服务自己的状态",
                ),
                None => health(
                    HealthState::Unavailable,
                    HealthReason::Other,
                    "识别服务的状态应答无效",
                ),
            },
            _ => health(
                HealthState::Unavailable,
                HealthReason::Failed,
                "识别服务没有应答状态请求",
            ),
        }
    }
}

fn state(state: PollState) -> SpeechPollResult {
    SpeechPollResult { state: Some(state) }
}

fn no_pinyin<T>() -> Result<T, Status> {
    Err(Status::unimplemented("本后端只有语音能力"))
}

#[tonic::async_trait]
impl EngineService for Service {
    async fn get_capabilities(
        &self,
        _request: Request<GetCapabilitiesRequest>,
    ) -> Result<Response<GetCapabilitiesResponse>, Status> {
        let mut declaration = GetCapabilitiesResponse::new(self.inner.config.engine_id.clone())
            .with_engine_version(env!("CARGO_PKG_VERSION"))
            .with_label(label::KIND, "asr")
            .with_capability(Capability::Speech)
            .with_feature_if(self.inner.config.level_command.is_some(), feature::SPEECH_LEVEL)
            .with_feature_if(self.inner.config.audio_input, feature::AUDIO_INPUT)
            .with_feature_if(self.inner.config.vocabulary, feature::VOCABULARY)
            .with_feature(feature::RESOURCE_USAGE);
        if let Some(priority) = self.inner.config.speech_priority {
            declaration = declaration.with_priority(Capability::Speech, priority);
        }
        Ok(Response::new(declaration))
    }

    async fn pinyin_candidates(
        &self,
        _request: Request<pinshuo_proto::engine::PinyinCandidatesRequest>,
    ) -> Result<Response<pinshuo_proto::engine::PinyinCandidatesResponse>, Status> {
        Err(Status::unimplemented("后端未声明读深能力"))
    }

    async fn set_vocabulary(
        &self,
        request: Request<SetVocabularyRequest>,
    ) -> Result<Response<SetVocabularyResponse>, Status> {
        if !self.inner.config.vocabulary {
            return Err(Status::unimplemented("后端没有声明词表能力"));
        }
        let phrases = request.into_inner().phrases;
        let outcome = match self
            .detached(move |i| async move { i.set_vocabulary(phrases).await })
            .await
        {
            Ok(accepted) => set_vocabulary_response::Outcome::Result(SetVocabularyResult { accepted }),
            Err(r) => set_vocabulary_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SetVocabularyResponse {
            outcome: Some(outcome),
        }))
    }

    async fn get_health(
        &self,
        _request: Request<GetHealthRequest>,
    ) -> Result<Response<GetHealthResponse>, Status> {
        Ok(Response::new(self.inner.health().await))
    }

    async fn pinyin_key(
        &self,
        _: Request<PinyinKeyRequest>,
    ) -> Result<Response<PinyinKeyResponse>, Status> {
        no_pinyin()
    }

    async fn pinyin_select(
        &self,
        _: Request<PinyinSelectRequest>,
    ) -> Result<Response<PinyinSelectResponse>, Status> {
        no_pinyin()
    }

    async fn pinyin_reset(
        &self,
        _: Request<PinyinResetRequest>,
    ) -> Result<Response<PinyinResetResponse>, Status> {
        no_pinyin()
    }

    async fn speech_press(
        &self,
        request: Request<SpeechPressRequest>,
    ) -> Result<Response<SpeechPressResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.press(&id).await })
            .await
        {
            Ok(()) => speech_press_response::Outcome::Result(()),
            Err(r) => speech_press_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechPressResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_release(
        &self,
        request: Request<SpeechReleaseRequest>,
    ) -> Result<Response<SpeechReleaseResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.release(&id).await })
            .await
        {
            Ok(()) => speech_release_response::Outcome::Result(()),
            Err(r) => speech_release_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechReleaseResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_poll(
        &self,
        request: Request<SpeechPollRequest>,
    ) -> Result<Response<SpeechPollResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.poll(&id).await })
            .await
        {
            Ok(result) => speech_poll_response::Outcome::Result(result),
            Err(r) => speech_poll_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechPollResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_ack(
        &self,
        request: Request<SpeechAckRequest>,
    ) -> Result<Response<SpeechAckResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.ack(&id).await })
            .await
        {
            Ok(()) => speech_ack_response::Outcome::Result(()),
            Err(r) => speech_ack_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechAckResponse {
            outcome: Some(outcome),
        }))
    }

    async fn speech_cancel(
        &self,
        request: Request<SpeechCancelRequest>,
    ) -> Result<Response<SpeechCancelResponse>, Status> {
        let id = request.into_inner().session_id;
        let outcome = match self
            .detached(move |i| async move { i.cancel(&id).await })
            .await
        {
            Ok(()) => speech_cancel_response::Outcome::Result(()),
            Err(r) => speech_cancel_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechCancelResponse {
            outcome: Some(outcome),
        }))
    }

    type SpeechAudioStream = pinshuo_audio_input::SpeechAudioStream;

    /// Gateway 推来的音频(决策 0045)。只有启用了音频输入的后端声明并接受;校验在共用 crate 的 `serve`。
    async fn speech_audio(
        &self,
        request: tonic::Request<tonic::Streaming<pinshuo_proto::engine::SpeechAudioIn>>,
    ) -> Result<tonic::Response<Self::SpeechAudioStream>, tonic::Status> {
        if !self.inner.config.audio_input {
            return Err(Status::unimplemented("后端没有声明音频输入"));
        }
        Ok(pinshuo_audio_input::serve(
            Arc::new(self.clone()),
            request.into_inner(),
        ))
    }

    async fn speech_level(
        &self,
        request: Request<SpeechLevelRequest>,
    ) -> Result<Response<SpeechLevelResponse>, Status> {
        // 没声明电平(没有 --level-command,例如音频由 Gateway 推来、电平由它算)就是 UNIMPLEMENTED,与 features.md 一致。
        if self.inner.config.level_command.is_none() {
            return Err(Status::unimplemented("后端没有声明输入电平"));
        }
        let id = request.into_inner().session_id;
        let outcome = match self.inner.level(&id).await {
            Ok(level) => speech_level_response::Outcome::Result(SpeechLevelResult { level }),
            Err(r) => speech_level_response::Outcome::Error(r.into()),
        };
        Ok(Response::new(SpeechLevelResponse {
            outcome: Some(outcome),
        }))
    }
}
