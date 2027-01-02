//! Multi-engine speech tests (simultaneous recognition, merging or choosing); run with: `cargo test -p pinshuo-gateway --test client_multi_speech`.
//!
//! The real Gateway frontend plus several fake backends (each giving a different final text); the client takes the full gRPC path over loopback TCP.
//! Covers: identical results merged and shown directly, different results shown as a choice card, MOVE stops the countdown, CONFIRM, automatic pick of the preferred engine when the countdown ends,
//! one lane failing does not affect the others, cancel, out-of-range and expired choice requests, capability status aggregation. Every wait has a bound.

#[allow(dead_code)]
mod common;
use common::GatedFinalizer;

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use pinshuo_backend_fake::{
    start as start_fake_server, FakeConfig, FakeServer, Faults, HealthConfig,
    HealthState as FakeHealth, ListenAddr as FakeListen, SpeechConfig, UtteranceEcho,
};
use pinshuo_gateway::{FrontendListener, FrontendServer, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, close_session_response, open_session_response, session_event, speech_choose_response,
    speech_press_response, speech_release_response, speech_reopen_choice_response, ChooseAction,
    ClientErrorCode, CloseSessionRequest,
    GetCapabilitiesRequest, LaneState, OpenSessionRequest, SessionEventsRequest,
    SpeechCancelRequest, SpeechChooseRequest, SpeechPhase, SpeechPressRequest,
    SpeechReleaseRequest, SpeechReopenChoiceRequest,
};
use pinshuo_proto::Capability as EngineCapability;
use tonic::transport::{Channel, Endpoint};
use tonic::Streaming;

const WAIT: Duration = Duration::from_secs(10);

type Client = ClientServiceClient<Channel>;

async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .unwrap_or_else(|_| panic!("not finished within {WAIT:?}: {what}"))
}

fn speech(text: &str) -> SpeechConfig {
    SpeechConfig {
        final_text: text.to_string(),
        ..SpeechConfig::default()
    }
}

async fn start_fake(speech: SpeechConfig, health: FakeHealth) -> FakeServer {
    let config = FakeConfig {
        capabilities: vec![EngineCapability::Speech],
        speech,
        health: HealthConfig {
            state: health,
            detail: "test-injected".to_string(),
        },
        faults: Faults::default(),
        ..FakeConfig::default()
    };
    let listen = FakeListen::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)));
    bounded("start fake backend", start_fake_server(listen, config))
        .await
        .expect("the fake backend should start")
}

fn port_of(server: &FakeServer) -> u16 {
    let FakeListen::Tcp(addr) = server.addr().clone() else {
        panic!("the loopback TCP listener should return a tcp address");
    };
    addr.port()
}

struct Rig {
    server: FrontendServer,
    client: Client,
    fakes: Vec<FakeServer>,
}

const DEFAULT_WAIT: u64 = u64::MAX;

/// Same as [`rig`], but without a choice countdown: uses the default countdown that scales with the character difference (decisions 0007, 0027).
async fn rig_default_wait(engines: Vec<(&str, SpeechConfig, FakeHealth)>) -> Rig {
    rig_full(engines, DEFAULT_WAIT, 4000, "off", "off", true).await
}

/// `engines`:(id, script, health state), in priority order. `choice_wait_ms` shortens the choice countdown.
async fn rig(engines: Vec<(&str, SpeechConfig, FakeHealth)>, choice_wait_ms: u64) -> Rig {
    rig_with(engines, choice_wait_ms, 4000).await
}

/// Same as [`rig`], but also sets the wait time for a lagging engine (`speech_straggler_wait_ms`).
async fn rig_with(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
) -> Rig {
    // Other tests do not touch the choice history: it is off, so nothing is written to the home directory of whoever runs the tests.
    rig_history(engines, choice_wait_ms, straggler_ms, "off").await
}

/// Same as [`rig_with`], but also sets the choice history file (`speech_history`); "off" disables it.
async fn rig_history(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
    history: &str,
) -> Rig {
    // The vocabulary is also off by default: the vocabulary in the home directory of whoever runs the tests is not read.
    rig_full(engines, choice_wait_ms, straggler_ms, history, "off", true).await
}

/// Same as [`rig_history`], but also sets the vocabulary directory (`vocabulary_dir`) and whether to replace locally (`voice_correction`).
async fn rig_full(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
    history: &str,
    vocabulary: &str,
    correction: bool,
) -> Rig {
    rig_full_extra(engines, choice_wait_ms, straggler_ms, history, vocabulary, correction, "").await
}

/// Same as [`rig_full`]; `extra` is extra lines appended under `[gateway]` (each ending with a newline).
async fn rig_full_extra(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
    history: &str,
    vocabulary: &str,
    correction: bool,
    extra: &str,
) -> Rig {
    rig_finalizing(engines, choice_wait_ms, straggler_ms, history, vocabulary, correction, extra, None).await
}

/// Same as [`rig_full_extra`], with a slow step before every final text is pushed (decision 0066).
#[allow(clippy::too_many_arguments)]
async fn rig_finalizing(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    choice_wait_ms: u64,
    straggler_ms: u64,
    history: &str,
    vocabulary: &str,
    correction: bool,
    extra: &str,
    finalizer: Option<std::sync::Arc<dyn pinshuo_gateway::VoiceFinalizer>>,
) -> Rig {
    // `DEFAULT_WAIT` means this line is not written, so the default countdown that scales with the character difference applies.
    let wait_line = if choice_wait_ms == DEFAULT_WAIT {
        String::new()
    } else {
        format!("speech_choice_wait_ms = {choice_wait_ms}\n")
    };
    let mut text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nspeech_final_timeout_ms = 3000\n\
         {wait_line}speech_straggler_wait_ms = {straggler_ms}\n\
         speech_history = {history:?}\nvocabulary_dir = {vocabulary:?}\nvoice_correction = {correction}\nlexicon_path = \"off\"\n{extra}\
         speech_engines = [{}]\n",
        engines
            .iter()
            .map(|(id, ..)| format!("\"{id}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut fakes = Vec::new();
    for (id, script, health) in engines {
        let fake = start_fake(script, health).await;
        text.push_str(&format!(
            "\n[[backend]]\nid = \"{id}\"\naddress = \"tcp:127.0.0.1:{}\"\n\
             request_timeout_ms = 500\nconnect_timeout_ms = 500\n\
             health_interval_ms = 100\nretry_initial_ms = 50\nretry_max_ms = 200\n",
            port_of(&fake)
        ));
        fakes.push(fake);
    }
    start_text_with(&text, fakes, finalizer).await
}

/// Starts the Gateway and frontend from ready-made config text, and waits until speech is usable.
async fn start_text(text: &str, fakes: Vec<FakeServer>) -> Rig {
    start_text_with(text, fakes, None).await
}

async fn start_text_with(
    text: &str,
    fakes: Vec<FakeServer>,
    finalizer: Option<std::sync::Arc<dyn pinshuo_gateway::VoiceFinalizer>>,
) -> Rig {
    let config = GatewayConfig::from_toml_str(text).expect("the test config should be valid");
    // If export_listen is set in the config (decision 0049), the export service is bound too, as main.rs does.
    let export = config.gateway.export_listen.clone();
    let gateway = bounded("Gateway start", Gateway::start(config))
        .await
        .expect("the Gateway should start");
    let mut listener = bounded(
        "bind frontend loopback port",
        FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)))),
    )
    .await
    .expect("the frontend should bind");
    if let Some(address) = &export {
        listener = bounded("bind export listener", listener.with_export(address)).await.expect("the export listener should bind");
    }
    let addr = listener.local_addr().expect("the TCP listener has an address");
    let server = listener.serve_with(std::sync::Arc::new(gateway), finalizer);
    let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("the endpoint address is valid");
    let channel = bounded("connect to frontend", endpoint.connect())
        .await
        .expect("the frontend should be connectable");
    let mut client = ClientServiceClient::new(channel);
    // Wait until speech is usable.
    let deadline = Instant::now() + WAIT;
    loop {
        let status = speech_status(&mut client).await;
        if status.usable {
            break;
        }
        assert!(Instant::now() < deadline, "speech still unusable: {status:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Rig {
        server,
        client,
        fakes,
    }
}

impl Rig {
    async fn finish(self) {
        for fake in self.fakes {
            bounded("shut down fake backend", fake.shutdown())
                .await
                .expect("the fake backend should shut down");
        }
        bounded("shut down frontend service", self.server.shutdown())
            .await
            .expect("the frontend service should shut down");
    }
}

async fn speech_status(client: &mut Client) -> pb::CapabilityStatus {
    let response = bounded(
        "GetCapabilities",
        client.get_capabilities(GetCapabilitiesRequest {}),
    )
    .await
    .expect("GetCapabilities should succeed")
    .into_inner();
    response
        .capabilities
        .into_iter()
        .find(|status| status.capability == pb::Capability::Speech as i32)
        .expect("speech capability should be present")
}

async fn open(client: &mut Client) -> String {
    let response = bounded(
        "OpenSession",
        client.open_session(OpenSessionRequest {
            frontend_id: "multi-test".to_string(),
        }),
    )
    .await
    .expect("OpenSession transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        open_session_response::Outcome::Result(result) => result.session_id,
        open_session_response::Outcome::Error(error) => panic!("failed to open session: {error:?}"),
    }
}

/// Passes the engine preference (`speech_engines`) on press; an empty slice means no preference.
async fn press_preferring(
    client: &mut Client,
    session: &str,
    engines: &[&str],
) -> Result<(), pb::ClientError> {
    press_translating(client, session, engines, "").await
}

/// [`press_preferring`] that also asks for a translation direction (decision 0066; empty for none).
async fn press_translating(
    client: &mut Client,
    session: &str,
    engines: &[&str],
    translate: &str,
) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechPress",
        client.speech_press(SpeechPressRequest { client_engines: Vec::new(),
            session_id: session.to_string(),
            speech_engines: engines.iter().map(|id| id.to_string()).collect(),
            field_kind: 0,
            translate: translate.to_string(),
            continuous: false,
            client_audio: false,
        }),
    )
    .await
    .expect("transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        speech_press_response::Outcome::Result(()) => Ok(()),
        speech_press_response::Outcome::Error(error) => Err(error),
    }
}

async fn release(client: &mut Client, session: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechRelease",
        client.speech_release(SpeechReleaseRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        speech_release_response::Outcome::Result(()) => Ok(()),
        speech_release_response::Outcome::Error(error) => Err(error),
    }
}

async fn choose(
    client: &mut Client,
    session: &str,
    choice_id: u64,
    action: ChooseAction,
    index: u32,
) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechChoose",
        client.speech_choose(SpeechChooseRequest {
            session_id: session.to_string(),
            choice_id,
            action: action as i32,
            index,
            engine_id: String::new(),
            text: String::new(),
            translate: None,
            forks: Vec::new(),
        }),
    )
    .await
    .expect("transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        speech_choose_response::Outcome::Result(()) => Ok(()),
        speech_choose_response::Outcome::Error(error) => Err(error),
    }
}

/// Reopens the previous choice card (SpeechReopenChoice).
async fn reopen(client: &mut Client, session: &str) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechReopenChoice",
        client.speech_reopen_choice(SpeechReopenChoiceRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        speech_reopen_choice_response::Outcome::Result(()) => Ok(()),
        speech_reopen_choice_response::Outcome::Error(error) => Err(error),
    }
}

async fn cancel(client: &mut Client, session: &str) {
    bounded(
        "SpeechCancel",
        client.speech_cancel(SpeechCancelRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("transport should succeed");
}

/// Taps a lane (PICK_LANE) while recognition is still running.
async fn pick_lane(
    client: &mut Client,
    session: &str,
    engine_id: &str,
) -> Result<(), pb::ClientError> {
    let response = bounded(
        "SpeechChoose(PICK_LANE)",
        client.speech_choose(SpeechChooseRequest {
            session_id: session.to_string(),
            choice_id: 0,
            action: ChooseAction::PickLane as i32,
            index: 0,
            engine_id: engine_id.to_string(),
            text: String::new(),
            translate: None,
            forks: Vec::new(),
        }),
    )
    .await
    .expect("transport should succeed")
    .into_inner();
    match response.outcome.expect("outcome should be present") {
        speech_choose_response::Outcome::Result(()) => Ok(()),
        speech_choose_response::Outcome::Error(error) => Err(error),
    }
}

struct Events {
    stream: Streaming<pb::SessionEvent>,
    last_seq: u64,
    seen: Vec<session_event::Event>,
}

async fn subscribe(client: &mut Client, session: &str) -> Events {
    let stream = bounded(
        "SessionEvents",
        client.session_events(SessionEventsRequest {
            session_id: session.to_string(),
        }),
    )
    .await
    .expect("SessionEvents should start")
    .into_inner();
    Events {
        stream,
        last_seq: 0,
        seen: Vec::new(),
    }
}

impl Events {
    async fn next(&mut self) -> session_event::Event {
        let message = bounded("read event", self.stream.message())
            .await
            .expect("the event stream should not fail")
            .expect("the event stream should not end early");
        assert_eq!(message.seq, self.last_seq + 1, "event sequence numbers must be consecutive");
        self.last_seq = message.seq;
        let event = message.event.expect("the event should have content");
        self.seen.push(event.clone());
        event
    }

    /// Reads events until one matches and returns it; events read on the way are recorded in `seen`.
    async fn until<T>(
        &mut self,
        what: &str,
        pick: impl Fn(&session_event::Event) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            assert!(Instant::now() < deadline, "nothing arrived within {WAIT:?}: {what}");
            let event = self.next().await;
            if let Some(value) = pick(&event) {
                return value;
            }
        }
    }

    async fn choice(&mut self) -> pb::SpeechChoice {
        self.until("SpeechChoice", |event| match event {
            session_event::Event::SpeechChoice(choice) => Some(choice.clone()),
            _ => None,
        })
        .await
    }

    /// The record of the next SpeechLanes (whatever the lane states).
    async fn lanes_record(&mut self) -> Vec<(String, u32, u32)> {
        self.until("SpeechLanes", |event| match event {
            session_event::Event::SpeechLanes(lanes) => Some(record_of(&lanes.record)),
            _ => None,
        })
        .await
    }

    async fn final_text(&mut self) -> String {
        self.final_result().await.text
    }

    /// The whole `SpeechFinal`: the text and the number of the decision it was recorded under (decision 0064 step 9).
    async fn final_result(&mut self) -> pb::SpeechFinal {
        self.until("FinalResult", |event| match event {
            session_event::Event::FinalResult(fin) => Some(fin.clone()),
            _ => None,
        })
        .await
    }

    async fn ended(&mut self) {
        self.until("ENDED", |event| match event {
            session_event::Event::SpeechPhase(phase) if *phase == SpeechPhase::Ended as i32 => {
                Some(())
            }
            _ => None,
        })
        .await
    }

    fn saw_choice(&self) -> bool {
        self.seen
            .iter()
            .any(|event| matches!(event, session_event::Event::SpeechChoice(_)))
    }

    fn saw_final(&self) -> bool {
        self.seen
            .iter()
            .any(|event| matches!(event, session_event::Event::FinalResult(_)))
    }
}

/// Press, speak and release, with the event stream already open.
async fn speak(client: &mut Client, session: &str) {
    speak_preferring(client, session, &[]).await;
}

/// Same as [`speak`], passing the engine preference on press.
async fn speak_preferring(client: &mut Client, session: &str, engines: &[&str]) {
    speak_translating(client, session, engines, "").await;
}

/// Same as [`speak_preferring`], asking for a translation direction.
async fn speak_translating(client: &mut Client, session: &str, engines: &[&str], translate: &str) {
    press_translating(client, session, engines, translate)
        .await
        .expect("press should succeed");
    tokio::time::sleep(Duration::from_millis(150)).await;
    release(client, session).await.expect("release should succeed");
}

/// Waits for a SpeechLanes in which every lane has final text, and returns the engine ids (in order of appearance).
async fn ready_lane_ids(events: &mut Events) -> Vec<String> {
    events
        .until("SpeechLanes with final text on every lane", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if !lanes.lanes.is_empty()
                    && lanes
                        .lanes
                        .iter()
                        .all(|lane| lane.state == LaneState::Ready as i32) =>
            {
                Some(lanes.lanes.iter().map(|lane| lane.engine_id.clone()).collect())
            }
            _ => None,
        })
        .await
}

#[tokio::test]
async fn identical_results_are_merged_without_a_choice() {
    let mut rig = rig(
        vec![
            ("a", speech("你好,世界。"), FakeHealth::Ready),
            ("b", speech("你好世界"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    // Different punctuation does not count as different: after merging, the preferred engine's text is shown directly.
    assert_eq!(events.final_text().await, "你好,世界。");
    events.ended().await;
    assert!(!events.saw_choice(), "identical results should not show a choice card");
    rig.finish().await;
}

#[tokio::test]
async fn lanes_are_reported_for_every_engine_in_configured_order() {
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("甲"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let lanes = events
        .until("SpeechLanes with final text on both lanes", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if lanes.lanes.len() == 2
                    && lanes
                        .lanes
                        .iter()
                        .all(|lane| lane.state == LaneState::Ready as i32) =>
            {
                Some(lanes.clone())
            }
            _ => None,
        })
        .await;
    assert_eq!(lanes.lanes[0].engine_id, "a");
    assert_eq!(lanes.lanes[1].engine_id, "b");
    assert_eq!(lanes.lanes[0].text, "甲");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn different_results_open_a_choice_and_confirm_picks_the_chosen_one() {
    // Config 0: no countdown, wait for the user to confirm.
    let mut rig = rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    assert_eq!(choice.items[0].text, "今天天气很好");
    assert_eq!(choice.items[0].engine_ids, vec!["a".to_string()]);
    assert_eq!(choice.items[1].text, "今天天空很坏");
    assert_eq!(choice.highlight, 0);
    assert_eq!(choice.auto_index, 0);
    assert!(choice.differences >= 1, "should report the differences");
    assert_eq!(choice.countdown_total_ms, 0, "there is no countdown when config is 0");

    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        1,
    )
    .await
    .expect("confirm should succeed");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    // The choice has ended: confirming again must be rejected.
    let error = choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        0,
    )
    .await
    .expect_err("the choice has already ended");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    rig.finish().await;
}

#[tokio::test]
async fn move_highlight_is_echoed_and_out_of_range_is_rejected() {
    let mut rig = rig(
        vec![
            ("a", speech("我想吃苹果"), FakeHealth::Ready),
            ("b", speech("我想吃平果"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;

    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Move,
        1,
    )
    .await
    .expect("move should succeed");
    let moved = events.choice().await;
    assert_eq!(moved.choice_id, choice.choice_id);
    assert_eq!(moved.highlight, 1);

    let error = choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Move,
        9,
    )
    .await
    .expect_err("out-of-range should be rejected");
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);
    let error = choose(
        &mut rig.client,
        &session,
        choice.choice_id + 7,
        ChooseAction::Confirm,
        0,
    )
    .await
    .expect_err("expired choice_id should be rejected");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);

    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        1,
    )
    .await
    .expect("confirm should succeed");
    assert_eq!(events.final_text().await, "我想吃平果");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn countdown_without_input_selects_the_first_engine() {
    let mut rig = rig(
        vec![
            ("a", speech("会议在三点开始"), FakeHealth::Ready),
            ("b", speech("会议在山点开始"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.countdown_total_ms, 300);
    assert!(choice.countdown_ms > 0 && choice.countdown_ms <= 300);
    // No action: when the time is up, the preferred engine (a)'s text is picked automatically.
    assert_eq!(events.final_text().await, "会议在三点开始");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn moving_the_highlight_stops_the_countdown() {
    let mut rig = rig(
        vec![
            ("a", speech("会议在三点开始"), FakeHealth::Ready),
            ("b", speech("会议在山点开始"), FakeHealth::Ready),
        ],
        400,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Move,
        1,
    )
    .await
    .expect("move should succeed");
    let moved = events.choice().await;
    assert_eq!(moved.countdown_ms, 0, "the countdown should stop after the highlight moves");
    // The countdown was 400 ms: even after waiting past it, there should be no result.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(!events.saw_final(), "no automatic choice may be made after the countdown stops");
    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        1,
    )
    .await
    .expect("confirm should succeed");
    assert_eq!(events.final_text().await, "会议在山点开始");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn one_failed_lane_does_not_stop_the_others() {
    // b is unavailable: only a's result, shown directly, with no choice card.
    let mut rig = rig(
        vec![
            ("a", speech("只有一路"), FakeHealth::Ready),
            ("b", speech("不会出现"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    // Stop b's fake backend and wait for the Gateway to notice it is unavailable (speech degraded).
    let b = rig.fakes.pop().expect("there should be two fake backends");
    bounded("shut down b", b.shutdown()).await.expect("should shut down");
    let deadline = Instant::now() + WAIT;
    while speech_status(&mut rig.client).await.state != pb::ServiceState::Degraded as i32 {
        assert!(Instant::now() < deadline, "speech should degrade");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "只有一路");
    events.ended().await;
    assert!(!events.saw_choice());
    rig.finish().await;
}

#[tokio::test]
async fn a_lane_with_no_speech_leaves_the_other_result() {
    let mut rig = rig(
        vec![
            (
                "a",
                SpeechConfig {
                    no_speech: true,
                    ..speech("无")
                },
                FakeHealth::Ready,
            ),
            ("b", speech("另一路听到了"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "另一路听到了");
    events.ended().await;
    rig.finish().await;
}

/// Decision 0070: one engine answers with the id of another recognition (a late result of an earlier one). That lane is dropped and its text never reaches the person;
/// the engine that answered for this recognition (and echoes the right id) is used alone.
#[tokio::test]
async fn a_lane_that_answers_for_another_recognition_is_dropped() {
    let mut rig = rig(
        vec![
            (
                "a",
                SpeechConfig {
                    utterance_echo: UtteranceEcho::Wrong,
                    ..speech("上一句的旧文字")
                },
                FakeHealth::Ready,
            ),
            (
                "b",
                SpeechConfig {
                    utterance_echo: UtteranceEcho::Echo,
                    ..speech("这一句的新文字")
                },
                FakeHealth::Ready,
            ),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "这一句的新文字");
    events.ended().await;
    assert!(!events.saw_choice(), "the dropped lane is not offered as a choice");
    rig.finish().await;
}

/// Engines that echo the right id, and engines that do not echo at all (old backends), are used as before.
#[tokio::test]
async fn lanes_that_echo_the_right_id_or_nothing_still_vote_together() {
    let mut rig = rig(
        vec![
            ("a", SpeechConfig { utterance_echo: UtteranceEcho::Echo, ..speech("北京欢迎你") }, FakeHealth::Ready),
            ("b", speech("北京欢迎你"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "北京欢迎你");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn all_lanes_without_speech_end_as_no_speech() {
    let silent = || SpeechConfig {
        no_speech: true,
        ..speech("无")
    };
    let mut rig = rig(
        vec![
            ("a", silent(), FakeHealth::Ready),
            ("b", silent(), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("NoSpeech", |event| match event {
            session_event::Event::NoSpeech(_) => Some(()),
            _ => None,
        })
        .await;
    events.ended().await;
    assert!(!events.saw_final());
    rig.finish().await;
}

#[tokio::test]
async fn cancel_discards_the_choice_and_frees_every_engine() {
    let mut rig = rig(
        vec![
            ("a", speech("北京欢迎你"), FakeHealth::Ready),
            ("b", speech("背景欢迎你"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let _ = events.choice().await;
    let response = bounded(
        "SpeechCancel",
        rig.client.speech_cancel(SpeechCancelRequest {
            session_id: session.clone(),
        }),
    )
    .await
    .expect("transport should succeed")
    .into_inner();
    assert!(matches!(
        response.outcome,
        Some(pb::speech_cancel_response::Outcome::Result(()))
    ));
    events.ended().await;
    assert!(!events.saw_final(), "nothing may be shown after cancel");

    // Both engines are released: a new segment can start right away.
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        0,
    )
    .await
    .expect("confirm should succeed");
    assert_eq!(events.final_text().await, "北京欢迎你");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn capability_is_available_when_every_configured_engine_is_ready() {
    let mut rig = rig(
        vec![
            ("a", speech("x"), FakeHealth::Ready),
            ("b", speech("x"), FakeHealth::Ready),
            ("c", speech("x"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let status = speech_status(&mut rig.client).await;
    assert_eq!(status.state, pb::ServiceState::Available as i32);
    assert!(status.usable);
    rig.finish().await;
}

#[tokio::test]
async fn three_engines_group_by_text_and_merge_the_equal_ones() {
    let mut rig = rig(
        vec![
            ("a", speech("打开设置页面"), FakeHealth::Ready),
            ("b", speech("打开设置页面。"), FakeHealth::Ready),
            ("c", speech("打开设置点面"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2, "a and b differ only in punctuation, so they should merge into one item");
    let merged = choice
        .items
        .iter()
        .find(|item| item.engine_ids.len() == 2)
        .expect("there should be one item given by both engines");
    assert!(merged.engine_ids.contains(&"a".to_string()));
    assert!(merged.engine_ids.contains(&"b".to_string()));
    choose(
        &mut rig.client,
        &session,
        choice.choice_id,
        ChooseAction::Confirm,
        0,
    )
    .await
    .expect("confirm should succeed");
    events.final_text().await;
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn punctuation_only_results_count_as_no_speech() {
    let mut rig = rig(
        vec![
            ("a", speech("。"), FakeHealth::Ready),
            ("b", speech(" ,"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("NoSpeech", |event| match event {
            session_event::Event::NoSpeech(_) => Some(()),
            _ => None,
        })
        .await;
    events.ended().await;
    assert!(!events.saw_final() && !events.saw_choice());
    rig.finish().await;
}

#[tokio::test]
async fn a_hung_engine_does_not_hold_back_the_others_for_the_whole_timeout() {
    // b never produces a result after release: after the first final result it waits only another 300 ms, not until the 3 s overall timeout.
    let hung = SpeechConfig {
        pending_polls: u32::MAX,
        ..speech("永远不会出现")
    };
    let mut rig = rig_with(
        vec![
            ("a", speech("先到的结果"), FakeHealth::Ready),
            ("b", hung, FakeHealth::Ready),
        ],
        300,
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    let started = Instant::now();
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "先到的结果");
    assert!(
        started.elapsed() < Duration::from_millis(2000),
        "a stuck engine must not drag the result out to the overall timeout, actual {:?}",
        started.elapsed()
    );
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn preference_narrows_the_engines_and_keeps_configured_order() {
    // Config order a, b, c; preference c, a (order does not affect the result). Only a and c are used, in config order.
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Ready),
            ("c", speech("甲"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak_preferring(&mut rig.client, &session, &["c", "a"]).await;
    assert_eq!(ready_lane_ids(&mut events).await, vec!["a", "c"]);
    // a and c give the same result, merged and shown directly; b did not take part, so its "乙" does not appear.
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    assert!(!events.saw_choice(), "the two selected lanes give the same result, so no choice card should appear");
    rig.finish().await;
}

#[tokio::test]
async fn preference_of_one_engine_finishes_without_a_choice() {
    // Two engines configured, the preference selects only b. Only one lane takes part: the result is shown directly, with no choice card, and the segment ends normally.
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak_preferring(&mut rig.client, &session, &["b"]).await;
    assert_eq!(ready_lane_ids(&mut events).await, vec!["b"]);
    assert_eq!(events.final_text().await, "乙");
    events.ended().await;
    assert!(!events.saw_choice(), "no choice card should appear when only one lane is used");
    rig.finish().await;
}

#[tokio::test]
async fn preference_with_no_configured_match_falls_back_to_every_engine() {
    // The preferred zzz is not in the config, so the intersection is empty: the preference is ignored and both lanes are used.
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("甲"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak_preferring(&mut rig.client, &session, &["zzz"]).await;
    assert_eq!(ready_lane_ids(&mut events).await, vec!["a", "b"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn no_preference_uses_every_configured_engine() {
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("甲"), FakeHealth::Ready),
            ("c", speech("甲"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(ready_lane_ids(&mut events).await, vec!["a", "b", "c"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn automatic_pick_takes_the_majority_even_when_the_first_engine_is_in_the_minority() {
    // a (highest priority) alone said 甲; b, c and d all said 乙. The automatic choice is 乙, which has the most votes (decision 0027), not the 甲 that a is on.
    let mut rig = rig(
        vec![
            ("a", speech("今天天空很好"), FakeHealth::Ready),
            ("b", speech("今天天气很好"), FakeHealth::Ready),
            ("c", speech("今天天气很好"), FakeHealth::Ready),
            ("d", speech("今天天气很好"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    assert_eq!(choice.items[0].engine_ids.len(), 3);
    assert_eq!(choice.auto_index, 0, "the majority is at item 0");
    assert_eq!(events.final_text().await, "今天天气很好");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn a_majority_shortens_the_default_countdown() {
    // speech_choice_wait_ms is not set (the default scales with the character difference, 3 to 10 seconds): when a majority agrees it is capped at 1.5 seconds; with no majority it is not shortened.
    let mut rig = rig_default_wait(vec![
        ("a", speech("今天天空很好"), FakeHealth::Ready),
        ("b", speech("今天天气很好"), FakeHealth::Ready),
        ("c", speech("今天天气很好"), FakeHealth::Ready),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.countdown_total_ms, 1500, "2/3 is a majority");
    rig.finish().await;

    let mut rig = rig_default_wait(vec![
        ("a", speech("今天天空很好"), FakeHealth::Ready),
        ("b", speech("今天天气很好"), FakeHealth::Ready),
    ])
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert!(choice.countdown_total_ms >= 3000, "one vote each is not a majority, so no shortening");
    rig.finish().await;
}

#[tokio::test]
async fn automatic_pick_uses_the_first_selected_engine_in_configured_order() {
    // Preference c, b (without a). The two results differ, so when the countdown ends the automatic choice should be b, the highest-priority selected engine, not the unselected a.
    let mut rig = rig(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Ready),
            ("c", speech("丙"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak_preferring(&mut rig.client, &session, &["c", "b"]).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2, "b and c give different results, so two items should appear");
    assert_eq!(events.final_text().await, "乙");
    events.ended().await;
    rig.finish().await;
}


// ---------------------------------------------------------------------------
// Pick-rate records (the bar labelled "选中率 近 90 天" in the UI)
// ---------------------------------------------------------------------------

fn record_of(record: &[pb::EngineRecord]) -> Vec<(String, u32, u32)> {
    record
        .iter()
        .map(|r| (r.engine_id.clone(), r.places, r.won))
        .collect()
}

fn rec(list: &[(&str, u32, u32)]) -> Vec<(String, u32, u32)> {
    list.iter()
        .map(|(id, places, won)| (id.to_string(), *places, *won))
        .collect()
}

/// Waits until the record file has `lines` (the file is written on a background thread, so it does not block the speech flow).
async fn wait_for_lines(path: &std::path::Path, lines: usize) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if text.lines().count() >= lines {
            return text;
        }
        assert!(Instant::now() < deadline, "record file had no {lines} lines within {WAIT:?}: {text:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Test rig with the evaluation corpus turned on (decision 0032).
async fn rig_corpus(engines: Vec<(&str, SpeechConfig, FakeHealth)>, choice_wait_ms: u64, corpus: &str) -> Rig {
    rig_full_extra(engines, choice_wait_ms, 4000, "off", "off", true, &format!("speech_corpus = {corpus:?}\n")).await
}

#[tokio::test]
async fn the_corpus_records_only_what_a_human_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("corpus.jsonl");
    let mut rig = rig_corpus(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    // The choice card has not been confirmed by a person yet: nothing is recorded.
    assert!(!path.exists());
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1).await.expect("confirm should succeed");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    let written = wait_for_lines(&path, 1).await;
    assert!(written.contains("今天天气很好") && written.contains("今天天空很坏"), "each lane's original text is present: {written}");
    let row: serde_json::Value = serde_json::from_str(written.lines().next().unwrap()).unwrap();
    assert_eq!(row["chosen"], serde_json::json!(["b"]));
    assert_eq!(row["text"], "今天天空很坏");
    assert_eq!(row["lanes"].as_array().unwrap().len(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    rig.finish().await;
}

#[tokio::test]
async fn the_corpus_ignores_an_automatic_pick_and_stays_off_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("corpus.jsonl");
    // Turned on, but the countdown picked automatically: not a person's decision, so nothing is recorded.
    let mut with_corpus = rig_corpus(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        150,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut with_corpus.client).await;
    let mut events = subscribe(&mut with_corpus.client, &session).await;
    speak(&mut with_corpus.client, &session).await;
    let _ = events.choice().await;
    assert_eq!(events.final_text().await, "今天天气很好");
    events.ended().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!path.exists(), "automatic choices are not recorded");
    with_corpus.finish().await;

    // Default (speech_corpus not set): nothing is recorded even when a person confirms.
    let mut plain = rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut plain.client).await;
    let mut events = subscribe(&mut plain.client, &session).await;
    speak(&mut plain.client, &session).await;
    let choice = events.choice().await;
    choose(&mut plain.client, &session, choice.choice_id, ChooseAction::Confirm, 0).await.expect("confirm should succeed");
    assert_eq!(events.final_text().await, "今天天气很好");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!path.exists());
    plain.finish().await;
}

#[tokio::test]
async fn a_human_confirm_is_counted_and_shown_on_the_next_lanes_and_choice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut rig = rig_history(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    // First time: there is no history yet, so neither the lanes nor the choice card carry records. A person picked b.
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[]));
    let choice = events.choice().await;
    assert!(choice.record.is_empty());
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect("confirm should succeed");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    let written = wait_for_lines(&path, 1).await;
    assert!(
        !written.contains("天气") && !written.contains("天空"),
        "the record must not contain recognized text: {written}"
    );

    // Second time: one item per configured engine, in config order; the two results differ in two places, and b was picked.
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[("a", 2, 0), ("b", 2, 2)]));
    let choice = events.choice().await;
    assert_eq!(record_of(&choice.record), rec(&[("a", 2, 0), ("b", 2, 2)]));
    rig.finish().await;
}

#[tokio::test]
async fn a_sentence_put_together_from_two_items_credits_each_engine_where_it_was_right() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut rig = rig_history(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    // Neither lane said this sentence: it is committed as it is, and each engine gets the one of the two places it had right.
    speak(&mut rig.client, &session).await;
    events.lanes_record().await;
    let choice = events.choice().await;
    let request = SpeechChooseRequest {
        session_id: session.clone(),
        choice_id: choice.choice_id,
        action: ChooseAction::Confirm as i32,
        index: 0,
        engine_id: String::new(),
        text: "今天天气很坏".to_string(),
        translate: None,
        forks: Vec::new(),
    };
    let response = rig.client.speech_choose(request).await.expect("transport should succeed").into_inner();
    assert_eq!(response.outcome, Some(speech_choose_response::Outcome::Result(())));
    assert_eq!(events.final_text().await, "今天天气很坏");
    events.ended().await;
    wait_for_lines(&path, 1).await;
    // A reopened card brings the sentence back.
    reopen(&mut rig.client, &session).await.expect("reopen should succeed");
    assert_eq!(events.choice().await.composed, "今天天气很坏");
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[("a", 2, 1), ("b", 2, 1)]));
    rig.finish().await;
}

#[tokio::test]
async fn the_countdown_auto_select_is_not_counted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut rig = rig_history(
        vec![
            ("a", speech("会议在三点开始"), FakeHealth::Ready),
            ("b", speech("会议在山点开始"), FakeHealth::Ready),
        ],
        200,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let _ = events.choice().await;
    assert_eq!(events.final_text().await, "会议在三点开始");
    events.ended().await;
    // The background write has had enough time to reach disk: an automatic choice should leave no record at all.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !path.exists() || std::fs::read_to_string(&path).unwrap().trim().is_empty(),
        "an automatic choice does not count as a person's choice"
    );
    rig.finish().await;
}

#[tokio::test]
async fn a_merged_item_counts_every_engine_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut rig = rig_history(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天气很好"), FakeHealth::Ready),
            ("c", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2, "a and b merge into one item");
    assert_eq!(choice.items[0].engine_ids, vec!["a".to_string(), "b".to_string()]);
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("confirm should succeed");
    events.final_text().await;
    events.ended().await;
    wait_for_lines(&path, 1).await;

    speak(&mut rig.client, &session).await;
    assert_eq!(
        events.lanes_record().await,
        rec(&[("a", 2, 2), ("b", 2, 2), ("c", 2, 0)])
    );
    rig.finish().await;
}

#[tokio::test]
async fn damaged_lines_and_lines_older_than_ninety_days_are_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let row = |t: u64, who: &str, won: u32| {
        format!("{{\"v\":2,\"t\":{t},\"engines\":[{{\"who\":\"{who}\",\"places\":1,\"won\":{won}}}]}}")
    };
    let text = [
        "this is not json".to_string(),
        row(now - 91 * 86_400, "a", 1), // outside the window
        row(now - 3600, "a", 1),
        "{\"v\":2,\"t\":".to_string(), // cut off partway
        row(now - 7200, "b", 0),
    ]
    .join("\n");
    std::fs::write(&path, text + "\n").unwrap();
    let mut rig = rig_history(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[("a", 1, 1), ("b", 1, 0)]));
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// Vocabulary: local replacement and ordering (decision 0008)
// ---------------------------------------------------------------------------

/// Creates a vocabulary directory: `terms` goes to `voice-terms/test.txt`,`hotwords` goes to `hotwords/test.txt`.
fn vocabulary_dir(tag: &str, terms: &str, hotwords: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pinshuo-vocab-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("voice-terms")).unwrap();
    std::fs::create_dir_all(dir.join("hotwords")).unwrap();
    std::fs::write(dir.join("voice-terms/test.txt"), terms).unwrap();
    std::fs::write(dir.join("hotwords/test.txt"), hotwords).unwrap();
    dir
}

async fn vocabulary_rig(
    engines: Vec<(&str, SpeechConfig, FakeHealth)>,
    dir: &std::path::Path,
    correction: bool,
) -> Rig {
    rig_full(engines, 300, 4000, "off", dir.to_str().unwrap(), correction).await
}

#[tokio::test]
async fn vocabulary_replacement_makes_differing_results_agree() {
    let dir = vocabulary_dir("agree", "HagiCode | Hegic Code\n", "");
    let mut rig = vocabulary_rig(
        vec![
            ("a", speech("我在用 Hegic Code 写代码"), FakeHealth::Ready),
            ("b", speech("我在用 HagiCode 写代码"), FakeHealth::Ready),
        ],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "我在用 HagiCode 写代码");
    events.ended().await;
    assert!(!events.saw_choice(), "after replacement they are the same, so no choice card should appear");
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn without_the_vocabulary_the_same_results_still_open_a_choice() {
    // Control: with the vocabulary off, the same two texts differ and a choice card must appear.
    let mut rig = rig(
        vec![
            ("a", speech("我在用 Hegic Code 写代码"), FakeHealth::Ready),
            ("b", speech("我在用 HagiCode 写代码"), FakeHealth::Ready),
        ],
        300,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    assert_eq!(choice.items[0].text, "我在用 Hegic Code 写代码", "no vocabulary: keep engine order");
    rig.finish().await;
}

#[tokio::test]
async fn voice_correction_off_leaves_texts_alone() {
    let dir = vocabulary_dir("off", "HagiCode | Hegic Code\n", "");
    let mut rig = vocabulary_rig(
        vec![
            ("a", speech("我在用 Hegic Code 写代码"), FakeHealth::Ready),
            ("b", speech("我在用 HagiCode 写代码"), FakeHealth::Ready),
        ],
        &dir,
        false,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items[0].text, "我在用 Hegic Code 写代码");
    assert_eq!(choice.items[1].text, "我在用 HagiCode 写代码");
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_result_holding_a_term_is_listed_first_but_not_auto_picked() {
    let dir = vocabulary_dir("order", "HagiCode | Hegic Code\n", "");
    let mut rig = vocabulary_rig(
        vec![
            ("a", speech("我用别的工具写代码"), FakeHealth::Ready),
            ("b", speech("我用 HagiCode 写代码"), FakeHealth::Ready),
        ],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    assert_eq!(choice.items[0].text, "我用 HagiCode 写代码", "the item containing the term comes first");
    assert_eq!(choice.items[0].engine_ids, vec!["b"]);
    assert_eq!(
        choice.auto_index, 1,
        "the countdown auto-pick rule is unchanged: the item of the first configured engine (a)"
    );
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_single_engine_final_is_corrected_but_its_drafts_are_not() {
    let dir = vocabulary_dir("single", "HagiCode | Hegic Code\n", "");
    let mut rig = vocabulary_rig(
        vec![("only", speech("我在用 Hegic Code 写代码"), FakeHealth::Ready)],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "我在用 HagiCode 写代码");
    events.ended().await;
    for event in &events.seen {
        if let session_event::Event::Draft(draft) = event {
            assert!(
                !draft.text.contains("HagiCode"),
                "the draft keeps the engine's text, so the UI can show that it was corrected: {}",
                draft.text.chars().count()
            );
        }
    }
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

/// Vocabulary rig with fuzzy pronunciation matching (decision 0036) turned on: hotword `锁文件`.
async fn fuzzy_rig(engines: Vec<(&str, SpeechConfig, FakeHealth)>, dir: &std::path::Path, fuzzy: bool) -> Rig {
    let extra = if fuzzy { "voice_fuzzy_correction = true\n" } else { "" };
    rig_full_extra(engines, 300, 4000, "off", dir.to_str().unwrap(), true, extra).await
}

#[tokio::test]
async fn fuzzy_correction_waits_for_peers_and_fixes_when_engines_disagree() {
    let dir = vocabulary_dir("fuzzy-disagree", "", "锁文件 suowenjian\n");
    let mut rig = fuzzy_rig(
        vec![
            ("a", speech("这个所文件很大"), FakeHealth::Ready),
            ("b", speech("这个锁文件很大"), FakeHealth::Ready),
        ],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "这个锁文件很大");
    events.ended().await;
    assert!(!events.saw_choice(), "after a is changed to the hotword by pronunciation the two lanes match, so no choice card should appear");
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn fuzzy_correction_leaves_a_window_alone_when_the_engines_agree_on_it() {
    // Both lanes write `压缩文件`: on its own it would be changed by pronunciation to `压锁文件`, but with a control present it is not changed.
    let dir = vocabulary_dir("fuzzy-agree", "", "锁文件 suowenjian\n");
    let mut rig = fuzzy_rig(
        vec![
            ("a", speech("打开压缩文件"), FakeHealth::Ready),
            ("b", speech("打开压缩文件"), FakeHealth::Ready),
        ],
        &dir,
        true,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "打开压缩文件");
    events.ended().await;
    assert!(!events.saw_choice());
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn fuzzy_correction_is_off_by_default() {
    let dir = vocabulary_dir("fuzzy-off", "", "锁文件 suowenjian\n");
    let mut rig = fuzzy_rig(
        vec![
            ("a", speech("这个所文件很大"), FakeHealth::Ready),
            ("b", speech("这个锁文件很大"), FakeHealth::Ready),
        ],
        &dir,
        false,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2, "fuzzy matching is off by default, so two different lanes must show a choice card");
    rig.finish().await;
    std::fs::remove_dir_all(dir).ok();
}

fn hung() -> SpeechConfig {
    SpeechConfig {
        pending_polls: u32::MAX,
        ..speech("永远不会出现")
    }
}

#[tokio::test]
async fn picking_a_lane_that_still_has_only_a_draft_uses_the_draft_at_once() {
    // After release, a sends many drafts before its final text; b never has text. Tap a once it has a draft: the draft is shown at once, without waiting for the final result.
    let full = "今天天气很好";
    let a = SpeechConfig {
        pending_polls: 0,
        draft_count: 50,
        ..speech(full)
    };
    let mut rig = rig_with(
        vec![("a", a, FakeHealth::Ready), ("b", hung(), FakeHealth::Ready)],
        0,
        60_000,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("lane a has a draft", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if lanes.lanes.iter().any(|lane| {
                    lane.engine_id == "a"
                        && lane.state == LaneState::Recognizing as i32
                        && !lane.text.is_empty()
                }) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    pick_lane(&mut rig.client, &session, "a")
        .await
        .expect("tap on a should succeed");
    let text = events.final_text().await;
    assert!(!text.is_empty() && full.starts_with(&text), "what is shown should be a's current text, actual {text:?}");
    events.ended().await;
    assert!(!events.saw_choice(), "no choice card should appear after a tap");
    rig.finish().await;
}

#[tokio::test]
async fn picking_a_lane_while_the_key_is_held_is_refused_until_it_has_text() {
    // While held, the engines have no text yet: the tap is rejected, the segment carries on, and releasing still succeeds.
    let mut rig = rig_with(
        vec![
            ("a", speech("甲乙丙"), FakeHealth::Ready),
            ("b", speech("甲乙丁"), FakeHealth::Ready),
        ],
        0,
        60_000,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    press_preferring(&mut rig.client, &session, &[])
        .await
        .expect("press should succeed");
    let error = pick_lane(&mut rig.client, &session, "a")
        .await
        .expect_err("no text yet while held");
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);
    release(&mut rig.client, &session).await.expect("release should succeed");
    let choice = events.choice().await;
    assert_eq!(choice.items.len(), 2);
    rig.finish().await;
}

#[tokio::test]
async fn picking_a_ready_lane_after_release_does_not_wait_for_the_others() {
    // a already has final text and b never produces a result: tapping a shows it at once, without waiting for b or the countdown.
    let mut rig = rig_with(
        vec![
            ("a", speech("先到的结果"), FakeHealth::Ready),
            ("b", hung(), FakeHealth::Ready),
        ],
        0,
        60_000,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("lane a has final text", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if lanes
                    .lanes
                    .iter()
                    .any(|lane| lane.engine_id == "a" && lane.state == LaneState::Ready as i32) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    let started = Instant::now();
    pick_lane(&mut rig.client, &session, "a")
        .await
        .expect("tap on a should succeed");
    assert_eq!(events.final_text().await, "先到的结果");
    events.ended().await;
    assert!(started.elapsed() < Duration::from_secs(5), "should not wait for the lagging lane");
    assert!(!events.saw_choice());
    rig.finish().await;
}

#[tokio::test]
async fn picking_an_empty_or_unknown_lane_is_rejected_and_the_segment_goes_on() {
    let mut rig = rig_with(
        vec![
            ("a", speech("先到的结果"), FakeHealth::Ready),
            ("b", hung(), FakeHealth::Ready),
        ],
        0,
        60_000,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events
        .until("lane a has final text", |event| match event {
            session_event::Event::SpeechLanes(lanes)
                if lanes
                    .lanes
                    .iter()
                    .any(|lane| lane.engine_id == "a" && lane.state == LaneState::Ready as i32) =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    let empty = pick_lane(&mut rig.client, &session, "b")
        .await
        .expect_err("b has no text yet");
    assert_eq!(empty.code, ClientErrorCode::InvalidRequest as i32);
    let unknown = pick_lane(&mut rig.client, &session, "nobody")
        .await
        .expect_err("there is no such lane");
    assert_eq!(unknown.code, ClientErrorCode::InvalidRequest as i32);
    // After the rejection the segment is still going: tapping a still succeeds.
    pick_lane(&mut rig.client, &session, "a")
        .await
        .expect("tap on a should succeed");
    assert_eq!(events.final_text().await, "先到的结果");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn picking_a_lane_is_refused_once_the_choice_card_is_open() {
    let mut rig = rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    let error = pick_lane(&mut rig.client, &session, "a")
        .await
        .expect_err("the choice card has appeared, so choose with the card");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect("the choice card should still be usable");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    rig.finish().await;
}

/// One engine whose results differ from the other's, with no countdown: waits for the user to choose.
async fn disagreeing_rig() -> Rig {
    rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天空很坏"), FakeHealth::Ready),
        ],
        0,
    )
    .await
}

#[tokio::test]
async fn reopen_shows_the_previous_comparison_and_confirm_inserts_the_other_text() {
    let mut rig = disagreeing_rig().await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let first = events.choice().await;
    choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("first confirm");
    assert_eq!(events.final_text().await, "今天天气很好");
    events.ended().await;

    reopen(&mut rig.client, &session).await.expect("reopen should succeed");
    let again = events.choice().await;
    assert!(again.choice_id > first.choice_id, "reopening is a new choice");
    assert_eq!(again.items.len(), 2);
    assert_eq!(again.items[0].text, "今天天气很好");
    assert_eq!(again.items[1].text, "今天天空很坏");
    assert_eq!(again.items[1].engine_ids, vec!["b".to_string()]);
    assert_eq!(again.highlight, 0, "the highlight is on the item picked last time");
    assert_eq!(again.countdown_ms, 0);
    assert_eq!(again.countdown_total_ms, 0, "reopening has no countdown");
    assert_eq!(again.differences, first.differences);

    // The old choice_id has expired.
    let stale = choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect_err("the old choice has already ended");
    assert_eq!(stale.code, ClientErrorCode::UnknownSession as i32);

    choose(&mut rig.client, &session, again.choice_id, ChooseAction::Move, 1)
        .await
        .expect("move the highlight");
    let moved = events.choice().await;
    assert_eq!((moved.choice_id, moved.highlight), (again.choice_id, 1));
    choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect("choose again");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    let done = choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect_err("the reopened choice has already ended");
    assert_eq!(done.code, ClientErrorCode::UnknownSession as i32);

    // Reopen once more: the highlight is on the item picked most recently.
    reopen(&mut rig.client, &session).await.expect("can be reopened repeatedly");
    assert_eq!(events.choice().await.highlight, 1);
    rig.finish().await;
}

#[tokio::test]
async fn reopen_without_a_previous_choice_is_refused() {
    let mut rig = disagreeing_rig().await;
    let session = open(&mut rig.client).await;
    let _events = subscribe(&mut rig.client, &session).await;
    let error = reopen(&mut rig.client, &session).await.expect_err("there is no choice yet");
    assert_eq!(error.code, ClientErrorCode::NoPreviousChoice as i32);
    rig.finish().await;
}

#[tokio::test]
async fn reopen_needs_the_event_stream() {
    let mut rig = disagreeing_rig().await;
    let session = open(&mut rig.client).await;
    let error = reopen(&mut rig.client, &session).await.expect_err("there is no event stream");
    // Without an event stream this is reported before "no previous choice", so the frontend knows to open the stream first.
    assert_eq!(error.code, ClientErrorCode::InvalidRequest as i32);
    rig.finish().await;
}

#[tokio::test]
async fn reopen_ends_the_tap_segment_first_and_cancel_closes_the_card() {
    let mut rig = disagreeing_rig().await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let first = events.choice().await;
    choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("first confirm");
    events.ended().await;

    // The first click of a double-click: the press started a segment and it is not released yet.
    press_preferring(&mut rig.client, &session, &[]).await.expect("press");
    let mark = events.seen.len();
    reopen(&mut rig.client, &session).await.expect("the segment in progress yields");
    let again = events.choice().await;
    let order: Vec<&session_event::Event> = events.seen[mark..].iter().collect();
    let ended_at = order
        .iter()
        .position(|event| matches!(event, session_event::Event::SpeechPhase(p) if *p == SpeechPhase::Ended as i32))
        .expect("the segment in progress should end first");
    let choice_at = order
        .iter()
        .position(|event| matches!(event, session_event::Event::SpeechChoice(_)))
        .expect("the choice card comes next");
    assert!(ended_at < choice_at, "ENDED comes before SpeechChoice");
    // This segment yielded: releasing no longer has any speech to release.
    let release_error = release(&mut rig.client, &session).await.expect_err("there is no speech in progress");
    assert_eq!(release_error.code, ClientErrorCode::NotInSpeech as i32);

    // Esc:SpeechCancel closes the reopened choice card, and nothing is shown.
    cancel(&mut rig.client, &session).await;
    let error = choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect_err("already cancelled");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    assert!(
        !events.seen[mark..]
            .iter()
            .any(|event| matches!(event, session_event::Event::FinalResult(_))),
        "cancel must not show anything"
    );
    // Cancel did not drop the saved choice.
    reopen(&mut rig.client, &session).await.expect("can still reopen after cancel");
    rig.finish().await;
}

#[tokio::test]
async fn reopen_works_in_a_new_session_after_the_old_one_was_closed() {
    // The frontend closes the session when it loses focus and the next key press opens a new one: the last comparison must survive across sessions.
    let mut rig = disagreeing_rig().await;
    let first_session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &first_session).await;
    speak(&mut rig.client, &first_session).await;
    let first = events.choice().await;
    choose(&mut rig.client, &first_session, first.choice_id, ChooseAction::Confirm, 1)
        .await
        .expect("first confirm of the second item");
    assert_eq!(events.final_text().await, "今天天空很坏");
    events.ended().await;
    let closed = bounded(
        "CloseSession",
        rig.client.close_session(CloseSessionRequest {
            session_id: first_session.clone(),
        }),
    )
    .await
    .expect("CloseSession transport should succeed")
    .into_inner();
    assert!(matches!(
        closed.outcome.expect("outcome should be present"),
        close_session_response::Outcome::Result(())
    ));

    let second_session = open(&mut rig.client).await;
    let mut second_events = subscribe(&mut rig.client, &second_session).await;
    reopen(&mut rig.client, &second_session).await.expect("the new session can also reopen");
    let again = second_events.choice().await;
    assert_eq!(again.items.len(), 2);
    assert_eq!(again.items[0].text, "今天天气很好");
    assert_eq!(again.highlight, 1, "the highlight is on the item picked last time");
    choose(&mut rig.client, &second_session, again.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("choose again in the new session");
    assert_eq!(second_events.final_text().await, "今天天气很好");
    second_events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn an_engine_that_is_not_running_is_left_out_of_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    // b was picked before, but it did not start in this segment: it must not appear in the pick-rate bar.
    let row = |who: &str, won: u32| {
        format!("{{\"v\":2,\"t\":{},\"engines\":[{{\"who\":\"{who}\",\"places\":1,\"won\":{won}}}]}}", now - 3600)
    };
    let text = [row("a", 1), row("b", 1), row("c", 0)].join("\n");
    std::fs::write(&path, text + "\n").unwrap();
    let mut rig = rig_history(
        vec![
            ("a", speech("甲"), FakeHealth::Ready),
            ("b", speech("乙"), FakeHealth::Unavailable),
            ("c", speech("丙"), FakeHealth::Ready),
        ],
        0,
        4000,
        path.to_str().unwrap(),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.lanes_record().await, rec(&[("a", 1, 1), ("c", 1, 0)]));
    rig.finish().await;
}

#[tokio::test]
async fn reopen_lists_every_engines_own_result_even_when_they_agreed() {
    // Of the three lanes, a and b agree (they differ by one punctuation mark) and c differs: then they merged into two items, and reopening must show the raw list with one item per lane.
    let mut rig = rig(
        vec![
            ("a", speech("打开设置页面"), FakeHealth::Ready),
            ("b", speech("打开设置页面。"), FakeHealth::Ready),
            ("c", speech("打开设置点面"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let first = events.choice().await;
    assert_eq!(first.items.len(), 2, "at the time a and b merged into one item");
    choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0)
        .await
        .expect("first confirm");
    assert_eq!(events.final_text().await, "打开设置页面");
    events.ended().await;

    reopen(&mut rig.client, &session).await.expect("reopen");
    let again = events.choice().await;
    let engines: Vec<Vec<String>> = again.items.iter().map(|item| item.engine_ids.clone()).collect();
    assert_eq!(
        engines,
        vec![vec!["a".to_string()], vec!["b".to_string()], vec!["c".to_string()]],
        "one item per lane, in engine order, not merged"
    );
    assert_eq!(again.items[1].text, "打开设置页面。");
    assert_eq!(again.highlight, 0, "the highlight is on the lane picked at the time");
    // Pick c instead, in the raw list.
    choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 2)
        .await
        .expect("pick c instead");
    assert_eq!(events.final_text().await, "打开设置点面");
    events.ended().await;
    reopen(&mut rig.client, &session).await.expect("reopen again");
    assert_eq!(events.choice().await.highlight, 2, "the highlight is on the lane picked most recently");
    rig.finish().await;
}

#[tokio::test]
async fn reopen_works_after_every_engine_agreed_and_no_card_was_shown() {
    let mut rig = rig(
        vec![
            ("a", speech("今天天气很好"), FakeHealth::Ready),
            ("b", speech("今天天气很好"), FakeHealth::Ready),
        ],
        0,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "今天天气很好", "when they agree the result is shown directly, with no choice card");
    events.ended().await;

    reopen(&mut rig.client, &session).await.expect("reopen should also work when they agree");
    let again = events.choice().await;
    assert_eq!(again.items.len(), 2);
    assert_eq!(again.items[0].engine_ids, vec!["a".to_string()]);
    assert_eq!(again.items[1].engine_ids, vec!["b".to_string()]);
    assert_eq!(again.differences, 0);
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// A segment in progress meets a registration (decision 0035): the engines used when the segment started do not change before it ends
// ---------------------------------------------------------------------------

/// Frontend with automatic registration: the speech backends are sockets in `dir`, the list is derived from the registry, and it is rescanned every 100 ms.
async fn discovering_rig(dir: &Path, engines: Vec<(&str, SpeechConfig)>) -> Rig {
    let mut fakes = Vec::new();
    for (id, script) in engines {
        fakes.push(start_discovered(dir, id, script).await);
    }
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\ndiscover = {:?}\ndiscover_timeout_ms = 400\n\
         discover_interval_ms = 100\nspeech_final_timeout_ms = 3000\nspeech_straggler_wait_ms = 4000\n\
         speech_choice_wait_ms = 300\nspeech_history = \"off\"\nvocabulary_dir = \"off\"\nvoice_correction = true\nlexicon_path = \"off\"\n",
        dir.display().to_string()
    );
    start_text(&text, fakes).await
}

/// Starts a speech backend in `dir` (socket `<id>.sock`); it is registered later by the periodic rescan.
async fn start_discovered(dir: &Path, id: &str, speech: SpeechConfig) -> FakeServer {
    let config = FakeConfig {
        capabilities: vec![EngineCapability::Speech],
        speech,
        health: HealthConfig {
            state: FakeHealth::Ready,
            detail: "test-injected".to_string(),
        },
        ..FakeConfig::default()
    };
    let listen = FakeListen::Unix(dir.join(format!("{id}.sock")));
    bounded("start fake backend", start_fake_server(listen, config))
        .await
        .expect("the fake backend should start")
}

/// Waits for a few periodic rescans (100 ms apart) so the newly registered backend can connect.
async fn let_scans_run() {
    tokio::time::sleep(Duration::from_millis(900)).await;
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

#[tokio::test]
async fn an_engine_registered_while_the_key_is_held_is_left_out_of_that_segment() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = discovering_rig(dir.path(), vec![("a", speech("甲")), ("b", speech("甲"))]).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press_preferring(&mut rig.client, &session, &[]).await.expect("press should succeed");
    // Register a third engine while held.
    rig.fakes.push(start_discovered(dir.path(), "c", speech("甲")).await);
    let_scans_run().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    release(&mut rig.client, &session).await.expect("release should succeed");

    // This segment has only the two engines from the press, and it ends normally.
    assert_eq!(sorted(ready_lane_ids(&mut events).await), ["a", "b"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;

    // The next press uses all three.
    speak(&mut rig.client, &session).await;
    assert_eq!(sorted(ready_lane_ids(&mut events).await), ["a", "b", "c"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    rig.finish().await;
}

#[tokio::test]
async fn a_single_engine_segment_stays_on_its_engine_when_another_registers_mid_press() {
    let dir = tempfile::tempdir().unwrap();
    let mut rig = discovering_rig(dir.path(), vec![("a", speech("甲"))]).await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;

    press_preferring(&mut rig.client, &session, &[]).await.expect("press should succeed");
    // Register a second engine while held: this segment is still single-engine, and the result comes from a.
    rig.fakes.push(start_discovered(dir.path(), "b", speech("甲")).await);
    let_scans_run().await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    release(&mut rig.client, &session).await.expect("release should succeed");

    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    assert!(!events.saw_choice(), "a single-engine segment should not show a choice card");

    // The next segment uses two engines.
    speak(&mut rig.client, &session).await;
    assert_eq!(sorted(ready_lane_ids(&mut events).await), ["a", "b"]);
    assert_eq!(events.final_text().await, "甲");
    events.ended().await;
    rig.finish().await;
}


/// The speech part of the decision event export (decision 0049): person confirms, countdown auto-pick, lanes agree, lane tapped.
mod export_rpc {
    use super::*;
    use hyper_util::rt::TokioIo;
    use pinshuo_proto::ingest::export_service_client::ExportServiceClient;
    use pinshuo_proto::ingest::{
        decision_event::Payload, pull_response, Correction, CorrectionKind, EngineMissReason, PullRequest, SpeechDecision,
        SpeechMiss, SpeechMissKind, SpeechSelection,
    };
    use tokio::net::UnixStream;
    use tower::service_fn;

    async fn rig_export(engines: Vec<(&str, SpeechConfig, FakeHealth)>, choice_wait_ms: u64, dir: &Path) -> (Rig, ExportServiceClient<Channel>) {
        let extra = format!("export_listen = \"unix:{}\"\n", dir.join("export.sock").display());
        let rig = rig_full_extra(engines, choice_wait_ms, 4000, "off", "off", true, &extra).await;
        let path = rig.server.export_socket_path().expect("the export listener is a Unix socket").to_path_buf();
        let channel = bounded(
            "connect to the export service",
            Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(
                move |_: tonic::codegen::http::Uri| {
                    let path = path.clone();
                    async move { UnixStream::connect(path).await.map(TokioIo::new) }
                },
            )),
        )
        .await
        .expect("should be able to connect to the export service");
        (rig, ExportServiceClient::new(channel))
    }

    /// Pulls at least `count` speech decisions (speech events are buffered asynchronously after the choice is made, but they are recorded in the same task, so they are usually already there).
    async fn speech_events(export: &mut ExportServiceClient<Channel>, count: usize) -> Vec<SpeechDecision> {
        let deadline = Instant::now() + WAIT;
        loop {
            let response = bounded(
                "Pull",
                export.pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 100, wait_ms: 0 }),
            )
            .await
            .expect("transport should succeed")
            .into_inner();
            let Some(pull_response::Outcome::Result(result)) = response.outcome else { panic!("pull should succeed") };
            let found: Vec<SpeechDecision> = result
                .events
                .into_iter()
                .filter_map(|e| match e.payload {
                    Some(Payload::Speech(d)) => Some(d),
                    _ => None,
                })
                .collect();
            if found.len() >= count {
                return found;
            }
            assert!(Instant::now() < deadline, "no {count} speech decisions within {WAIT:?}, found {}", found.len());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Pulls at least `count` speech-miss events (decision 0053), and returns every one found.
    async fn miss_events(export: &mut ExportServiceClient<Channel>, count: usize) -> Vec<SpeechMiss> {
        let deadline = Instant::now() + WAIT;
        loop {
            let found = all_misses(export).await;
            if found.len() >= count {
                return found;
            }
            assert!(Instant::now() < deadline, "no {count} speech-miss events within {WAIT:?}, found {}", found.len());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn all_misses(export: &mut ExportServiceClient<Channel>) -> Vec<SpeechMiss> {
        let response = bounded(
            "Pull",
            export.pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 100, wait_ms: 0 }),
        )
        .await
        .expect("transport should succeed")
        .into_inner();
        let Some(pull_response::Outcome::Result(result)) = response.outcome else { panic!("pull should succeed") };
        result
            .events
            .into_iter()
            .filter_map(|e| match e.payload {
                Some(Payload::SpeechMiss(m)) => Some(m),
                _ => None,
            })
            .collect()
    }

    fn miss_pairs(miss: &SpeechMiss) -> Vec<(&str, i32)> {
        miss.engines.iter().map(|e| (e.engine_id.as_str(), e.reason)).collect()
    }

    fn lane_pairs(decision: &SpeechDecision) -> Vec<(&str, &str)> {
        decision.lanes.iter().map(|l| (l.engine_id.as_str(), l.text.as_str())).collect()
    }

    #[tokio::test]
    async fn a_human_confirm_is_recorded_with_all_lanes_and_the_thinking_time() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", speech("今天天气很好"), FakeHealth::Ready),
                ("b", speech("今天天空很坏"), FakeHealth::Ready),
            ],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let choice = events.choice().await;
        tokio::time::sleep(Duration::from_millis(60)).await;
        choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1).await.expect("confirm should succeed");
        assert_eq!(events.final_text().await, "今天天空很坏");

        let decisions = speech_events(&mut export, 1).await;
        assert_eq!(decisions.len(), 1, "{decisions:?}");
        let d = &decisions[0];
        assert_eq!(d.selection, SpeechSelection::HumanConfirm as i32);
        assert_eq!((d.text.as_str(), d.chosen_engines.as_slice()), ("今天天空很坏", ["b".to_string()].as_slice()));
        assert_eq!(lane_pairs(d), [("a", "今天天气很好"), ("b", "今天天空很坏")]);
        assert!(d.deliberation_ms >= 50, "the person looked for at least 60 ms: {}", d.deliberation_ms);
        rig.finish().await;
    }

    #[tokio::test]
    async fn a_countdown_pick_is_recorded_as_automatic() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", speech("今天天气很好"), FakeHealth::Ready),
                ("b", speech("今天天空很坏"), FakeHealth::Ready),
            ],
            150,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let _ = events.choice().await;
        assert_eq!(events.final_text().await, "今天天气很好");

        let decisions = speech_events(&mut export, 1).await;
        let d = &decisions[0];
        assert_eq!(d.selection, SpeechSelection::AutoCountdown as i32, "not a person's decision, so the label must differ: {d:?}");
        assert_eq!(d.chosen_engines, ["a"]);
        assert_eq!(lane_pairs(d).len(), 2);
        rig.finish().await;
    }

    #[tokio::test]
    async fn lanes_that_agree_are_recorded_as_one_automatic_decision() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", speech("今天天气很好"), FakeHealth::Ready),
                ("b", speech("今天天气很好"), FakeHealth::Ready),
            ],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        assert_eq!(events.final_text().await, "今天天气很好");

        let decisions = speech_events(&mut export, 1).await;
        let d = &decisions[0];
        assert_eq!(d.selection, SpeechSelection::AutoAgreed as i32);
        assert_eq!(lane_pairs(d), [("a", "今天天气很好"), ("b", "今天天气很好")]);
        assert_eq!(d.chosen_engines, ["a", "b"]);
        assert_eq!(d.deliberation_ms, 0);
        rig.finish().await;
    }

    /// Every event in the export buffer, in order.
    async fn all_events(export: &mut ExportServiceClient<Channel>) -> Vec<pinshuo_proto::ingest::DecisionEvent> {
        let response = bounded("Pull", export.pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 100, wait_ms: 0 }))
            .await
            .expect("transport should succeed")
            .into_inner();
        let Some(pull_response::Outcome::Result(result)) = response.outcome else { panic!("pull should succeed") };
        result.events
    }

    async fn report_outcome(rig: &mut Rig, session: &str, kind: pb::SpeechOutcomeKind, decision_seq: u64) {
        bounded(
            "SpeechOutcome",
            rig.client.speech_outcome(pb::SpeechOutcomeRequest { session_id: session.to_string(), kind: kind as i32, decision_seq }),
        )
        .await
        .expect("SpeechOutcome transport must succeed");
    }

    fn corrections(events: &[pinshuo_proto::ingest::DecisionEvent]) -> Vec<Correction> {
        events
            .iter()
            .filter_map(|e| match &e.payload {
                Some(Payload::Correction(c)) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    // Decision 0064 step 9: `SpeechFinal` carries the number of the decision, the frontend hands it back with `Undone`, and the export gets a correction pointing at that decision.
    #[tokio::test]
    async fn a_voice_undo_is_exported_as_a_correction_pointing_at_the_decision_its_final_carried() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![("a", speech("今天天气很好"), FakeHealth::Ready), ("b", speech("今天天气很好"), FakeHealth::Ready)],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let fin = events.final_result().await;
        events.ended().await;
        let decisions = all_events(&mut export).await;
        let decision_seq =
            decisions.iter().find(|e| matches!(e.payload, Some(Payload::Speech(_)))).map(|e| e.seq).expect("the speech decision was recorded");
        assert_eq!(fin.decision_seq, decision_seq, "the final carries the decision's number");

        // Settled is a count and exports nothing.
        report_outcome(&mut rig, &session, pb::SpeechOutcomeKind::Settled, fin.decision_seq).await;
        assert!(corrections(&all_events(&mut export).await).is_empty());

        report_outcome(&mut rig, &session, pb::SpeechOutcomeKind::Undone, fin.decision_seq).await;
        let found = corrections(&all_events(&mut export).await);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].kind, CorrectionKind::UndoneByBackspace as i32);
        assert_eq!(found[0].target_seq, decision_seq);
        assert!(found[0].text.is_empty() && found[0].chosen_engines.is_empty(), "a correction of this kind carries no text");
        rig.finish().await;
    }

    #[tokio::test]
    async fn an_undo_that_names_no_speech_decision_exports_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![("a", speech("今天天气很好"), FakeHealth::Ready), ("b", speech("今天天气很好"), FakeHealth::Ready)],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let fin = events.final_result().await;
        events.ended().await;
        // No number, a number never given out, and a number that is a decision of another kind (the first correction itself).
        report_outcome(&mut rig, &session, pb::SpeechOutcomeKind::Undone, 0).await;
        report_outcome(&mut rig, &session, pb::SpeechOutcomeKind::Undone, 9_999).await;
        assert!(corrections(&all_events(&mut export).await).is_empty());
        report_outcome(&mut rig, &session, pb::SpeechOutcomeKind::Undone, fin.decision_seq).await;
        let correction_seq = all_events(&mut export)
            .await
            .iter()
            .find(|e| matches!(e.payload, Some(Payload::Correction(_))))
            .map(|e| e.seq)
            .expect("the real one was recorded");
        report_outcome(&mut rig, &session, pb::SpeechOutcomeKind::Undone, correction_seq).await;
        assert_eq!(corrections(&all_events(&mut export).await).len(), 1, "a number that is not a speech decision is refused");
        rig.finish().await;
    }

    #[tokio::test]
    async fn a_reopened_card_commits_without_a_new_decision_number() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, _export) = rig_export(
            vec![("a", speech("今天天气很好"), FakeHealth::Ready), ("b", speech("今天天空很坏"), FakeHealth::Ready)],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let first = events.choice().await;
        choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0).await.expect("first confirm");
        assert_ne!(events.final_result().await.decision_seq, 0, "a person's confirmation is a decision");
        events.ended().await;
        reopen(&mut rig.client, &session).await.expect("reopen");
        let again = events.choice().await;
        choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 1).await.expect("pick another");
        assert_eq!(events.final_result().await.decision_seq, 0, "re-choosing corrects the old decision; it is not a new one");
        rig.finish().await;
    }

    #[tokio::test]
    async fn rechoosing_in_a_reopened_card_adds_a_correction_pointing_at_the_original_decision() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", speech("今天天气很好"), FakeHealth::Ready),
                ("b", speech("今天天空很坏"), FakeHealth::Ready),
            ],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let first = events.choice().await;
        choose(&mut rig.client, &session, first.choice_id, ChooseAction::Confirm, 0).await.expect("first confirm");
        assert_eq!(events.final_text().await, "今天天气很好");
        events.ended().await;

        reopen(&mut rig.client, &session).await.expect("reopen");
        let again = events.choice().await;
        // Only moving the highlight is not a decision, so no event is recorded.
        choose(&mut rig.client, &session, again.choice_id, ChooseAction::Move, 1).await.expect("move");
        let _ = events.choice().await;
        choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 1).await.expect("pick another");
        assert_eq!(events.final_text().await, "今天天空很坏");

        let deadline = Instant::now() + WAIT;
        let (original_seq, corrections) = loop {
            let response = bounded(
                "Pull",
                export.pull(PullRequest { boot_id: String::new(), after_seq: 0, max_events: 100, wait_ms: 0 }),
            )
            .await
            .expect("transport should succeed")
            .into_inner();
            let Some(pull_response::Outcome::Result(result)) = response.outcome else { panic!("pull should succeed") };
            let original = result.events.iter().find(|e| matches!(e.payload, Some(Payload::Speech(_)))).map(|e| e.seq);
            let corrections: Vec<Correction> = result
                .events
                .iter()
                .filter_map(|e| match &e.payload {
                    Some(Payload::Correction(c)) => Some(c.clone()),
                    _ => None,
                })
                .collect();
            if let (Some(seq), false) = (original, corrections.is_empty()) {
                break (seq, corrections);
            }
            assert!(Instant::now() < deadline, "no correction event within {WAIT:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(corrections.len(), 1, "{corrections:?}");
        let c = &corrections[0];
        assert_eq!(c.kind, CorrectionKind::Rechosen as i32);
        assert_eq!(c.target_seq, original_seq);
        assert_eq!((c.text.as_str(), c.chosen_engines.as_slice()), ("今天天空很坏", ["b".to_string()].as_slice()));
        rig.finish().await;
    }

    #[tokio::test]
    async fn an_engine_that_heard_nothing_is_recorded_as_a_partial_miss_next_to_the_decision() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![
                ("a", SpeechConfig { no_speech: true, ..speech("无") }, FakeHealth::Ready),
                ("b", speech("另一路听到了"), FakeHealth::Ready),
            ],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        assert_eq!(events.final_text().await, "另一路听到了");

        let misses = miss_events(&mut export, 1).await;
        assert_eq!(misses.len(), 1, "{misses:?}");
        assert_eq!(misses[0].kind, SpeechMissKind::Partial as i32);
        assert_eq!(miss_pairs(&misses[0]), [("a", EngineMissReason::NoSpeech as i32)]);
        // The utterance itself still has its own decision, which lists only the engine that gave text.
        let decisions = speech_events(&mut export, 1).await;
        assert_eq!(lane_pairs(&decisions[0]), [("b", "另一路听到了")]);
        rig.finish().await;
    }

    #[tokio::test]
    async fn an_utterance_nobody_heard_is_recorded_with_every_engine() {
        let dir = tempfile::tempdir().unwrap();
        let silent = || SpeechConfig { no_speech: true, ..speech("无") };
        let (mut rig, mut export) = rig_export(
            vec![("a", silent(), FakeHealth::Ready), ("b", silent(), FakeHealth::Ready)],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        events
            .until("NoSpeech", |event| match event {
                session_event::Event::NoSpeech(_) => Some(()),
                _ => None,
            })
            .await;

        let misses = miss_events(&mut export, 1).await;
        assert_eq!(misses[0].kind, SpeechMissKind::NoSpeech as i32);
        let no_speech = EngineMissReason::NoSpeech as i32;
        assert_eq!(miss_pairs(&misses[0]), [("a", no_speech), ("b", no_speech)]);
        rig.finish().await;
    }

    #[tokio::test]
    async fn cancelling_after_release_records_the_engines_that_had_not_answered() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) =
            rig_export(vec![("a", hung(), FakeHealth::Ready), ("b", hung(), FakeHealth::Ready)], 0, dir.path()).await;
        let session = open(&mut rig.client).await;
        let _events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        cancel(&mut rig.client, &session).await;

        let misses = miss_events(&mut export, 1).await;
        assert_eq!(misses[0].kind, SpeechMissKind::Cancelled as i32);
        let pending = EngineMissReason::Pending as i32;
        assert_eq!(miss_pairs(&misses[0]), [("a", pending), ("b", pending)]);
        rig.finish().await;
    }

    #[tokio::test]
    async fn cancelling_while_the_key_is_still_held_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![("a", speech("今天天气很好"), FakeHealth::Ready), ("b", speech("今天天气很好"), FakeHealth::Ready)],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        press_preferring(&mut rig.client, &session, &[]).await.expect("press");
        cancel(&mut rig.client, &session).await;
        events.ended().await;
        // A complete utterance afterwards is a barrier: once its decision is there, an earlier miss event would be there too.
        speak(&mut rig.client, &session).await;
        assert_eq!(events.final_text().await, "今天天气很好");
        let _ = speech_events(&mut export, 1).await;
        assert!(all_misses(&mut export).await.is_empty(), "a change of mind before release is not a miss");
        rig.finish().await;
    }

    #[tokio::test]
    async fn the_key_and_every_engine_are_timed() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(
            vec![("a", speech("今天天气很好"), FakeHealth::Ready), ("b", speech("今天天气很好"), FakeHealth::Ready)],
            0,
            dir.path(),
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await; // holds the key for 150 ms
        assert_eq!(events.final_text().await, "今天天气很好");
        let d = &speech_events(&mut export, 1).await[0];
        assert!((100..2000).contains(&d.hold_ms), "the key was held for about 150 ms: {}", d.hold_ms);
        assert!(d.wait_ms > 0, "recognition takes at least one poll: {d:?}");
        for lane in &d.lanes {
            assert!(lane.answered_ms > 0 && lane.answered_ms <= d.wait_ms, "each engine answered before the summary: {d:?}");
        }
        rig.finish().await;
    }

    #[tokio::test]
    async fn an_engine_that_never_answers_is_a_timeout_and_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) =
            rig_export(vec![("a", speech("今天天气很好"), FakeHealth::Ready), ("b", hung(), FakeHealth::Ready)], 0, dir.path()).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        assert_eq!(events.final_text().await, "今天天气很好");

        let misses = miss_events(&mut export, 1).await;
        assert_eq!(misses[0].kind, SpeechMissKind::Partial as i32);
        assert_eq!(miss_pairs(&misses[0]), [("b", EngineMissReason::Timeout as i32)]);
        assert!(misses[0].wait_ms >= 2500, "the Gateway waited for the final timeout (3 s in this rig): {}", misses[0].wait_ms);
        let d = &speech_events(&mut export, 1).await[0];
        assert_eq!(lane_pairs(d), [("a", "今天天气很好")]);
        assert!(d.lanes[0].answered_ms > 0, "{d:?}");
        rig.finish().await;
    }

    #[tokio::test]
    async fn cancelling_after_release_records_how_long_the_person_waited() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(vec![("a", hung(), FakeHealth::Ready)], 0, dir.path()).await;
        let session = open(&mut rig.client).await;
        let _events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel(&mut rig.client, &session).await;
        let misses = miss_events(&mut export, 1).await;
        assert_eq!(misses[0].kind, SpeechMissKind::Cancelled as i32);
        assert!((100..2000).contains(&misses[0].hold_ms), "{misses:?}");
        assert!(misses[0].wait_ms >= 150, "waited at least the 200 ms sleep: {misses:?}");
        rig.finish().await;
    }

    #[tokio::test]
    async fn a_single_speech_engine_that_heard_nothing_is_recorded_too() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) =
            rig_export(vec![("only", SpeechConfig { no_speech: true, ..speech("无") }, FakeHealth::Ready)], 0, dir.path()).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        events
            .until("NoSpeech", |event| match event {
                session_event::Event::NoSpeech(_) => Some(()),
                _ => None,
            })
            .await;
        let misses = miss_events(&mut export, 1).await;
        assert_eq!(misses[0].kind, SpeechMissKind::NoSpeech as i32);
        assert_eq!(miss_pairs(&misses[0]), [("only", EngineMissReason::NoSpeech as i32)]);
        rig.finish().await;
    }
    #[tokio::test]
    async fn a_single_engine_utterance_carries_its_decision_number_too() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rig, mut export) = rig_export(vec![("only", speech("你好世界"), FakeHealth::Ready)], 0, dir.path()).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let fin = events.final_result().await;
        events.ended().await;
        let decision_seq = all_events(&mut export)
            .await
            .iter()
            .find(|e| matches!(e.payload, Some(Payload::Speech(_))))
            .map(|e| e.seq)
            .expect("the decision was recorded");
        assert_eq!(fin.decision_seq, decision_seq);
        report_outcome(&mut rig, &session, pb::SpeechOutcomeKind::Undone, fin.decision_seq).await;
        let found = corrections(&all_events(&mut export).await);
        assert_eq!(found.iter().map(|c| c.target_seq).collect::<Vec<_>>(), [decision_seq]);
        rig.finish().await;
    }

    /// With `voice_postprocess` on, the decision log keeps the text from before the rules (ADR 0060): the same raw text as the choice card and the lanes.
    /// The committed text is processed; it is not recorded.
    #[tokio::test]
    async fn a_human_confirm_with_postprocess_on_records_the_text_before_the_rules() {
        let dir = tempfile::tempdir().unwrap();
        let extra = format!(
            "export_listen = \"unix:{}\"\nvoice_postprocess = true\n",
            dir.path().join("export.sock").display()
        );
        let mut rig = rig_full_extra(
            vec![
                ("a", speech("用Pinshuo很好"), FakeHealth::Ready),
                ("b", speech("用Pinshuo很坏"), FakeHealth::Ready),
            ],
            0,
            4000,
            "off",
            "off",
            true,
            &extra,
        )
        .await;
        let path = rig.server.export_socket_path().expect("the export listener is a Unix socket").to_path_buf();
        let channel = bounded(
            "connect to the export service",
            Endpoint::from_static("http://[::]:50051").connect_with_connector(service_fn(
                move |_: tonic::codegen::http::Uri| {
                    let path = path.clone();
                    async move { UnixStream::connect(path).await.map(TokioIo::new) }
                },
            )),
        )
        .await
        .expect("should be able to connect to the export service");
        let mut export = ExportServiceClient::new(channel);

        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let choice = events.choice().await;
        assert_eq!(choice.items[0].text, "用Pinshuo很好", "the card keeps the raw text");
        tokio::time::sleep(Duration::from_millis(60)).await;
        // A sentence equal to an item, with where its one fork stands (decision 0091).
        let response = rig
            .client
            .speech_choose(SpeechChooseRequest {
                session_id: session.to_string(),
                choice_id: choice.choice_id,
                action: ChooseAction::Confirm as i32,
                index: 0,
                engine_id: String::new(),
                text: choice.items[0].text.clone(),
                translate: None,
                forks: vec![pb::ForkMark { start: 9, len: 1, by_hand: true, flags: 1 }],
            })
            .await
            .expect("confirm should be answered");
        assert!(!matches!(response.into_inner().outcome, Some(pb::speech_choose_response::Outcome::Error(_))));
        assert_eq!(events.final_text().await, "用 Pinshuo 很好", "the committed text is processed");

        let decisions = speech_events(&mut export, 1).await;
        assert_eq!(decisions.len(), 1, "{decisions:?}");
        let d = &decisions[0];
        assert_eq!(d.text, "用Pinshuo很好", "the decision records the text before the rules");
        assert_eq!(d.forks.iter().map(|f| (f.start, f.len, f.by_hand)).collect::<Vec<_>>(), [(9, 1, true)]);
        assert_eq!(lane_pairs(d), [("a", "用Pinshuo很好"), ("b", "用Pinshuo很坏")]);
        rig.finish().await;
    }
}

// ---------------------------------------------------------------------------
// Voice post-processing (ADR 0060, step 1): the text that reaches SpeechFinal on each path that emits it.
// Each test runs its path twice: with `voice_postprocess` off (the default) the committed text is exactly what the engines and the vocabulary gave;
// with it on, the rules apply. The choice card keeps the raw items either way, and so does the corpus (see `the_corpus_and_the_card_keep_the_raw_text`).
// ---------------------------------------------------------------------------

const POSTPROCESS_OFF: &str = "";
const POSTPROCESS_ON: &str = "voice_postprocess = true\n";

/// Same as [`rig_full_extra`] with the default countdown, no history and no vocabulary; `extra` sets the post-processing switch.
async fn postprocess_rig(engines: Vec<(&str, SpeechConfig, FakeHealth)>, choice_wait_ms: u64, extra: &str) -> Rig {
    rig_full_extra(engines, choice_wait_ms, 4000, "off", "off", true, extra).await
}

#[tokio::test]
async fn single_engine_final_text_follows_the_postprocess_switch() {
    // One engine takes the single-engine path (speech.rs), not the multi-engine one.
    for (extra, expected) in [(POSTPROCESS_OFF, "用Pinshuo测试二零二六年"), (POSTPROCESS_ON, "用 Pinshuo 测试2026年")] {
        let mut rig = postprocess_rig(vec![("a", speech("用Pinshuo测试二零二六年"), FakeHealth::Ready)], 0, extra).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        assert_eq!(events.final_text().await, expected, "switch: {extra:?}");
        events.ended().await;
        rig.finish().await;
    }
}

#[tokio::test]
async fn agreeing_engines_commit_the_processed_text_only_when_the_switch_is_on() {
    for (extra, expected) in [(POSTPROCESS_OFF, "用Pinshuo测试二零二六年"), (POSTPROCESS_ON, "用 Pinshuo 测试2026年")] {
        let mut rig = postprocess_rig(
            vec![
                ("a", speech("用Pinshuo测试二零二六年"), FakeHealth::Ready),
                ("b", speech("用Pinshuo测试二零二六年"), FakeHealth::Ready),
            ],
            0,
            extra,
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        assert_eq!(events.final_text().await, expected, "switch: {extra:?}");
        events.ended().await;
        assert!(!events.saw_choice(), "the engines agreed, so there is no choice card");
        rig.finish().await;
    }
}

#[tokio::test]
async fn countdown_auto_pick_commits_the_processed_text_only_when_the_switch_is_on() {
    for (extra, expected) in [(POSTPROCESS_OFF, "会议在二零二六年三点"), (POSTPROCESS_ON, "会议在2026年三点")] {
        let mut rig = postprocess_rig(
            vec![
                ("a", speech("会议在二零二六年三点"), FakeHealth::Ready),
                ("b", speech("会议在二零二六年山点"), FakeHealth::Ready),
            ],
            300,
            extra,
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let choice = events.choice().await;
        assert_eq!(choice.items[0].text, "会议在二零二六年三点", "the card keeps the raw text");
        // No action: the countdown picks the preferred engine's item.
        assert_eq!(events.final_text().await, expected, "switch: {extra:?}");
        events.ended().await;
        rig.finish().await;
    }
}

#[tokio::test]
async fn confirm_commits_the_processed_text_and_the_card_stays_raw() {
    for (extra, expected) in [(POSTPROCESS_OFF, "用Pinshuo很好"), (POSTPROCESS_ON, "用 Pinshuo 很好")] {
        let mut rig = postprocess_rig(
            vec![
                ("a", speech("用Pinshuo很好"), FakeHealth::Ready),
                ("b", speech("用Pinshuo很坏"), FakeHealth::Ready),
            ],
            0,
            extra,
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let choice = events.choice().await;
        assert_eq!(choice.items[0].text, "用Pinshuo很好", "the card keeps the raw text");
        choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 0).await.expect("confirm should succeed");
        assert_eq!(events.final_text().await, expected, "switch: {extra:?}");
        events.ended().await;
        rig.finish().await;
    }
}

#[tokio::test]
async fn picking_a_lane_commits_the_processed_text_only_when_the_switch_is_on() {
    for (extra, expected) in [(POSTPROCESS_OFF, "先到的Pinshuo结果"), (POSTPROCESS_ON, "先到的 Pinshuo 结果")] {
        // a already has final text and b never answers; the long straggler wait keeps the choice card from appearing first.
        let mut rig = rig_full_extra(
            vec![("a", speech("先到的Pinshuo结果"), FakeHealth::Ready), ("b", hung(), FakeHealth::Ready)],
            0,
            60_000,
            "off",
            "off",
            true,
            extra,
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        events
            .until("lane a has final text", |event| match event {
                session_event::Event::SpeechLanes(lanes)
                    if lanes.lanes.iter().any(|lane| lane.engine_id == "a" && lane.state == LaneState::Ready as i32) =>
                {
                    Some(())
                }
                _ => None,
            })
            .await;
        pick_lane(&mut rig.client, &session, "a").await.expect("tap on a should succeed");
        assert_eq!(events.final_text().await, expected, "switch: {extra:?}");
        events.ended().await;
        rig.finish().await;
    }
}

#[tokio::test]
async fn reopened_card_confirm_commits_the_processed_text_only_when_the_switch_is_on() {
    for (extra, first, second) in [
        (POSTPROCESS_OFF, "用Pinshuo很好", "用Pinshuo很坏"),
        (POSTPROCESS_ON, "用 Pinshuo 很好", "用 Pinshuo 很坏"),
    ] {
        let mut rig = postprocess_rig(
            vec![
                ("a", speech("用Pinshuo很好"), FakeHealth::Ready),
                ("b", speech("用Pinshuo很坏"), FakeHealth::Ready),
            ],
            0,
            extra,
        )
        .await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak(&mut rig.client, &session).await;
        let choice = events.choice().await;
        choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 0).await.expect("first confirm");
        assert_eq!(events.final_text().await, first, "switch: {extra:?}");
        events.ended().await;

        reopen(&mut rig.client, &session).await.expect("reopen should succeed");
        let again = events.choice().await;
        assert_eq!(again.items[1].text, "用Pinshuo很坏", "the reopened card keeps the raw text");
        choose(&mut rig.client, &session, again.choice_id, ChooseAction::Confirm, 1).await.expect("confirm after reopen");
        assert_eq!(events.final_text().await, second, "switch: {extra:?}");
        events.ended().await;
        rig.finish().await;
    }
}

#[tokio::test]
async fn the_corpus_and_the_card_keep_the_raw_text() {
    // The evaluation corpus compares the merge with the person's choice, in the raw domain: the processed text is not written.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("corpus.jsonl");
    let extra = format!("speech_corpus = {:?}\n{POSTPROCESS_ON}", path.to_str().unwrap());
    let mut rig = rig_full_extra(
        vec![
            ("a", speech("用Pinshuo很好"), FakeHealth::Ready),
            ("b", speech("用Pinshuo很坏"), FakeHealth::Ready),
        ],
        0,
        4000,
        "off",
        "off",
        true,
        &extra,
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    let choice = events.choice().await;
    choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 0).await.expect("confirm should succeed");
    assert_eq!(events.final_text().await, "用 Pinshuo 很好");
    events.ended().await;
    let written = wait_for_lines(&path, 1).await;
    let row: serde_json::Value = serde_json::from_str(written.lines().next().unwrap()).unwrap();
    assert_eq!(row["text"], "用Pinshuo很好");
    rig.finish().await;
}

// ---------------------------------------------------------------------------
// The slow step before a final text is pushed (decision 0066, plan step 1): it runs off the session lock.
//
// A finalizer with a gate stands in for a model. While its gate is shut the utterance waits inside `finalize`; the tests check, for each place that pushes a final text,
// that the session is still served during the wait, that the text is committed after it, and that a cancel, a closed session or a lost event stream during the wait ends the utterance
// without a stale `SpeechFinal`. The lifecycle outcome of each way out (`Cancelled`, `Lost`) is not visible at the Gateway's edge; those moves are the ones the lifecycle table
// already has for a segment that has not reached `Finalizing`, and a rejected move is a `debug_assert` in these (debug) test builds.
// ---------------------------------------------------------------------------

use std::sync::Arc;

/// Where in the multi-engine path the final text is pushed.
#[derive(Clone, Copy, Debug)]
enum Site {
    /// The engines agree: merged and pushed at once (`try_finish`).
    Merged,
    /// The choice card ran out of time and took the automatic pick (`countdown_task`).
    Countdown,
    /// The person confirmed an item on the card (`choose`).
    Confirm,
    /// The person tapped a lane (`pick_lane`).
    PickLane,
    /// The person confirmed an item on the reopened card (`choose_reopened`).
    Reopened,
}

/// The direction every utterance of `reach_wait` asks for.
const DIRECTION: &str = "zh-en";

const SITES: [Site; 5] = [Site::Merged, Site::Countdown, Site::Confirm, Site::PickLane, Site::Reopened];

/// How an utterance leaves the wait without a commit.
#[derive(Clone, Copy, Debug)]
enum Exit {
    /// The person cancels (Esc).
    Cancel,
    /// The session is closed.
    Close,
    /// The frontend drops the event stream (focus loss).
    DropStream,
}

const EXITS: [Exit; 3] = [Exit::Cancel, Exit::Close, Exit::DropStream];

struct Waiting {
    rig: Rig,
    session: String,
    events: Events,
    gate: Arc<GatedFinalizer>,
    /// The text the person committed, before the finalizer.
    text: &'static str,
}

async fn wait_entered(gate: &GatedFinalizer, calls: usize) {
    let deadline = Instant::now() + WAIT;
    while gate.entered() < calls {
        assert!(Instant::now() < deadline, "the finalizer was not called within {WAIT:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Gets a session to the point where `site` has pushed its text into the finalizer and the finalizer is waiting at its gate.
async fn reach_wait(site: Site, gate: Arc<GatedFinalizer>) -> Waiting {
    let dyn_gate: Arc<dyn pinshuo_gateway::VoiceFinalizer> = gate.clone();
    let agree = || vec![("a", speech("你好世界"), FakeHealth::Ready), ("b", speech("你好世界"), FakeHealth::Ready)];
    let differ = || vec![("a", speech("今天天气很好"), FakeHealth::Ready), ("b", speech("今天天空很坏"), FakeHealth::Ready)];
    let build = |engines, choice_wait_ms, straggler_ms| {
        rig_finalizing(engines, choice_wait_ms, straggler_ms, "off", "off", true, "", Some(dyn_gate.clone()))
    };
    match site {
        Site::Merged => {
            let mut rig = build(agree(), 300, 4000).await;
            let session = open(&mut rig.client).await;
            let events = subscribe(&mut rig.client, &session).await;
            speak_translating(&mut rig.client, &session, &[], DIRECTION).await;
            wait_entered(&gate, 1).await;
            Waiting { rig, session, events, gate, text: "你好世界" }
        }
        Site::Countdown => {
            let mut rig = build(differ(), 200, 4000).await;
            let session = open(&mut rig.client).await;
            let mut events = subscribe(&mut rig.client, &session).await;
            speak_translating(&mut rig.client, &session, &[], DIRECTION).await;
            events.choice().await;
            wait_entered(&gate, 1).await;
            Waiting { rig, session, events, gate, text: "今天天气很好" }
        }
        Site::Confirm => {
            let mut rig = build(differ(), 0, 4000).await;
            let session = open(&mut rig.client).await;
            let mut events = subscribe(&mut rig.client, &session).await;
            speak_translating(&mut rig.client, &session, &[], DIRECTION).await;
            let choice = events.choice().await;
            choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 1).await.expect("confirm");
            wait_entered(&gate, 1).await;
            Waiting { rig, session, events, gate, text: "今天天空很坏" }
        }
        Site::PickLane => {
            let mut rig = build(vec![("a", speech("先到的结果"), FakeHealth::Ready), ("b", hung(), FakeHealth::Ready)], 0, 60_000).await;
            let session = open(&mut rig.client).await;
            let mut events = subscribe(&mut rig.client, &session).await;
            speak_translating(&mut rig.client, &session, &[], DIRECTION).await;
            events
                .until("lane a has final text", |event| match event {
                    session_event::Event::SpeechLanes(lanes)
                        if lanes.lanes.iter().any(|lane| lane.engine_id == "a" && lane.state == LaneState::Ready as i32) =>
                    {
                        Some(())
                    }
                    _ => None,
                })
                .await;
            pick_lane(&mut rig.client, &session, "a").await.expect("tap");
            wait_entered(&gate, 1).await;
            Waiting { rig, session, events, gate, text: "先到的结果" }
        }
        Site::Reopened => {
            // The first utterance goes through with the gate open, so there is a choice to reopen; then the gate is shut for the confirm on the reopened card.
            gate.open();
            let mut rig = build(differ(), 0, 4000).await;
            let session = open(&mut rig.client).await;
            let mut events = subscribe(&mut rig.client, &session).await;
            speak_translating(&mut rig.client, &session, &[], DIRECTION).await;
            let choice = events.choice().await;
            choose(&mut rig.client, &session, choice.choice_id, ChooseAction::Confirm, 0).await.expect("confirm");
            events.final_text().await;
            events.ended().await;
            gate.shut_again();
            reopen(&mut rig.client, &session).await.expect("reopen");
            let card = events.choice().await;
            choose(&mut rig.client, &session, card.choice_id, ChooseAction::Confirm, 1).await.expect("confirm on the reopened card");
            wait_entered(&gate, 2).await;
            Waiting { rig, session, events, gate, text: "今天天空很坏" }
        }
    }
}

/// Reads events for `span` and fails if a `SpeechFinal` is among them. Returns the events read.
async fn no_final_within(events: &mut Events, span: Duration, label: &str) -> Vec<session_event::Event> {
    let until = Instant::now() + span;
    let mut read = Vec::new();
    while let Ok(message) = tokio::time::timeout(until.saturating_duration_since(Instant::now()), events.stream.message()).await {
        let Some(message) = message.expect("the event stream should not fail") else { break };
        let event = message.event.expect("the event should have content");
        assert!(!matches!(event, session_event::Event::FinalResult(_)), "{label}: a stale SpeechFinal was pushed");
        read.push(event);
    }
    read
}

#[tokio::test]
async fn a_final_text_waits_for_the_finalizer_off_the_lock_and_is_committed_after_it() {
    for site in SITES {
        let mut w = reach_wait(site, GatedFinalizer::shut()).await;
        // The wait is off the lock: the session answers while the finalizer is stuck. These all take the session lock; none of them can be served if it is held.
        // At the reopened card there is no segment, so a press starts a new one: that is a way out, covered by its own test.
        if !matches!(site, Site::Reopened) {
            let again = press_preferring(&mut w.rig.client, &w.session, &[]).await;
            let again = again.expect_err(&format!("{site:?}: a second press must be refused during the wait"));
            assert_eq!(again.code, ClientErrorCode::SpeechInProgress as i32, "{site:?}");
            let released = release(&mut w.rig.client, &w.session).await.expect_err("release during the wait");
            assert_eq!(released.code, ClientErrorCode::NotInSpeech as i32, "{site:?}");
        }
        assert!(w.gate.left() < w.gate.entered(), "{site:?}: the finalizer is still inside its call");
        w.gate.open();
        let text = w.events.final_text().await;
        assert_eq!(text, format!("{}{}", w.text, GatedFinalizer::SUFFIX), "{site:?}");
        w.events.ended().await;
        w.rig.finish().await;
    }
}

#[tokio::test]
async fn the_choice_actions_are_refused_while_the_text_is_being_finalized() {
    // Confirm, tap and countdown must not push a second final text for the same utterance.
    let mut w = reach_wait(Site::Confirm, GatedFinalizer::shut()).await;
    let error = choose(&mut w.rig.client, &w.session, 1, ChooseAction::Confirm, 0).await.expect_err("a second confirm");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    let error = pick_lane(&mut w.rig.client, &w.session, "a").await.expect_err("a tap during the wait");
    assert_eq!(error.code, ClientErrorCode::UnknownSession as i32);
    w.gate.open();
    assert_eq!(w.events.final_text().await, format!("今天天空很坏{}", GatedFinalizer::SUFFIX));
    w.events.ended().await;
    // Exactly one final text came out of this utterance.
    no_final_within(&mut w.events, Duration::from_millis(300), "one final text per utterance").await;
    w.rig.finish().await;
}

#[tokio::test]
async fn a_cancel_a_close_or_a_lost_stream_during_the_wait_pushes_nothing() {
    for site in SITES {
        for exit in EXITS {
            let mut w = reach_wait(site, GatedFinalizer::shut()).await;
            let label = format!("{site:?} / {exit:?}");
            match exit {
                Exit::Cancel => {
                    cancel(&mut w.rig.client, &w.session).await;
                    // A segment ends with ENDED; at the reopened card there is no segment and nothing more to say.
                    if !matches!(site, Site::Reopened) {
                        w.events.ended().await;
                    }
                }
                Exit::Close => {
                    close_session(&mut w.rig.client, &w.session).await;
                }
                Exit::DropStream => {
                    // No new stream yet: with none open the segment, if any, ends as lost.
                    drop(w.events);
                    let deadline = Instant::now() + WAIT;
                    loop {
                        let other = open(&mut w.rig.client).await;
                        let _other_events = subscribe(&mut w.rig.client, &other).await;
                        let freed = press_preferring(&mut w.rig.client, &other, &[]).await.is_ok();
                        if freed {
                            cancel(&mut w.rig.client, &other).await;
                            break;
                        }
                        assert!(Instant::now() < deadline, "{label}: the segment did not end after the stream was dropped");
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    // This new stream only watches what comes next.
                    w.events = subscribe(&mut w.rig.client, &w.session).await;
                }
            }
            // Now let the finalizer return. Its text must not appear anywhere.
            w.gate.open();
            let deadline = Instant::now() + WAIT;
            while w.gate.left() < 1 {
                assert!(Instant::now() < deadline, "{label}: the finalizer did not return");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if !matches!(exit, Exit::Close) {
                no_final_within(&mut w.events, Duration::from_millis(400), &label).await;
            } else {
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            // The engines were freed: a new session can use them.
            let other = open(&mut w.rig.client).await;
            let _other_events = subscribe(&mut w.rig.client, &other).await;
            press_preferring(&mut w.rig.client, &other, &[]).await.unwrap_or_else(|e| panic!("{label}: the engines were not freed: {e:?}"));
            cancel(&mut w.rig.client, &other).await;
            w.rig.finish().await;
        }
    }
}

#[tokio::test]
async fn a_confirm_can_switch_translation_off_and_on_for_that_sentence() {
    // Decision 0090. The gated finalizer wants every utterance, so what it is handed shows the direction that was used.
    for (pressed, sent) in [(DIRECTION, ""), ("", DIRECTION)] {
        let gate = GatedFinalizer::open_gate();
        let dyn_gate: Arc<dyn pinshuo_gateway::VoiceFinalizer> = gate.clone();
        let differ = vec![("a", speech("今天天气很好"), FakeHealth::Ready), ("b", speech("今天天空很坏"), FakeHealth::Ready)];
        let mut rig = rig_finalizing(differ, 0, 4000, "off", "off", true, "", Some(dyn_gate)).await;
        let session = open(&mut rig.client).await;
        let mut events = subscribe(&mut rig.client, &session).await;
        speak_translating(&mut rig.client, &session, &[], pressed).await;
        let choice = events.choice().await;
        assert_eq!(choice.translate, pressed);
        assert!(choice.can_translate);
        let request = SpeechChooseRequest {
            session_id: session.clone(),
            choice_id: choice.choice_id,
            action: ChooseAction::Confirm as i32,
            index: 0,
            engine_id: String::new(),
            text: String::new(),
            translate: Some(sent.to_string()),
            forks: Vec::new(),
        };
        bounded("SpeechChoose", rig.client.speech_choose(request)).await.expect("confirm");
        events.final_text().await;
        assert_eq!(gate.directions(), [sent.to_string()]);
        rig.finish().await;
    }
}

#[tokio::test]
async fn a_new_press_while_a_reopened_confirm_is_being_finalized_drops_that_text() {
    let mut w = reach_wait(Site::Reopened, GatedFinalizer::shut()).await;
    press_preferring(&mut w.rig.client, &w.session, &[]).await.expect("a new press leaves the reopened card");
    w.gate.open();
    let deadline = Instant::now() + WAIT;
    while w.gate.left() < 1 {
        assert!(Instant::now() < deadline, "the finalizer did not return");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    no_final_within(&mut w.events, Duration::from_millis(400), "reopened confirm after a new press").await;
    cancel(&mut w.rig.client, &w.session).await;
    w.rig.finish().await;
}

#[tokio::test]
async fn a_finalizer_that_panics_leaves_the_text_unchanged() {
    let gate = GatedFinalizer::panicking();
    let dyn_gate: Arc<dyn pinshuo_gateway::VoiceFinalizer> = gate.clone();
    let mut rig = rig_finalizing(
        vec![("a", speech("你好世界"), FakeHealth::Ready), ("b", speech("你好世界"), FakeHealth::Ready)],
        300,
        4000,
        "off",
        "off",
        true,
        "",
        Some(dyn_gate),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    assert_eq!(events.final_text().await, "你好世界", "failure is acceptable: the source text is committed");
    events.ended().await;
    rig.finish().await;
}

async fn close_session(client: &mut Client, session: &str) {
    let response = bounded("CloseSession", client.close_session(CloseSessionRequest { session_id: session.to_string() }))
        .await
        .expect("transport should succeed")
        .into_inner();
    match response.outcome.expect("outcome should be present") {
        close_session_response::Outcome::Result(()) => {}
        close_session_response::Outcome::Error(error) => panic!("failed to close the session: {error:?}"),
    }
}

#[tokio::test]
async fn the_direction_of_the_press_reaches_the_finalizer_at_every_site_and_a_reopened_card_uses_its_own() {
    for site in SITES {
        let w = reach_wait(site, GatedFinalizer::shut()).await;
        w.gate.open();
        let mut w = w;
        w.events.final_text().await;
        w.events.ended().await;
        let directions = w.gate.directions();
        // At the reopened card the first utterance went through the finalizer too (gate open), and the confirm on the reopened card is the second call: it asks for the direction stored
        // with the utterance that card belongs to, though no press came with it.
        let expected = if matches!(site, Site::Reopened) { 2 } else { 1 };
        assert_eq!(directions, vec![DIRECTION.to_string(); expected], "{site:?}");
        // The budget is the Gateway's own final-result limit, not more.
        let limit = Duration::from_millis(60_000);
        assert!(w.gate.budgets().iter().all(|budget| *budget > Duration::ZERO && *budget <= limit), "{site:?}: {:?}", w.gate.budgets());
        w.rig.finish().await;
    }
}

#[tokio::test]
async fn an_utterance_that_asks_for_nothing_reaches_the_finalizer_with_no_direction() {
    let gate = GatedFinalizer::open_gate();
    let dyn_gate: Arc<dyn pinshuo_gateway::VoiceFinalizer> = gate.clone();
    let mut rig = rig_finalizing(
        vec![("a", speech("你好世界"), FakeHealth::Ready), ("b", speech("你好世界"), FakeHealth::Ready)],
        300,
        4000,
        "off",
        "off",
        true,
        "",
        Some(dyn_gate),
    )
    .await;
    let session = open(&mut rig.client).await;
    let mut events = subscribe(&mut rig.client, &session).await;
    speak(&mut rig.client, &session).await;
    events.final_text().await;
    events.ended().await;
    assert_eq!(gate.directions(), vec![String::new()]);
    rig.finish().await;
}
