//! Gateway 客户端:拼音需要的 gRPC 调用(OpenSession、CloseSession、PinyinKey、PinyinSelect、PinyinReset)。
//! 对应 C++ 的 pinyin-client.* 与 gateway-connection.*。语音不移植。
//!
//! 接口是同步的:控制器全部在主循环的一个线程上顺序调用,每次调用都带截止时间,
//! 所以主循环最多卡一个超时长度(与 C++ 版同一个保证)。

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::client as cpb;
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use tonic::transport::{Channel, Endpoint};

/// 候选页:与前端核心共用同一个类型,候选卡片要页码、来源、通道这些字段。
pub use pinshuo_frontend_core::types::CandidatePageView;

/// `PinyinResult` 的副本。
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

/// 失败的种类:Transport 是 gRPC 层失败(连不上、超时),Business 是 Gateway 返回了 `ClientError`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallErrorKind {
    Transport,
    Business(i32),
}

/// `detail` 只含方法名与状态码或错误码,不含拼音和 Gateway 的错误说明(日志用)。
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

/// PinyinEvents 流推来的事件(与语音的 SessionEvents 分开)。
#[derive(Clone, Debug, PartialEq)]
pub enum PinyinPush {
    /// Gateway 丢弃了组合(后端断开、重连或不可用)。
    CompositionLost,
    /// 候选在后台整合后更新:当前页和新快照号。
    CandidatesUpdated(CandidatePageView),
}

/// 事件到达时的回调。在 gRPC 运行时的线程上调用,所以只做投递,不碰控制器。
pub type PushSink = Arc<dyn Fn(PinyinPush) + Send + Sync>;

/// 订阅的句柄:丢弃即取消订阅(中止读流的任务)。
pub trait Subscription: Send {}

pub trait Gateway: Send + Sync {
    fn open_session(&self) -> Result<String, CallError>;
    fn close_session(&self, session_id: &str) -> Result<(), CallError>;
    fn pinyin_key(&self, session_id: &str, virtual_key: u32) -> Result<PinyinReply, CallError>;
    /// `snapshot` 为 0 时 Gateway 不校验快照。
    fn pinyin_select(&self, session_id: &str, index_in_page: u32, snapshot: u64) -> Result<PinyinReply, CallError>;
    fn pinyin_reset(&self, session_id: &str) -> Result<(), CallError>;
    /// 订阅这个会话的拼音事件流(PinyinEvents)。不支持推送的实现(默认)返回 None,
    /// 此时候选不会被推送刷新,组合丢弃仍由下一次按键的结果告知。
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
        cpb::pinyin_event::Event::SegmentResolved(_) => None, // 流式分段输入的结果:TSF 代理不用它
        cpb::pinyin_event::Event::Error(_) => None, // 未知会话:流随后结束,没有可推的状态
    }
}

/// 读流的任务;丢弃时中止。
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

/// 选词调用的期限(至少是普通调用的期限)。选词是唯一会让文字上屏的调用:Gateway 已经选定、后端已经提交时,
/// 代理若因等不及而放弃,上屏文字就丢了。后端在剩余拼音很长时单次选词要几百毫秒,所以比普通调用宽。
/// 必须小于 DLL 等代理应答的上限(`dll/src/client.rs` 的 `REPLY_TIMEOUT_MS`,2500 毫秒),否则 DLL 先放弃。
pub const SELECT_TIMEOUT: Duration = Duration::from_millis(2000);

/// tonic 实现。自带一个单工作线程的 tokio 运行时,调用方用 `block_on` 同步等待。
pub struct TonicGateway {
    rt: tokio::runtime::Runtime,
    client: ClientServiceClient<Channel>,
    timeout: Duration,
    select_timeout: Duration,
}

impl TonicGateway {
    /// `target` 是 `127.0.0.1:端口`。连接是惰性的:Gateway 还没起来也不会失败,按键时再连。
    /// `unix:` 地址在这一版里不支持(Windows 前端只连回环 TCP)。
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
        // timeout() 要在运行时上下文里创建(它建一个定时器),所以包进 async 块再 block_on。
        match self.rt.block_on(async move { tokio::time::timeout(timeout, fut).await }) {
            Err(_elapsed) => Err(transport(method, tonic::Code::DeadlineExceeded as i32)),
            Ok(Err(status)) => Err(transport(method, status.code() as i32)),
            Ok(Ok(resp)) => Ok(resp.into_inner()),
        }
    }

    /// 启动时探一下能力:失败不致命,调用方只记一行日志。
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
        // 流没有超时:它一直开着,直到会话结束或订阅被丢弃。Gateway 不认识这个 RPC(老版本)或流断开时任务结束,
        // 候选不再被推送,组合丢弃仍由下一次按键的结果告知。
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
