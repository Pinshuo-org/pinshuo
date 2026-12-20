//! Fake Gateway for tests (real tonic server, scripted replies) and the DLL-side client.
//! The fake Gateway follows the same approach as the C++ frontends/common/tests/fake-gateway.*: one answer queue per method; an empty queue returns UNIMPLEMENTED;
//! every call is recorded in arrival order (seq), so tests can assert that "Reset comes before Close".
#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_proto::client as cpb;
use pinshuo_proto::client::client_service_server::{ClientService, ClientServiceServer};
use pinshuo_tsf_ipc::{read_frame, FromProxy, RenderState, ToProxy, PROTOCOL_VERSION};
use pinshuo_tsf_proxy::gateway::TonicGateway;
use pinshuo_tsf_proxy::server::Server;
use pinshuo_tsf_proxy::transport::tcp::TcpTransport;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status};

// ---------------------------------------------------------------- Fake Gateway

#[derive(Clone, Debug, Default)]
pub struct Call {
    pub seq: u64,
    pub method: &'static str,
    pub session_id: String,
    pub virtual_key: u32,
    pub index_in_page: u32,
    pub snapshot: u64,
}

#[derive(Default)]
struct State {
    seq: AtomicU64,
    calls: Mutex<Vec<Call>>,
    open: Mutex<VecDeque<Result<cpb::OpenSessionResponse, Status>>>,
    close: Mutex<VecDeque<Result<cpb::CloseSessionResponse, Status>>>,
    key: Mutex<VecDeque<Result<cpb::PinyinKeyResponse, Status>>>,
    select: Mutex<VecDeque<Result<cpb::PinyinSelectResponse, Status>>>,
    reset: Mutex<VecDeque<Result<cpb::PinyinResetResponse, Status>>>,
    capability_requests: AtomicU64,
    /// Push queue for PinyinEvents: tests put events here, and open streams write them out.
    events: Mutex<VecDeque<cpb::PinyinEvent>>,
}

impl State {
    fn record(&self, mut c: Call) {
        c.seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.calls.lock().unwrap().push(c);
    }
}

fn answer<T>(q: &Mutex<VecDeque<Result<T, Status>>>, method: &str) -> Result<Response<T>, Status> {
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
        self.0.capability_requests.fetch_add(1, Ordering::SeqCst);
        Ok(Response::new(cpb::GetCapabilitiesResponse { protocol_version: 1, ..Default::default() }))
    }
    type WatchStatusStream = Stream<cpb::StatusOverview>;
    async fn watch_status(&self, _r: Request<cpb::WatchStatusRequest>) -> Result<Response<Self::WatchStatusStream>, Status> {
        Err(Status::unimplemented("WatchStatus"))
    }
    async fn pinyin_key(&self, r: Request<cpb::PinyinKeyRequest>) -> Result<Response<cpb::PinyinKeyResponse>, Status> {
        let r = r.into_inner();
        self.0.record(Call { method: "PinyinKey", session_id: r.session_id, virtual_key: r.key.map(|k| k.virtual_key).unwrap_or(0), ..Default::default() });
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
    async fn pinyin_events(&self, r: Request<cpb::PinyinEventsRequest>) -> Result<Response<Self::PinyinEventsStream>, Status> {
        self.0.record(Call { method: "PinyinEvents", session_id: r.into_inner().session_id, ..Default::default() });
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let state = self.0.clone();
        tokio::spawn(async move {
            loop {
                let next = state.events.lock().unwrap().pop_front();
                match next {
                    Some(event) => {
                        if tx.send(Ok(event)).await.is_err() {
                            return;
                        }
                    }
                    None => {
                        if tx.is_closed() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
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
    pub fn start() -> FakeGateway {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake gateway");
        std_listener.set_nonblocking(true).unwrap();
        let port = std_listener.local_addr().unwrap().port();
        let state = Arc::new(State::default());
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let st = state.clone();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
                let _ = tonic::transport::Server::builder()
                    .add_service(ClientServiceServer::new(Fake(st)))
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                        let _ = rx.await;
                    })
                    .await;
            });
        });
        FakeGateway { state, port, shutdown: Some(tx), thread: Some(thread) }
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

    pub fn capability_requests(&self) -> u64 {
        self.state.capability_requests.load(Ordering::SeqCst)
    }

    pub fn push_open_session(&self, id: &str) {
        let r = cpb::OpenSessionResponse {
            outcome: Some(cpb::open_session_response::Outcome::Result(cpb::OpenSessionResult { session_id: id.into(), protocol_version: 1 })),
        };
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

    pub fn push_key_error(&self, code: cpb::ClientErrorCode) {
        let e = cpb::ClientError { code: code as i32, message: String::new() };
        self.state.key.lock().unwrap().push_back(Ok(cpb::PinyinKeyResponse { outcome: Some(cpb::pinyin_key_response::Outcome::Error(e)) }));
    }

    pub fn push_composing(&self, preedit: &str, texts: &[&str]) {
        self.push_key_result(composing_result(preedit, texts));
    }

    /// Pushes one candidate-update event (current page, new snapshot number).
    pub fn push_candidates_updated(&self, seq: u64, snapshot: u64, texts: &[&str]) {
        let page = cpb::CandidatePage { snapshot, page_size: 5, page_count: 3, total: 15, texts: texts.iter().map(|t| t.to_string()).collect(), ..Default::default() };
        let event = cpb::PinyinEvent { seq, event: Some(cpb::pinyin_event::Event::CandidatesUpdated(cpb::PinyinCandidatesUpdated { page: Some(page) })) };
        self.state.events.lock().unwrap().push_back(event);
    }

    /// Pushes one composition-drop event.
    pub fn push_composition_lost(&self, seq: u64) {
        let error = cpb::ClientError { code: cpb::ClientErrorCode::CapabilityUnavailable as i32, message: String::new() };
        self.state.events.lock().unwrap().push_back(cpb::PinyinEvent { seq, event: Some(cpb::pinyin_event::Event::CompositionLost(error)) });
    }

    pub fn push_select_committed(&self, text: &str) {
        let r = cpb::PinyinResult { code: cpb::PinyinOutcome::Committed as i32, commit_text: text.into(), ..Default::default() };
        self.state.select.lock().unwrap().push_back(Ok(cpb::PinyinSelectResponse { outcome: Some(cpb::pinyin_select_response::Outcome::Result(r)) }));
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

pub fn composing_result(preedit: &str, texts: &[&str]) -> cpb::PinyinResult {
    cpb::PinyinResult {
        code: cpb::PinyinOutcome::Composing as i32,
        preedit: preedit.into(),
        cursor: preedit.len() as u32,
        page: Some(cpb::CandidatePage {
            snapshot: 1,
            page_index: 0,
            page_count: 1,
            page_size: 5,
            total: texts.len() as u32,
            texts: texts.iter().map(|t| t.to_string()).collect(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

// ---------------------------------------------------------------- One test environment

/// Fake Gateway + real proxy server (TCP loopback transport). Each scenario has its own.
pub struct Env {
    pub gw: FakeGateway,
    pub server: Option<Server>,
    pub proxy_addr: std::net::SocketAddr,
}

impl Env {
    pub fn new() -> Env {
        Env::with_symbols(Arc::new(pinshuo_symbols::SymbolMode::default))
    }

    /// Same as `new`, but the symbol mode (full-width/half-width, Chinese/English punctuation) is given by the test and the machine's settings file is not read.
    pub fn with_symbols(symbols: pinshuo_tsf_proxy::controller::SymbolSource) -> Env {
        let gw = FakeGateway::start();
        let gateway = TonicGateway::connect(&gw.target(), Duration::from_millis(700)).expect("connect gateway");
        let transport = TcpTransport::bind_loopback().expect("bind proxy");
        let proxy_addr = transport.local_addr();
        let server = Server::start_with_symbols(transport, Arc::new(gateway), symbols);
        Env { gw, server: Some(server), proxy_addr }
    }

    pub fn client(&self) -> DllClient {
        DllClient::connect(self.proxy_addr)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if let Some(mut s) = self.server.take() {
            s.stop();
        }
    }
}

pub fn wait_for(mut pred: impl FnMut() -> bool, ms: u64) -> bool {
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    pred()
}

// ---------------------------------------------------------------- DLL-side client

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    Render(RenderState),
    Commit(String),
}

#[derive(Debug)]
pub struct Reply {
    pub effects: Vec<Effect>,
    pub eaten: bool,
}

impl Reply {
    pub fn last_render(&self) -> Option<&RenderState> {
        self.effects.iter().rev().find_map(|e| if let Effect::Render(r) = e { Some(r) } else { None })
    }
    pub fn commits(&self) -> Vec<String> {
        self.effects.iter().filter_map(|e| if let Effect::Commit(t) = e { Some(t.clone()) } else { None }).collect()
    }
}

pub struct DllClient {
    pub stream: TcpStream,
}

impl DllClient {
    /// Connects and completes Hello/HelloAck.
    pub fn connect(addr: std::net::SocketAddr) -> DllClient {
        let stream = TcpStream::connect(addr).expect("connect proxy");
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        stream.set_nodelay(true).unwrap();
        let mut c = DllClient { stream };
        c.send(&ToProxy::Hello { version: PROTOCOL_VERSION, instance: 7, pid: 1 });
        let ack = c.read();
        assert_eq!(ack, Some(FromProxy::HelloAck { version: PROTOCOL_VERSION, gateway_ok: true }), "HelloAck");
        c
    }

    pub fn send(&mut self, m: &ToProxy) {
        self.stream.write_all(&m.encode()).expect("write to proxy");
    }

    pub fn send_raw(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).expect("write to proxy");
    }

    /// Reads and decodes one frame; returns `None` on timeout, disconnect or decode failure.
    pub fn read(&mut self) -> Option<FromProxy> {
        let payload = read_frame(&mut self.stream).ok()?;
        FromProxy::decode(&payload)
    }

    /// Waits for the next frame the proxy pushes unprompted (no request waiting). Returns `None` on timeout or disconnect.
    pub fn next_push(&mut self, ms: u64) -> Option<FromProxy> {
        self.stream.set_read_timeout(Some(Duration::from_millis(ms))).unwrap();
        let frame = self.read();
        self.stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        frame
    }

    /// Sends a request that expects KeyReply, and collects all effects before KeyReply.
    pub fn request(&mut self, m: &ToProxy) -> Option<Reply> {
        self.send(m);
        let mut effects = Vec::new();
        loop {
            match self.read()? {
                FromProxy::Render(r) => effects.push(Effect::Render(r)),
                FromProxy::Commit(t) => effects.push(Effect::Commit(t)),
                FromProxy::KeyReply { eaten } => return Some(Reply { effects, eaten }),
                FromProxy::HelloAck { .. } => return None,
            }
        }
    }

    pub fn key(&mut self, keysym: u32, mods: u32, release: bool, probe: bool) -> Option<Reply> {
        self.request(&ToProxy::Key { keysym, mods, release, probe })
    }
    pub fn focus(&mut self, focus_in: bool) -> Option<Reply> {
        self.request(&ToProxy::Focus { focus_in })
    }
    pub fn pick_row(&mut self, row: u32) -> Option<Reply> {
        self.request(&ToProxy::PickRow(row))
    }
    pub fn reset(&mut self) -> Option<Reply> {
        self.request(&ToProxy::Reset)
    }
}
