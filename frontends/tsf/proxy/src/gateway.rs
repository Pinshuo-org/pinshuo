//! Gateway client: the gRPC calls pinyin needs (OpenSession, CloseSession, PinyinKey, PinyinSelect, PinyinReset). Voice is not ported.
//! Corresponds to the C++ pinyin-client.* and gateway-connection.*.
//!
//! The interface is synchronous: the controller calls it sequentially on the main loop's single thread, and every call carries a deadline,
//! so the main loop stalls for at most one timeout length (the same guarantee as the C++ version).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::client as cpb;
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use tonic::transport::{Channel, Endpoint};

/// Candidate page: the same type as the frontend core uses; the candidate card needs fields such as page number, source and channel.
pub use pinshuo_frontend_core::types::CandidatePageView;

/// Copy of `PinyinResult`.
#[derive(Clone, Debug)]
pub struct PinyinReply {
    pub outcome: i32,
    pub commit_text: String,
    pub preedit: String,
    pub cursor: u32,
    pub has_page: bool,
    pub page: CandidatePageView,
    pub composition_lost: bool,
}

impl PinyinReply {
    pub const UNHANDLED: i32 = cpb::PinyinOutcome::Unhandled as i32;
    pub const COMMITTED: i32 = cpb::PinyinOutcome::Committed as i32;
}

/// Kind of failure: Transport is a gRPC-layer failure (cannot connect, timeout), Business means the Gateway returned a `ClientError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallErrorKind {
    Transport,
    Business(i32),
}

/// `detail` contains only the method name and status or error code, not pinyin or the Gateway's error description (for logs).
#[derive(Clone, Debug)]
pub struct CallError {
    pub kind: CallErrorKind,
    pub detail: String,
}

impl CallError {
    pub fn is_unknown_session(&self) -> bool {
        self.kind == CallErrorKind::Business(cpb::ClientErrorCode::UnknownSession as i32)
    }
}

/// Events pushed by the PinyinEvents stream (separate from voice's SessionEvents).
#[derive(Clone, Debug, PartialEq)]
pub enum PinyinPush {
    /// The Gateway dropped the composition (backend disconnected, reconnected or unavailable).
    CompositionLost,
    /// Candidates updated after background merging: the current page and the new snapshot number.
    CandidatesUpdated(CandidatePageView),
}

/// Callback when an event arrives. Called on the gRPC runtime's thread, so it only hands the event over and does not touch the controller.
pub type PushSink = Arc<dyn Fn(PinyinPush) + Send + Sync>;

/// Subscription handle: dropping it cancels the subscription (aborts the task reading the stream).
pub trait Subscription: Send {}

pub trait Gateway: Send + Sync {
    fn open_session(&self) -> Result<String, CallError>;
    fn close_session(&self, session_id: &str) -> Result<(), CallError>;
    fn pinyin_key(&self, session_id: &str, virtual_key: u32) -> Result<PinyinReply, CallError>;
    /// When `snapshot` is 0 the Gateway does not validate the snapshot.
    fn pinyin_select(&self, session_id: &str, index_in_page: u32, snapshot: u64) -> Result<PinyinReply, CallError>;
    fn pinyin_reset(&self, session_id: &str) -> Result<(), CallError>;
    /// Subscribes to the pinyin event stream (PinyinEvents) for this session. Implementations that do not support push (the default) return None,
    /// in which case candidates are not refreshed by push, and composition drops are still reported by the result of the next keypress.
    fn subscribe_pinyin_events(&self, _session_id: &str, _sink: PushSink) -> Option<Box<dyn Subscription>> {
        None
    }
}

fn transport(method: &str, code: i32) -> CallError {
    CallError { kind: CallErrorKind::Transport, detail: format!("{method} failed with gRPC status {code}") }
}

fn business(method: &str, e: &cpb::ClientError) -> CallError {
    CallError { kind: CallErrorKind::Business(e.code), detail: format!("{method} refused with ClientError code {}", e.code) }
}

fn no_outcome(method: &str) -> CallError {
    CallError { kind: CallErrorKind::Transport, detail: format!("{method} returned no outcome") }
}

fn page_of(p: cpb::CandidatePage) -> CandidatePageView {
    pinshuo_frontend_core::client::candidate_page_view(&p)
}

fn push_of(event: cpb::PinyinEvent) -> Option<PinyinPush> {
    match event.event? {
        cpb::pinyin_event::Event::CompositionLost(_) => Some(PinyinPush::CompositionLost),
        cpb::pinyin_event::Event::CandidatesUpdated(u) => u.page.map(|p| PinyinPush::CandidatesUpdated(page_of(p))),
        cpb::pinyin_event::Event::SegmentResolved(_) => None, // Results of streaming segment input: the TSF proxy does not use it
        cpb::pinyin_event::Event::Error(_) => None, // Unknown session: the stream ends afterwards, with no state to push
    }
}

/// The task reading the stream; aborted when dropped.
struct EventTask(tokio::task::JoinHandle<()>);

impl Drop for EventTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Subscription for EventTask {}

fn reply_of(r: cpb::PinyinResult) -> PinyinReply {
    let (has_page, page) = match r.page {
        Some(p) => (true, page_of(p)),
        None => (false, CandidatePageView::default()),
    };
    PinyinReply { outcome: r.code, commit_text: r.commit_text, preedit: r.preedit, cursor: r.cursor, has_page, page, composition_lost: r.composition_lost }
}

/// Deadline for a select call (at least that of an ordinary call). Select is the only call that commits text: once the Gateway has chosen and the backend has committed,
/// if the proxy gives up because it waited too long, the committed text is lost. For a long remaining pinyin, a single select can take hundreds of milliseconds, so it is wider than ordinary calls.
/// It must be less than the limit the DLL waits for the proxy's reply (`REPLY_TIMEOUT_MS` in `dll/src/client.rs`, 2500 ms), otherwise the DLL gives up first.
pub const SELECT_TIMEOUT: Duration = Duration::from_millis(2000);

/// tonic implementation. Has its own single-worker tokio runtime; callers wait synchronously with `block_on`.
pub struct TonicGateway {
    rt: tokio::runtime::Runtime,
    client: ClientServiceClient<Channel>,
    timeout: Duration,
    select_timeout: Duration,
}

impl TonicGateway {
    /// `target` is `127.0.0.1:port`. The connection is lazy: it does not fail if the Gateway is not up yet; it connects at keypress time.
    /// `unix:` addresses are not supported in this version (the Windows frontend only connects over loopback TCP).
    pub fn connect(target: &str, timeout: Duration) -> Result<Self, String> {
        if target.starts_with("unix:") {
            return Err(format!("unix: gateway addresses are not supported by this proxy (got '{target}'); use 127.0.0.1:port"));
        }
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("pinshuo-grpc")
            .build()
            .map_err(|e| format!("cannot start the async runtime: {e}"))?;
        let endpoint = Endpoint::from_shared(format!("http://{target}"))
            .map_err(|e| format!("bad gateway endpoint: {e}"))?
            .connect_timeout(timeout);
        let channel = {
            let _guard = rt.enter();
            endpoint.connect_lazy()
        };
        Ok(TonicGateway { rt, client: ClientServiceClient::new(channel), timeout, select_timeout: SELECT_TIMEOUT.max(timeout) })
    }

    fn call<T>(&self, method: &str, timeout: Duration, fut: impl Future<Output = Result<tonic::Response<T>, tonic::Status>>) -> Result<T, CallError> {
        // timeout() must be created inside a runtime context (it creates a timer), so wrap it in an async block and block_on.
        match self.rt.block_on(async move { tokio::time::timeout(timeout, fut).await }) {
            Err(_elapsed) => Err(transport(method, tonic::Code::DeadlineExceeded as i32)),
            Ok(Err(status)) => Err(transport(method, status.code() as i32)),
            Ok(Ok(resp)) => Ok(resp.into_inner()),
        }
    }

    /// Probes capabilities at startup: failure is not fatal; the caller only logs one line.
    pub fn probe_capabilities(&self, timeout: Duration) -> Result<(), String> {
        let mut c = self.client.clone();
        let out = self.rt.block_on(async move { tokio::time::timeout(timeout, c.get_capabilities(cpb::GetCapabilitiesRequest {})).await });
        match out {
            Err(_) => Err(format!("GetCapabilities failed with gRPC status {}", tonic::Code::DeadlineExceeded as i32)),
            Ok(Err(s)) => Err(format!("GetCapabilities failed with gRPC status {}: {}", s.code() as i32, s.message())),
            Ok(Ok(_)) => Ok(()),
        }
    }
}

impl Gateway for TonicGateway {
    fn open_session(&self) -> Result<String, CallError> {
        let mut c = self.client.clone();
        let resp = self.call("OpenSession", self.timeout, c.open_session(cpb::OpenSessionRequest { frontend_id: "tsf".into() }))?;
        match resp.outcome {
            Some(cpb::open_session_response::Outcome::Result(r)) => Ok(r.session_id),
            Some(cpb::open_session_response::Outcome::Error(e)) => Err(business("OpenSession", &e)),
            None => Err(no_outcome("OpenSession")),
        }
    }

    fn close_session(&self, session_id: &str) -> Result<(), CallError> {
        let mut c = self.client.clone();
        let resp = self.call("CloseSession", self.timeout, c.close_session(cpb::CloseSessionRequest { session_id: session_id.into() }))?;
        match resp.outcome {
            Some(cpb::close_session_response::Outcome::Error(e)) => Err(business("CloseSession", &e)),
            _ => Ok(()),
        }
    }

    fn pinyin_key(&self, session_id: &str, virtual_key: u32) -> Result<PinyinReply, CallError> {
        let mut c = self.client.clone();
        let req = cpb::PinyinKeyRequest { session_id: session_id.into(), key: Some(cpb::KeyEvent { virtual_key, ..Default::default() }), ..Default::default() };
        let resp = self.call("PinyinKey", self.timeout, c.pinyin_key(req))?;
        match resp.outcome {
            Some(cpb::pinyin_key_response::Outcome::Result(r)) => Ok(reply_of(r)),
            Some(cpb::pinyin_key_response::Outcome::Error(e)) => Err(business("PinyinKey", &e)),
            None => Err(no_outcome("PinyinKey")),
        }
    }

    fn pinyin_select(&self, session_id: &str, index_in_page: u32, snapshot: u64) -> Result<PinyinReply, CallError> {
        let mut c = self.client.clone();
        let req = cpb::PinyinSelectRequest { session_id: session_id.into(), index_in_page, snapshot };
        let resp = self.call("PinyinSelect", self.select_timeout, c.pinyin_select(req))?;
        match resp.outcome {
            Some(cpb::pinyin_select_response::Outcome::Result(r)) => Ok(reply_of(r)),
            Some(cpb::pinyin_select_response::Outcome::Error(e)) => Err(business("PinyinSelect", &e)),
            None => Err(no_outcome("PinyinSelect")),
        }
    }

    fn subscribe_pinyin_events(&self, session_id: &str, sink: PushSink) -> Option<Box<dyn Subscription>> {
        let mut c = self.client.clone();
        let request = cpb::PinyinEventsRequest { session_id: session_id.into() };
        // The stream has no timeout: it stays open until the session ends or the subscription is dropped. If the Gateway does not recognize this RPC (older version) or the stream breaks, the task ends,
        // candidates are no longer pushed, and composition drops are still reported by the result of the next keypress.
        let task = self.rt.spawn(async move {
            let Ok(response) = c.pinyin_events(request).await else { return };
            let mut stream = response.into_inner();
            let mut last_seq = 0u64;
            while let Ok(Some(event)) = stream.message().await {
                if event.seq <= last_seq {
                    continue;
                }
                last_seq = event.seq;
                if let Some(push) = push_of(event) {
                    sink(push);
                }
            }
        });
        Some(Box::new(EventTask(task)))
    }

    fn pinyin_reset(&self, session_id: &str) -> Result<(), CallError> {
        let mut c = self.client.clone();
        let resp = self.call("PinyinReset", self.timeout, c.pinyin_reset(cpb::PinyinResetRequest { session_id: session_id.into(), ..Default::default() }))?;
        match resp.outcome {
            Some(cpb::pinyin_reset_response::Outcome::Error(e)) => Err(business("PinyinReset", &e)),
            _ => Ok(()),
        }
    }
}
