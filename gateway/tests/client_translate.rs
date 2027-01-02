//! Voice translation in the Gateway (decision 0066, plan step 3; online services since decision 0068): `cargo test -p pinshuo-gateway --test client_translate`.
//!
//! The real Gateway frontend service with the real [`Translator`] (wired from the configuration, as the binary does), a fake voice backend (`pinshuo-backend-fake`) and a **fake translation service**: a small
//! HTTP server in this file that speaks the two online interfaces (Azure AI Translator and the free Google endpoint) over loopback, can answer with a function of the text, stall, fail, refuse or answer with
//! something very long, and records every call it gets (the languages, a character count and the Azure headers; never kept anywhere else). Nothing here talks to the internet.
//!
//! The paths that reach the finalizer from the multi-engine and reopened-card sites are covered in `client_multi_speech.rs` (the direction travels with the utterance); this file covers what the translation does.

use std::net::SocketAddr;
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
use pinshuo_proto::Capability as EngineCapability;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tonic::transport::{Channel, Endpoint};

const WAIT: Duration = Duration::from_secs(15);

/// The Azure key the tests put in the key file. It must never reach a log.
const KEY: &str = "KEY-SECRET-123";
const REGION: &str = "testregion";

async fn bounded<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future).await.unwrap_or_else(|_| panic!("not completed within {WAIT:?}: {what}"))
}

// ---------------------------------------------------------------------------
// The fake translation service
// ---------------------------------------------------------------------------

/// What the fake does with a call.
#[derive(Clone)]
enum Mode {
    /// Answers with a function of the text.
    Answer(Arc<dyn Fn(&str) -> String + Send + Sync>),
    /// Waits this long, then answers `"late"`.
    Stall(Duration),
    /// HTTP 500: the service is there and went wrong.
    Break,
    /// HTTP 403: a refusal (a bad key, a blocked address).
    Refuse,
}

fn answer(f: impl Fn(&str) -> String + Send + Sync + 'static) -> Mode {
    Mode::Answer(Arc::new(f))
}

/// What the fake saw of one call: which interface it was, the two language codes, the number of characters of the text and the Azure headers. Not the text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Call {
    provider: &'static str,
    from: String,
    to: String,
    chars: usize,
    key: Option<String>,
    region: Option<String>,
}

struct Completion {
    mode: Mutex<Mode>,
    calls: Mutex<Vec<Call>>,
    count: AtomicUsize,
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
        bounded("stop the translation service", self.task).await.expect("the translation service task must not panic");
    }
}

/// One request as the fake reads it.
struct Request {
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.lines();
    let target = lines.next()?.split_whitespace().nth(1)?.to_string();
    let headers: Vec<(String, String)> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())).collect();
    let length: usize = headers.iter().find(|(k, _)| k == "content-length").and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some(Request { target, headers, body })
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).expect("a valid escape"));
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8(out).expect("UTF-8")
}

fn query_of(target: &str) -> Vec<(String, String)> {
    target.split_once('?').map(|(_, q)| q).unwrap_or("").split('&').filter_map(|pair| pair.split_once('=')).map(|(k, v)| (k.to_string(), percent_decode(v))).collect()
}

async fn handle(mut stream: TcpStream, state: Arc<Completion>) {
    let Some(request) = read_request(&mut stream).await else { return };
    let query = query_of(&request.target);
    let get = |name: &str| query.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default();
    let header = |name: &str| request.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    let (call, text) = if request.target.starts_with("/translate?") {
        let value: serde_json::Value = serde_json::from_slice(&request.body).expect("the body is JSON");
        let text = value[0]["Text"].as_str().expect("one text").to_string();
        assert_eq!(get("api-version"), "3.0");
        (Call { provider: "azure", from: get("from"), to: get("to"), chars: text.chars().count(), key: header("ocp-apim-subscription-key"), region: header("ocp-apim-subscription-region") }, text)
    } else if request.target.starts_with("/translate_a/single?") {
        let text = get("q");
        assert_eq!(get("client"), "gtx");
        (Call { provider: "google", from: get("sl"), to: get("tl"), chars: text.chars().count(), key: None, region: None }, text)
    } else {
        panic!("an unexpected request: {}", request.target)
    };
    let provider = call.provider;
    state.calls.lock().unwrap().push(call);
    state.count.fetch_add(1, Ordering::SeqCst);
    let mode = state.mode.lock().unwrap().clone();
    let render = |translated: &str| -> String {
        if provider == "azure" {
            serde_json::json!([{ "detectedLanguage": { "language": "x", "score": 1.0 }, "translations": [{ "text": translated, "to": "x" }] }]).to_string()
        } else {
            serde_json::json!([[[translated, "source", null, null, 10]], null, "x"]).to_string()
        }
    };
    let (status, body) = match mode {
        Mode::Answer(f) => ("200 OK", render(&f(&text))),
        Mode::Stall(span) => {
            tokio::time::sleep(span).await;
            ("200 OK", render("late"))
        }
        Mode::Break => ("500 Internal Server Error", "{}".to_string()),
        Mode::Refuse => ("403 Forbidden", r#"{"error":{"code":403000,"message":"no"}}"#.to_string()),
    };
    let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Starts the fake on `port` (0 for any) and returns it with the port it got.
async fn start_completion(port: u16, mode: Mode) -> (CompletionServer, u16) {
    let state = Arc::new(Completion { mode: Mutex::new(mode), calls: Mutex::default(), count: AtomicUsize::new(0) });
    let listener = TcpListener::bind(("127.0.0.1", port)).await.expect("bind the translation service");
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(Notify::new());
    let stopped = stop.clone();
    let shared = state.clone();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stopped.notified() => break,
                accepted = listener.accept() => {
                    let (stream, _) = accepted.expect("accept");
                    tokio::spawn(handle(stream, shared.clone()));
                }
            }
        }
    });
    (CompletionServer { state, stop, task }, port)
}

/// A loopback port nothing listens on.
async fn closed_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    listener.local_addr().unwrap().port()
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
    port: u16,
}

struct Setup {
    /// What the voice backend recognizes.
    source: String,
    /// `None`: no service is started (nothing listens on the port).
    mode: Option<Mode>,
    /// `[gateway] voice_translate`.
    on: bool,
    /// `azure` or `google`.
    provider: &'static str,
    /// Azure: whether the key file exists from the start.
    key: bool,
    speech_final_ms: u64,
    extra: String,
}

impl Setup {
    fn new(source: &str, mode: Mode) -> Self {
        Self { source: source.to_string(), mode: Some(mode), on: true, provider: "azure", key: true, speech_final_ms: 10_000, extra: String::new() }
    }

    fn google(self) -> Self {
        Self { provider: "google", ..self }
    }
}

async fn world(setup: Setup) -> World {
    let dir = tempfile::tempdir().expect("temporary directory");
    let key_file = dir.path().join("azure.key");
    if setup.key {
        std::fs::write(&key_file, format!("{KEY}\n")).unwrap();
    }
    let (completion, port) = match setup.mode {
        Some(mode) => {
            let (server, port) = start_completion(0, mode).await;
            (Some(server), port)
        }
        None => (None, closed_port().await),
    };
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
    let translate = if !setup.on {
        String::new()
    } else if setup.provider == "azure" {
        format!(
            "voice_translate = true\nvoice_translate_provider = \"azure\"\nvoice_translate_endpoint = \"http://127.0.0.1:{port}\"\nvoice_translate_azure_key_file = \"{}\"\nvoice_translate_azure_region = \"{REGION}\"\n",
            key_file.display()
        )
    } else {
        format!("voice_translate = true\nvoice_translate_provider = \"google\"\nvoice_translate_endpoint = \"http://127.0.0.1:{port}/translate_a/single\"\n")
    };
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
    World { dir, fake, frontend, client, completion, port }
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
        world.client.speech_press(SpeechPressRequest { client_engines: Vec::new(), session_id: session.clone(), speech_engines: Vec::new(), field_kind: 0, translate: direction.to_string(), continuous: false, client_audio: false }),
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
    assert!(w.completion.as_ref().unwrap().calls().is_empty());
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
// On, with each direction and each service
// ---------------------------------------------------------------------------

#[tokio::test]
async fn zh_en_commits_the_translation_with_azure() {
    let mut w = world(Setup::new("你好世界", answer(|_| "  Hello, world.\n".into()))).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("Hello, world.", TranslationStatus::Applied));
    let calls = w.completion.as_ref().unwrap().calls();
    assert_eq!(
        calls,
        [Call { provider: "azure", from: "zh-Hans".into(), to: "en".into(), chars: 4, key: Some(KEY.into()), region: Some(REGION.into()) }],
        "Azure is asked with its own language codes, the key from the file and the region"
    );
    w.finish().await;
}

#[tokio::test]
async fn zh_en_commits_the_translation_with_google() {
    let mut w = world(Setup::new("你好世界", answer(|_| "Hello, world.".into())).google()).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("Hello, world.", TranslationStatus::Applied));
    assert_eq!(w.completion.as_ref().unwrap().calls(), [Call { provider: "google", from: "zh-CN".into(), to: "en".into(), chars: 4, key: None, region: None }]);
    w.finish().await;
}

#[tokio::test]
async fn en_zh_commits_the_translation_with_both_services() {
    for setup in [Setup::new("hello world", answer(|_| "你好,世界".into())), Setup::new("hello world", answer(|_| "你好,世界".into())).google()] {
        let provider = setup.provider;
        let mut w = world(setup).await;
        let said = say(&mut w, "en-zh").await;
        assert_eq!((said.text.as_str(), said.translation), ("你好,世界", TranslationStatus::Applied), "{provider}");
        let calls = w.completion.as_ref().unwrap().calls();
        assert_eq!((calls[0].from.as_str(), calls[0].to.as_str(), calls[0].chars), ("en", if provider == "azure" { "zh-Hans" } else { "zh-CN" }, 11), "{provider}");
        w.finish().await;
    }
}

#[tokio::test]
async fn the_direction_is_read_per_utterance_and_a_different_one_after_a_change_is_used() {
    let mut w = world(Setup::new("你好世界", answer(|text| format!("<{text}>")))).await;
    assert_eq!(say(&mut w, "zh-en").await.translation, TranslationStatus::Applied);
    assert_eq!(say(&mut w, "").await.translation, TranslationStatus::Unspecified, "off again for the next utterance");
    assert_eq!(say(&mut w, " EN-ZH ").await.translation, TranslationStatus::Applied, "case and spaces are ignored");
    let calls = w.completion.as_ref().unwrap().calls();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].to.as_str(), calls[1].to.as_str()), ("en", "zh-Hans"));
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
async fn a_service_that_breaks_or_refuses_leaves_the_source_text_as_failed() {
    for mode in [Mode::Break, Mode::Refuse] {
        for setup in [Setup::new("你好世界", mode.clone()), Setup::new("你好世界", mode.clone()).google()] {
            let provider = setup.provider;
            let mut w = world(setup).await;
            let said = say(&mut w, "zh-en").await;
            assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Failed), "{provider}");
            assert_eq!(w.completion.as_ref().unwrap().calls().len(), 1, "it was asked");
            w.finish().await;
        }
    }
}

#[tokio::test]
async fn a_service_that_is_not_reachable_leaves_the_source_text_as_skipped_and_the_gateway_starts() {
    // Nothing listens on the port: the Gateway started anyway (nothing is contacted at start), and the utterance is committed as spoken.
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
    // The service starts at the configured place; the Gateway connects on the next utterance.
    let (server, _) = start_completion(w.port, answer(|_| "Hello, world".into())).await;
    w.completion = Some(server);
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("Hello, world", TranslationStatus::Applied));
    w.finish().await;
}

#[tokio::test]
async fn azure_without_a_key_is_skipped_and_never_called_and_a_key_put_in_place_later_is_used() {
    let mut w = world(Setup { key: false, ..Setup::new("你好世界", answer(|_| "Hello, world".into())) }).await;
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Skipped));
    assert!(w.completion.as_ref().unwrap().calls().is_empty(), "without a key nothing is sent");
    std::fs::write(w.dir.path().join("azure.key"), "ANOTHER-KEY\n").unwrap();
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("Hello, world", TranslationStatus::Applied));
    assert_eq!(w.completion.as_ref().unwrap().calls()[0].key.as_deref(), Some("ANOTHER-KEY"), "the key is read again on every call");
    w.finish().await;
}

#[tokio::test]
async fn the_settings_page_alone_switches_translation_on_names_the_service_and_holds_the_key() {
    // Nothing about translation in gateway.toml: only a settings directory for the page to write into (decision 0069).
    let settings = tempfile::tempdir().unwrap();
    let put = |name: &str, text: &str| std::fs::write(settings.path().join(name), text).unwrap();
    let extra = format!("settings_dir = \"{}\"\n", settings.path().display());
    let mut w = world(Setup { on: false, extra, ..Setup::new("你好世界", answer(|_| "Hello, world.".into())) }).await;
    let calls = |w: &World| w.completion.as_ref().unwrap().calls();

    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Unspecified), "nothing is switched on: not asked, not called");
    put("voice-translate-enabled", "on\n");
    assert_eq!(say(&mut w, "zh-en").await.translation, TranslationStatus::Unspecified, "the switch without a named service sends nothing anywhere");
    assert!(calls(&w).is_empty());

    put("voice-translate-provider", "azure\n");
    put("voice-translate-azure-endpoint", &format!("http://127.0.0.1:{}\n", w.port));
    put("voice-translate-azure-region", &format!("{REGION}\n"));
    put("voice-translate-azure-key", "PAGE-KEY\n");
    let said = say(&mut w, "zh-en").await;
    assert_eq!((said.text.as_str(), said.translation), ("Hello, world.", TranslationStatus::Applied), "no restart after the page wrote its files");
    assert_eq!(
        calls(&w),
        [Call { provider: "azure", from: "zh-Hans".into(), to: "en".into(), chars: 4, key: Some("PAGE-KEY".into()), region: Some(REGION.into()) }],
        "the key and the region are the page's"
    );

    put("voice-translate-azure-key", "NEW-KEY\n");
    assert_eq!(say(&mut w, "zh-en").await.translation, TranslationStatus::Applied);
    assert_eq!(calls(&w)[1].key.as_deref(), Some("NEW-KEY"), "a key typed on the page is used for the next utterance");

    put("voice-translate-enabled", "off\n");
    assert_eq!(say(&mut w, "zh-en").await.translation, TranslationStatus::Unspecified, "off on the page is off");
    assert_eq!(calls(&w).len(), 2, "and nothing more was sent");
    w.finish().await;
}

#[tokio::test]
async fn google_needs_no_key() {
    let mut w = world(Setup { key: false, ..Setup::new("你好世界", answer(|_| "Hello".into())).google() }).await;
    assert_eq!(say(&mut w, "zh-en").await.translation, TranslationStatus::Applied);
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
        assert_eq!(w.completion.as_ref().unwrap().calls().len(), 1);
        w.finish().await;
    }
}

#[tokio::test]
async fn a_zh_en_answer_much_longer_than_its_source_is_kept_up_to_eight_times_and_a_runaway_is_not() {
    // The measured case: a 26-character sentence with a 154-character translation (ratio 5.9). A limit of four times would have thrown it away.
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
    assert_eq!((said.text.as_str(), said.translation), ("你好世界", TranslationStatus::Skipped), "the service had nothing to translate");
    w.finish().await;
}

// ---------------------------------------------------------------------------
// The budget
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_budget_too_small_for_a_call_skips_the_translation() {
    // A 200 ms limit leaves less than the 250 ms floor: the service is not asked.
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
async fn a_sensitive_field_never_starts_voice_so_nothing_is_sent() {
    let mut w = world(Setup::new("你好世界", answer(|_| "x".into()))).await;
    let response = bounded("OpenSession", w.client.open_session(OpenSessionRequest { frontend_id: "test-frontend".into() })).await.expect("OpenSession").into_inner();
    let session = match response.outcome.expect("outcome") {
        open_session_response::Outcome::Result(result) => result.session_id,
        open_session_response::Outcome::Error(error) => panic!("failed to open a session: {error:?}"),
    };
    let _stream = bounded("SessionEvents", w.client.session_events(SessionEventsRequest { session_id: session.clone() })).await.expect("SessionEvents");
    let press = bounded(
        "SpeechPress",
        w.client.speech_press(SpeechPressRequest { client_engines: Vec::new(), session_id: session, speech_engines: Vec::new(), field_kind: pb::InputFieldKind::Sensitive as i32, translate: "zh-en".into(), continuous: false, client_audio: false }),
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
    assert_eq!(lifecycle(&mut w.client).await.voice_translate_failed_total, 1);
    w.finish().await;

    let mut w = world(Setup { key: false, ..Setup::new("你好世界", Mode::Refuse) }).await;
    say(&mut w, "zh-en").await;
    assert_eq!(lifecycle(&mut w.client).await.voice_translate_skipped_total, 1, "no key: nothing was tried");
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
    assert!(printed.contains("via azure"), "{printed}");
    assert!(printed.contains("http 500"), "a refusal says the status the service gave:\n{printed}");
    assert!(printed.contains("voice translation: failed, zh-en, 8 chars"), "{printed}");
    assert!(printed.contains("voice translation: timed out, zh-en, 8 chars"), "{printed}");
    let everything = format!("{printed}{}", String::from_utf8_lossy(&output.stdout));
    assert!(!everything.contains(LOG_SOURCE) && !everything.contains(LOG_ANSWER), "the text must not be logged");
    assert!(!everything.contains(KEY), "the key must not be logged");
}
