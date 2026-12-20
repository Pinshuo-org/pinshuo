//! Fake Gateway for tests: a tonic `ClientService` server whose reply to each rpc can be scripted. Corresponds to C++ `frontends/common/tests/fake-gateway.*`.
//!
//! Scripts are FIFO queues: each call takes the item at the head as its reply and records the request (method name, session, virtual key, index within the page, snapshot, page-turn direction,
//! the choice card choice_id, action and index, and the voice engine preference). When the queue is empty, the rpc returns `UNIMPLEMENTED`,
//! so an extra call in a test fails instead of passing silently.
//! `GetCapabilities` has no queue: it always replies with fixed values (pinyin AVAILABLE, speech DEGRADED), which confirms that the frontend really decodes the reply.
//!
//! The server runs in its own tokio runtime, and the test itself is an ordinary `#[test]` (the frontend core's synchronous calls cannot be made on a runtime thread).
//! `Scripted::delay` is used only to test timeouts and does not exceed 2 seconds; shutdown has a grace period.

#![allow(dead_code)] // each test file uses only part of these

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

/// Maximum length of one run of letters the real Gateway accepts (`MAX_LETTERS` in `gateway/src/frontend/pinyin_segments.rs`).
pub const RESOLVE_MAX_LETTERS: usize = 64;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream, UnixListenerStream};
use tonic::{Request, Response, Status};

/// Upper bound on how long the fake server sleeps: a test must not wait forever.
const MAX_DELAY: Duration = Duration::from_millis(2000);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One scripted reply. When `status` is `Some`, a transport-layer error is returned (e.g. `UNAVAILABLE`); `delay` makes the server sleep first before answering.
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

    /// Number of replies not yet taken.
    pub fn len(&self) -> usize {
        lock(&self.queue).len()
    }
}

/// One request received by the server (only the fields the tests need are recorded).
#[derive(Debug, Clone, Default)]
pub struct Call {
    pub method: String,
    pub session_id: String,
    pub virtual_key: u32,
    pub index_in_page: u32,
    pub snapshot: u64,
    pub previous: bool,
    pub choice_id: u64,
    /// `SpeechOutcome`: the `decision_seq` the report carried.
    pub decision_seq: u64,
    pub action: i32,
    pub index: u32,
    /// Channel engine identifier of SpeechChoose(PICK_LANE).
    pub engine_id: String,
    pub frontend_id: String,
    pub speech_engines: Vec<String>,
    /// `SpeechPress`: the `InputFieldKind` value the press carried.
    pub field_kind: i32,
    /// `SpeechPress`: the translation direction the press carried (decision 0066); empty is off.
    pub translate: String,
    /// `PinyinResolve`, `PinyinResolveCancel`: segment number, revision number, letters, and the old revision number it displaced.
    pub segment_id: u64,
    pub revision: u64,
    pub letters: String,
    pub supersedes: u64,
    /// Arrival sequence number, starting from 1, across all methods; used to assert ordering.
    pub seq: u64,
    /// `PinyinKey`: the input context carried in the request (decision 0022).
    pub context: Option<pb::InputContext>,
    /// `PinyinReset`: whether it carried the "count of the last commit to undo" (decision 0037).
    pub retract: bool,
    /// `PinyinReportSelections`: the segments the person picked (decision 0054).
    pub reported: Vec<pb::SelectedSegment>,
}

struct EventQueue<E> {
    state: Mutex<(VecDeque<E>, bool, u64)>, // queue, closed flag, next sequence number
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
    /// `assign` gives the event a sequence number when `seq` is 0.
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

    /// `Ok(Some)`: took an item; `Ok(None)`: queue empty; `Err(())`: closed and queue empty.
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

/// Shared state of the fake Gateway. The script queues are public fields; tests call `gateway.pinyin_key.push(..)` directly.
#[derive(Default)]
pub struct State {
    pub open_session: Script<pb::OpenSessionResponse>,
    pub close_session: Script<pb::CloseSessionResponse>,
    pub pinyin_key: Script<pb::PinyinKeyResponse>,
    pub pinyin_page: Script<pb::PinyinPageResponse>,
    pub pinyin_select: Script<pb::PinyinSelectResponse>,
    pub pinyin_reset: Script<pb::PinyinResetResponse>,
    /// Script for `PinyinResolve` replies: when the queue is empty it defaults to answering "received" (segmented input sends one request per letter, too verbose to script one by one);
    /// to simulate a failure, push one first. `PinyinResolveCancel` always answers success.
    pub pinyin_resolve: Script<pb::PinyinResolveResponse>,
    pub speech_press: Script<pb::SpeechPressResponse>,
    pub speech_release: Script<pb::SpeechReleaseResponse>,
    pub speech_cancel: Script<pb::SpeechCancelResponse>,
    pub speech_choose: Script<pb::SpeechChooseResponse>,
    pub speech_reopen_choice: Script<pb::SpeechReopenChoiceResponse>,

    /// When true, `WatchStatus` returns `UNIMPLEMENTED` (simulates an older Gateway).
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

    /// Copies of the requests received, in arrival order.
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.calls).clone()
    }

    /// Requests received by one method, in arrival order.
    pub fn calls_of(&self, method: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == method)
            .collect()
    }

    /// Number of times one method was received.
    pub fn count(&self, method: &str) -> usize {
        self.calls_of(method).len()
    }

    /// Virtual keys received by `PinyinKey`, in arrival order.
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

    /// Pushes one voice session event (`seq` is assigned when it is 0).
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

    /// Pinyin event stream (`PinyinEvents`): a separate queue from `SessionEvents`. Opening the stream pushes no initial event (same as the real Gateway).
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

    /// Status watch (`WatchStatus`): each stream first receives the most recently pushed status (or waits if there is none), and after that every `push_status` delivers the latest one
    /// (rapid pushes may be merged; as with the real Gateway, only the final state is guaranteed).
    pub fn push_status(&self, status: pb::StatusOverview) {
        {
            let mut state = lock(&self.status);
            state.latest = Some(status);
            state.version += 1;
        }
        self.status_notify.notify_waiters();
    }

    /// Closes all current `WatchStatus` streams (simulates the Gateway exiting); new streams after that work normally.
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
            // Same as the real Gateway (`gateway/src/frontend/pinyin_segments.rs`): a segment may only be 1 to 64 a-z.
            let valid = (1..=RESOLVE_MAX_LETTERS).contains(&letters_len) && letters_ascii_alpha;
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

    async fn pinyin_report_selections(
        &self,
        request: Request<pb::PinyinReportSelectionsRequest>,
    ) -> Result<Response<pb::PinyinReportSelectionsResponse>, Status> {
        let req = request.into_inner();
        self.0.record(Call {
            method: "PinyinReportSelections".into(),
            session_id: req.session_id,
            reported: req.segments,
            ..Default::default()
        });
        Ok(Response::new(pb::PinyinReportSelectionsResponse {
            outcome: Some(pb::pinyin_report_selections_response::Outcome::Result(())),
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
            field_kind: request.field_kind,
            translate: request.translate,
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

    async fn speech_outcome(
        &self,
        request: Request<pb::SpeechOutcomeRequest>,
    ) -> Result<Response<pb::SpeechOutcomeResponse>, Status> {
        let request = request.into_inner();
        // `action` carries the `SpeechOutcomeKind` value.
        self.0.record(Call { method: "SpeechOutcome".into(), session_id: request.session_id, action: request.kind, decision_seq: request.decision_seq, ..Default::default() });
        Ok(Response::new(pb::SpeechOutcomeResponse { outcome: Some(pb::speech_outcome_response::Outcome::Result(())) }))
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
            // On opening the stream, first push one initial status: pinyin AVAILABLE (the real Gateway pushes the full capability state when a stream opens).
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

/// Writes queued events to the stream in order, until the queue is closed or the client cancels.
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

    /// Listens on a Unix socket (absolute path).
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

    /// Listens on a temporary port on 127.0.0.1.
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

    /// The address the frontend should use, same form as `PINSHUO_GATEWAY_ADDR`: `unix:/path` or `127.0.0.1:port`.
    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn state(&self) -> Arc<State> {
        self.state.clone()
    }
}

impl Drop for FakeGateway {
    fn drop(&mut self) {
        // End the event streams first, otherwise graceful shutdown waits for them forever.
        self.state.events.close();
        self.state.pinyin_events.close();
        self.state.close_status();
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let (Some(runtime), Some(server)) = (self.runtime.take(), self.server.take()) {
            // Has a deadline: after 3 seconds stop waiting and drop the runtime directly.
            let _ = runtime
                .block_on(async { tokio::time::timeout(Duration::from_secs(3), server).await });
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
    }
}
