//! 测试用假 Gateway:一个 tonic `ClientService` 服务端,可脚本化每个 rpc 的应答。对应 C++ 的 `frontends/common/tests/fake-gateway.*`。
//!
//! 脚本是 FIFO 队列:每次调用取队列头的一项作为应答,并记录请求(方法名、会话、虚拟键、页内下标、快照、翻页方向、
//! 选择卡的 choice_id、动作和下标、语音引擎偏好)。队列为空时该 rpc 返回 `UNIMPLEMENTED`,
//! 于是测试里多余的调用会失败,而不是静默通过。
//! `GetCapabilities` 没有队列:固定应答(拼音 AVAILABLE、语音 DEGRADED),据此确认前端真的解码了回答。
//!
//! 服务端跑在自己的 tokio 运行时里,测试本身是普通的 `#[test]`(前端核心的同步调用不能在运行时线程上调)。
//! `Scripted::delay` 只用于测试超时,不超过 2 秒;关闭有宽限期。

#![allow(dead_code)] // 每个测试文件只用其中一部分

use std::collections::VecDeque;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pinshuo_proto::client as pb;
use pinshuo_proto::client::client_service_server::{ClientService, ClientServiceServer};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::{mpsc, oneshot, Notify};

/// 真 Gateway 接受的一段字母的最大长度(`gateway/src/frontend/pinyin_segments.rs` 的 `MAX_LETTERS`)。
pub const RESOLVE_MAX_LETTERS: usize = 64;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream, UnixListenerStream};
use tonic::{Request, Response, Status};

/// 假服务端睡眠的上限:不能让测试等待无限久。
const MAX_DELAY: Duration = Duration::from_millis(2000);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 一次脚本化的应答。`status` 为 `Some` 时返回传输层错误(例如 `UNAVAILABLE`);`delay` 让服务端先睡一会儿再答。
pub struct Scripted<T> {
    pub status: Option<Status>,
    pub response: T,
    pub delay: Duration,
}

impl<T> Scripted<T> {
    pub fn ok(response: T) -> Self {
        Self {
            status: None,
            response,
            delay: Duration::ZERO,
        }
    }

    pub fn down(code: tonic::Code, response: T) -> Self {
        Self {
            status: Some(Status::new(code, "test: transport failure")),
            response,
            delay: Duration::ZERO,
        }
    }

    pub fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

pub struct Script<T> {
    queue: Mutex<VecDeque<Scripted<T>>>,
}

impl<T> Default for Script<T> {
    fn default() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
        }
    }
}

impl<T> Script<T> {
    pub fn push(&self, item: Scripted<T>) {
        lock(&self.queue).push_back(item);
    }

    fn pop(&self) -> Option<Scripted<T>> {
        lock(&self.queue).pop_front()
    }

    /// 还没被取走的应答数。
    pub fn len(&self) -> usize {
        lock(&self.queue).len()
    }
}

/// 服务端收到的一次请求(只记录测试需要的字段)。
#[derive(Debug, Clone, Default)]
pub struct Call {
    pub method: String,
    pub session_id: String,
    pub virtual_key: u32,
    pub index_in_page: u32,
    pub snapshot: u64,
    pub previous: bool,
    pub choice_id: u64,
    pub action: i32,
    pub index: u32,
    /// SpeechChoose(PICK_LANE)的通道引擎标识。
    pub engine_id: String,
    pub frontend_id: String,
    pub speech_engines: Vec<String>,
    /// `PinyinResolve`、`PinyinResolveCancel`:段号、修订号、字母、被顶掉的旧修订号。
    pub segment_id: u64,
    pub revision: u64,
    pub letters: String,
    pub supersedes: u64,
    /// 到达序号,从 1 起,跨所有方法;用于断言先后顺序。
    pub seq: u64,
    /// `PinyinKey`:请求里带的输入上下文(决策 0022)。
    pub context: Option<pb::InputContext>,
    /// `PinyinReset`:是否带了"撤销上一次上屏的计数"(决策 0037)。
    pub retract: bool,
}

struct EventQueue<E> {
    state: Mutex<(VecDeque<E>, bool, u64)>, // 队列、已关闭、下一个序号
    notify: Notify,
}

impl<E> Default for EventQueue<E> {
    fn default() -> Self {
        Self {
            state: Mutex::new((VecDeque::new(), false, 1)),
            notify: Notify::new(),
        }
    }
}

impl<E> EventQueue<E> {
    /// `assign` 在 `seq` 为 0 时给事件分配序号。
    fn push(&self, mut event: E, assign: impl FnOnce(&mut E, u64) -> bool) {
        {
            let mut state = lock(&self.state);
            let next = state.2;
            if assign(&mut event, next) {
                state.2 += 1;
            }
            state.0.push_back(event);
        }
        self.notify.notify_waiters();
    }

    fn take_seq(&self) -> u64 {
        let mut state = lock(&self.state);
        let seq = state.2;
        state.2 += 1;
        seq
    }

    fn close(&self) {
        lock(&self.state).1 = true;
        self.notify.notify_waiters();
    }

    /// `Ok(Some)`:取到一项;`Ok(None)`:队列空;`Err(())`:已关闭且队列空。
    fn pop(&self) -> Result<Option<E>, ()> {
        let mut state = lock(&self.state);
        if let Some(event) = state.0.pop_front() {
            return Ok(Some(event));
        }
        if state.1 {
            Err(())
        } else {
            Ok(None)
        }
    }
}

#[derive(Default)]
struct StatusState {
    latest: Option<pb::StatusOverview>,
    version: u64,
    close_epoch: u64,
}

/// 假 Gateway 的共享状态。脚本队列是公开字段,测试直接 `gateway.pinyin_key.push(..)`。
#[derive(Default)]
pub struct State {
    pub open_session: Script<pb::OpenSessionResponse>,
    pub close_session: Script<pb::CloseSessionResponse>,
    pub pinyin_key: Script<pb::PinyinKeyResponse>,
    pub pinyin_page: Script<pb::PinyinPageResponse>,
    pub pinyin_select: Script<pb::PinyinSelectResponse>,
    pub pinyin_reset: Script<pb::PinyinResetResponse>,
    /// `PinyinResolve` 的应答脚本:队列为空时默认答"已收到"(分段输入每个字母一次请求,逐个脚本化太啰嗦);
    /// 要模拟失败就先往里放。`PinyinResolveCancel` 一律答成功。
    pub pinyin_resolve: Script<pb::PinyinResolveResponse>,
    pub speech_press: Script<pb::SpeechPressResponse>,
    pub speech_release: Script<pb::SpeechReleaseResponse>,
    pub speech_cancel: Script<pb::SpeechCancelResponse>,
    pub speech_choose: Script<pb::SpeechChooseResponse>,
    pub speech_reopen_choice: Script<pb::SpeechReopenChoiceResponse>,

    /// 为真时 `WatchStatus` 返回 `UNIMPLEMENTED`(模拟老的 Gateway)。
    pub watch_unimplemented: AtomicBool,

    calls: Mutex<Vec<Call>>,
    capability_requests: AtomicI32,
    watch_streams: AtomicI32,
    events: EventQueue<pb::SessionEvent>,
    pinyin_events: EventQueue<pb::PinyinEvent>,
    status: Mutex<StatusState>,
    status_notify: Notify,
}

impl State {
    fn record(&self, mut call: Call) {
        let mut calls = lock(&self.calls);
        call.seq = calls.len() as u64 + 1;
        calls.push(call);
    }

    /// 收到的请求的副本,按到达顺序。
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.calls).clone()
    }

    /// 某个方法收到的请求,按到达顺序。
    pub fn calls_of(&self, method: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == method)
            .collect()
    }

    /// 某个方法收到的次数。
    pub fn count(&self, method: &str) -> usize {
        self.calls_of(method).len()
    }

    /// `PinyinKey` 收到的虚拟键,按到达顺序。
    pub fn keys_sent(&self) -> Vec<u32> {
        self.calls_of("PinyinKey")
            .iter()
            .map(|c| c.virtual_key)
            .collect()
    }

    pub fn capability_requests(&self) -> i32 {
        self.capability_requests.load(Ordering::SeqCst)
    }

    pub fn watch_streams(&self) -> i32 {
        self.watch_streams.load(Ordering::SeqCst)
    }

    /// 推一条语音会话事件(`seq` 为 0 时分配序号)。
    pub fn push_event(&self, event: pb::SessionEvent) {
        self.events.push(event, |e, next| {
            if e.seq == 0 {
                e.seq = next;
                true
            } else {
                false
            }
        });
    }

    pub fn close_events(&self) {
        self.events.close();
    }

    /// 拼音事件流(`PinyinEvents`):与 `SessionEvents` 分开的另一条队列。开流时不推初始事件(与真的 Gateway 一样)。
    pub fn push_pinyin_event(&self, event: pb::PinyinEvent) {
        self.pinyin_events.push(event, |e, next| {
            if e.seq == 0 {
                e.seq = next;
                true
            } else {
                false
            }
        });
    }

    pub fn close_pinyin_events(&self) {
        self.pinyin_events.close();
    }

    /// 状态监视(`WatchStatus`):每条流先收到最近一次推送的状态(没有就等),之后每次 `push_status` 都收到最新的一条
    /// (快速连推时可能合并,和真的 Gateway 一样只保证最终状态)。
    pub fn push_status(&self, status: pb::StatusOverview) {
        {
            let mut state = lock(&self.status);
            state.latest = Some(status);
            state.version += 1;
        }
        self.status_notify.notify_waiters();
    }

    /// 关掉当前所有 `WatchStatus` 流(模拟 Gateway 退出),之后的新流照常工作。
    pub fn close_status(&self) {
        lock(&self.status).close_epoch += 1;
        self.status_notify.notify_waiters();
    }

    async fn answer<T>(&self, method: &str, script: &Script<T>) -> Result<Response<T>, Status> {
        let Some(item) = script.pop() else {
            return Err(Status::unimplemented(format!(
                "no scripted answer for {method}"
            )));
        };
        if !item.delay.is_zero() {
            tokio::time::sleep(item.delay.min(MAX_DELAY)).await;
        }
        match item.status {
            Some(status) => Err(status),
            None => Ok(Response::new(item.response)),
        }
    }
}

struct Service(Arc<State>);

type EventResult<E> = Result<E, Status>;

#[tonic::async_trait]
impl ClientService for Service {
    type SessionEventsStream = Pin<Box<ReceiverStream<EventResult<pb::SessionEvent>>>>;
    type PinyinEventsStream = Pin<Box<ReceiverStream<EventResult<pb::PinyinEvent>>>>;
    type WatchStatusStream = Pin<Box<ReceiverStream<EventResult<pb::StatusOverview>>>>;

    async fn get_capabilities(
        &self,
        _request: Request<pb::GetCapabilitiesRequest>,
    ) -> Result<Response<pb::GetCapabilitiesResponse>, Status> {
        self.0.capability_requests.fetch_add(1, Ordering::SeqCst);
        Ok(Response::new(pb::GetCapabilitiesResponse {
            protocol_version: 1,
            capabilities: vec![
                pb::CapabilityStatus {
                    capability: pb::Capability::Pinyin as i32,
                    state: pb::ServiceState::Available as i32,
                    reason: pb::StatusReason::None as i32,
                    usable: true,
                    ..Default::default()
                },
                pb::CapabilityStatus {
                    capability: pb::Capability::Speech as i32,
                    state: pb::ServiceState::Degraded as i32,
                    reason: pb::StatusReason::SlowResponse as i32,
                    detail: "fake gateway".to_string(),
                    usable: true,
                },
            ],
            backends: Vec::new(),
        }))
    }

    async fn open_session(
        &self,
        request: Request<pb::OpenSessionRequest>,
    ) -> Result<Response<pb::OpenSessionResponse>, Status> {
        self.0.record(Call {
            method: "OpenSession".into(),
            frontend_id: request.into_inner().frontend_id,
            ..Default::default()
        });
        self.0.answer("OpenSession", &self.0.open_session).await
    }

    async fn close_session(
        &self,
        request: Request<pb::CloseSessionRequest>,
    ) -> Result<Response<pb::CloseSessionResponse>, Status> {
        self.0.record(Call {
            method: "CloseSession".into(),
            session_id: request.into_inner().session_id,
            ..Default::default()
        });
        self.0.answer("CloseSession", &self.0.close_session).await
    }

    async fn pinyin_key(
        &self,
        request: Request<pb::PinyinKeyRequest>,
    ) -> Result<Response<pb::PinyinKeyResponse>, Status> {
        let request = request.into_inner();
        self.0.record(Call {
            method: "PinyinKey".into(),
            session_id: request.session_id,
            virtual_key: request.key.map(|k| k.virtual_key).unwrap_or(0),
            context: request.context,
            ..Default::default()
        });
        self.0.answer("PinyinKey", &self.0.pinyin_key).await
    }

    async fn pinyin_page(
        &self,
        request: Request<pb::PinyinPageRequest>,
    ) -> Result<Response<pb::PinyinPageResponse>, Status> {
        let request = request.into_inner();
        self.0.record(Call {
            method: "PinyinPage".into(),
            session_id: request.session_id,
            previous: request.direction == pb::PageDirection::Previous as i32,
            ..Default::default()
        });
        self.0.answer("PinyinPage", &self.0.pinyin_page).await
    }

    async fn pinyin_select(
        &self,
        request: Request<pb::PinyinSelectRequest>,
    ) -> Result<Response<pb::PinyinSelectResponse>, Status> {
        let request = request.into_inner();
        self.0.record(Call {
            method: "PinyinSelect".into(),
            session_id: request.session_id,
            index_in_page: request.index_in_page,
            snapshot: request.snapshot,
            ..Default::default()
        });
        self.0.answer("PinyinSelect", &self.0.pinyin_select).await
    }

    async fn pinyin_reset(
        &self,
        request: Request<pb::PinyinResetRequest>,
    ) -> Result<Response<pb::PinyinResetResponse>, Status> {
        let request = request.into_inner();
        self.0.record(Call {
            method: "PinyinReset".into(),
            session_id: request.session_id,
            retract: request.retract_last_commit,
            ..Default::default()
        });
        self.0.answer("PinyinReset", &self.0.pinyin_reset).await
    }

    async fn pinyin_resolve(
        &self,
        request: Request<pb::PinyinResolveRequest>,
    ) -> Result<Response<pb::PinyinResolveResponse>, Status> {
        let req = request.into_inner();
        let letters_len = req.letters.len();
        let letters_ascii_alpha = req.letters.bytes().all(|b| b.is_ascii_alphabetic());
        self.0.record(Call {
            method: "PinyinResolve".into(),
            session_id: req.session_id,
            segment_id: req.segment_id,
            revision: req.revision,
            letters: req.letters,
            supersedes: req.supersedes,
            ..Default::default()
        });
        if self.0.pinyin_resolve.len() == 0 {
            // 与真 Gateway 一致(`gateway/src/frontend/pinyin_segments.rs`):一段只能是 1 到 64 个 a-z。
            let valid = (1..=RESOLVE_MAX_LETTERS).contains(&letters_len)
                && letters_ascii_alpha;
            let outcome = if valid {
                pb::pinyin_resolve_response::Outcome::Accepted(())
            } else {
                pb::pinyin_resolve_response::Outcome::Error(pb::ClientError {
                    code: pb::ClientErrorCode::InvalidRequest as i32,
                    message: "段的字母只能是 a 到 z,长度 1 到 64".into(),
                })
            };
            return Ok(Response::new(pb::PinyinResolveResponse {
                outcome: Some(outcome),
            }));
        }
        self.0.answer("PinyinResolve", &self.0.pinyin_resolve).await
    }

    async fn pinyin_resolve_cancel(
        &self,
        request: Request<pb::PinyinResolveCancelRequest>,
    ) -> Result<Response<pb::PinyinResolveCancelResponse>, Status> {
        let req = request.into_inner();
        self.0.record(Call {
            method: "PinyinResolveCancel".into(),
            session_id: req.session_id,
            segment_id: req.segment_id,
            revision: req.revision,
            ..Default::default()
        });
        Ok(Response::new(pb::PinyinResolveCancelResponse {
            outcome: Some(pb::pinyin_resolve_cancel_response::Outcome::Result(())),
        }))
    }

    async fn speech_press(
        &self,
        request: Request<pb::SpeechPressRequest>,
    ) -> Result<Response<pb::SpeechPressResponse>, Status> {
        let request = request.into_inner();
        self.0.record(Call {
            method: "SpeechPress".into(),
            session_id: request.session_id,
            speech_engines: request.speech_engines,
            ..Default::default()
        });
        self.0.answer("SpeechPress", &self.0.speech_press).await
    }

    async fn speech_release(
        &self,
        request: Request<pb::SpeechReleaseRequest>,
    ) -> Result<Response<pb::SpeechReleaseResponse>, Status> {
        self.0.record(Call {
            method: "SpeechRelease".into(),
            session_id: request.into_inner().session_id,
            ..Default::default()
        });
        self.0.answer("SpeechRelease", &self.0.speech_release).await
    }

    async fn speech_cancel(
        &self,
        request: Request<pb::SpeechCancelRequest>,
    ) -> Result<Response<pb::SpeechCancelResponse>, Status> {
        self.0.record(Call {
            method: "SpeechCancel".into(),
            session_id: request.into_inner().session_id,
            ..Default::default()
        });
        self.0.answer("SpeechCancel", &self.0.speech_cancel).await
    }

    async fn speech_reopen_choice(
        &self,
        request: Request<pb::SpeechReopenChoiceRequest>,
    ) -> Result<Response<pb::SpeechReopenChoiceResponse>, Status> {
        self.0.record(Call {
            method: "SpeechReopenChoice".into(),
            session_id: request.into_inner().session_id,
            ..Default::default()
        });
        self.0
            .answer("SpeechReopenChoice", &self.0.speech_reopen_choice)
            .await
    }

    async fn speech_choose(
        &self,
        request: Request<pb::SpeechChooseRequest>,
    ) -> Result<Response<pb::SpeechChooseResponse>, Status> {
        let request = request.into_inner();
        self.0.record(Call {
            method: "SpeechChoose".into(),
            session_id: request.session_id,
            choice_id: request.choice_id,
            action: request.action,
            index: request.index,
            engine_id: request.engine_id,
            ..Default::default()
        });
        self.0.answer("SpeechChoose", &self.0.speech_choose).await
    }

    async fn session_events(
        &self,
        request: Request<pb::SessionEventsRequest>,
    ) -> Result<Response<Self::SessionEventsStream>, Status> {
        let state = self.0.clone();
        state.record(Call {
            method: "SessionEvents".into(),
            session_id: request.into_inner().session_id,
            ..Default::default()
        });
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            // 开流时先推一条初始状态:拼音 AVAILABLE(真的 Gateway 开流时全量推送能力状态)。
            let initial = pb::SessionEvent {
                seq: state.events.take_seq(),
                event: Some(pb::session_event::Event::Status(pb::CapabilityStatus {
                    capability: pb::Capability::Pinyin as i32,
                    state: pb::ServiceState::Available as i32,
                    reason: pb::StatusReason::None as i32,
                    usable: true,
                    ..Default::default()
                })),
            };
            if tx.send(Ok(initial)).await.is_err() {
                return;
            }
            drain(&state.events, tx).await;
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn pinyin_events(
        &self,
        request: Request<pb::PinyinEventsRequest>,
    ) -> Result<Response<Self::PinyinEventsStream>, Status> {
        let state = self.0.clone();
        state.record(Call {
            method: "PinyinEvents".into(),
            session_id: request.into_inner().session_id,
            ..Default::default()
        });
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move { drain(&state.pinyin_events, tx).await });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }

    async fn watch_status(
        &self,
        _request: Request<pb::WatchStatusRequest>,
    ) -> Result<Response<Self::WatchStatusStream>, Status> {
        let state = self.0.clone();
        state.record(Call {
            method: "WatchStatus".into(),
            ..Default::default()
        });
        if state.watch_unimplemented.load(Ordering::SeqCst) {
            return Err(Status::unimplemented("fake: old gateway"));
        }
        state.watch_streams.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            let epoch = lock(&state.status).close_epoch;
            let mut seen = 0u64;
            loop {
                let next = {
                    let status = lock(&state.status);
                    if status.close_epoch != epoch {
                        break;
                    }
                    match &status.latest {
                        Some(latest) if status.version != seen => {
                            seen = status.version;
                            Some(latest.clone())
                        }
                        _ => None,
                    }
                };
                match next {
                    Some(overview) => {
                        if tx.send(Ok(overview)).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        tokio::select! {
                            _ = state.status_notify.notified() => {}
                            _ = tx.closed() => break,
                            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                        }
                    }
                }
            }
            state.watch_streams.fetch_sub(1, Ordering::SeqCst);
        });
        Ok(Response::new(Box::pin(ReceiverStream::new(rx))))
    }
}

/// 把队列里的事件按序写进流,直到队列被关闭或客户端取消。
async fn drain<E: Send + 'static>(queue: &EventQueue<E>, tx: mpsc::Sender<EventResult<E>>) {
    loop {
        match queue.pop() {
            Ok(Some(event)) => {
                if tx.send(Ok(event)).await.is_err() {
                    return;
                }
            }
            Ok(None) => {
                tokio::select! {
                    _ = queue.notify.notified() => {}
                    _ = tx.closed() => return,
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
            }
            Err(()) => return,
        }
    }
}

pub struct FakeGateway {
    state: Arc<State>,
    target: String,
    shutdown: Option<oneshot::Sender<()>>,
    server: Option<tokio::task::JoinHandle<()>>,
    runtime: Option<tokio::runtime::Runtime>,
}

impl std::ops::Deref for FakeGateway {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl FakeGateway {
    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("fake-gateway")
            .build()
            .expect("runtime")
    }

    /// 监听 Unix socket(绝对路径)。
    pub fn start_unix(path: &Path) -> std::io::Result<Self> {
        let runtime = Self::runtime();
        let state = Arc::new(State::default());
        let (tx, rx) = oneshot::channel::<()>();
        let listener = {
            let _guard = runtime.enter();
            UnixListener::bind(path)?
        };
        let service = ClientServiceServer::new(Service(state.clone()));
        let server = runtime.spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(UnixListenerStream::new(listener), async {
                    let _ = rx.await;
                })
                .await;
        });
        Ok(Self {
            state,
            target: format!("unix:{}", path.display()),
            shutdown: Some(tx),
            server: Some(server),
            runtime: Some(runtime),
        })
    }

    /// 监听 127.0.0.1 的一个临时端口。
    pub fn start_loopback() -> std::io::Result<Self> {
        let runtime = Self::runtime();
        let state = Arc::new(State::default());
        let (tx, rx) = oneshot::channel::<()>();
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0"))?;
        let port = listener.local_addr()?.port();
        let service = ClientServiceServer::new(Service(state.clone()));
        let server = runtime.spawn(async move {
            let _ = tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = rx.await;
                })
                .await;
        });
        Ok(Self {
            state,
            target: format!("127.0.0.1:{port}"),
            shutdown: Some(tx),
            server: Some(server),
            runtime: Some(runtime),
        })
    }

    /// 前端应当使用的地址,和 `PINSHUO_GATEWAY_ADDR` 同形:`unix:/path` 或 `127.0.0.1:port`。
    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn state(&self) -> Arc<State> {
        self.state.clone()
    }
}

impl Drop for FakeGateway {
    fn drop(&mut self) {
        // 先让事件流结束,否则优雅关闭会一直等它们。
        self.state.events.close();
        self.state.pinyin_events.close();
        self.state.close_status();
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let (Some(runtime), Some(server)) = (self.runtime.take(), self.server.take()) {
            // 有截止时间:3 秒后不再等,直接丢掉运行时。
            let _ = runtime
                .block_on(async { tokio::time::timeout(Duration::from_secs(3), server).await });
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
    }
}
