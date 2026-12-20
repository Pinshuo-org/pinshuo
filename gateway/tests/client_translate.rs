//! Voice translation in the Gateway (decision 0066, plan step 3): `cargo test -p pinshuo-gateway --test client_translate`.
//!
//! The real Gateway frontend service with the real [`Translator`] (wired from the configuration, as the binary does), a fake voice backend (`pinshuo-backend-fake`) and a **fake completion service**: a small
//! `PostprocessService` in this file that can answer with a function of the text, stall, fail, refuse or answer with something very long, and records every call it gets (numbers and the instruction, never kept anywhere else).
//!
//! The paths that reach the finalizer from the multi-engine and reopened-card sites are covered in `client_multi_speech.rs` (the direction travels with the utterance); this file covers what the translation does.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeServer, Faults, HealthConfig, HealthState as FakeHealth, ListenAddr as FakeListen,
    SpeechConfig,
};
use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress, Translator};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, open_session_response, session_event, speech_press_response, speech_release_response, OpenSessionRequest, SessionEventsRequest,
    SpeechPhase, SpeechPressRequest, SpeechReleaseRequest, TranslationStatus,
};
use pinshuo_proto::postprocess::postprocess_service_server::{PostprocessService, PostprocessServiceServer};
use pinshuo_proto::postprocess::{CompleteRequest, CompleteResponse, CompleteStatus};
use pinshuo_proto::Capability as EngineCapability;
use tokio::net::UnixListener;
use tokio::sync::Notify;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Request, Response, Status};

const WAIT: Duration = Duration::from_secs(15);

async fn bounded<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future).await.unwrap_or_else(|_| panic!("not completed within {WAIT:?}: {what}"))
}

// ---------------------------------------------------------------------------
// The fake completion service
// ---------------------------------------------------------------------------

/// What the fake does with a call.
#[derive(Clone)]
enum Mode {
    /// Answers with a function of the text.
    Answer(Arc<dyn Fn(&str) -> String + Send + Sync>),
    /// Waits this long, then answers `"late"`.
    Stall(Duration),
    /// A gRPC error that is not "unavailable": the service is there and went wrong.
    Break,
    /// `COMPLETE_STATUS_REFUSED`.
    Refuse,
}

fn answer(f: impl Fn(&str) -> String + Send + Sync + 'static) -> Mode {
    Mode::Answer(Arc::new(f))
}

/// What the fake saw of one call: the instruction, the number of characters of the text and the deadline. Not the text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Call {
    instruction: String,
    chars: usize,
    deadline_ms: u32,
}

/// The service as tonic wants it: a type of this crate that shares the state with the test.
struct Fake(Arc<Completion>);

struct Completion {
    mode: Mutex<Mode>,
    calls: Mutex<Vec<Call>>,
    count: AtomicUsize,
}

#[tonic::async_trait]
impl PostprocessService for Fake {
    async fn get_capabilities(&self, _: Request<pinshuo_proto::engine::GetCapabilitiesRequest>) -> Result<Response<pinshuo_proto::engine::GetCapabilitiesResponse>, Status> {
        Err(Status::unimplemented("not needed here"))
    }

    async fn get_health(&self, _: Request<pinshuo_proto::engine::GetHealthRequest>) -> Result<Response<pinshuo_proto::engine::GetHealthResponse>, Status> {
        Err(Status::unimplemented("not needed here"))
    }

    async fn complete(&self, request: Request<CompleteRequest>) -> Result<Response<CompleteResponse>, Status> {
        let request = request.into_inner();
        self.0.calls.lock().unwrap().push(Call { instruction: request.instruction.clone(), chars: request.text.chars().count(), deadline_ms: request.deadline_ms });
        self.0.count.fetch_add(1, Ordering::SeqCst);
        let mode = self.0.mode.lock().unwrap().clone();
        match mode {
            Mode::Answer(f) => Ok(Response::new(CompleteResponse { status: CompleteStatus::Done as i32, text: f(&request.text), elapsed_ms: 1 })),
            Mode::Stall(span) => {
                tokio::time::sleep(span).await;
                Ok(Response::new(CompleteResponse { status: CompleteStatus::Done as i32, text: "late".into(), elapsed_ms: span.as_millis() as u32 }))
            }
            Mode::Break => Err(Status::internal("the model fell over")),
            Mode::Refuse => Ok(Response::new(CompleteResponse { status: CompleteStatus::Refused as i32, text: String::new(), elapsed_ms: 0 })),
        }
    }
}

struct CompletionServer {
    state: Arc<Completion>,
    stop: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl CompletionServer {
    fn calls(&self) -> Vec<Call> {
        self.state.calls.lock().unwrap().clone()
    }

    async fn stop(self) {
        self.stop.notify_one();
        bounded("stop the completion service", self.task).await.expect("the completion service task must not panic");
    }
}

fn start_completion(path: PathBuf, mode: Mode) -> CompletionServer {
    let state = Arc::new(Completion { mode: Mutex::new(mode), calls: Mutex::default(), count: AtomicUsize::new(0) });
    let listener = UnixListener::bind(&path).expect("bind the completion socket");
    let stop = Arc::new(Notify::new());
    let stopped = stop.clone();
    let service = PostprocessServiceServer::new(Fake(state.clone()));
    let task = tokio::spawn(async move {
        Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(UnixListenerStream::new(listener), async move { stopped.notified().await })
            .await
            .expect("the completion service must run");
    });
    CompletionServer { state, stop, task }
}

// ---------------------------------------------------------------------------
// The rig: voice backend, Gateway with the translator, a client
// ---------------------------------------------------------------------------

type Client = ClientServiceClient<Channel>;

struct World {
    dir: tempfile::TempDir,
    fake: FakeServer,
    frontend: FrontendServer,
    client: Client,
    completion: Option<CompletionServer>,
}

struct Setup {
    /// What the voice backend recognizes.
    source: String,
    /// `None`: no service is started (the socket does not exist).
    mode: Option<Mode>,
    /// `[gateway] voice_translate`.
    on: bool,
    speech_final_ms: u64,
    extra: String,
}

impl Setup {
    fn new(source: &str, mode: Mode) -> Self {
        Self { source: source.to_string(), mode: Some(mode), on: true, speech_final_ms: 10_000, extra: String::new() }
    }
}

async fn world(setup: Setup) -> World {
    let dir = tempfile::tempdir().expect("temporary directory");
    let socket = dir.path().join("complete.sock");
    let completion = setup.mode.map(|mode| start_completion(socket.clone(), mode));
    let fake = bounded(
        "start the voice backend",
        start_fake_server(
            FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
            FakeConfig {
                capabilities: vec![EngineCapability::Speech],
                speech: SpeechConfig { final_text: setup.source.clone(), ..SpeechConfig::default() },
                health: HealthConfig { state: FakeHealth::Ready, detail: "test".into() },
                faults: Faults::default(),
                ..FakeConfig::default()
            },
        ),
    )
    .await
    .expect("the voice backend must start");
    let FakeListen::Tcp(backend) = fake.addr().clone() else { panic!("a loopback listener has a tcp address") };
    let translate = if setup.on { format!("voice_translate = true\nvoice_translate_service = \"unix:{}\"\n", socket.display()) } else { String::new() };
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\nspeech_final_timeout_ms = {}\n{translate}{}\n\
         [[backend]]\nid = \"fake\"\naddress = \"tcp:{backend}\"\nrequest_timeout_ms = 300\nconnect_timeout_ms = 300\nhealth_interval_ms = 50\nretry_initial_ms = 50\nretry_max_ms = 200\n",
        setup.speech_final_ms, setup.extra
    );
    let config = GatewayConfig::from_toml_str(&text).expect("test config must be valid");
    let finalizer = Translator::from_config(&config).expect("the translator must be set up");
    let export = config.gateway.export_listen.clone();
    let gateway = bounded("Gateway start", Gateway::start(config)).await.expect("Gateway must start");
    let mut listener = bounded("bind the frontend", FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))))
        .await
        .expect("the frontend must bind");
    if let Some(address) = &export {
        listener = bounded("bind the export listener", listener.with_export(address)).await.expect("the export listener must bind");
    }
    let addr = listener.local_addr().expect("a tcp listener has an address");
    let frontend = listener.serve_with(Arc::new(gateway), finalizer);
    let channel = bounded("connect", Endpoint::from_shared(format!("http://{addr}")).unwrap().connect()).await.expect("connect");
    let mut client = ClientServiceClient::new(channel);
    let deadline = Instant::now() + WAIT;
    loop {
        let status = bounded("GetCapabilities", client.get_capabilities(pb::GetCapabilitiesRequest {})).await.expect("GetCapabilities").into_inner();
        if status.capabilities.iter().any(|c| c.capability == pb::Capability::Speech as i32 && c.usable) {
            break;
        }
        assert!(Instant::now() < deadline, "the voice backend did not become usable");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    World { dir, fake, frontend, client, completion }
}

impl World {
    async fn finish(self) {
        if let Some(completion) = self.completion {
            completion.stop().await;
        }
        bounded("stop the voice backend", self.fake.shutdown()).await.expect("the voice backend must stop");
        bounded("stop the frontend", self.frontend.shutdown()).await.expect("the frontend must stop");
        drop(self.dir);
    }
}

/// What one utterance came to.
#[derive(Debug)]
struct Said {
    text: String,
    translation: TranslationStatus,
    /// From the release to the end of the segment.
    took: Duration,
}

/// One utterance: open a session, press (asking for `direction`, empty for none), release, read the events until the segment ends.
async fn say(world: &mut World, direction: &str) -> Said {
    let response = bounded("OpenSession", world.client.open_session(OpenSessionRequest { frontend_id: "test-frontend".into() })).await.expect("OpenSession").into_inner();
    let session = match response.outcome.expect("outcome") {
        open_session_response::Outcome::Result(result) => result.session_id,
        open_session_response::Outcome::Error(error) => panic!("failed to open a session: {error:?}"),
    };
    let mut stream = bounded("SessionEvents", world.client.session_events(SessionEventsRequest { session_id: session.clone() })).await.expect("SessionEvents").into_inner();
    let press = bounded(
        "SpeechPress",
        world.client.speech_press(SpeechPressRequest { session_id: session.clone(), speech_engines: Vec::new(), field_kind: 0, translate: direction.to_string() }),
    )
    .await
    .expect("SpeechPress")
    .into_inner();
    match press.outcome.expect("outcome") {
        speech_press_response::Outcome::Result(()) => {}
        speech_press_response::Outcome::Error(error) => panic!("the press failed: {error:?}"),
    }
    let released = Instant::now();
    match bounded("SpeechRelease", world.client.speech_release(SpeechReleaseRequest { session_id: session.clone() })).await.expect("SpeechRelease").into_inner().outcome.expect("outcome") {
        speech_release_response::Outcome::Result(()) => {}
        speech_release_response::Outcome::Error(error) => panic!("the release failed: {error:?}"),
    }
    let mut finals = Vec::new();
    loop {
        let message = bounded("read an event", stream.message()).await.expect("the event stream must not fail").expect("the event stream must not end early");
        match message.event.expect("an event has content") {
            session_event::Event::FinalResult(fin) => finals.push((fin.text, TranslationStatus::try_from(fin.translation).expect("a known status"))),
            session_event::Event::SpeechPhase(phase) if phase == SpeechPhase::Ended as i32 => break,
            _ => {}
        }
    }
    let took = released.elapsed();
    assert_eq!(finals.len(), 1, "an utterance is committed once");
    let (text, translation) = finals.remove(0);
    Said { text, translation, took }
}

/// A Chinese sentence of `n` characters (the same one repeated), and its full-width stops count as characters too.
fn chinese(n: usize) -> String {
    "你好世界".chars().cycle().take(n).collect()
}

// ---------------------------------------------------------------------------
// Off, and nothing asked
// ---------------------------------------------------------------------------

#[tokio::test]
async fn with_the_switch_off_nothing_is_translated_and_nothing_is_called() {
    let mut w = world(Setup { on: false, ..Setup::new("你好世界", answer(|_| "Hello, world".into())) }).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Unspecified));
    w.finish().await;
}

#[tokio::test]
async fn an_utterance_that_asks_for_no_direction_is_not_translated() {
    for direction in ["", "zh-zh", "fr-en", "garbage"] {
        let mut w = world(Setup::new("你好世界", answer(|_| "Hello, world".into()))).await;
        let said = say(&mut w, direction).await;
        assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Unspecified), "direction {direction:?}");
        assert!(w.completion.as_ref().unwrap().calls().is_empty(), "direction {direction:?}: the service must not be called");
        w.finish().await;
    }
}

// ---------------------------------------------------------------------------
// On, with each direction
// ---------------------------------------------------------------------------

#[tokio::test]
async fn zh_en_commits_the_translation_and_asks_for_english() {
    let mut w = world(Setup::new("你好世界", answer(|_| "  Hello, world.\n".into()))).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("Hello, world.", TranslationStatus::Applied));
    let calls = w.completion.as_ref().unwrap().calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].instruction.contains("English") && !calls[0].instruction.contains("Chinese"), "the target language is in the instruction: {:?}", calls[0].instruction);
    assert_eq!(calls[0].chars, 4);
    // 4 characters: 1.0 s + 4 * 40 ms.
    assert_eq!(calls[0].deadline_ms, 1160);
    w.finish().await;
}

#[tokio::test]
async fn en_zh_commits_the_translation_and_asks_for_chinese() {
    let mut w = world(Setup::new("hello world", answer(|_| "你好,世界".into()))).await;
    let said = say(&mut w, "en-zh").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好,世界", TranslationStatus::Applied));
    let calls = w.completion.as_ref().unwrap().calls();
    assert!(calls[0].instruction.contains("Chinese") && !calls[0].instruction.contains("English"), "{:?}", calls[0].instruction);
    assert_eq!(calls[0].chars, 11);
    w.finish().await;
}

#[tokio::test]
async fn the_direction_is_read_per_utterance_and_a_different_one_after_a_change_is_used() {
    let mut w = world(Setup::new("你好世界", answer(|text| format!("<{text}>")))).await;
    assert_eq!(say(&mut w, "zh-en").await.translation, TranslationStatus::Applied);
    assert_eq!(say(&mut w, "").await.translation, TranslationStatus::Unspecified, "off again for the next utterance");
    assert_eq!(say(&mut w, " EN-ZH ").await.translation, TranslationStatus::Applied, "case and spaces are ignored");
    let calls = w.completion.as_ref().unwrap().calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].instruction.contains("English") && calls[1].instruction.contains("Chinese"));
    w.finish().await;
}

// ---------------------------------------------------------------------------
// Failure: every kind commits the source text and says why
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_service_that_stalls_is_given_up_on_at_the_deadline() {
    let mut w = world(Setup::new("你好世界", Mode::Stall(Duration::from_secs(6)))).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::TimedOut));
    assert!(said.took >= Duration::from_millis(1000) && said.took < Duration::from_secs(4), "the wait is the deadline (1.16 s), not the stall: {:?}", said.took);
    w.finish().await;
}

#[tokio::test]
async fn a_service_that_breaks_leaves_the_source_text_as_failed() {
    let mut w = world(Setup::new("你好世界", Mode::Break)).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Failed));
    w.finish().await;
}

#[tokio::test]
async fn a_service_that_refuses_leaves_the_source_text_as_skipped() {
    let mut w = world(Setup::new("你好世界", Mode::Refuse)).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Skipped));
    assert_eq!(w.completion.as_ref().unwrap().calls().len(), 1, "it was asked");
    w.finish().await;
}

#[tokio::test]
async fn a_service_that_is_not_there_leaves_the_source_text_as_skipped_and_the_gateway_starts() {
    // No socket exists: the Gateway started anyway (the connection is lazy), and the utterance is committed as spoken.
    let mut w = world(Setup { mode: None, ..Setup::new("你好世界", Mode::Refuse) }).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Skipped));
    assert!(said.took < Duration::from_secs(3), "no service is a quick answer: {:?}", said.took);
    w.finish().await;
}

#[tokio::test]
async fn a_service_that_comes_up_later_is_used_without_restarting_the_gateway() {
    let mut w = world(Setup { mode: None, ..Setup::new("你好世界", Mode::Refuse) }).await;
    assert_eq!(say(&mut w, "zh-en").await.translation, TranslationStatus::Skipped);
    // The service starts at the configured place; the Gateway connects again on the next utterance.
    w.completion = Some(start_completion(w.dir.path().join("complete.sock"), answer(|_| "Hello, world".into())));
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("Hello, world", TranslationStatus::Applied));
    w.finish().await;
}

// ---------------------------------------------------------------------------
// The window and the growth limit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn text_outside_the_window_is_not_sent() {
    for source in [chinese(1), chinese(176), chinese(400)] {
        let mut w = world(Setup::new(&source, answer(|_| "x".into()))).await;
        let said = say(&mut w, "zh-en").await;
        assert_eq!((said.text.as_str(), said.translation), (source.as_str(), TranslationStatus::Skipped), "{} characters", source.chars().count());
        assert!(w.completion.as_ref().unwrap().calls().is_empty(), "{} characters: the service must not be called", source.chars().count());
        w.finish().await;
    }
    // The edges of the window are inside it.
    for source in [chinese(2), chinese(175)] {
        let mut w = world(Setup::new(&source, answer(|_| "x".into()))).await;
        let said = say(&mut w, "zh-en").await;
        assert_eq!(said.translation, TranslationStatus::Applied, "{} characters", source.chars().count());
        let calls = w.completion.as_ref().unwrap().calls();
        assert_eq!(calls.len(), 1);
        w.finish().await;
    }
}

#[tokio::test]
async fn a_zh_en_answer_much_longer_than_its_source_is_kept_up_to_eight_times_and_a_runaway_is_not() {
    // The measured case: a 26-character sentence with a 154-character translation (ratio 5.9). The flow's default limit (4 * 26 + 32 = 136) would have thrown it away.
    let source = chinese(26);
    let long = "a".repeat(154);
    let mut w = world(Setup::new(&source, answer({
        let long = long.clone();
        move |_| long.clone()
    })))
    .await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), (long.as_str(), TranslationStatus::Applied));
    w.finish().await;

    // A 3-character source with a 57-character answer is over 8 * 3 + 32 = 56.
    let mut w = world(Setup::new("你好吗", answer(|_| "a".repeat(57)))).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好吗", TranslationStatus::Failed));
    w.finish().await;

    // The edge itself is kept.
    let mut w = world(Setup::new("你好吗", answer(|_| "a".repeat(56)))).await;
    assert_eq!(say(&mut w, "zh-en").await.translation, TranslationStatus::Applied);
    w.finish().await;
}

#[tokio::test]
async fn an_en_zh_answer_uses_the_default_growth_limit() {
    // 5 characters: 4 * 5 + 32 = 52 is the longest kept.
    let mut w = world(Setup::new("hello", answer(|_| "你".repeat(52)))).await;
    assert_eq!(say(&mut w, "en-zh").await.translation, TranslationStatus::Applied);
    w.finish().await;
    let mut w = world(Setup::new("hello", answer(|_| "你".repeat(53)))).await;
    let said = say(&mut w, "en-zh").await;
    assert_eq!((said.text.as_str(), said.translation), ("hello", TranslationStatus::Failed));
    w.finish().await;
}

#[tokio::test]
async fn an_empty_answer_and_an_answer_that_is_the_source_are_not_a_translation() {
    let mut w = world(Setup::new("你好世界", answer(|_| " \n".into()))).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Failed), "an empty answer is a failure");
    w.finish().await;
    let mut w = world(Setup::new("你好世界", answer(|text| text.to_string()))).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Skipped), "the model had nothing to translate");
    w.finish().await;
}

// ---------------------------------------------------------------------------
// The deadline and the budget
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_deadline_grows_with_the_text_and_stops_at_eight_seconds() {
    let mut w = world(Setup::new(&chinese(110), answer(|_| "x".into()))).await;
    say(&mut w, "zh-en").await;
    assert_eq!(w.completion.as_ref().unwrap().calls()[0].deadline_ms, 5400);
    w.finish().await;
    let mut w = world(Setup::new(&chinese(175), answer(|_| "x".into()))).await;
    say(&mut w, "zh-en").await;
    assert_eq!(w.completion.as_ref().unwrap().calls()[0].deadline_ms, 8000);
    w.finish().await;
}

#[tokio::test]
async fn the_deadline_is_never_longer_than_the_final_result_timeout() {
    // 110 characters ask for 5.4 s; the Gateway's own limit for a final result is 2 s, so the service is told 2 s.
    let mut w = world(Setup { speech_final_ms: 2000, ..Setup::new(&chinese(110), answer(|_| "x".into())) }).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!(said.translation, TranslationStatus::Applied);
    assert_eq!(w.completion.as_ref().unwrap().calls()[0].deadline_ms, 2000);
    w.finish().await;
}

#[tokio::test]
async fn a_budget_too_small_for_a_call_skips_the_translation() {
    // A 200 ms limit leaves less than the 250 ms floor: the model is not asked.
    let mut w = world(Setup { speech_final_ms: 200, ..Setup::new("你好世界", answer(|_| "x".into())) }).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Skipped));
    assert!(w.completion.as_ref().unwrap().calls().is_empty());
    w.finish().await;
}

// ---------------------------------------------------------------------------
// A sensitive field
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_sensitive_field_never_starts_voice_so_nothing_reaches_the_model() {
    let mut w = world(Setup::new("你好世界", answer(|_| "x".into()))).await;
    let response = bounded("OpenSession", w.client.open_session(OpenSessionRequest { frontend_id: "test-frontend".into() })).await.expect("OpenSession").into_inner();
    let session = match response.outcome.expect("outcome") {
        open_session_response::Outcome::Result(result) => result.session_id,
        open_session_response::Outcome::Error(error) => panic!("failed to open a session: {error:?}"),
    };
    let _stream = bounded("SessionEvents", w.client.session_events(SessionEventsRequest { session_id: session.clone() })).await.expect("SessionEvents");
    let press = bounded(
        "SpeechPress",
        w.client.speech_press(SpeechPressRequest { session_id: session, speech_engines: Vec::new(), field_kind: pb::InputFieldKind::Sensitive as i32, translate: "zh-en".into() }),
    )
    .await
    .expect("SpeechPress")
    .into_inner();
    assert!(matches!(press.outcome, Some(speech_press_response::Outcome::Error(_))), "voice is refused in a sensitive field");
    assert!(w.completion.as_ref().unwrap().calls().is_empty());
    w.finish().await;
}

// ---------------------------------------------------------------------------
// The status, the counters, the log, and what the records keep
// ---------------------------------------------------------------------------

async fn lifecycle(client: &mut Client) -> pb::LifecycleHooksStatus {
    let mut stream = bounded("WatchStatus", client.watch_status(pb::WatchStatusRequest {})).await.expect("WatchStatus").into_inner();
    let overview = bounded("the first status", stream.message()).await.expect("status stream").expect("a status");
    overview.lifecycle_hooks.expect("the Gateway reports its hooks")
}

#[tokio::test]
async fn the_counters_and_the_switches_reach_the_status() {
    let mut w = world(Setup::new("你好世界", answer(|_| "Hello".into()))).await;
    let before = lifecycle(&mut w.client).await;
    assert!(before.voice_translate_configured && before.voice_translate_active);
    assert_eq!(
        (before.voice_translated_total, before.voice_translate_skipped_total, before.voice_translate_timed_out_total, before.voice_translate_failed_total),
        (0, 0, 0, 0)
    );
    say(&mut w, "zh-en").await;
    say(&mut w, "zh-en").await;
    say(&mut w, "").await; // asked for nothing: not counted
    let after = lifecycle(&mut w.client).await;
    assert_eq!(after.voice_translated_total, 2);
    assert_eq!((after.voice_translate_skipped_total, after.voice_translate_timed_out_total, after.voice_translate_failed_total), (0, 0, 0));
    w.finish().await;

    let mut w = world(Setup { on: false, ..Setup::new("你好世界", answer(|_| "Hello".into())) }).await;
    let off = lifecycle(&mut w.client).await;
    assert!(!off.voice_translate_configured && !off.voice_translate_active);
    w.finish().await;

    let mut w = world(Setup::new("你好世界", Mode::Break)).await;
    say(&mut w, "zh-en").await;
    assert_eq!(lifecycle(&mut w.client).await.voice_translate_failed_total, 1);
    w.finish().await;

    let mut w = world(Setup::new("你好世界", Mode::Refuse)).await;
    say(&mut w, "zh-en").await;
    assert_eq!(lifecycle(&mut w.client).await.voice_translate_skipped_total, 1);
    w.finish().await;

    let mut w = world(Setup::new("你好世界", Mode::Stall(Duration::from_secs(6)))).await;
    say(&mut w, "zh-en").await;
    assert_eq!(lifecycle(&mut w.client).await.voice_translate_timed_out_total, 1);
    w.finish().await;
}

#[tokio::test]
async fn the_decision_log_keeps_the_source_text_and_not_the_translation() {
    use hyper_util::rt::TokioIo;
    use pinshuo_proto::ingest::export_service_client::ExportServiceClient;
    use pinshuo_proto::ingest::{decision_event::Payload, pull_response, PullRequest};
    use tokio::net::UnixStream;
    use tower::service_fn;

    let dir = tempfile::tempdir().unwrap();
    let export = dir.path().join("export.sock");
    let mut w = world(Setup { extra: format!("export_listen = \"unix:{}\"\n", export.display()), ..Setup::new("你好世界", answer(|_| "Hello, world".into())) }).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("Hello, world", TranslationStatus::Applied));

    let path = w.frontend.export_socket_path().expect("the export listener is a Unix socket").to_path_buf();
    let channel = bounded(
        "connect to the export service",
        Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(move |_: tonic::codegen::http::Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path).await.map(TokioIo::new) }
        })),
    )
    .await
    .expect("the export service connects");
    let reply = bounded("Pull", ExportServiceClient::new(channel).pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 100, wait_ms: 0 }))
        .await
        .expect("Pull")
        .into_inner();
    let events = match reply.outcome.expect("a result") {
        pull_response::Outcome::Result(result) => result.events,
        pull_response::Outcome::Error(error) => panic!("the pull must succeed: {error:?}"),
    };
    let decisions: Vec<_> = events.iter().filter_map(|e| if let Some(Payload::Speech(d)) = &e.payload { Some(d) } else { None }).collect();
    assert_eq!(decisions.len(), 1, "one decision for one utterance");
    assert_eq!(decisions[0].text, "你好世界", "the record keeps what was recognized");
    assert!(decisions[0].lanes.iter().all(|lane| lane.text == "你好世界"));
    w.finish().await;
    drop(dir);
}

/// The scenario whose log is read by [`the_log_has_the_status_and_counts_but_not_the_text`]. It does nothing unless that test started it in a child process: the log is the standard error of the process,
/// and the test harness holds back (and keeps for itself) what a test prints, so the only way to read it is to run the test binary again with `--nocapture` and read its standard error.
#[test]
fn the_log_scenario() {
    if std::env::var_os(LOG_CHILD).is_none() {
        return;
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        for mode in [answer(|_| LOG_ANSWER.to_string()), Mode::Break, Mode::Stall(Duration::from_secs(6))] {
            let mut w = world(Setup::new(LOG_SOURCE, mode)).await;
            say(&mut w, "zh-en").await;
            w.finish().await;
        }
    });
}

const LOG_CHILD: &str = "PINSHUO_TRANSLATE_LOG_CHILD";
const LOG_SOURCE: &str = "机密原文甲乙丙丁";
const LOG_ANSWER: &str = "SECRET-TRANSLATION-XYZ";

#[test]
fn the_log_has_the_status_and_counts_but_not_the_text() {
    let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args(["--exact", "the_log_scenario", "--nocapture", "--test-threads=1"])
        .env(LOG_CHILD, "1")
        .output()
        .expect("run the scenario");
    assert!(output.status.success(), "the scenario failed:\n{}", String::from_utf8_lossy(&output.stdout));
    let printed = String::from_utf8_lossy(&output.stderr);
    assert!(printed.contains("voice translation: applied, zh-en, 8 chars"), "the status line is there:\n{printed}");
    assert!(printed.contains("voice translation: failed, zh-en, 8 chars"), "{printed}");
    assert!(printed.contains("voice translation: timed out, zh-en, 8 chars"), "{printed}");
    let everything = format!("{printed}{}", String::from_utf8_lossy(&output.stdout));
    assert!(!everything.contains(LOG_SOURCE) && !everything.contains(LOG_ANSWER), "the text must not be logged");
}
