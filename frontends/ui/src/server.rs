//! 界面协议(`pinshuo.ui.v1`)的服务端。不依赖 Qt:界面通过 `Sink` 接入,测试里可以换成假的。
//!
//! 规则见 `protocol/ui/ui.proto`:
//! - 第一条必须是 FrontendHello;主版本不同时回自己的 HelperHello 然后结束流。
//! - 每个 Scene 都得到一条 SceneResult。不大于已处理 seq 的 Scene 不再应用,
//!   但仍然回一条带该 seq 和当前显示状态的结果,前端的 200 毫秒规则不会落空。

use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use pinshuo_proto::ui::ui_service_server::UiService;
use pinshuo_proto::ui::{
    frontend_message, helper_message, Appearance, DisplayFailure, DisplayState, FrontendMessage, HelperFeatures,
    HelperHello, HelperMessage, OpenSettings, Placement, Scene, SceneResult, ServiceOverview, Toolbar,
};
use pinshuo_proto::UI_PROTOCOL_VERSION;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::{Request, Response, Status, Streaming};

/// 应用 Scene 后调用一次,告知显示结果。
pub type Reply = Box<dyn FnOnce(DisplayState, DisplayFailure) + Send>;
static NEXT_FRONTEND_SESSION: AtomicU64 = AtomicU64::new(1);

/// 界面一侧。实现者负责把调用转到界面线程。
pub trait Sink: Send + Sync + 'static {
    /// 应用一个 Scene,应用完(或失败)后调用 `reply`。不得丢掉 `reply`。
    fn apply_scene(&self, scene: Scene, reply: Reply);
    fn apply_appearance(&self, appearance: Appearance);
    fn apply_placement(&self, placement: Placement);
    /// 悬浮工具栏的状态。流结束时用默认值(不活动)调用一次,工具栏随前端一起收起。不回话。
    fn apply_toolbar(&self, _toolbar: Toolbar) {}
    /// 请求打开设置面板。
    fn open_settings(&self, _request: OpenSettings) {}
    /// 托盘的服务状态(前端经 Gateway 的 WatchStatus 取得)。不回话。
    fn apply_overview(&self, _session: u64, _overview: ServiceOverview) {}
    /// 前端的会话开始(Hello 通过之后):托盘此刻还没有状态可显示。
    fn frontend_connected(&self, _session: u64) {}
    /// 前端的会话结束:移除该会话的托盘状态。
    fn frontend_gone(&self, _session: u64) {}
}

/// 辅助进程发给前端的事件(鼠标点选等)的出口。界面线程经它发送,不等待也不阻塞;
/// 只有会话流存活时才有效,流结束后发送返回 false。
#[derive(Default)]
pub struct Outbox {
    tx: Mutex<Option<mpsc::Sender<Result<HelperMessage, Status>>>>,
}

impl Outbox {
    /// 发送一条;会话不在或通道满时丢弃并返回 false(界面的点击不值得阻塞渲染)。
    pub fn send(&self, message: HelperMessage) -> bool {
        match self.tx.lock().unwrap().as_ref() {
            Some(tx) => tx.try_send(Ok(message)).is_ok(),
            None => false,
        }
    }

    fn attach(&self, tx: mpsc::Sender<Result<HelperMessage, Status>>) {
        *self.tx.lock().unwrap() = Some(tx);
    }

    fn detach(&self) {
        *self.tx.lock().unwrap() = None;
    }
}

pub struct UiServer<S: Sink> {
    sink: Arc<S>,
    features: HelperFeatures,
    version: String,
    outbox: Arc<Outbox>,
}

impl<S: Sink> UiServer<S> {
    pub fn new(sink: Arc<S>, features: HelperFeatures, version: impl Into<String>) -> Self {
        Self { sink, features, version: version.into(), outbox: Arc::new(Outbox::default()) }
    }

    /// 发送出口,由界面一侧保存(界面的鼠标事件经它回到前端)。
    pub fn outbox(&self) -> Arc<Outbox> {
        self.outbox.clone()
    }

    fn hello(&self) -> HelperMessage {
        HelperMessage {
            message: Some(helper_message::Message::Hello(HelperHello {
                protocol_version: UI_PROTOCOL_VERSION,
                helper_version: self.version.clone(),
                features: Some(self.features.clone()),
            })),
        }
    }
}

fn result_message(seq: u64, state: DisplayState, failure: DisplayFailure) -> HelperMessage {
    HelperMessage {
        message: Some(helper_message::Message::SceneResult(SceneResult { seq, state: state as i32, failure: failure as i32 })),
    }
}

#[tonic::async_trait]
impl<S: Sink> UiService for UiServer<S> {
    type SessionStream = ReceiverStream<Result<HelperMessage, Status>>;

    async fn session(&self, request: Request<Streaming<FrontendMessage>>) -> Result<Response<Self::SessionStream>, Status> {
        let mut inbound = request.into_inner();
        let (tx, rx) = mpsc::channel::<Result<HelperMessage, Status>>(64);

        // 立刻返回响应流,Hello 的校验放进后台任务:客户端常常是先拿到响应再发第一条消息,
        // 在这里等 Hello 会让双方互相等待。
        let sink = self.sink.clone();
        let outbox = self.outbox.clone();
        let hello_message = self.hello();
        tokio::spawn(async move {
            // 第一条必须是 Hello,否则以 failed_precondition 结束流。
            let hello = match inbound.next().await {
                Some(Ok(FrontendMessage { message: Some(frontend_message::Message::Hello(hello)) })) => hello,
                Some(Err(_)) => return,
                _ => {
                    let _ = tx.send(Err(Status::failed_precondition("第一条消息必须是 FrontendHello"))).await;
                    return;
                }
            };
            if tx.send(Ok(hello_message)).await.is_err() {
                return;
            }
            if hello.protocol_version != UI_PROTOCOL_VERSION {
                // 版本不同:回了自己的版本就结束流(tx 随任务结束被丢弃),由前端退回系统自带候选窗。
                return;
            }
            outbox.attach(tx.clone());
            let session = NEXT_FRONTEND_SESSION.fetch_add(1, Ordering::Relaxed);
            sink.frontend_connected(session);
            let mut last_seq: u64 = 0;
            // 当前显示状态,供过期的 Scene 回话用。
            let state = Arc::new(AtomicI32::new(DisplayState::Hidden as i32));
            while let Some(Ok(msg)) = inbound.next().await {
                match msg.message {
                    Some(frontend_message::Message::Scene(scene)) => {
                        let seq = scene.seq;
                        if seq <= last_seq {
                            let current = DisplayState::try_from(state.load(Ordering::SeqCst)).unwrap_or(DisplayState::Hidden);
                            let _ = tx.send(Ok(result_message(seq, current, DisplayFailure::Unspecified))).await;
                            continue;
                        }
                        last_seq = seq;
                        let tx = tx.clone();
                        let state = state.clone();
                        sink.apply_scene(
                            scene,
                            Box::new(move |shown, failure| {
                                state.store(shown as i32, Ordering::SeqCst);
                                // 通道满或前端已走:丢掉结果即可,不阻塞界面线程。
                                let _ = tx.try_send(Ok(result_message(seq, shown, failure)));
                            }),
                        );
                    }
                    Some(frontend_message::Message::Appearance(a)) => sink.apply_appearance(a),
                    Some(frontend_message::Message::Placement(p)) => sink.apply_placement(p),
                    Some(frontend_message::Message::Toolbar(t)) => sink.apply_toolbar(t),
                    Some(frontend_message::Message::OpenSettings(o)) => sink.open_settings(o),
                    Some(frontend_message::Message::Overview(o)) => sink.apply_overview(session, o),
                    // 重复的 Hello 或空消息:忽略。
                    Some(frontend_message::Message::Hello(_)) | None => {}
                }
            }
            outbox.detach();
            // 前端关流或断开:收起界面,避免留下孤立的卡片。
            let hide = Scene { exit: pinshuo_proto::ui::ExitStyle::Immediate as i32, ..Scene::default() };
            sink.apply_scene(hide, Box::new(|_, _| {}));
            sink.apply_toolbar(Toolbar::default());
            sink.frontend_gone(session);
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use pinshuo_proto::ui::ui_service_client::UiServiceClient;
    use pinshuo_proto::ui::ui_service_server::UiServiceServer;
    use pinshuo_proto::ui::{CandidateCard, FrontendHello, Platform};
    use tokio::net::TcpListener;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::transport::Server;

    /// 假界面:记录收到的 Scene 序号;有面板就回 SHOWN,没有回 HIDDEN。
    #[derive(Default)]
    struct FakeSink {
        applied: Mutex<Vec<u64>>,
        appearances: Mutex<u32>,
    }

    impl Sink for FakeSink {
        fn apply_scene(&self, scene: Scene, reply: Reply) {
            self.applied.lock().unwrap().push(scene.seq);
            let shown = scene.card.is_some() || scene.voice.is_some() || scene.notice.is_some();
            reply(if shown { DisplayState::Shown } else { DisplayState::Hidden }, DisplayFailure::Unspecified);
        }
        fn apply_appearance(&self, _: Appearance) {
            *self.appearances.lock().unwrap() += 1;
        }
        fn apply_placement(&self, _: Placement) {}
    }

    async fn start(sink: Arc<FakeSink>) -> UiServiceClient<tonic::transport::Channel> {
        start_with_outbox(sink).await.0
    }

    /// 同 `start`,另外返回界面一侧的发送出口(模拟界面的鼠标点选)。
    async fn start_with_outbox(sink: Arc<FakeSink>) -> (UiServiceClient<tonic::transport::Channel>, Arc<Outbox>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = UiServer::new(sink, HelperFeatures { animation: true, ..Default::default() }, "test");
        let outbox = server.outbox();
        tokio::spawn(async move {
            Server::builder().add_service(UiServiceServer::new(server)).serve_with_incoming(TcpListenerStream::new(listener)).await.unwrap();
        });
        (UiServiceClient::connect(format!("http://{addr}")).await.unwrap(), outbox)
    }

    fn hello(version: u32) -> FrontendMessage {
        FrontendMessage {
            message: Some(frontend_message::Message::Hello(FrontendHello {
                protocol_version: version,
                frontend_id: "test".into(),
                platform: Platform::LinuxWayland as i32,
            })),
        }
    }

    fn scene(seq: u64, with_card: bool) -> FrontendMessage {
        let card = with_card.then(|| CandidateCard { preedit: "ni".into(), ..Default::default() });
        FrontendMessage { message: Some(frontend_message::Message::Scene(Scene { seq, card, ..Default::default() })) }
    }

    async fn next_result(inbound: &mut Streaming<HelperMessage>) -> SceneResult {
        match inbound.next().await.unwrap().unwrap().message {
            Some(helper_message::Message::SceneResult(r)) => r,
            other => panic!("应是 SceneResult,实际 {other:?}"),
        }
    }

    #[tokio::test]
    async fn hello_scene_and_hide_get_results() {
        let sink = Arc::new(FakeSink::default());
        let mut client = start(sink.clone()).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();

        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        let Some(helper_message::Message::Hello(h)) = inbound.next().await.unwrap().unwrap().message else { panic!("应是 HelperHello") };
        assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION);
        assert!(h.features.unwrap().animation);

        tx.send(scene(1, true)).await.unwrap();
        let r = next_result(&mut inbound).await;
        assert_eq!((r.seq, r.state), (1, DisplayState::Shown as i32));

        tx.send(scene(2, false)).await.unwrap();
        let r = next_result(&mut inbound).await;
        assert_eq!((r.seq, r.state), (2, DisplayState::Hidden as i32));
        assert_eq!(*sink.applied.lock().unwrap(), vec![1, 2]);
    }

    #[tokio::test]
    async fn stale_scene_is_not_applied_but_still_answered_with_current_state() {
        let sink = Arc::new(FakeSink::default());
        let mut client = start(sink.clone()).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        inbound.next().await.unwrap().unwrap();

        tx.send(scene(5, true)).await.unwrap();
        assert_eq!(next_result(&mut inbound).await.state, DisplayState::Shown as i32);
        // 更小的 seq 和重复的 seq 都是过期的:不应用,但回当前状态(SHOWN)。
        for stale in [3, 5] {
            tx.send(scene(stale, false)).await.unwrap();
            let r = next_result(&mut inbound).await;
            assert_eq!((r.seq, r.state), (stale, DisplayState::Shown as i32));
        }
        assert_eq!(*sink.applied.lock().unwrap(), vec![5]);
    }

    #[tokio::test]
    async fn version_mismatch_answers_with_own_version_then_ends_the_stream() {
        let mut client = start(Arc::new(FakeSink::default())).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION + 1)).await.unwrap();
        let Some(helper_message::Message::Hello(h)) = inbound.next().await.unwrap().unwrap().message else { panic!("应是 HelperHello") };
        assert_eq!(h.protocol_version, UI_PROTOCOL_VERSION);
        assert!(inbound.next().await.is_none(), "版本不同,流应当结束");
    }

    #[tokio::test]
    async fn first_message_must_be_hello() {
        let mut client = start(Arc::new(FakeSink::default())).await;
        let (tx, rx) = mpsc::channel(8);
        tx.send(scene(1, true)).await.unwrap();
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        let err = inbound.next().await.unwrap().err().expect("没有 Hello 应当被拒绝");
        assert_eq!(err.code(), tonic::Code::FailedPrecondition);
    }

    #[tokio::test]
    async fn closing_the_stream_hides_the_ui() {
        let sink = Arc::new(FakeSink::default());
        let mut client = start(sink.clone()).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        inbound.next().await.unwrap().unwrap();
        tx.send(scene(1, true)).await.unwrap();
        next_result(&mut inbound).await;
        drop(tx);
        // 流关闭后界面收到一个无面板的 Scene(序号 0,由辅助进程自己发出)。
        for _ in 0..50 {
            if sink.applied.lock().unwrap().len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(*sink.applied.lock().unwrap(), vec![1, 0]);
    }

    #[tokio::test]
    async fn appearance_is_forwarded() {
        let sink = Arc::new(FakeSink::default());
        let mut client = start(sink.clone()).await;
        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        inbound.next().await.unwrap().unwrap();
        tx.send(FrontendMessage { message: Some(frontend_message::Message::Appearance(Appearance { reduce_motion: Some(true), ..Default::default() })) })
            .await
            .unwrap();
        for _ in 0..50 {
            if *sink.appearances.lock().unwrap() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(*sink.appearances.lock().unwrap(), 1);
    }

    /// 界面的选择卡被点了一项:只有会话流存活时才送到前端;流结束后发送失败。
    #[tokio::test]
    async fn a_choice_pick_reaches_the_open_session_only() {
        let sink = Arc::new(FakeSink::default());
        let (mut client, outbox) = start_with_outbox(sink).await;
        let pick = |seq: u64, index: u32| HelperMessage {
            message: Some(helper_message::Message::ChoicePicked(pinshuo_proto::ui::ChoicePicked { scene_seq: seq, index })),
        };
        assert!(!outbox.send(pick(1, 0)), "没有会话时不能发");

        let (tx, rx) = mpsc::channel(8);
        let mut inbound = client.session(ReceiverStream::new(rx)).await.unwrap().into_inner();
        tx.send(hello(UI_PROTOCOL_VERSION)).await.unwrap();
        inbound.next().await.unwrap().unwrap();

        assert!(outbox.send(pick(7, 2)));
        match inbound.next().await.unwrap().unwrap().message {
            Some(helper_message::Message::ChoicePicked(p)) => assert_eq!((p.scene_seq, p.index), (7, 2)),
            other => panic!("应是 ChoicePicked,实际 {other:?}"),
        }

        // 前端关流后,会话结束、出口摘掉;之后的点击发不出去。
        drop(tx);
        drop(inbound);
        for _ in 0..100 {
            if !outbox.send(pick(8, 0)) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("会话结束后出口仍然可用");
    }
}
