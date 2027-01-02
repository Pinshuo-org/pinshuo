//! Smoke test against a real backend (decision 0045): `#[ignore]`, run by hand.
//!
//! Environment variables: `PINSHUO_AT_BACKEND` is the unix socket of a real backend that declares `audio-input` (for example a local recognition container started with `--audio-input`),
//! `PINSHUO_AT_RAW` is a raw 16 kHz s16le mono audio file. The capture command uses `cat` in place of the microphone, so the Gateway pushes this file to the backend as "microphone content",
//! then presses, waits a moment, releases, and prints and checks the final recognized text (`PINSHUO_AT_EXPECT` lists comma-separated words, at least one of which must appear, case-insensitive).
//!
//! `PINSHUO_AT_BACKEND=/run/user/1000/pinshuo-at/sensevoice.sock PINSHUO_AT_RAW=/path/speech.raw PINSHUO_AT_EXPECT=hello,weather \
//!  cargo test -p pinshuo-gateway --test real_engine_audio -- --ignored --nocapture`

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_gateway::{FrontendListener, Gateway, GatewayConfig, ListenAddress};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    self as pb, open_session_response, session_event, OpenSessionRequest, SessionEventsRequest, SpeechPhase,
    SpeechPressRequest, SpeechReleaseRequest,
};
use tonic::transport::Endpoint;

#[tokio::test]
#[ignore]
async fn real_backend_recognises_audio_pushed_by_the_gateway() {
    let backend = std::env::var("PINSHUO_AT_BACKEND").expect("PINSHUO_AT_BACKEND");
    let raw = std::env::var("PINSHUO_AT_RAW").expect("PINSHUO_AT_RAW");
    let expect = std::env::var("PINSHUO_AT_EXPECT").unwrap_or_default().to_lowercase();
    let text = format!(
        "[gateway]\nlisten = \"tcp:127.0.0.1:50051\"\nvocabulary_dir = \"off\"\nlexicon_path = \"off\"\n\
         speech_final_timeout_ms = 20000\nspeech_audio_command = [\"sh\", \"-c\", \"cat '{raw}'; exec sleep 60\"]\n\
         [[backend]]\nid = \"real\"\naddress = \"unix:{backend}\"\nrequest_timeout_ms = 5000\nconnect_timeout_ms = 2000\n\
         health_interval_ms = 500\nretry_initial_ms = 100\nretry_max_ms = 500\n"
    );
    let gateway = Gateway::start(GatewayConfig::from_toml_str(&text).expect("config is valid"))
        .await
        .expect("Gateway start");
    let listener = FrontendListener::bind(&ListenAddress::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
        .await
        .expect("bind frontend");
    let addr = listener.local_addr().unwrap();
    let server = listener.serve(Arc::new(gateway));
    let channel = Endpoint::from_shared(format!("http://{addr}")).unwrap().connect().await.unwrap();
    let mut client = ClientServiceClient::new(channel);

    // Wait until the speech capability is usable (the backend must be ready first).
    for _ in 0..200 {
        let caps = client.get_capabilities(pb::GetCapabilitiesRequest {}).await.unwrap().into_inner();
        if caps.capabilities.iter().any(|c| c.capability == pb::Capability::Speech as i32 && c.usable) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let session = match client
        .open_session(OpenSessionRequest { frontend_id: "real-smoke".into() })
        .await
        .unwrap()
        .into_inner()
        .outcome
        .unwrap()
    {
        open_session_response::Outcome::Result(r) => r.session_id,
        open_session_response::Outcome::Error(e) => panic!("{e:?}"),
    };
    let mut events = client
        .session_events(SessionEventsRequest { session_id: session.clone() })
        .await
        .unwrap()
        .into_inner();
    client
        .speech_press(SpeechPressRequest { client_engines: Vec::new(), session_id: session.clone(), speech_engines: Vec::new(), field_kind: 0, translate: String::new(), continuous: false, client_audio: false })
        .await
        .unwrap();
    // Let cat finish feeding the file (the Gateway buffers it and pushes it to the backend), then release.
    tokio::time::sleep(Duration::from_secs(2)).await;
    client.speech_release(SpeechReleaseRequest { session_id: session.clone() }).await.unwrap();

    let mut final_text = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    while tokio::time::Instant::now() < deadline {
        let message = tokio::time::timeout(Duration::from_secs(40), events.message())
            .await
            .expect("event timed out")
            .unwrap()
            .expect("event stream ended");
        match message.event {
            Some(session_event::Event::FinalResult(f)) => final_text = Some(f.text),
            Some(session_event::Event::SpeechPhase(p)) if p == SpeechPhase::Ended as i32 => break,
            _ => {}
        }
    }
    let final_text = final_text.expect("no final result");
    println!("final recognized text: {final_text}");
    if !expect.is_empty() {
        let lower = final_text.to_lowercase();
        assert!(expect.split(',').any(|w| lower.contains(w.trim())), "no expected word in the recognized text: {final_text}");
    }
    let _ = server.shutdown().await;
}
