//! 拼音和语音的 gRPC 调用,以及两条服务端事件流。对应 C++ 的 `pinyin-client.*`。
//!
//! 覆盖 `client.proto` 的 `OpenSession`、`CloseSession`、`PinyinKey`、`PinyinSelect`、`PinyinReset`、`SpeechPress`、
//! `SpeechRelease`、`SpeechCancel`、`SpeechChoose`。翻页不调用 `PinyinPage`:PgUp、PgDn 按 Gateway 的键路径作为
//! `PinyinKey`(0x21、0x22)发送。
//!
//! 每次调用都有截止时间(超时即返回 `Transport` 失败)。这是主线程不会卡死的保证:框架的事件循环最多等一个超时长度。
//!
//! 方法的错误值是 [`CallResult`]:`kind` 只会是 `Transport` 或 `Business`(成功走 `Ok`)。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use pinshuo_proto::client as pb;
use pinshuo_proto::client::{
    ChooseAction, ClientErrorCode, PinyinLaneState, PinyinOutcome, PreferredReason,
};
use tokio::sync::Notify;
use tonic::Status;

use crate::connection::{call_with_deadline, runtime, Connection};
use crate::types::{CallKind, CallResult, CandidatePageView, Lane, PinyinReply};

/// 拼音和普通调用的默认超时(适配层按框架选择,fcitx5 用 700 ms)。
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_millis(700);
/// 语音调用的默认超时。
pub const DEFAULT_SPEECH_TIMEOUT: Duration = Duration::from_millis(1500);
/// 选词调用的默认超时(至少是普通调用的超时)。选词是唯一会让文字上屏的调用:Gateway 已经选定、后端已经提交时,
/// 前端若因等不及而放弃,上屏文字就丢了,按键还会漏给应用。后端在剩余拼音很长时单次选词要几百毫秒,
/// 所以比普通调用宽。
pub const DEFAULT_SELECT_TIMEOUT: Duration = Duration::from_millis(2500);

fn transport_failure(method: &str, status: &Status) -> CallResult {
    CallResult {
        kind: CallKind::Transport,
        error_code: ClientErrorCode::Unspecified,
        detail: format!("{method} failed with gRPC status {}", status.code() as i32),
    }
}

fn business_failure(method: &str, error: &pb::ClientError) -> CallResult {
    CallResult {
        kind: CallKind::Business,
        error_code: ClientErrorCode::try_from(error.code).unwrap_or(ClientErrorCode::Unspecified),
        detail: format!("{method} refused with ClientError code {}", error.code),
    }
}

fn no_outcome(method: &str) -> CallResult {
    CallResult {
        kind: CallKind::Transport,
        error_code: ClientErrorCode::Unspecified,
        detail: format!("{method} returned no outcome"),
    }
}

/// 把协议里的 `CandidatePage` 转成前端副本(拼音结果和 `PinyinEvents` 的更新共用)。
/// `sources` 与 `texts` 等长才有效,长度不符当作没有。
pub fn candidate_page_view(page: &pb::CandidatePage) -> CandidatePageView {
    let sources = if page.sources.len() == page.texts.len() {
        page.sources
            .iter()
            .map(|one| one.engine_ids.clone())
            .collect()
    } else {
        Vec::new()
    };
    CandidatePageView {
        snapshot: page.snapshot,
        page_index: page.page_index,
        page_count: page.page_count,
        page_size: page.page_size,
        total: page.total,
        texts: page.texts.clone(),
        highlight_in_page: page.highlight_in_page,
        sources,
        lanes: page
            .lanes
            .iter()
            .map(|lane| Lane {
                engine_id: lane.engine_id.clone(),
                active: lane.state == PinyinLaneState::Active as i32,
            })
            .collect(),
        preferred: PreferredReason::try_from(page.preferred)
            .unwrap_or(PreferredReason::Unspecified),
    }
}

fn reply_of(result: &pb::PinyinResult) -> PinyinReply {
    PinyinReply {
        outcome: PinyinOutcome::try_from(result.code).unwrap_or(PinyinOutcome::Unspecified),
        commit_text: result.commit_text.clone(),
        preedit: result.preedit.clone(),
        cursor: result.cursor,
        has_page: result.page.is_some(),
        page: result
            .page
            .as_ref()
            .map(candidate_page_view)
            .unwrap_or_default(),
        composition_lost: result.composition_lost,
    }
}

pub struct Client {
    connection: Connection,
    timeout: Duration,
    speech_timeout: Duration,
    select_timeout: Duration,
    frontend_id: String,
}

impl Client {
    /// `frontend_id` 写进 `OpenSession`(只用于日志和状态展示),例如 `"fcitx5"`、`"ibus"`。
    pub fn new(connection: Connection, timeout: Duration, frontend_id: &str) -> Self {
        Self {
            connection,
            timeout,
            speech_timeout: DEFAULT_SPEECH_TIMEOUT,
            select_timeout: DEFAULT_SELECT_TIMEOUT.max(timeout),
            frontend_id: frontend_id.to_string(),
        }
    }

    pub fn with_speech_timeout(mut self, speech_timeout: Duration) -> Self {
        self.speech_timeout = speech_timeout;
        self
    }

    pub fn with_select_timeout(mut self, select_timeout: Duration) -> Self {
        self.select_timeout = select_timeout;
        self
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// 成功返回会话 id。
    pub fn open_session(&self) -> Result<String, CallResult> {
        let request = tonic::Request::new(pb::OpenSessionRequest {
            frontend_id: self.frontend_id.clone(),
        });
        let response =
            call_with_deadline(self.timeout, self.connection.stub().open_session(request))
                .map_err(|s| transport_failure("OpenSession", &s))?;
        match response.outcome {
            Some(pb::open_session_response::Outcome::Error(e)) => {
                Err(business_failure("OpenSession", &e))
            }
            Some(pb::open_session_response::Outcome::Result(r)) => Ok(r.session_id),
            None => Err(no_outcome("OpenSession")),
        }
    }

    pub fn close_session(&self, session_id: &str) -> Result<(), CallResult> {
        let request = tonic::Request::new(pb::CloseSessionRequest {
            session_id: session_id.to_string(),
        });
        let response =
            call_with_deadline(self.timeout, self.connection.stub().close_session(request))
                .map_err(|s| transport_failure("CloseSession", &s))?;
        match response.outcome {
            Some(pb::close_session_response::Outcome::Error(e)) => {
                Err(business_failure("CloseSession", &e))
            }
            _ => Ok(()),
        }
    }

    pub fn pinyin_key(
        &self,
        session_id: &str,
        virtual_key: u32,
    ) -> Result<PinyinReply, CallResult> {
        self.pinyin_key_with_context(session_id, virtual_key, None)
    }

    /// 带输入上下文的按键(决策 0022)。`context` 只在一次组合的第一个按键里给。
    pub fn pinyin_key_with_context(
        &self,
        session_id: &str,
        virtual_key: u32,
        context: Option<pb::InputContext>,
    ) -> Result<PinyinReply, CallResult> {
        let message = pb::PinyinKeyRequest {
            session_id: session_id.to_string(),
            key: Some(pb::KeyEvent {
                virtual_key,
                modifiers: None,
            }),
            context,
            // 每段组合第一个按键上生效;设置面板改了开关,下一段组合就用新的。
            pinyin_engines: crate::pinyin_engines::read_pinyin_engine_preference(),
        };
        let response = call_with_deadline(
            self.timeout,
            self.connection
                .stub()
                .pinyin_key(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("PinyinKey", &s))?;
        match response.outcome {
            Some(pb::pinyin_key_response::Outcome::Error(e)) => {
                Err(business_failure("PinyinKey", &e))
            }
            Some(pb::pinyin_key_response::Outcome::Result(r)) => Ok(reply_of(&r)),
            None => Err(no_outcome("PinyinKey")),
        }
    }

    /// 数字键选词:`index_in_page` 是页内下标,`snapshot` 为 0 时 Gateway 不校验快照。
    pub fn pinyin_select(
        &self,
        session_id: &str,
        index_in_page: u32,
        snapshot: u64,
    ) -> Result<PinyinReply, CallResult> {
        let message = pb::PinyinSelectRequest {
            session_id: session_id.to_string(),
            index_in_page,
            snapshot,
        };
        let response = call_with_deadline(
            self.select_timeout,
            self.connection
                .stub()
                .pinyin_select(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("PinyinSelect", &s))?;
        match response.outcome {
            Some(pb::pinyin_select_response::Outcome::Error(e)) => {
                Err(business_failure("PinyinSelect", &e))
            }
            Some(pb::pinyin_select_response::Outcome::Result(r)) => Ok(reply_of(&r)),
            None => Err(no_outcome("PinyinSelect")),
        }
    }

    pub fn pinyin_reset(&self, session_id: &str) -> Result<(), CallResult> {
        self.pinyin_reset_with(session_id, false)
    }

    /// 刚上屏一个词、紧接着的退格键:让 Gateway 撤销这次上屏对个人词库的计数(决策 0037)。
    /// 没有组合可重置,所以这是一次只带撤销标志的 `PinyinReset`。
    pub fn pinyin_retract_last_commit(&self, session_id: &str) -> Result<(), CallResult> {
        self.pinyin_reset_with(session_id, true)
    }

    fn pinyin_reset_with(&self, session_id: &str, retract: bool) -> Result<(), CallResult> {
        let message = pb::PinyinResetRequest {
            session_id: session_id.to_string(),
            retract_last_commit: retract,
        };
        let response = call_with_deadline(
            self.timeout,
            self.connection
                .stub()
                .pinyin_reset(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("PinyinReset", &s))?;
        match response.outcome {
            Some(pb::pinyin_reset_response::Outcome::Error(e)) => {
                Err(business_failure("PinyinReset", &e))
            }
            _ => Ok(()),
        }
    }

    /// `engines` 是这次按下的引擎偏好(见 `speech_engines`),空表示没有偏好。
    pub fn speech_press(&self, session_id: &str, engines: &[String]) -> Result<(), CallResult> {
        let message = pb::SpeechPressRequest {
            session_id: session_id.to_string(),
            speech_engines: engines.to_vec(),
        };
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_press(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechPress", &s))?;
        match response.outcome {
            Some(pb::speech_press_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechPress", &e))
            }
            _ => Ok(()),
        }
    }

    pub fn speech_release(&self, session_id: &str) -> Result<(), CallResult> {
        let message = pb::SpeechReleaseRequest {
            session_id: session_id.to_string(),
        };
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_release(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechRelease", &s))?;
        match response.outcome {
            Some(pb::speech_release_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechRelease", &e))
            }
            _ => Ok(()),
        }
    }

    /// 重新打开上一次的选择卡(录音键双击)。成功后 Gateway 经事件流推来一份新的 `SpeechChoice`(没有倒计时);
    /// 没有可打开的返回业务错误 `NoPreviousChoice`,出错时进行中的语音不受影响。
    pub fn speech_reopen_choice(&self, session_id: &str) -> Result<(), CallResult> {
        let message = pb::SpeechReopenChoiceRequest {
            session_id: session_id.to_string(),
        };
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_reopen_choice(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechReopenChoice", &s))?;
        match response.outcome {
            Some(pb::speech_reopen_choice_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechReopenChoice", &e))
            }
            _ => Ok(()),
        }
    }

    pub fn speech_cancel(&self, session_id: &str) -> Result<(), CallResult> {
        let message = pb::SpeechCancelRequest {
            session_id: session_id.to_string(),
        };
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_cancel(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechCancel", &s))?;
        match response.outcome {
            Some(pb::speech_cancel_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechCancel", &e))
            }
            _ => Ok(()),
        }
    }

    /// 多引擎选择卡:`Move` 移动高亮到 `index`(停止倒计时),`Confirm` 确认 `index`。
    /// `choice_id` 必须是 `SpeechChoice` 给的那个。
    pub fn speech_choose(
        &self,
        session_id: &str,
        choice_id: u64,
        action: ChooseAction,
        index: u32,
    ) -> Result<(), CallResult> {
        self.speech_choose_request(pb::SpeechChooseRequest {
            session_id: session_id.to_string(),
            choice_id,
            action: action as i32,
            index,
            engine_id: String::new(),
        })
    }

    /// 识别还在进行时点了某一路通道:立即选用 `engine_id` 这一路此刻的文字,Gateway 推 `SpeechFinal` 并结束这一段。
    pub fn speech_pick_lane(&self, session_id: &str, engine_id: &str) -> Result<(), CallResult> {
        self.speech_choose_request(pb::SpeechChooseRequest {
            session_id: session_id.to_string(),
            choice_id: 0,
            action: ChooseAction::PickLane as i32,
            index: 0,
            engine_id: engine_id.to_string(),
        })
    }

    fn speech_choose_request(&self, message: pb::SpeechChooseRequest) -> Result<(), CallResult> {
        let response = call_with_deadline(
            self.speech_timeout,
            self.connection
                .stub()
                .speech_choose(tonic::Request::new(message)),
        )
        .map_err(|s| transport_failure("SpeechChoose", &s))?;
        match response.outcome {
            Some(pb::speech_choose_response::Outcome::Error(e)) => {
                Err(business_failure("SpeechChoose", &e))
            }
            _ => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// 事件流
// ---------------------------------------------------------------------------

/// 流任务和持有者之间共享的状态。
struct StreamShared {
    stopped: AtomicBool,
    cancel: Notify,
    /// `None`:还没有结论;`Some(true)`:收到了第一条事件;`Some(false)`:流在第一条事件之前就结束了。
    ready: Mutex<Option<bool>>,
    ready_changed: Condvar,
}

impl StreamShared {
    fn mark_ready(&self, ok: bool) {
        let mut ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
        if ready.is_none() {
            *ready = Some(ok);
        }
        self.ready_changed.notify_all();
    }
}

/// 事件流的持有者:`stop()` 或销毁时取消后台任务并等它结束(有上限)。
struct StreamCore {
    shared: Arc<StreamShared>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
}

impl StreamCore {
    fn spawn<E, Fut>(
        open: Fut,
        on_event: impl Fn(E) + Send + 'static,
        on_end: impl FnOnce(bool) + Send + 'static,
    ) -> Self
    where
        E: Send + 'static,
        Fut: std::future::Future<Output = Result<tonic::Response<tonic::Streaming<E>>, Status>>
            + Send
            + 'static,
    {
        let shared = Arc::new(StreamShared {
            stopped: AtomicBool::new(false),
            cancel: Notify::new(),
            ready: Mutex::new(None),
            ready_changed: Condvar::new(),
        });
        let (done_tx, done_rx) = mpsc::channel();
        let task_shared = shared.clone();
        runtime().spawn(async move {
            let ok = Self::run(&task_shared, open, on_event).await;
            task_shared.mark_ready(false); // 没等到第一条事件就结束:等待者不要再等
            if let Some(ok) = ok {
                if !task_shared.stopped.load(Ordering::SeqCst) {
                    on_end(ok);
                }
            }
            let _ = done_tx.send(());
        });
        Self {
            shared,
            done: Mutex::new(Some(done_rx)),
        }
    }

    /// 返回 `None` 表示被取消(不报告结束);`Some(ok)`:流自己结束,`ok` 为真表示正常结束。
    async fn run<E, Fut>(shared: &StreamShared, open: Fut, on_event: impl Fn(E)) -> Option<bool>
    where
        Fut: std::future::Future<Output = Result<tonic::Response<tonic::Streaming<E>>, Status>>,
    {
        let opened = tokio::select! {
            biased;
            _ = shared.cancel.notified() => return None,
            opened = open => opened,
        };
        let mut stream = match opened {
            Ok(response) => response.into_inner(),
            Err(_) => return Some(false),
        };
        loop {
            let next = tokio::select! {
                biased;
                _ = shared.cancel.notified() => return None,
                next = stream.message() => next,
            };
            match next {
                Ok(Some(event)) => {
                    shared.mark_ready(true);
                    if !shared.stopped.load(Ordering::SeqCst) {
                        on_event(event);
                    }
                }
                Ok(None) => return Some(true),
                Err(_) => return Some(false),
            }
        }
    }

    fn wait_ready(&self, timeout: Duration) -> bool {
        let ready = self.shared.ready.lock().unwrap_or_else(|e| e.into_inner());
        let (ready, _) = self
            .shared
            .ready_changed
            .wait_timeout_while(ready, timeout, |state| state.is_none())
            .unwrap_or_else(|e| e.into_inner());
        *ready == Some(true)
    }

    fn stop(&self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.cancel.notify_one();
        let receiver = self.done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(receiver) = receiver {
            // 在运行时自己的线程上(例如事件回调里)调用 stop 时不能等:任务就在这个线程上,等只会白等到超时。
            if tokio::runtime::Handle::try_current().is_err() {
                let _ = receiver.recv_timeout(Duration::from_secs(2));
            }
        }
    }
}

impl Drop for StreamCore {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 会话事件服务端流(`SessionEvents`):在后台任务里持续读取事件并回调。回调在运行时的线程上执行,
/// 要自己把事件交回框架的主线程(见 `host::MainPoster`)。销毁或 `stop()` 时取消并等任务结束。
pub struct SessionEventStream {
    core: StreamCore,
}

impl SessionEventStream {
    /// `on_end(ok)`:流自己结束时调用一次(`stop()` 之后不再调用);`ok` 为真表示服务端正常结束。
    pub fn start(
        connection: &Connection,
        session_id: &str,
        on_event: impl Fn(pb::SessionEvent) + Send + 'static,
        on_end: impl FnOnce(bool) + Send + 'static,
    ) -> Self {
        let mut stub = connection.stub();
        let request = tonic::Request::new(pb::SessionEventsRequest {
            session_id: session_id.to_string(),
        });
        let open = async move { stub.session_events(request).await };
        Self {
            core: StreamCore::spawn(open, on_event, on_end),
        }
    }

    /// 等第一条事件到达(Gateway 开流时推一条初始状态),确保 Gateway 已登记事件流后再发 `SpeechPress`。
    /// 流在第一条事件之前结束或超时返回 `false`。
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        self.core.wait_ready(timeout)
    }

    pub fn stop(&self) {
        self.core.stop();
    }
}

/// 拼音事件服务端流(`PinyinEvents`):与语音的 `SessionEvents` 分开,只推拼音自己的事件(候选在后台整合后的更新、
/// 组合丢弃)。Gateway 开流时不推初始事件,所以没有 `wait_ready`:流登记得晚一点也不丢事件(组合丢弃在登记前发生时,
/// 会留到下一次按键或选词的结果里告知)。Gateway 不认识这个 RPC(老版本)时流直接结束,`on_end(false)`,
/// 此时组合丢弃仍走语音的 `SessionEvents`。
pub struct PinyinEventStream {
    core: StreamCore,
}

impl PinyinEventStream {
    pub fn start(
        connection: &Connection,
        session_id: &str,
        on_event: impl Fn(pb::PinyinEvent) + Send + 'static,
        on_end: impl FnOnce(bool) + Send + 'static,
    ) -> Self {
        let mut stub = connection.stub();
        let request = tonic::Request::new(pb::PinyinEventsRequest {
            session_id: session_id.to_string(),
        });
        let open = async move { stub.pinyin_events(request).await };
        Self {
            core: StreamCore::spawn(open, on_event, on_end),
        }
    }

    pub fn stop(&self) {
        self.core.stop();
    }
}
