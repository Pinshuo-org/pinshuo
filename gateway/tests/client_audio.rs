//! Gateway 统一采集音频并推给后端(决策 0045)的测试:`cargo test -p pinshuo-gateway --test client_audio`。
//!
//! 后端是真的 gRPC 服务(`AudioStub`),声明了 `audio-input`:记录它收到的 `SpeechAudio` 消息和语音调用的顺序,
//! 可以在收到一定量音频之后要求重发(`replay`)。采集命令用 `sh -c` 造出确定的字节再 `exec sleep`,保持管道开着直到松开。
//! 前端是真的 Gateway 前端服务,客户端经回环 TCP 连接。所有等待都有上限。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, open_session_response, session_event, speech_press_response, speech_release_response,
    OpenSessionRequest, SessionEventsRequest, SpeechPhase, SpeechPressRequest, SpeechReleaseRequest,
};
use pinshuo_proto::engine::engine_service_server::{EngineService, EngineServiceServer};
use pinshuo_proto::engine::{
    self as eng, speech_audio_in, speech_audio_out, speech_poll_result, ErrorCode, HealthReason,
    HealthState,
};
use pinshuo_proto::feature;
use pinshuo_proto::Capability as EngineCapability;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Request, Response, Status, Streaming};

const WAIT: Duration = Duration::from_secs(10);
const FINAL_TEXT: &str = "你好世界";

type Client = ClientServiceClient<Channel>;

async fn bounded<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("{WAIT:?} 内未完成:{what}"))
}

async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "{WAIT:?} 内未满足:{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// 后端桩
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Stub {
    /// 为真:声明 audio-input。
    declare_audio: AtomicBool,
    /// 为真:收到总量达到 3200 字节的音频之后,发一次 `replay{from_offset: 0}`。
    replay_once: AtomicBool,
    replayed: AtomicBool,
    /// 按顺序记录的事件:`press`、`open:<会话>@<起始偏移>`、`chunk@<偏移>+<长度>`、`end@<总数>`、`release`、`poll`、`ack`、`cancel`。
    log: Mutex<Vec<String>>,
    /// 收到的 chunk 内容是否全是 `a`(0x61)。
    content_ok: AtomicBool,
    held: Mutex<Option<String>>,
    released: AtomicBool,
}

impl Stub {
    fn new(declare_audio: bool) -> Arc<Self> {
        let stub = Self::default();
        stub.declare_audio.store(declare_audio, Ordering::SeqCst);
        stub.content_ok.store(true, Ordering::SeqCst);
        Arc::new(stub)
    }

    fn push(&self, line: String) {
        self.log.lock().unwrap().push(line);
    }

    fn lines(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn position(&self, prefix: &str) -> Option<usize> {
        self.lines().iter().position(|l| l.starts_with(prefix))
    }

    /// 收到的 chunk 字节总数(含重发)。
    fn chunk_bytes(&self) -> usize {
        self.lines()
            .iter()
            .filter_map(|l| l.strip_prefix("chunk@"))
            .filter_map(|l| l.split('+').nth(1)?.parse::<usize>().ok())
            .sum()
    }
}

struct AudioStub(Arc<Stub>);

#[tonic::async_trait]
impl EngineService for AudioStub {
    async fn get_capabilities(
        &self,
        _: Request<eng::GetCapabilitiesRequest>,
    ) -> Result<Response<eng::GetCapabilitiesResponse>, Status> {
        let mut declaration =
            eng::GetCapabilitiesResponse::new("audio-stub").with_capability(EngineCapability::Speech);
        if self.0.declare_audio.load(Ordering::SeqCst) {
            declaration = declaration.with_feature(feature::AUDIO_INPUT);
        }
        Ok(Response::new(declaration))
    }

    async fn get_health(
        &self,
        _: Request<eng::GetHealthRequest>,
    ) -> Result<Response<eng::GetHealthResponse>, Status> {
        Ok(Response::new(eng::GetHealthResponse {
            state: HealthState::Ready as i32,
            reason: HealthReason::None as i32,
            detail: String::new(),
            resources: None,
        }))
    }

    async fn pinyin_key(&self, _: Request<eng::PinyinKeyRequest>) -> Result<Response<eng::PinyinKeyResponse>, Status> {
        Err(Status::unimplemented("桩只做语音"))
    }
    async fn pinyin_select(&self, _: Request<eng::PinyinSelectRequest>) -> Result<Response<eng::PinyinSelectResponse>, Status> {
        Err(Status::unimplemented("桩只做语音"))
    }
    async fn pinyin_reset(&self, _: Request<eng::PinyinResetRequest>) -> Result<Response<eng::PinyinResetResponse>, Status> {
        Err(Status::unimplemented("桩只做语音"))
    }
    async fn pinyin_candidates(&self, _: Request<eng::PinyinCandidatesRequest>) -> Result<Response<eng::PinyinCandidatesResponse>, Status> {
        Err(Status::unimplemented("桩只做语音"))
    }
    async fn set_vocabulary(&self, _: Request<eng::SetVocabularyRequest>) -> Result<Response<eng::SetVocabularyResponse>, Status> {
        Err(Status::unimplemented("桩没有词表"))
    }
    async fn speech_level(&self, _: Request<eng::SpeechLevelRequest>) -> Result<Response<eng::SpeechLevelResponse>, Status> {
        Err(Status::unimplemented("桩没有电平"))
    }

    async fn speech_press(
        &self,
        request: Request<eng::SpeechPressRequest>,
    ) -> Result<Response<eng::SpeechPressResponse>, Status> {
        self.0.push("press".to_string());
        *self.0.held.lock().unwrap() = Some(request.into_inner().session_id);
        self.0.released.store(false, Ordering::SeqCst);
        Ok(Response::new(eng::SpeechPressResponse {
            outcome: Some(eng::speech_press_response::Outcome::Result(())),
        }))
    }

    async fn speech_release(
        &self,
        _: Request<eng::SpeechReleaseRequest>,
    ) -> Result<Response<eng::SpeechReleaseResponse>, Status> {
        self.0.push("release".to_string());
        self.0.released.store(true, Ordering::SeqCst);
        Ok(Response::new(eng::SpeechReleaseResponse {
            outcome: Some(eng::speech_release_response::Outcome::Result(())),
        }))
    }

    async fn speech_poll(
        &self,
        _: Request<eng::SpeechPollRequest>,
    ) -> Result<Response<eng::SpeechPollResponse>, Status> {
        let state = if self.0.released.load(Ordering::SeqCst) {
            speech_poll_result::State::FinalResult(eng::SpeechFinal {
                text: FINAL_TEXT.to_string(),
            })
        } else {
            speech_poll_result::State::Pending(eng::SpeechPending {})
        };
        Ok(Response::new(eng::SpeechPollResponse {
            outcome: Some(eng::speech_poll_response::Outcome::Result(eng::SpeechPollResult {
                state: Some(state),
            })),
        }))
    }

    async fn speech_ack(
        &self,
        _: Request<eng::SpeechAckRequest>,
    ) -> Result<Response<eng::SpeechAckResponse>, Status> {
        self.0.push("ack".to_string());
        *self.0.held.lock().unwrap() = None;
        Ok(Response::new(eng::SpeechAckResponse {
            outcome: Some(eng::speech_ack_response::Outcome::Result(())),
        }))
    }

    async fn speech_cancel(
        &self,
        _: Request<eng::SpeechCancelRequest>,
    ) -> Result<Response<eng::SpeechCancelResponse>, Status> {
        self.0.push("cancel".to_string());
        let outcome = if self.0.held.lock().unwrap().take().is_some() {
            eng::speech_cancel_response::Outcome::Result(())
        } else {
            eng::speech_cancel_response::Outcome::Error(eng::EngineError {
                code: ErrorCode::UnknownSession as i32,
                message: "语音会话不存在".to_string(),
            })
        };
        Ok(Response::new(eng::SpeechCancelResponse { outcome: Some(outcome) }))
    }

    type SpeechAudioStream = ReceiverStream<Result<eng::SpeechAudioOut, Status>>;

    async fn speech_audio(
        &self,
        request: Request<Streaming<eng::SpeechAudioIn>>,
    ) -> Result<Response<Self::SpeechAudioStream>, Status> {
        if !self.0.declare_audio.load(Ordering::SeqCst) {
            return Err(Status::unimplemented("桩没有声明 audio-input"));
        }
        let stub = self.0.clone();
        let mut inbound = request.into_inner();
        let (out_tx, out_rx) = mpsc::channel(8);
        tokio::spawn(async move {
            let mut received = 0usize;
            while let Ok(Some(message)) = inbound.message().await {
                match message.msg {
                    Some(speech_audio_in::Msg::Open(open)) => {
                        assert_eq!(open.format, eng::AudioFormat::PcmS16le16kMono as i32);
                        stub.push(format!("open:{}@{}", open.session_id, open.start_offset));
                    }
                    Some(speech_audio_in::Msg::Chunk(chunk)) => {
                        if chunk.pcm.iter().any(|b| *b != b'a') {
                            stub.content_ok.store(false, Ordering::SeqCst);
                        }
                        received += chunk.pcm.len();
                        stub.push(format!("chunk@{}+{}", chunk.offset, chunk.pcm.len()));
                        if stub.replay_once.load(Ordering::SeqCst)
                            && received >= 3200
                            && !stub.replayed.swap(true, Ordering::SeqCst)
                        {
                            stub.push("replay-asked".to_string());
                            let replay = eng::SpeechAudioOut {
                                msg: Some(speech_audio_out::Msg::Replay(eng::SpeechAudioReplay {
                                    from_offset: 0,
                                })),
                            };
                            let _ = out_tx.send(Ok(replay)).await;
                        }
                    }
                    Some(speech_audio_in::Msg::End(end)) => stub.push(format!("end@{}", end.total)),
                    None => {}
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(out_rx)))
    }
}

// ---------------------------------------------------------------------------
// 启动
// ---------------------------------------------------------------------------

struct Rig {
    server: FrontendServer,
    client: Client,
    stub: Arc<Stub>,
    stop: Option<oneshot::Sender<()>>,
}

/// `command` 是 TOML 里的 `speech_audio_command` 数组的内容(例如 `"sh", "-c", '...'`)。
async fn rig(stub: Arc<Stub>, command: &str) -> Rig {
    rig_many(&[("audio", stub)], command).await
}

/// 多个后端桩(id 和状态)。两个以上时配成多引擎语音。返回的 `Rig::stub` 是第一个。
async fn rig_many(stubs: &[(&str, Arc<Stub>)], command: &str) -> Rig {
    // 关闭信号:`Rig::finish` 发出后,所有桩服务一起停。
    let stopped = Arc::new(tokio::sync::Notify::new());
    let (stop, stop_rx) = oneshot::channel::<()>();
    let stop_all = stopped.clone();
    tokio::spawn(async move {
        let _ = stop_rx.await;
        stop_all.notify_waiters();
    });
    let mut backends = String::new();
    let mut ids = Vec::new();
    for (id, stub) in stubs {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("桩端口");
        let stub_addr = listener.local_addr().unwrap();
        let service = EngineServiceServer::new(AudioStub(stub.clone()));
        let stopped = stopped.clone();
        tokio::spawn(async move {
            Server::builder()
                .add_service(service)
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                    stopped.notified().await;
                })
                .await
                .expect("桩服务应能运行");
        });
        backends.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"tcp:{stub_addr}\"\nrequest_timeout_ms = 2000\n\
             connect_timeout_ms = 2000\nhealth_interval_ms = 100\nretry_initial_ms = 50\nretry_max_ms = 200\n"
        ));
        ids.push(format!("\"{id}\""));
    }
    let engines = if stubs.len() >= 2 {
        format!("speech_engines = [{}]\nspeech_straggler_wait_ms = 2000\n", ids.join(", "))
    } else {
        String::new()
    };
    let stub = stubs[0].1.clone();
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n\
         speech_final_timeout_ms = 5000\nspeech_audio_command = [{command}]\n{engines}{backends}"
    );
    let gateway = bounded("Gateway 启动", Gateway::start(GatewayConfig::from_toml_str(&text).expect("配置有效")))
        .await
        .expect("Gateway 应能启动");
    let listener = bounded(
        "绑定前端",
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))),
    )
    .await
    .expect("前端应能绑定");
    let addr = listener.local_addr().unwrap();
    let server = listener.serve(Arc::new(gateway));
    let channel = bounded(
        "连接前端",
        Endpoint::from_shared(format!("http://{addr}")).unwrap().connect(),
    )
    .await
    .expect("前端应可连接");
    let mut client = ClientServiceClient::new(channel);
    // 等语音能力可用。
    let deadline = Instant::now() + WAIT;
    loop {
        let reply = client
            .get_capabilities(pb::GetCapabilitiesRequest {})
            .await
            .expect("GetCapabilities")
            .into_inner();
        if reply
            .capabilities
            .iter()
            .any(|c| c.capability == pb::Capability::Speech as i32 && c.usable)
        {
            break;
        }
        assert!(Instant::now() < deadline, "语音能力 {WAIT:?} 内没有可用");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Rig {
        server,
        client,
        stub,
        stop: Some(stop),
    }
}

impl Rig {
    async fn finish(mut self) {
        bounded("关闭前端", self.server.shutdown()).await.expect("前端应能关闭");
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

async fn open(client: &mut Client) -> String {
    let reply = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: "audio-test".to_string(),
        }),
    )
    .await
    .expect("OpenSession")
    .into_inner();
    match reply.outcome.expect("outcome") {
        open_session_response::Outcome::Result(r) => r.session_id,
        open_session_response::Outcome::Error(e) => panic!("打开会话失败:{e:?}"),
    }
}

async fn subscribe(client: &mut Client, session_id: &str) -> Streaming<pb::SessionEvent> {
    bounded(
        "SessionEvents",
        client.session_events(SessionEventsRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("SessionEvents")
    .into_inner()
}

async fn press(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
    let reply = bounded(
        "SpeechPress",
        client.speech_press(SpeechPressRequest {
            session_id: session_id.to_string(),
            speech_engines: Vec::new(),
        }),
    )
    .await
    .expect("SpeechPress 传输")
    .into_inner();
    match reply.outcome.expect("outcome") {
        speech_press_response::Outcome::Result(()) => Ok(()),
        speech_press_response::Outcome::Error(e) => Err(e),
    }
}

async fn release(client: &mut Client, session_id: &str) {
    let reply = bounded(
        "SpeechRelease",
        client.speech_release(SpeechReleaseRequest {
            session_id: session_id.to_string(),
        }),
    )
    .await
    .expect("SpeechRelease 传输")
    .into_inner();
    match reply.outcome.expect("outcome") {
        speech_release_response::Outcome::Result(()) => {}
        speech_release_response::Outcome::Error(e) => panic!("松开失败:{e:?}"),
    }
}

/// 读事件直到出现满足条件的,返回一路上看到的全部语音事件(不含能力状态)。
async fn events_until(
    events: &mut Streaming<pb::SessionEvent>,
    what: &str,
    done: impl Fn(&session_event::Event) -> bool,
) -> Vec<session_event::Event> {
    let deadline = Instant::now() + WAIT;
    let mut seen = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "{WAIT:?} 内没有{what},已收到 {} 条", seen.len());
        let message = bounded("读取事件", events.message())
            .await
            .expect("事件流不应出错")
            .expect("事件流不应提前结束");
        let event = message.event.expect("事件有内容");
        if matches!(event, session_event::Event::Status(_)) {
            continue;
        }
        let stop = done(&event);
        seen.push(event);
        if stop {
            return seen;
        }
    }
}

fn is_ended(event: &session_event::Event) -> bool {
    matches!(event, session_event::Event::SpeechPhase(p) if *p == SpeechPhase::Ended as i32)
}

/// 输出 6400 字节的 `a`(200 毫秒音频),之后 `exec sleep` 保持管道开着,直到松开时被杀。
const SIX_THOUSAND_A: &str = r#""sh", "-c", 'head -c 6400 /dev/zero | tr "\0" "a"; exec sleep 30'"#;

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

/// 音频按偏移顺序推给后端;松开时 `end` 先于 `SpeechRelease` 到达;识别结果照常经事件流送出,引擎收尾。
#[tokio::test]
async fn audio_is_pushed_in_order_and_ended_before_the_release_call() {
    let mut rig = rig(Stub::new(true), SIX_THOUSAND_A).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("按下应成功");
    let stub = rig.stub.clone();
    wait_until("后端收到按下以来的全部 6400 字节", || stub.chunk_bytes() >= 6400).await;
    assert!(rig.stub.position("end@").is_none(), "松开之前不应有 end");

    release(&mut rig.client, &session).await;
    let segment = events_until(&mut events, "语音段结束", is_ended).await;
    assert!(
        segment
            .iter()
            .any(|e| matches!(e, session_event::Event::FinalResult(f) if f.text == FINAL_TEXT)),
        "识别结果照常送达"
    );

    let lines = rig.stub.lines();
    assert_eq!(
        lines.iter().filter(|l| l.starts_with("open:")).count(),
        1,
        "每段语音只开一条流:{lines:?}"
    );
    assert_eq!(lines[1], format!("open:{session}@0"), "先按下,再开流,从偏移 0 起:{lines:?}");
    assert_eq!(lines[0], "press");
    assert_eq!(
        &lines[2..4],
        ["chunk@0+3200", "chunk@3200+3200"],
        "音频按 100 毫秒一块、偏移连续:{lines:?}"
    );
    let end = rig.stub.position("end@6400").unwrap_or_else(|| panic!("缺少 end@6400:{lines:?}"));
    let release_call = rig.stub.position("release").expect("应调用 SpeechRelease");
    assert!(end < release_call, "end 必须先于 SpeechRelease:{lines:?}");
    assert!(rig.stub.content_ok.load(Ordering::SeqCst), "音频内容无损");
    rig.finish().await;
}

/// 后端要求重发:Gateway 从缓存里从 0 起重新发送,偏移不变,内容相同,总量不变。
#[tokio::test]
async fn replay_resends_the_buffered_audio_from_the_requested_offset() {
    let stub = Stub::new(true);
    stub.replay_once.store(true, Ordering::SeqCst);
    let mut rig = rig(stub, SIX_THOUSAND_A).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("按下应成功");
    let stub = rig.stub.clone();
    // 6400 字节发完之后,重发又来一遍:chunk 字节总数至少 12800。
    wait_until("重发之后后端又收到一遍", || stub.chunk_bytes() >= 12_800).await;

    release(&mut rig.client, &session).await;
    events_until(&mut events, "语音段结束", is_ended).await;

    let lines = rig.stub.lines();
    let asked = rig.stub.position("replay-asked").expect("后端应已要求重发");
    // 要求重发时,已经在途的一块可能先到;之后一定从偏移 0 起整段重来。
    let after: Vec<&str> = lines[asked + 1..]
        .iter()
        .filter(|l| l.starts_with("chunk@"))
        .map(|l| l.as_str())
        .collect();
    let restart = after
        .iter()
        .position(|l| *l == "chunk@0+3200")
        .unwrap_or_else(|| panic!("重发应从偏移 0 起:{lines:?}"));
    assert_eq!(
        &after[restart..],
        ["chunk@0+3200", "chunk@3200+3200"],
        "重发的整段偏移连续:{lines:?}"
    );
    assert!(
        lines.contains(&"end@6400".to_string()),
        "重发不改变总量,仍然以 end@6400 收尾:{lines:?}"
    );
    assert!(rig.stub.content_ok.load(Ordering::SeqCst), "重发的内容与原来一致");
    rig.finish().await;
}

/// 采集命令起不来:声明了 audio-input 的引擎这一段不可用,不会去按下它(它不能去读别的麦克风)。
#[tokio::test]
async fn a_missing_capture_command_makes_the_audio_engine_unavailable_without_pressing_it() {
    let mut rig = rig(Stub::new(true), r#""/nonexistent/pinshuo-capture""#).await;
    let session = open(&mut rig.client).await;
    let _events = subscribe(&mut rig.client, &session).await;

    let error = press(&mut rig.client, &session).await.expect_err("采集不可用时按下应失败");
    assert_eq!(error.code, pb::ClientErrorCode::CapabilityUnavailable as i32, "{error:?}");
    assert!(rig.stub.lines().is_empty(), "后端没有被按下:{:?}", rig.stub.lines());
    rig.finish().await;
}

/// 没有声明 audio-input 的引擎不受影响:不起采集(命令坏了也照常语音),不开音频流。
#[tokio::test]
async fn an_engine_without_audio_input_is_untouched_by_the_capture() {
    let mut rig = rig(Stub::new(false), r#""/nonexistent/pinshuo-capture""#).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("没声明 audio-input 的引擎照常按下");
    release(&mut rig.client, &session).await;
    let segment = events_until(&mut events, "语音段结束", is_ended).await;
    assert!(segment
        .iter()
        .any(|e| matches!(e, session_event::Event::FinalResult(f) if f.text == FINAL_TEXT)));
    let lines = rig.stub.lines();
    assert!(!lines.iter().any(|l| l.starts_with("open:") || l.starts_with("chunk@")), "{lines:?}");
    rig.finish().await;
}

/// 电平由 Gateway 从采集算出,经事件流推给前端:满幅的音频是 100%。
#[tokio::test]
async fn the_level_comes_from_the_gateway_capture() {
    // 0x7f7f 是接近满幅的样本。
    let loud = r#""sh", "-c", 'head -c 6400 /dev/zero | tr "\0" "\177"; exec sleep 30'"#;
    let mut rig = rig(Stub::new(true), loud).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("按下应成功");
    let seen = events_until(
        &mut events,
        "接近满幅的电平",
        |e| matches!(e, session_event::Event::SpeechLevel(l) if l.level >= 0.95),
    )
    .await;
    assert!(
        seen.iter().all(|e| !matches!(e, session_event::Event::SpeechError(_))),
        "不应有语音错误"
    );

    release(&mut rig.client, &session).await;
    events_until(&mut events, "语音段结束", is_ended).await;
    rig.finish().await;
}

/// 多引擎:声明了 audio-input 的通道收到 Gateway 推的音频,没声明的通道不收,两路结果一致时合并为一个最终结果。
#[tokio::test]
async fn in_multi_engine_speech_only_the_audio_input_lane_gets_the_stream() {
    let audio = Stub::new(true);
    let plain = Stub::new(false);
    let mut rig = rig_many(&[("audio", audio.clone()), ("plain", plain.clone())], SIX_THOUSAND_A).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("按下应成功");
    let probe = audio.clone();
    wait_until("音频通道收到 6400 字节", || probe.chunk_bytes() >= 6400).await;

    release(&mut rig.client, &session).await;
    let segment = events_until(&mut events, "语音段结束", is_ended).await;
    assert!(
        segment
            .iter()
            .any(|e| matches!(e, session_event::Event::FinalResult(f) if f.text == FINAL_TEXT)),
        "两路都识别出同一句,合并成最终结果"
    );
    let lines = audio.lines();
    assert!(
        audio.position("end@6400").unwrap() < audio.position("release").unwrap(),
        "end 先于 SpeechRelease:{lines:?}"
    );
    assert!(
        !plain.lines().iter().any(|l| l.starts_with("open:") || l.starts_with("chunk@")),
        "没声明 audio-input 的通道不收音频:{:?}",
        plain.lines()
    );
    rig.finish().await;
}

/// 多引擎:采集起不来时,音频通道直接失败(不按下它),另一路照常完成这一段。
#[tokio::test]
async fn in_multi_engine_speech_a_broken_capture_fails_only_the_audio_lane() {
    let audio = Stub::new(true);
    let plain = Stub::new(false);
    let mut rig = rig_many(
        &[("audio", audio.clone()), ("plain", plain.clone())],
        r#""/nonexistent/pinshuo-capture""#,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("还有一路可用,按下应成功");
    release(&mut rig.client, &session).await;
    let segment = events_until(&mut events, "语音段结束", is_ended).await;
    assert!(
        segment
            .iter()
            .any(|e| matches!(e, session_event::Event::FinalResult(f) if f.text == FINAL_TEXT)),
        "另一路照常出最终结果"
    );
    assert!(audio.lines().is_empty(), "音频通道没有被按下:{:?}", audio.lines());
    assert!(plain.position("press").is_some());
    rig.finish().await;
}
