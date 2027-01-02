//! Tests for Gateway-side audio capture pushed to backends (decision 0045): `cargo test -p pinshuo-gateway --test client_audio`.
//!
//! The backend is a real gRPC service (`AudioStub`) declaring `audio-input`: it records the `SpeechAudio` messages it receives and the order of speech calls,
//! and can ask for a resend (`replay`) after receiving a set amount of audio. The capture command uses `sh -c` to produce fixed bytes and then `exec sleep`, keeping the pipe open until release.
//! The frontend is the real Gateway frontend service; the client connects over loopback TCP. Every wait has an upper bound.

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
        .unwrap_or_else(|_| panic!("not completed within {WAIT:?}: {what}"))
}

async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < deadline, "not met within {WAIT:?}: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// Backend stub
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Stub {
    /// When true: declares audio-input.
    declare_audio: AtomicBool,
    /// When true: after receiving 3200 bytes of audio in total, sends one `replay{from_offset: 0}`.
    replay_once: AtomicBool,
    replayed: AtomicBool,
    /// Events recorded in order: `press`, `open:<session>@<start offset>`, `chunk@<offset>+<length>`, `end@<total>`, `release`, `poll`, `ack`, `cancel`.
    log: Mutex<Vec<String>>,
    /// Whether all received chunk content is `a` (0x61).
    content_ok: AtomicBool,
    held: Mutex<Option<String>>,
    released: AtomicBool,
    /// The final text, when it is not [`FINAL_TEXT`].
    text: Mutex<Option<String>>,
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

    /// Total number of chunk bytes received (including resends).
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
        Err(Status::unimplemented("stub only does speech"))
    }
    async fn pinyin_select(&self, _: Request<eng::PinyinSelectRequest>) -> Result<Response<eng::PinyinSelectResponse>, Status> {
        Err(Status::unimplemented("stub only does speech"))
    }
    async fn pinyin_reset(&self, _: Request<eng::PinyinResetRequest>) -> Result<Response<eng::PinyinResetResponse>, Status> {
        Err(Status::unimplemented("stub only does speech"))
    }
    async fn pinyin_candidates(&self, _: Request<eng::PinyinCandidatesRequest>) -> Result<Response<eng::PinyinCandidatesResponse>, Status> {
        Err(Status::unimplemented("stub only does speech"))
    }
    async fn set_vocabulary(&self, _: Request<eng::SetVocabularyRequest>) -> Result<Response<eng::SetVocabularyResponse>, Status> {
        Err(Status::unimplemented("stub has no vocabulary"))
    }
    async fn speech_level(&self, _: Request<eng::SpeechLevelRequest>) -> Result<Response<eng::SpeechLevelResponse>, Status> {
        Err(Status::unimplemented("stub has no level"))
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
                text: self.0.text.lock().unwrap().clone().unwrap_or_else(|| FINAL_TEXT.to_string()),
            })
        } else {
            speech_poll_result::State::Pending(eng::SpeechPending {})
        };
        Ok(Response::new(eng::SpeechPollResponse {
            outcome: Some(eng::speech_poll_response::Outcome::Result(eng::SpeechPollResult {
                state: Some(state),
                ..Default::default()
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
                message: "speech session does not exist".to_string(),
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
            return Err(Status::unimplemented("stub did not declare audio-input"));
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
// Startup
// ---------------------------------------------------------------------------

/// The chunks in a log as (offset, length), in order. How the capture pipe cuts the stream into chunks depends on timing (it may give 3200+896+2304 as well as 3200+3200),
/// so tests check that the offsets are contiguous and that the bytes add up, never where the boundaries fall.
fn chunk_spans(lines: &[String]) -> Vec<(usize, usize)> {
    lines
        .iter()
        .filter_map(|l| l.strip_prefix("chunk@"))
        .filter_map(|l| {
            let (offset, len) = l.split_once('+')?;
            Some((offset.parse().ok()?, len.parse().ok()?))
        })
        .collect()
}

/// Whether the spans, taken from the first one that starts at offset 0, follow each other without a gap or an overlap and reach `total`.
fn covers_from_zero(spans: &[(usize, usize)], total: usize) -> bool {
    let Some(start) = spans.iter().position(|(offset, _)| *offset == 0) else { return false };
    let mut next = 0;
    for (offset, len) in &spans[start..] {
        if *offset != next {
            return false;
        }
        next += len;
    }
    next == total
}

struct Rig {
    server: FrontendServer,
    client: Client,
    stub: Arc<Stub>,
    stop: Option<oneshot::Sender<()>>,
}

/// `command` is the contents of the `speech_audio_command` array in TOML (for example `"sh", "-c", '...'`).
async fn rig(stub: Arc<Stub>, command: &str) -> Rig {
    rig_many(&[("audio", stub)], command).await
}

/// Multiple backend stubs (id and state). With two or more, multi-engine speech is configured. The returned `Rig::stub` is the first one.
async fn rig_many(stubs: &[(&str, Arc<Stub>)], command: &str) -> Rig {
    rig_with(stubs, command, "").await
}

/// As [`rig_many`], with `extra` appended to the `[gateway]` section (for example audio retention and export settings).
async fn rig_with(stubs: &[(&str, Arc<Stub>)], command: &str, extra: &str) -> Rig {
    // Shutdown signal: after `Rig::finish` sends it, all stub services stop together.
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
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("stub port");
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
                .expect("stub service should be able to run");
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
         speech_final_timeout_ms = 5000\nspeech_audio_lead_in_ms = 0\nspeech_audio_command = [{command}]\n{extra}\n{engines}{backends}"
    );
    let config = GatewayConfig::from_toml_str(&text).expect("config is valid");
    let export = config.gateway.export_listen.clone();
    let gateway = bounded("Gateway start", Gateway::start(config)).await.expect("Gateway should start");
    let mut listener = bounded(
        "bind frontend",
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))),
    )
    .await
    .expect("frontend should be able to bind");
    if let Some(address) = &export {
        listener = bounded("bind export listener", listener.with_export(address)).await.expect("export listener should bind");
    }
    let addr = listener.local_addr().unwrap();
    let server = listener.serve(Arc::new(gateway));
    let channel = bounded(
        "connect to frontend",
        Endpoint::from_shared(format!("http://{addr}")).unwrap().connect(),
    )
    .await
    .expect("frontend should be connectable");
    let mut client = ClientServiceClient::new(channel);
    // Wait until the speech capability is usable.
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
        assert!(Instant::now() < deadline, "speech capability not usable within {WAIT:?}");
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
        bounded("shut down frontend", self.server.shutdown()).await.expect("frontend should be able to shut down");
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
        open_session_response::Outcome::Error(e) => panic!("failed to open session: {e:?}"),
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
        client.speech_press(SpeechPressRequest { client_engines: Vec::new(),
            session_id: session_id.to_string(),
            speech_engines: Vec::new(),
            field_kind: 0,
            translate: String::new(),
            continuous: false,
            client_audio: false,
        }),
    )
    .await
    .expect("SpeechPress transport")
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
    .expect("SpeechRelease transport")
    .into_inner();
    match reply.outcome.expect("outcome") {
        speech_release_response::Outcome::Result(()) => {}
        speech_release_response::Outcome::Error(e) => panic!("release failed: {e:?}"),
    }
}

/// Reads events until one meets the condition, and returns all speech events seen along the way (excluding capability status).
async fn events_until(
    events: &mut Streaming<pb::SessionEvent>,
    what: &str,
    done: impl Fn(&session_event::Event) -> bool,
) -> Vec<session_event::Event> {
    let deadline = Instant::now() + WAIT;
    let mut seen = Vec::new();
    loop {
        assert!(Instant::now() < deadline, "no {what} within {WAIT:?}; {} events received so far", seen.len());
        let message = bounded("read events", events.message())
            .await
            .expect("event stream should not error")
            .expect("event stream should not end early");
        let event = message.event.expect("event has content");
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

/// Outputs 6400 bytes of `a` (200 milliseconds of audio), then `exec sleep` keeps the pipe open until it is killed on release.
const SIX_THOUSAND_A: &str = r#""sh", "-c", 'head -c 6400 /dev/zero | tr "\0" "a"; exec sleep 30'"#;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Audio is pushed to the backend in offset order; on release `end` arrives before `SpeechRelease`; the recognition result is still delivered through the event stream, and the engine finishes.
#[tokio::test]
async fn audio_is_pushed_in_order_and_ended_before_the_release_call() {
    let mut rig = rig(Stub::new(true), SIX_THOUSAND_A).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("press should succeed");
    let stub = rig.stub.clone();
    wait_until("backend received all 6400 bytes since press", || stub.chunk_bytes() >= 6400).await;
    assert!(rig.stub.position("end@").is_none(), "there should be no end before release");

    release(&mut rig.client, &session).await;
    let segment = events_until(&mut events, "speech segment ended", is_ended).await;
    assert!(
        segment
            .iter()
            .any(|e| matches!(e, session_event::Event::FinalResult(f) if f.text == FINAL_TEXT)),
        "recognition result delivered as usual"
    );

    let lines = rig.stub.lines();
    assert_eq!(
        lines.iter().filter(|l| l.starts_with("open:")).count(),
        1,
        "each speech segment opens only one stream: {lines:?}"
    );
    assert_eq!(lines[1], format!("open:{session}@0"), "press first, then open the stream, starting from offset 0: {lines:?}");
    assert_eq!(lines[0], "press");
    let spans = chunk_spans(&lines);
    assert!(spans.iter().all(|(_, len)| *len <= 3200), "no chunk is longer than 100 milliseconds: {lines:?}");
    assert!(covers_from_zero(&spans, 6400) && spans[0].0 == 0, "the offsets are contiguous from 0 and add up to 6400: {lines:?}");
    assert!(lines[2].starts_with("chunk@0+"), "the first chunk comes right after open: {lines:?}");
    let end = rig.stub.position("end@6400").unwrap_or_else(|| panic!("missing end@6400: {lines:?}"));
    let release_call = rig.stub.position("release").expect("SpeechRelease should be called");
    assert!(end < release_call, "end must come before SpeechRelease: {lines:?}");
    assert!(rig.stub.content_ok.load(Ordering::SeqCst), "audio content intact");
    rig.finish().await;
}

/// Backend asks for a resend: the Gateway resends from 0 out of its cache; offsets, content and total stay the same.
#[tokio::test]
async fn replay_resends_the_buffered_audio_from_the_requested_offset() {
    let stub = Stub::new(true);
    stub.replay_once.store(true, Ordering::SeqCst);
    let mut rig = rig(stub, SIX_THOUSAND_A).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("press should succeed");
    let stub = rig.stub.clone();
    // Wait for the resend itself, not for a byte total: when the request reaches the Gateway before the second chunk went out for the first time, the resend replaces that chunk
    // and the total stays below 12800 (three chunks), so a byte count would wait for something that never comes.
    wait_until("backend received everything again after the resend", || {
        let lines = stub.lines();
        let Some(asked) = lines.iter().position(|l| l == "replay-asked") else { return false };
        covers_from_zero(&chunk_spans(&lines[asked + 1..]), 6400)
    })
    .await;

    release(&mut rig.client, &session).await;
    events_until(&mut events, "speech segment ended", is_ended).await;

    let lines = rig.stub.lines();
    let asked = rig.stub.position("replay-asked").expect("backend should have asked for a resend");
    // When a resend is requested, one chunk already in transit may arrive first; after that the whole segment must restart from offset 0.
    let after = chunk_spans(&lines[asked + 1..]);
    assert!(after.iter().any(|(offset, _)| *offset == 0), "resend should start from offset 0: {lines:?}");
    assert!(covers_from_zero(&after, 6400), "the resent segment has contiguous offsets and adds up to 6400: {lines:?}");
    assert!(
        lines.contains(&"end@6400".to_string()),
        "a resend does not change the total; it still ends with end@6400: {lines:?}"
    );
    assert!(rig.stub.content_ok.load(Ordering::SeqCst), "resent content matches the original");
    rig.finish().await;
}

/// The capture command fails to start: the engine that declares audio-input is unavailable for this segment, and is not pressed (it must not read another microphone).
#[tokio::test]
async fn a_missing_capture_command_makes_the_audio_engine_unavailable_without_pressing_it() {
    let mut rig = rig(Stub::new(true), r#""/nonexistent/pinshuo-capture""#).await;
    let session = open(&mut rig.client).await;
    let _events = subscribe(&mut rig.client, &session).await;

    let error = press(&mut rig.client, &session).await.expect_err("press should fail when capture is unavailable");
    assert_eq!(error.code, pb::ClientErrorCode::CapabilityUnavailable as i32, "{error:?}");
    assert!(rig.stub.lines().is_empty(), "backend was not pressed: {:?}", rig.stub.lines());
    rig.finish().await;
}

/// Engines that do not declare audio-input are unaffected: no capture is started (speech works as usual even if the command is broken), and no audio stream is opened.
#[tokio::test]
async fn an_engine_without_audio_input_is_untouched_by_the_capture() {
    let mut rig = rig(Stub::new(false), r#""/nonexistent/pinshuo-capture""#).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("engine without audio-input presses as usual");
    release(&mut rig.client, &session).await;
    let segment = events_until(&mut events, "speech segment ended", is_ended).await;
    assert!(segment
        .iter()
        .any(|e| matches!(e, session_event::Event::FinalResult(f) if f.text == FINAL_TEXT)));
    let lines = rig.stub.lines();
    assert!(!lines.iter().any(|l| l.starts_with("open:") || l.starts_with("chunk@")), "{lines:?}");
    rig.finish().await;
}

/// The level is computed by the Gateway from the capture and pushed to the frontend through the event stream: full-scale audio is 100%.
#[tokio::test]
async fn the_level_comes_from_the_gateway_capture() {
    // 0x7f7f is a near-full-scale sample.
    let loud = r#""sh", "-c", 'head -c 6400 /dev/zero | tr "\0" "\177"; exec sleep 30'"#;
    let mut rig = rig(Stub::new(true), loud).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("press should succeed");
    let seen = events_until(
        &mut events,
        "near-full-scale level",
        |e| matches!(e, session_event::Event::SpeechLevel(l) if l.level >= 0.95),
    )
    .await;
    assert!(
        seen.iter().all(|e| !matches!(e, session_event::Event::SpeechError(_))),
        "there should be no speech error"
    );

    release(&mut rig.client, &session).await;
    events_until(&mut events, "speech segment ended", is_ended).await;
    rig.finish().await;
}

/// Multi-engine: channels declaring audio-input receive the audio the Gateway pushes, channels that do not declare it receive none, and when both results agree they are merged into one final result.
#[tokio::test]
async fn in_multi_engine_speech_only_the_audio_input_lane_gets_the_stream() {
    let audio = Stub::new(true);
    let plain = Stub::new(false);
    let mut rig = rig_many(&[("audio", audio.clone()), ("plain", plain.clone())], SIX_THOUSAND_A).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press(&mut rig.client, &session).await.expect("press should succeed");
    let probe = audio.clone();
    wait_until("audio channel received 6400 bytes", || probe.chunk_bytes() >= 6400).await;

    release(&mut rig.client, &session).await;
    let segment = events_until(&mut events, "speech segment ended", is_ended).await;
    assert!(
        segment
            .iter()
            .any(|e| matches!(e, session_event::Event::FinalResult(f) if f.text == FINAL_TEXT)),
        "both channels recognized the same sentence; merged into the final result"
    );
    let lines = audio.lines();
    assert!(
        audio.position("end@6400").unwrap() < audio.position("release").unwrap(),
        "end before SpeechRelease: {lines:?}"
    );
    assert!(
        !plain.lines().iter().any(|l| l.starts_with("open:") || l.starts_with("chunk@")),
        "channel without audio-input receives no audio: {:?}",
        plain.lines()
    );
    rig.finish().await;
}

/// Multi-engine: when capture fails to start, the audio channel fails directly (it is not pressed), and the other channel completes this segment as usual.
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

    press(&mut rig.client, &session).await.expect("another channel is available, press should succeed");
    release(&mut rig.client, &session).await;
    let segment = events_until(&mut events, "speech segment ended", is_ended).await;
    assert!(
        segment
            .iter()
            .any(|e| matches!(e, session_event::Event::FinalResult(f) if f.text == FINAL_TEXT)),
        "the other channel produces the final result as usual"
    );
    assert!(audio.lines().is_empty(), "audio channel was not pressed: {:?}", audio.lines());
    assert!(plain.position("press").is_some());
    rig.finish().await;
}

/// Audio retention (decision 0056): the audio of a released utterance is stored under the id that its decision event carries.
mod retention {
    use super::*;
    use hyper_util::rt::TokioIo;
    use pinshuo_proto::ingest::export_service_client::ExportServiceClient;
    use pinshuo_proto::ingest::{decision_event::Payload, pull_response, PullRequest};
    use tokio::net::UnixStream;
    use tower::service_fn;

    /// The stand-in encoder copies standard input, so the stored file is the raw audio and its size can be checked.
    pub(super) fn settings(dir: &std::path::Path, with_export: bool) -> String {
        let mut text = format!(
            "speech_audio_retain_dir = \"{}\"\nspeech_audio_retain_command = [\"sh\", \"-c\", \"cat > \\\"$0\\\"\", \"{{output}}\"]\n",
            dir.join("audio").display()
        );
        if with_export {
            text.push_str(&format!("export_listen = \"unix:{}\"\n", dir.join("export.sock").display()));
        }
        text
    }

    async fn pull_all(rig: &Rig) -> Vec<pinshuo_proto::ingest::DecisionEvent> {
        let path = rig.server.export_socket_path().expect("export listener is a Unix socket").to_path_buf();
        let channel = bounded(
            "connect to export service",
            Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(move |_: tonic::codegen::http::Uri| {
                let path = path.clone();
                async move { UnixStream::connect(path).await.map(TokioIo::new) }
            })),
        )
        .await
        .expect("export service connects");
        let reply = bounded(
            "Pull",
            ExportServiceClient::new(channel).pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 100, wait_ms: 0 }),
        )
        .await
        .expect("Pull transport")
        .into_inner();
        match reply.outcome.expect("has a result") {
            pull_response::Outcome::Result(result) => result.events,
            pull_response::Outcome::Error(error) => panic!("pull should succeed: {error:?}"),
        }
    }

    fn stored(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        with_extension(dir, "opus")
    }

    /// The `.recording` markers in the store (decision 0082).
    pub(super) fn markers(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        with_extension(dir, "recording")
    }

    fn with_extension(dir: &std::path::Path, extension: &str) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        for day in std::fs::read_dir(dir.join("audio")).into_iter().flatten().flatten() {
            for file in std::fs::read_dir(day.path()).into_iter().flatten().flatten() {
                // A file appears under its final name only when it is complete; `.opus.part` is the encoder still writing (retain.rs renames it at the end).
                if file.path().extension().is_some_and(|e| e == extension) {
                    files.push(file.path());
                }
            }
        }
        files
    }

    #[tokio::test]
    async fn a_released_utterance_is_stored_and_its_decision_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        // One second of audio is the shortest worth keeping here (the encoder is a plain copy).
        let command = r#""sh", "-c", 'head -c 32000 /dev/zero | tr "\0" "a"; exec sleep 30'"#;
        let mut rig = rig_with(&[("audio", Stub::new(true))], command, &settings(dir.path(), true)).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        press(&mut rig.client, &session).await.expect("press should succeed");
        let stub = rig.stub.clone();
        wait_until("backend received the whole second", || stub.chunk_bytes() >= 32000).await;
        release(&mut rig.client, &session).await;
        events_until(&mut events, "speech segment ended", is_ended).await;

        let pulled = pull_all(&rig).await;
        let Some(Payload::Speech(decision)) = pulled.iter().find_map(|e| e.payload.as_ref().filter(|p| matches!(p, Payload::Speech(_)))) else {
            panic!("a speech decision was recorded: {pulled:?}");
        };
        assert_eq!(decision.text, FINAL_TEXT);
        assert!(!decision.utterance_id.is_empty(), "the decision names the retained audio");
        wait_until("the audio file appears", || !stored(dir.path()).is_empty()).await;
        let files = stored(dir.path());
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0].file_name().unwrap().to_string_lossy(), format!("{}.opus", decision.utterance_id));
        assert_eq!(std::fs::metadata(&files[0]).unwrap().len(), 32000);
        rig.finish().await;
    }

    #[tokio::test]
    async fn a_recording_is_marked_while_it_is_made_and_no_longer() {
        let dir = tempfile::tempdir().unwrap();
        let command = r#""sh", "-c", 'head -c 32000 /dev/zero | tr "\0" "a"; exec sleep 30'"#;
        let mut rig = rig_with(&[("audio", Stub::new(true))], command, &settings(dir.path(), false)).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;

        press(&mut rig.client, &session).await.expect("press should succeed");
        let marked = markers(dir.path());
        assert_eq!(marked.len(), 1, "marked as soon as the press returns: {marked:?}");
        assert!(stored(dir.path()).is_empty());
        let stub = rig.stub.clone();
        wait_until("backend received the whole second", || stub.chunk_bytes() >= 32000).await;
        release(&mut rig.client, &session).await;
        events_until(&mut events, "speech segment ended", is_ended).await;
        wait_until("the marker gives way to the audio", || markers(dir.path()).is_empty()).await;
        assert_eq!(stored(dir.path())[0].file_stem(), marked[0].file_stem(), "the same utterance id");

        // A cancelled recording leaves neither.
        press(&mut rig.client, &session).await.expect("press should succeed");
        assert_eq!(markers(dir.path()).len(), 1);
        let reply = bounded("SpeechCancel", rig.client.speech_cancel(pb::SpeechCancelRequest { session_id: session.clone() })).await;
        reply.expect("SpeechCancel transport");
        wait_until("the marker goes with the cancelled recording", || markers(dir.path()).is_empty()).await;
        assert_eq!(stored(dir.path()).len(), 1);
        rig.finish().await;
    }

    #[tokio::test]
    async fn without_the_setting_nothing_is_stored_and_events_carry_no_id() {
        let dir = tempfile::tempdir().unwrap();
        let export = format!("export_listen = \"unix:{}\"\n", dir.path().join("export.sock").display());
        let mut rig = rig_with(&[("audio", Stub::new(true))], SIX_THOUSAND_A, &export).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        press(&mut rig.client, &session).await.expect("press should succeed");
        let stub = rig.stub.clone();
        wait_until("backend received the audio", || stub.chunk_bytes() >= 6400).await;
        release(&mut rig.client, &session).await;
        events_until(&mut events, "speech segment ended", is_ended).await;
        let pulled = pull_all(&rig).await;
        let Some(Payload::Speech(decision)) = pulled.iter().find_map(|e| e.payload.as_ref().filter(|p| matches!(p, Payload::Speech(_)))) else {
            panic!("a speech decision was recorded: {pulled:?}");
        };
        assert!(decision.utterance_id.is_empty());
        assert!(stored(dir.path()).is_empty());
        rig.finish().await;
    }
}

/// Continuous dictation (decision 0078): one press with `continuous`, one final per sentence, until the release switches it off.
mod dictation {
    use super::*;

    /// A square wave (`true`) or silence, per piece of the given length in milliseconds, as 16 kHz s16le in a file; the capture command prints it at once and keeps the pipe open.
    struct Speech(std::path::PathBuf);

    impl Speech {
        fn new(name: &str, pieces: &[(bool, u64)]) -> Self {
            let mut pcm = Vec::new();
            for (loud, ms) in pieces {
                for i in 0..ms * 16 {
                    let sample: i16 = if !loud { 0 } else if (i / 20) % 2 == 0 { 8000 } else { -8000 };
                    pcm.extend_from_slice(&sample.to_le_bytes());
                }
            }
            let path = std::env::temp_dir().join(format!("pinshuo-dictation-{}-{name}.pcm", std::process::id()));
            std::fs::write(&path, pcm).expect("write the synthetic audio");
            Self(path)
        }

        fn command(&self) -> String {
            format!(r#""sh", "-c", 'cat "$0"; exec sleep 30', "{}""#, self.0.display())
        }
    }

    impl Drop for Speech {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    const TWO_SENTENCES: &[(bool, u64)] = &[(false, 500), (true, 1000), (false, 1500), (true, 800), (false, 1500)];

    async fn start(client: &mut Client, session_id: &str) -> Result<(), pb::ClientError> {
        let request = SpeechPressRequest { session_id: session_id.to_string(), continuous: true, ..Default::default() };
        let reply = bounded("SpeechPress", client.speech_press(request)).await.expect("SpeechPress transport").into_inner();
        match reply.outcome.expect("outcome") {
            speech_press_response::Outcome::Result(()) => Ok(()),
            speech_press_response::Outcome::Error(e) => Err(e),
        }
    }

    fn finals(events: &[session_event::Event]) -> Vec<String> {
        events.iter().filter_map(|e| match e { session_event::Event::FinalResult(f) => Some(f.text.clone()), _ => None }).collect()
    }

    /// Reads until `count` finals have arrived.
    async fn until_finals(events: &mut Streaming<pb::SessionEvent>, count: usize) -> Vec<session_event::Event> {
        let mut seen = Vec::new();
        while finals(&seen).len() < count {
            seen.extend(events_until(events, "a final result", |e| matches!(e, session_event::Event::FinalResult(_))).await);
        }
        seen
    }

    /// Nothing that would end or interrupt a dictation in the frontend.
    fn assert_uninterrupted(events: &[session_event::Event]) {
        assert!(
            !events.iter().any(|e| is_ended(e) || matches!(e, session_event::Event::NoSpeech(_) | session_event::Event::SpeechError(_) | session_event::Event::SpeechChoice(_))),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn each_sentence_is_recognised_in_turn_and_recording_goes_on_until_switched_off() {
        let speech = Speech::new("two", TWO_SENTENCES);
        let mut rig = rig(Stub::new(true), &speech.command()).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;

        start(&mut rig.client, &session).await.expect("dictation starts");
        let during = until_finals(&mut events, 2).await;
        assert_eq!(finals(&during), [FINAL_TEXT, FINAL_TEXT]);
        assert_uninterrupted(&during);
        assert!(matches!(during.first(), Some(session_event::Event::SpeechPhase(p)) if *p == SpeechPhase::Listening as i32), "{during:?}");

        // A second press of either kind is refused while it runs.
        assert_eq!(press(&mut rig.client, &session).await.unwrap_err().code, pb::ClientErrorCode::SpeechInProgress as i32);
        assert_eq!(start(&mut rig.client, &session).await.unwrap_err().code, pb::ClientErrorCode::SpeechInProgress as i32);

        release(&mut rig.client, &session).await;
        let after = events_until(&mut events, "dictation ended", is_ended).await;
        assert!(finals(&after).is_empty(), "{after:?}");

        let lines = rig.stub.lines();
        assert_eq!(lines.iter().filter(|l| *l == "press").count(), 2, "one press per sentence: {lines:?}");
        assert_eq!(lines.iter().filter(|l| *l == "release").count(), 2, "{lines:?}");
        // Each sentence got its own audio, roughly the sentence plus what is kept around it, never the whole pause.
        let totals: Vec<usize> = lines.iter().filter_map(|l| l.strip_prefix("end@")?.parse().ok()).collect();
        assert_eq!(totals.len(), 2, "{lines:?}");
        assert!((32_000..60_000).contains(&totals[0]) && (25_000..55_000).contains(&totals[1]), "{totals:?}");

        // It can be started again, and ordinary hold-to-speak works again.
        press(&mut rig.client, &session).await.expect("hold to speak after dictation");
        release(&mut rig.client, &session).await;
        events_until(&mut events, "speech segment ended", is_ended).await;
        rig.finish().await;
    }

    /// Decision 0082: a dictation captures all the time, so the marker follows the sentences, not the capture.
    #[tokio::test]
    async fn a_sentence_being_spoken_is_marked_and_silence_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let settings = super::retention::settings(dir.path(), false);
        // Silence only: the capture runs, nothing is marked.
        let quiet = Speech::new("quiet", &[(false, 1000)]);
        let mut silent = rig_with(&[("audio", Stub::new(true))], &quiet.command(), &settings).await;
        let session = open(&mut silent.client).await;
        let _events = subscribe(&mut silent.client, &session).await;
        start(&mut silent.client, &session).await.expect("dictation starts");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(super::retention::markers(dir.path()).is_empty());
        release(&mut silent.client, &session).await;
        silent.finish().await;

        // A sentence still being spoken: marked until the dictation is switched off.
        let speech = Speech::new("marked", &[(false, 500), (true, 1000)]);
        let mut rig = rig_with(&[("audio", Stub::new(true))], &speech.command(), &settings).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        start(&mut rig.client, &session).await.expect("dictation starts");
        wait_until("the sentence is marked", || super::retention::markers(dir.path()).len() == 1).await;
        release(&mut rig.client, &session).await;
        events_until(&mut events, "dictation ended", is_ended).await;
        wait_until("no marker is left", || super::retention::markers(dir.path()).is_empty()).await;
        rig.finish().await;
    }

    #[tokio::test]
    async fn switching_off_in_the_middle_of_a_sentence_still_gives_its_text() {
        let speech = Speech::new("open", &[(false, 500), (true, 1000)]);
        let mut rig = rig(Stub::new(true), &speech.command()).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;

        start(&mut rig.client, &session).await.expect("dictation starts");
        events_until(&mut events, "somebody is speaking", |e| matches!(e, session_event::Event::Dictation(d) if d.hearing)).await;
        release(&mut rig.client, &session).await;
        let after = events_until(&mut events, "dictation ended", is_ended).await;
        assert_eq!(finals(&after), [FINAL_TEXT]);
        rig.finish().await;
    }

    #[tokio::test]
    async fn engines_that_disagree_are_decided_at_once_without_a_card() {
        let speech = Speech::new("disagree", &[(false, 500), (true, 1000), (false, 1500)]);
        let (a, b) = (Stub::new(true), Stub::new(true));
        *b.text.lock().unwrap() = Some("另一个结果".to_string());
        let plain = Stub::new(false);
        let mut rig = rig_many(&[("a", a.clone()), ("b", b.clone()), ("plain", plain.clone())], &speech.command()).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;

        start(&mut rig.client, &session).await.expect("dictation starts");
        let during = until_finals(&mut events, 1).await;
        // The first engine in the configured order wins a tie.
        assert_eq!(finals(&during), [FINAL_TEXT]);
        assert_uninterrupted(&during);
        assert!(plain.lines().iter().all(|l| l != "press"), "an engine without audio-input takes no part: {:?}", plain.lines());
        release(&mut rig.client, &session).await;
        events_until(&mut events, "dictation ended", is_ended).await;
        rig.finish().await;
    }

    #[tokio::test]
    async fn without_an_engine_that_takes_audio_it_is_refused() {
        let speech = Speech::new("plain", TWO_SENTENCES);
        let mut rig = rig(Stub::new(false), &speech.command()).await;
        let session = open(&mut rig.client).await;
        let _events = subscribe(&mut rig.client, &session).await;
        assert_eq!(start(&mut rig.client, &session).await.unwrap_err().code, pb::ClientErrorCode::CapabilityUnavailable as i32);
        assert!(rig.stub.lines().is_empty());
        rig.finish().await;
    }

    #[tokio::test]
    async fn cancel_ends_it_and_silence_reaches_no_engine() {
        let speech = Speech::new("silence", &[(false, 3000)]);
        let mut rig = rig(Stub::new(true), &speech.command()).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;

        start(&mut rig.client, &session).await.expect("dictation starts");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let cancel = bounded("SpeechCancel", rig.client.speech_cancel(pb::SpeechCancelRequest { session_id: session.clone() })).await;
        cancel.expect("SpeechCancel transport");
        let seen = events_until(&mut events, "dictation ended", is_ended).await;
        assert!(finals(&seen).is_empty());
        assert!(rig.stub.lines().is_empty(), "{:?}", rig.stub.lines());
        rig.finish().await;
    }
}

/// Decision 0085: with `client_audio` the Gateway captures nothing (a broken capture command does not matter) and pushes what the frontend uploads.
#[tokio::test]
async fn uploaded_audio_reaches_the_backend_without_any_gateway_capture() {
    let mut rig = rig(Stub::new(true), r#""/nonexistent/pinshuo-capture""#).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    let request = SpeechPressRequest { session_id: session.clone(), client_audio: true, ..Default::default() };
    let reply = bounded("SpeechPress", rig.client.speech_press(request)).await.expect("transport").into_inner();
    assert!(matches!(reply.outcome, Some(speech_press_response::Outcome::Result(()))), "press should succeed");
    let chunks = vec![pb::SpeechAudioUploadRequest { session_id: session.clone(), pcm: vec![b'a'; 3200] }; 2];
    let uploaded = bounded("SpeechAudioUpload", rig.client.speech_audio_upload(tokio_stream::iter(chunks)))
        .await
        .expect("upload")
        .into_inner();
    assert_eq!(uploaded.received_bytes, 6400);
    release(&mut rig.client, &session).await;
    events_until(&mut events, "end", is_ended).await;
    let lines = rig.stub.log.lock().unwrap().clone();
    assert!(lines.iter().any(|l| l == "end@6400"), "{lines:?}");
    assert!(covers_from_zero(&chunk_spans(&lines), 6400), "{lines:?}");
    assert!(rig.stub.content_ok.load(Ordering::SeqCst));
    rig.finish().await;
}

/// Decision 0093: a lane the frontend recognises itself waits for SpeechClientResult and then stands on the choice card beside the engine's.
#[tokio::test]
async fn a_client_engine_lane_joins_the_choice_with_the_result_the_frontend_sends() {
    let mut rig = rig_many(&[("audio", Stub::new(true)), ("other", Stub::new(true))], r#""/nonexistent/pinshuo-capture""#).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    let request = SpeechPressRequest { session_id: session.clone(), client_audio: true, client_engines: vec!["apple".into()], ..Default::default() };
    let reply = bounded("SpeechPress", rig.client.speech_press(request)).await.expect("transport").into_inner();
    assert!(matches!(reply.outcome, Some(speech_press_response::Outcome::Result(()))), "press should succeed");
    let chunks = vec![pb::SpeechAudioUploadRequest { session_id: session.clone(), pcm: vec![b'a'; 3200] }];
    bounded("SpeechAudioUpload", rig.client.speech_audio_upload(tokio_stream::iter(chunks))).await.expect("upload");
    release(&mut rig.client, &session).await;
    let result = pb::SpeechClientResultRequest { session_id: session.clone(), engine_id: "apple".into(), text: "苹果听到的另一句话".into(), failed: false };
    bounded("SpeechClientResult", rig.client.speech_client_result(result)).await.expect("transport");
    let seen = events_until(&mut events, "the choice card", |event| matches!(event, session_event::Event::SpeechChoice(_))).await;
    let choice = seen.iter().find_map(|event| match event {
        session_event::Event::SpeechChoice(choice) => Some(choice),
        _ => None,
    });
    let items = &choice.expect("a choice card").items;
    assert!(items.iter().any(|item| item.engine_ids == ["apple"] && item.text == "苹果听到的另一句话"), "{} items", items.len());
    assert_eq!(items.len(), 2);
    rig.finish().await;
}

/// The voiceprint vote (decision 0092): the card shows at once without it, shows again with it, and what the person confirms is taught back.
#[tokio::test]
async fn the_voiceprint_service_votes_on_the_card_and_learns_from_the_confirmation() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let dir = std::env::temp_dir().join(format!("pvg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("v.sock");
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let (asked, mut requests) = mpsc::unbounded_channel::<(String, usize)>();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let bytes = line.split("\"bytes\":").nth(1).and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()).unwrap_or(0);
            reader.read_exact(&mut vec![0; bytes]).await.unwrap();
            let reply = if line.contains("\"op\":\"vote\"") {
                "{\"ok\":true,\"votes\":[{\"engine\":\"other\",\"start\":2,\"len\":1}]}\n"
            } else {
                "{\"ok\":true}\n"
            };
            reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
            let _ = asked.send((line, bytes));
        }
    });

    let audio = Stub::new(true);
    let other = Stub::new(true);
    *other.text.lock().unwrap() = Some("你好视界".to_string());
    let extra = format!("speech_voiceprint_socket = \"{}\"\nspeech_choice_wait_ms = 0\n", path.display());
    let mut rig = rig_with(&[("audio", audio.clone()), ("other", other.clone())], SIX_THOUSAND_A, &extra).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    press(&mut rig.client, &session).await.expect("press should succeed");
    let probe = audio.clone();
    wait_until("the audio arrived", || probe.chunk_bytes() >= 6400).await;
    release(&mut rig.client, &session).await;

    let mut cards = Vec::new();
    while cards.len() < 2 {
        let seen = events_until(&mut events, "a choice card", |e| matches!(e, session_event::Event::SpeechChoice(_))).await;
        cards.extend(seen.into_iter().filter_map(|e| match e {
            session_event::Event::SpeechChoice(card) => Some(card),
            _ => None,
        }));
    }
    assert!(cards[0].voice_votes.is_empty(), "the card does not wait for the vote");
    let item = cards[1].items.iter().position(|item| item.text == "你好视界").expect("the other engine's item") as u32;
    assert_eq!(cards[1].voice_votes, vec![pb::VoiceVote { item, start: 2, len: 1 }]);
    assert_eq!(cards[1].choice_id, cards[0].choice_id);

    let reply = rig
        .client
        .speech_choose(pb::SpeechChooseRequest {
            session_id: session.clone(),
            choice_id: cards[1].choice_id,
            action: pb::ChooseAction::Confirm as i32,
            index: item,
            ..Default::default()
        })
        .await
        .expect("choose");
    drop(reply);

    let mut ops = Vec::new();
    while ops.len() < 3 {
        let (line, bytes) = bounded("a voiceprint request", requests.recv()).await.expect("requests");
        if line.contains("\"op\":\"encode\"") {
            assert_eq!(bytes, 6400);
        }
        if line.contains("\"op\":\"learn\"") {
            assert!(line.contains("你好视界"), "learns the confirmed sentence");
        }
        ops.push(["encode", "vote", "learn"].into_iter().find(|op| line.contains(&format!("\"op\":\"{op}\""))).unwrap());
    }
    assert_eq!(ops, ["encode", "vote", "learn"]);
    rig.finish().await;
    std::fs::remove_dir_all(&dir).unwrap();
}
