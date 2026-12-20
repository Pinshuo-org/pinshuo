//! Scripted fake Gateway (real tonic server): one answer queue per method; an empty queue returns UNIMPLEMENTED.
//! Ported from the C++ frontends/common/tests/fake-gateway.* and tsf/tests/fake-gateway-main.cpp (only the pinyin methods used by the Windows frontend).
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pinshuo_proto::client as cpb;
use pinshuo_proto::client::client_service_server::{ClientService, ClientServiceServer};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status};

/// Record of one call, numbered in arrival order.
#[derive(Clone, Debug, Default)]
pub struct Call {
    pub seq: u64,
    pub method: &'static str,
    pub session_id: String,
    pub index_in_page: u32,
    pub snapshot: u64,
}

type Queue<T> = Mutex<VecDeque<Result<T, Status>>>;

#[derive(Default)]
struct State {
    seq: AtomicU64,
    calls: Mutex<Vec<Call>>,
    open: Queue<cpb::OpenSessionResponse>,
    close: Queue<cpb::CloseSessionResponse>,
    key: Queue<cpb::PinyinKeyResponse>,
    select: Queue<cpb::PinyinSelectResponse>,
    reset: Queue<cpb::PinyinResetResponse>,
}

impl State {
    fn record(&self, mut c: Call) {
        c.seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.calls.lock().unwrap().push(c);
    }
}

fn answer<T>(q: &Queue<T>, method: &str) -> Result<Response<T>, Status> {
    match q.lock().unwrap().pop_front() {
        Some(Ok(v)) => Ok(Response::new(v)),
        Some(Err(s)) => Err(s),
        None => Err(Status::unimplemented(format!("no scripted answer for {method}"))),
    }
}

struct Fake(Arc<State>);
type Stream<T> = ReceiverStream<Result<T, Status>>;

#[tonic::async_trait]
impl ClientService for Fake {
    async fn open_session(&self, _r: Request<cpb::OpenSessionRequest>) -> Result<Response<cpb::OpenSessionResponse>, Status> {
        self.0.record(Call { method: "OpenSession", ..Default::default() });
        answer(&self.0.open, "OpenSession")
    }
    async fn close_session(&self, r: Request<cpb::CloseSessionRequest>) -> Result<Response<cpb::CloseSessionResponse>, Status> {
        self.0.record(Call { method: "CloseSession", session_id: r.into_inner().session_id, ..Default::default() });
        answer(&self.0.close, "CloseSession")
    }
    async fn get_capabilities(&self, _r: Request<cpb::GetCapabilitiesRequest>) -> Result<Response<cpb::GetCapabilitiesResponse>, Status> {
        // Same as the C++ version: pinyin available, voice degraded but usable.
        Ok(Response::new(cpb::GetCapabilitiesResponse {
            protocol_version: 1,
            capabilities: vec![
                cpb::CapabilityStatus {
                    capability: cpb::Capability::Pinyin as i32,
                    state: cpb::ServiceState::Available as i32,
                    reason: cpb::StatusReason::None as i32,
                    usable: true,
                    ..Default::default()
                },
                cpb::CapabilityStatus {
                    capability: cpb::Capability::Speech as i32,
                    state: cpb::ServiceState::Degraded as i32,
                    reason: cpb::StatusReason::SlowResponse as i32,
                    detail: "fake gateway".into(),
                    usable: true,
                },
            ],
            ..Default::default()
        }))
    }
    type WatchStatusStream = Stream<cpb::StatusOverview>;
    async fn watch_status(&self, _r: Request<cpb::WatchStatusRequest>) -> Result<Response<Self::WatchStatusStream>, Status> {
        Err(Status::unimplemented("WatchStatus"))
    }
    async fn pinyin_key(&self, r: Request<cpb::PinyinKeyRequest>) -> Result<Response<cpb::PinyinKeyResponse>, Status> {
        self.0.record(Call { method: "PinyinKey", session_id: r.into_inner().session_id, ..Default::default() });
        answer(&self.0.key, "PinyinKey")
    }
    async fn pinyin_page(&self, _r: Request<cpb::PinyinPageRequest>) -> Result<Response<cpb::PinyinPageResponse>, Status> {
        Err(Status::unimplemented("PinyinPage"))
    }
    async fn pinyin_select(&self, r: Request<cpb::PinyinSelectRequest>) -> Result<Response<cpb::PinyinSelectResponse>, Status> {
        let r = r.into_inner();
        self.0.record(Call { method: "PinyinSelect", session_id: r.session_id, index_in_page: r.index_in_page, snapshot: r.snapshot, ..Default::default() });
        answer(&self.0.select, "PinyinSelect")
    }
    async fn pinyin_reset(&self, r: Request<cpb::PinyinResetRequest>) -> Result<Response<cpb::PinyinResetResponse>, Status> {
        self.0.record(Call { method: "PinyinReset", session_id: r.into_inner().session_id, ..Default::default() });
        answer(&self.0.reset, "PinyinReset")
    }
    async fn pinyin_resolve(
        &self,
        _r: Request<cpb::PinyinResolveRequest>,
    ) -> Result<Response<cpb::PinyinResolveResponse>, Status> {
        Err(Status::unimplemented("PinyinResolve"))
    }

    async fn pinyin_resolve_cancel(
        &self,
        _r: Request<cpb::PinyinResolveCancelRequest>,
    ) -> Result<Response<cpb::PinyinResolveCancelResponse>, Status> {
        Err(Status::unimplemented("PinyinResolveCancel"))
    }

    async fn pinyin_report_selections(
        &self,
        _r: Request<cpb::PinyinReportSelectionsRequest>,
    ) -> Result<Response<cpb::PinyinReportSelectionsResponse>, Status> {
        Err(Status::unimplemented("PinyinReportSelections"))
    }

    async fn speech_press(&self, _r: Request<cpb::SpeechPressRequest>) -> Result<Response<cpb::SpeechPressResponse>, Status> {
        Err(Status::unimplemented("SpeechPress"))
    }
    async fn speech_release(&self, _r: Request<cpb::SpeechReleaseRequest>) -> Result<Response<cpb::SpeechReleaseResponse>, Status> {
        Err(Status::unimplemented("SpeechRelease"))
    }
    async fn speech_cancel(&self, _r: Request<cpb::SpeechCancelRequest>) -> Result<Response<cpb::SpeechCancelResponse>, Status> {
        Err(Status::unimplemented("SpeechCancel"))
    }
    async fn speech_choose(&self, _r: Request<cpb::SpeechChooseRequest>) -> Result<Response<cpb::SpeechChooseResponse>, Status> {
        Err(Status::unimplemented("SpeechChoose"))
    }
    async fn speech_reopen_choice(&self, _r: Request<cpb::SpeechReopenChoiceRequest>) -> Result<Response<cpb::SpeechReopenChoiceResponse>, Status> {
        Err(Status::unimplemented("SpeechReopenChoice"))
    }
    async fn speech_outcome(&self, _r: Request<cpb::SpeechOutcomeRequest>) -> Result<Response<cpb::SpeechOutcomeResponse>, Status> {
        Err(Status::unimplemented("SpeechOutcome"))
    }
    type PinyinEventsStream = Stream<cpb::PinyinEvent>;
    async fn pinyin_events(&self, _r: Request<cpb::PinyinEventsRequest>) -> Result<Response<Self::PinyinEventsStream>, Status> {
        Err(Status::unimplemented("PinyinEvents"))
    }
    type SessionEventsStream = Stream<cpb::SessionEvent>;
    async fn session_events(&self, _r: Request<cpb::SessionEventsRequest>) -> Result<Response<Self::SessionEventsStream>, Status> {
        Err(Status::unimplemented("SessionEvents"))
    }
}

pub struct FakeGateway {
    state: Arc<State>,
    pub port: u16,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeGateway {
    /// Starts on a temporary port on 127.0.0.1.
    pub fn start() -> std::io::Result<FakeGateway> {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        std_listener.set_nonblocking(true)?;
        let port = std_listener.local_addr()?.port();
        let state = Arc::new(State::default());
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let st = state.clone();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("tokio runtime");
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).expect("listener");
                let _ = tonic::transport::Server::builder()
                    .add_service(ClientServiceServer::new(Fake(st)))
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                        let _ = rx.await;
                    })
                    .await;
            });
        });
        Ok(FakeGateway { state, port, shutdown: Some(tx), thread: Some(thread) })
    }

    pub fn target(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state.calls.lock().unwrap().clone()
    }

    pub fn count(&self, method: &str) -> usize {
        self.state.calls.lock().unwrap().iter().filter(|c| c.method == method).count()
    }

    pub fn push_open_session(&self, id: &str) {
        let r = cpb::OpenSessionResponse { outcome: Some(cpb::open_session_response::Outcome::Result(cpb::OpenSessionResult { session_id: id.into(), protocol_version: 1 })) };
        self.state.open.lock().unwrap().push_back(Ok(r));
    }
    pub fn push_close_session(&self) {
        let r = cpb::CloseSessionResponse { outcome: Some(cpb::close_session_response::Outcome::Result(())) };
        self.state.close.lock().unwrap().push_back(Ok(r));
    }
    pub fn push_reset_ok(&self) {
        let r = cpb::PinyinResetResponse { outcome: Some(cpb::pinyin_reset_response::Outcome::Result(())) };
        self.state.reset.lock().unwrap().push_back(Ok(r));
    }
    pub fn push_key_result(&self, result: cpb::PinyinResult) {
        self.state.key.lock().unwrap().push_back(Ok(cpb::PinyinKeyResponse { outcome: Some(cpb::pinyin_key_response::Outcome::Result(result)) }));
    }
    pub fn push_select_committed(&self, text: &str) {
        let r = cpb::PinyinResult { code: cpb::PinyinOutcome::Committed as i32, commit_text: text.into(), ..Default::default() };
        self.state.select.lock().unwrap().push_back(Ok(cpb::PinyinSelectResponse { outcome: Some(cpb::pinyin_select_response::Outcome::Result(r)) }));
    }

    /// Scripted behavior for the desktop test (same as the C++ fake-gateway-main.cpp):
    /// Each round: opens session `desktop-<round number>`; typing n i h a o yields the preedits n, ni, nih, niha, nihao and one page of candidates
    /// (你好、你、尼、泥、拟 are the candidate data; snapshot number = which key); digit 1 selects the first, "你好" is committed; then a Reset and a CloseSession answer are queued.
    pub fn script_desktop_rounds(&self, rounds: usize) {
        const WORD: &str = "nihao";
        const TEXTS: [&str; 5] = ["你好", "你", "尼", "泥", "拟"];
        for round in 0..rounds {
            self.push_open_session(&format!("desktop-{round}"));
            for i in 1..=WORD.len() {
                let preedit = &WORD[..i];
                self.push_key_result(cpb::PinyinResult {
                    code: cpb::PinyinOutcome::Composing as i32,
                    preedit: preedit.into(),
                    cursor: preedit.len() as u32,
                    page: Some(cpb::CandidatePage {
                        snapshot: i as u64,
                        page_index: 0,
                        page_count: 1,
                        page_size: 5,
                        total: TEXTS.len() as u32,
                        texts: TEXTS.iter().map(|t| t.to_string()).collect(),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
            }
            self.push_select_committed("你好");
            self.push_reset_ok();
            self.push_close_session();
        }
    }
}

impl Drop for FakeGateway {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
