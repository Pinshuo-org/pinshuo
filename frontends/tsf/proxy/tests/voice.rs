//! Voice input through the proxy: the DLL's messages in, the frames it would draw out. Real proxy server and frontend core, a fake Gateway
//! (the core's tests' one, real tonic), a fake microphone, and TCP loopback in place of the named pipe.
#[path = "../../../core/tests/common/fake_gateway.rs"]
mod fake_gateway;

use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use fake_gateway::{FakeGateway, Scripted};
use pinshuo_frontend_core::address::GatewayAddress;
use pinshuo_frontend_core::voice::{AudioSink, Recording};
use pinshuo_proto::client as pb;
use pinshuo_proto::client::session_event::Event;
use pinshuo_tsf_ipc::{read_frame, FromProxy, ToProxy, FEATURE_VOICE, PROTOCOL_VERSION};
use pinshuo_tsf_proxy::audio::Microphone;
use pinshuo_tsf_proxy::controller::default_symbol_source;
use pinshuo_tsf_proxy::gateway::TonicGateway;
use pinshuo_tsf_proxy::server::Server;
use pinshuo_tsf_proxy::transport::tcp::TcpTransport;
use pinshuo_tsf_proxy::voice::VoiceSetup;

const ESC: u32 = 0xff1b;

#[derive(Default)]
struct FakeMicrophone {
    started: AtomicUsize,
    running: Arc<AtomicUsize>,
}

struct Running(Arc<AtomicUsize>);

impl Recording for Running {}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Microphone for FakeMicrophone {
    fn start(&self, mut sink: AudioSink) -> Option<Box<dyn Recording>> {
        self.started.fetch_add(1, Ordering::SeqCst);
        self.running.fetch_add(1, Ordering::SeqCst);
        sink(&[1; 640]);
        Some(Box::new(Running(self.running.clone())))
    }
}

struct Env {
    gw: FakeGateway,
    microphone: Arc<FakeMicrophone>,
    stream: TcpStream,
    _server: Server,
}

/// The developer machine's settings must not reach the tests.
fn isolate_config() {
    static DIR: OnceLock<std::path::PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("pinshuo-tsf-voice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["XDG_CONFIG_HOME", "APPDATA", "XDG_RUNTIME_DIR"] {
            std::env::set_var(name, &dir);
        }
        dir
    });
}

impl Env {
    fn new(features: u32) -> Env {
        isolate_config();
        let gw = FakeGateway::start_loopback().expect("fake gateway");
        let target = gw.target().to_string();
        let microphone = Arc::new(FakeMicrophone::default());
        let listener = TcpTransport::bind_loopback().unwrap();
        let addr = listener.local_addr();
        let pinyin = Arc::new(TonicGateway::connect(&target, Duration::from_millis(700)).unwrap());
        let setup = VoiceSetup { address: GatewayAddress { target }, microphone: microphone.clone() };
        let server = Server::start_with_voice(listener, pinyin, default_symbol_source(), None, Some(setup));
        let stream = TcpStream::connect(addr).unwrap();
        let mut env = Env { gw, microphone, stream, _server: server };
        env.send(ToProxy::Hello { version: PROTOCOL_VERSION, instance: 1, pid: 1, features });
        let ack = env.read(3000);
        assert_eq!(ack, Some(FromProxy::HelloAck { version: PROTOCOL_VERSION, gateway_ok: true, features }));
        env
    }

    fn send(&mut self, message: ToProxy) {
        self.stream.write_all(&message.encode()).unwrap();
    }

    fn read(&mut self, ms: u64) -> Option<FromProxy> {
        self.stream.set_read_timeout(Some(Duration::from_millis(ms))).unwrap();
        FromProxy::decode(&read_frame(&mut self.stream).ok()?)
    }

    /// Reads pushed frames up to the first that satisfies `found`; returns all of them.
    fn until(&mut self, what: &str, found: impl Fn(&FromProxy) -> bool) -> Vec<FromProxy> {
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(frame) = self.read(200) {
                let done = found(&frame);
                seen.push(frame);
                if done {
                    return seen;
                }
            }
        }
        panic!("never saw {what}: {seen:?}");
    }

    /// A key request: whether it was consumed.
    fn key(&mut self, keysym: u32, probe: bool) -> bool {
        self.send(ToProxy::Key { keysym, mods: 0, release: false, probe });
        match self.until("KeyReply", |f| matches!(f, FromProxy::KeyReply { .. })).last() {
            Some(FromProxy::KeyReply { eaten }) => *eaten,
            _ => unreachable!(),
        }
    }

    fn press_ok(&self) {
        self.gw.open_session.push(Scripted::ok(pb::OpenSessionResponse {
            outcome: Some(pb::open_session_response::Outcome::Result(pb::OpenSessionResult { session_id: "s".into(), protocol_version: 1, ..Default::default() })),
        }));
        self.gw.speech_press.push(Scripted::ok(pb::SpeechPressResponse { outcome: Some(pb::speech_press_response::Outcome::Result(())) }));
        self.gw.speech_release.push(Scripted::ok(pb::SpeechReleaseResponse { outcome: Some(pb::speech_release_response::Outcome::Result(())) }));
    }

    fn press(&mut self) {
        self.press_ok();
        self.send(ToProxy::VoiceKey { down: true, sensitive: false });
        self.until("the press", |f| matches!(f, FromProxy::Voice { active: true, .. }));
    }

    fn event(&self, event: Event) {
        self.gw.push_event(pb::SessionEvent { seq: 0, event: Some(event) });
    }

    fn wait(&self, what: &str, done: impl Fn(&Env) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn recording(&self) -> usize {
        self.microphone.running.load(Ordering::SeqCst)
    }
}

fn status(preedit: &'static str) -> impl Fn(&FromProxy) -> bool {
    move |f| matches!(f, FromProxy::Voice { preedit: p, .. } if p == preedit)
}

fn ended(f: &FromProxy) -> bool {
    matches!(f, FromProxy::Voice { active: false, preedit, .. } if preedit.is_empty())
}

/// The final result and the end of the segment, as the Gateway sends them.
fn finish(env: &Env, text: &str) {
    env.event(Event::FinalResult(pb::SpeechFinal { text: text.into(), decision_seq: 0, translation: 0 }));
    env.event(Event::SpeechPhase(pb::SpeechPhase::Ended as i32));
}

#[test]
fn hold_and_release_records_uploads_and_commits() {
    let mut env = Env::new(FEATURE_VOICE);
    env.press();
    env.until("the listening line", status("正在聆听..."));
    assert_eq!(env.recording(), 1);
    env.send(ToProxy::VoiceKey { down: false, sensitive: false });
    env.until("the recognizing line", status("正在识别..."));
    assert_eq!(env.recording(), 0, "the microphone is off on release");
    assert_eq!(env.gw.uploaded.load(Ordering::SeqCst), 640);
    assert_eq!(env.gw.count("SpeechRelease"), 1);
    assert!(!env.key(b'a' as u32, false), "while recognizing, letters go to the application");
    finish(&env, "你好");
    let seen = env.until("the end", ended);
    assert!(seen.contains(&FromProxy::Commit("你好".into())), "{seen:?}");
}

#[test]
fn a_password_field_records_nothing() {
    let mut env = Env::new(FEATURE_VOICE);
    env.send(ToProxy::VoiceKey { down: true, sensitive: true });
    env.until("the refusal", |f| matches!(f, FromProxy::Voice { active: false, .. }));
    assert_eq!(env.microphone.started.load(Ordering::SeqCst), 0);
    assert_eq!(env.gw.count("SpeechPress") + env.gw.count("OpenSession"), 0);
}

#[test]
fn an_unavailable_gateway_says_so_and_takes_no_key() {
    let mut env = Env::new(FEATURE_VOICE);
    env.send(ToProxy::VoiceKey { down: true, sensitive: false });
    env.until("the refusal", |f| matches!(f, FromProxy::Voice { active: false, .. }));
    env.until("the hint", status("语音不可用"));
    env.until("the hint goes away", status(""));
    assert_eq!(env.recording(), 0);
    assert!(!env.key(ESC, false));
}

#[test]
fn cancel_while_held_and_esc_while_recognizing() {
    let mut env = Env::new(FEATURE_VOICE);
    env.press();
    env.gw.speech_cancel.push(Scripted::ok(Default::default()));
    env.send(ToProxy::VoiceCancel);
    env.until("the end", ended);
    assert_eq!((env.recording(), env.gw.count("SpeechCancel")), (0, 1));

    env.gw.speech_press.push(Scripted::ok(pb::SpeechPressResponse { outcome: Some(pb::speech_press_response::Outcome::Result(())) }));
    env.gw.speech_release.push(Scripted::ok(pb::SpeechReleaseResponse { outcome: Some(pb::speech_release_response::Outcome::Result(())) }));
    env.gw.speech_cancel.push(Scripted::ok(Default::default()));
    env.send(ToProxy::VoiceKey { down: true, sensitive: false });
    env.send(ToProxy::VoiceKey { down: false, sensitive: false });
    assert!(env.key(ESC, true), "Esc is voice's while it is in progress");
    assert_eq!(env.gw.count("SpeechCancel"), 1, "a probe changes nothing");
    assert!(env.key(ESC, false));
    assert_eq!(env.gw.count("SpeechCancel"), 2);
    assert!(!env.key(ESC, false));
}

#[test]
fn the_choice_card_takes_the_keyboard_and_a_digit_picks() {
    let mut env = Env::new(FEATURE_VOICE);
    env.press();
    env.send(ToProxy::VoiceKey { down: false, sensitive: false });
    env.gw.speech_choose.push(Scripted::ok(Default::default()));
    let item = |engine: &str, text: &str| pb::SpeechChoiceItem { engine_ids: vec![engine.into()], text: text.into(), ..Default::default() };
    env.event(Event::SpeechChoice(pb::SpeechChoice { choice_id: 1, items: vec![item("a", "你好"), item("b", "你号")], ..Default::default() }));
    env.until("the card", |f| matches!(f, FromProxy::Voice { choice: true, preedit, .. } if preedit.contains("2 b:你号")));
    assert!(env.key(b'x' as u32, false), "other keys are swallowed while the card is open");
    assert!(env.key(b'2' as u32, true));
    assert_eq!(env.gw.count("SpeechChoose"), 0);
    assert!(env.key(b'2' as u32, false));
    assert_eq!(env.gw.count("SpeechChoose"), 1);
    finish(&env, "你号");
    let seen = env.until("the end", ended);
    assert!(seen.contains(&FromProxy::Commit("你号".into())), "{seen:?}");
}

#[test]
fn focus_out_stops_the_microphone_and_closes_the_session() {
    let mut env = Env::new(FEATURE_VOICE);
    env.press();
    env.gw.close_session.push(Scripted::ok(Default::default()));
    env.send(ToProxy::Focus { focus_in: false });
    env.wait("the session to close", |e| e.gw.count("CloseSession") == 1);
    assert_eq!(env.recording(), 0);
}

#[test]
fn a_lost_connection_stops_the_microphone() {
    let mut env = Env::new(FEATURE_VOICE);
    env.press();
    env.gw.close_session.push(Scripted::ok(Default::default()));
    env.stream.shutdown(std::net::Shutdown::Both).unwrap();
    env.wait("the microphone to stop", |e| e.recording() == 0);
}

#[test]
fn a_dll_without_voice_never_gets_voice_frames() {
    let mut env = Env::new(0);
    env.send(ToProxy::VoiceKey { down: true, sensitive: false });
    env.send(ToProxy::Focus { focus_in: true });
    assert_eq!(env.read(2000), Some(FromProxy::KeyReply { eaten: false }));
    assert_eq!(env.microphone.started.load(Ordering::SeqCst), 0);
}
