//! Audio input contract test (decision 0045): `cargo test -p pinshuo-backend-asr --test audio`.
//!
//! Calls the real backend through a gRPC client (loopback TCP); the client plays the Gateway: press, open the `SpeechAudio` stream, push audio, release;
//! the recognition service is replaced by a fake (same JSON-line interface), which records the `speech.audio` bytes received and the event order.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_backend_asr::{Config, Service};
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::engine_service_server::EngineServiceServer;
use pinshuo_proto::engine::speech_audio_in::Msg as In;
use pinshuo_proto::engine::{
    speech_press_response, speech_release_response, AudioFormat, GetCapabilitiesRequest, SpeechAudioChunk,
    SpeechAudioEnd, SpeechAudioIn, SpeechAudioOpen, SpeechPressRequest, SpeechReleaseRequest,
};
use pinshuo_proto::{feature, Capability};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::mpsc;
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::transport::{Channel, Server};
use tonic::Code;

/// What the fake recognition service received.
#[derive(Default)]
struct Seen {
    /// Events in arrival order: "audio" or "release".
    events: Vec<&'static str>,
    pcm: Vec<u8>,
}

fn unbase64(text: &str) -> Vec<u8> {
    let value = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    };
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    for group in bytes.chunks(4) {
        let pad = group.iter().filter(|&&c| c == b'=').count();
        let n = group.iter().fold(0u32, |acc, &c| (acc << 6) | value(c));
        let raw = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&raw[..3 - pad]);
    }
    out
}

fn start_fake(dir: &Path) -> Arc<Mutex<Seen>> {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let listener = UnixListener::bind(dir.join("api.sock")).unwrap();
    let shared = seen.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let seen = shared.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let reply = match value["method"].as_str().unwrap() {
                        "speech.press" => "{\"ok\":true,\"result\":{\"session\":7}}".to_string(),
                        "speech.audio" => {
                            assert_eq!(value["session"], 7);
                            assert!(line.len() < 4096, "a single line must not exceed the service's limit");
                            let data = unbase64(value["params"]["data"].as_str().unwrap());
                            let mut s = seen.lock().unwrap();
                            s.events.push("audio");
                            s.pcm.extend_from_slice(&data);
                            "{\"ok\":true,\"result\":{}}".to_string()
                        }
                        "speech.release" => {
                            seen.lock().unwrap().events.push("release");
                            "{\"ok\":true,\"result\":{}}".to_string()
                        }
                        _ => "{\"ok\":false,\"error\":\"unknown_method\"}".to_string(),
                    };
                    write.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                }
            });
        }
    });
    seen
}

async fn backend(dir: &Path, audio: bool) -> (EngineServiceClient<Channel>, Arc<Mutex<Seen>>) {
    let seen = start_fake(dir);
    let mut config = Config::new("fake", dir.join("api.sock"));
    config.audio_input = audio;
    config.audio_drain_max = Duration::from_secs(2);
    let service = Service::new(config).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        Server::builder()
            .add_service(EngineServiceServer::new(service))
            .serve_with_incoming(TcpListenerStream::new(listener))
            .await
            .unwrap();
    });
    let client = EngineServiceClient::connect(format!("http://{addr}")).await.unwrap();
    (client, seen)
}

async fn press(client: &mut EngineServiceClient<Channel>, id: &str) {
    let r = client
        .speech_press(SpeechPressRequest { session_id: id.into(), ..Default::default() })
        .await
        .unwrap()
        .into_inner();
    assert!(matches!(r.outcome, Some(speech_press_response::Outcome::Result(()))), "{r:?}");
}

async fn release(client: &mut EngineServiceClient<Channel>, id: &str) {
    let r = client
        .speech_release(SpeechReleaseRequest { session_id: id.into() })
        .await
        .unwrap()
        .into_inner();
    assert!(matches!(r.outcome, Some(speech_release_response::Outcome::Result(()))), "{r:?}");
}

fn open(session: &str, start: u64) -> SpeechAudioIn {
    SpeechAudioIn {
        msg: Some(In::Open(SpeechAudioOpen {
            session_id: session.into(),
            format: AudioFormat::PcmS16le16kMono as i32,
            start_offset: start,
        })),
    }
}

fn chunk(offset: u64, pcm: Vec<u8>) -> SpeechAudioIn {
    SpeechAudioIn {
        msg: Some(In::Chunk(SpeechAudioChunk { offset, pcm })),
    }
}

fn end(total: u64) -> SpeechAudioIn {
    SpeechAudioIn {
        msg: Some(In::End(SpeechAudioEnd { total })),
    }
}

#[tokio::test]
async fn declares_audio_input_only_when_enabled_and_never_with_level() {
    let dir = tempfile::tempdir().unwrap();
    let (mut on, _) = backend(dir.path(), true).await;
    let caps = on.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    let has = |c: &pinshuo_proto::engine::GetCapabilitiesResponse, key: &str| c.annotations.contains_key(key);
    assert!(has(&caps, feature::AUDIO_INPUT), "{caps:?}");
    assert!(has(&caps, Capability::Speech.feature_key()), "{caps:?}");
    assert!(!has(&caps, feature::SPEECH_LEVEL), "the level is computed by the Gateway");
    let status = on
        .speech_level(pinshuo_proto::engine::SpeechLevelRequest { session_id: "a".into() })
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::Unimplemented);

    let dir2 = tempfile::tempdir().unwrap();
    let (mut off, _) = backend(dir2.path(), false).await;
    let caps = off.get_capabilities(GetCapabilitiesRequest {}).await.unwrap().into_inner();
    assert!(!has(&caps, feature::AUDIO_INPUT));
    // No --level-command means no level declared: SpeechLevel is UNIMPLEMENTED (consistent with features.md).
    let status = off
        .speech_level(pinshuo_proto::engine::SpeechLevelRequest { session_id: "a".into() })
        .await
        .unwrap_err();
    assert_eq!(status.code(), Code::Unimplemented);
    let (tx, rx) = mpsc::channel(4);
    tx.send(open("a", 0)).await.unwrap();
    let status = off.speech_audio(ReceiverStream::new(rx)).await.unwrap_err();
    assert_eq!(status.code(), Code::Unimplemented);
}

#[test]
fn audio_input_and_level_command_exclude_each_other() {
    let mut config = Config::new("fake", "/tmp/x.sock");
    config.audio_input = true;
    config.level_command = Some(vec!["parec".into()]);
    assert!(config.validate().is_err());
}

#[tokio::test]
async fn pushed_audio_reaches_the_service_in_order_and_before_the_release() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, seen) = backend(dir.path(), true).await;
    press(&mut client, "s1").await;

    let (tx, rx) = mpsc::channel(16);
    let mut out = client.speech_audio(ReceiverStream::new(rx)).await.unwrap().into_inner();
    tx.send(open("s1", 0)).await.unwrap();
    // Out-of-order arrival plus one repeated chunk: the service should receive each part once, in order.
    tx.send(chunk(4, vec![5, 6, 7, 8])).await.unwrap();
    tx.send(chunk(0, vec![1, 2, 3, 4])).await.unwrap();
    tx.send(chunk(4, vec![5, 6, 7, 8])).await.unwrap();
    // One chunk larger than the per-message limit: it must be split.
    let big: Vec<u8> = (0..7000u32).map(|i| (i % 251) as u8).collect();
    tx.send(chunk(8, big.clone())).await.unwrap();
    tx.send(end(8 + 7000)).await.unwrap();

    release(&mut client, "s1").await;
    drop(tx);
    assert!(out.message().await.unwrap().is_none(), "the backend did not ask for a resend, so the stream should end normally");

    let s = seen.lock().unwrap();
    let mut want = vec![1, 2, 3, 4, 5, 6, 7, 8];
    want.extend_from_slice(&big);
    assert_eq!(s.pcm, want);
    assert_eq!(s.events.last(), Some(&"release"));
    assert_eq!(s.events.iter().filter(|e| **e == "release").count(), 1);
    assert!(s.events.iter().filter(|e| **e == "audio").count() >= 3, "a large chunk should be split into several messages");
}

#[tokio::test]
async fn release_waits_for_audio_that_arrives_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, seen) = backend(dir.path(), true).await;
    press(&mut client, "s2").await;
    let (tx, rx) = mpsc::channel(16);
    let _out = client.speech_audio(ReceiverStream::new(rx)).await.unwrap();
    tx.send(open("s2", 0)).await.unwrap();
    tx.send(chunk(0, vec![9; 640])).await.unwrap();

    // Release arrives first; the audio's end arrives 300 ms later: release must wait until the audio has been sent.
    let late = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        tx.send(chunk(640, vec![8; 640])).await.unwrap();
        tx.send(end(1280)).await.unwrap();
        tx
    });
    let started = Instant::now();
    release(&mut client, "s2").await;
    assert!(started.elapsed() >= Duration::from_millis(250), "release did not wait for the audio");
    let _tx = late.await.unwrap();

    let s = seen.lock().unwrap();
    assert_eq!(s.pcm.len(), 1280);
    assert_eq!(s.events.last(), Some(&"release"), "release must come after all audio: {:?}", s.events);
}

#[tokio::test]
async fn release_does_not_wait_when_no_stream_was_ever_opened() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, seen) = backend(dir.path(), true).await;
    press(&mut client, "s3").await;
    let started = Instant::now();
    release(&mut client, "s3").await;
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(seen.lock().unwrap().events, vec!["release"]);
}

#[tokio::test]
async fn bad_streams_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (mut client, _) = backend(dir.path(), true).await;
    press(&mut client, "s4").await;

    // Wrong session.
    let (tx, rx) = mpsc::channel(4);
    let mut out = client.speech_audio(ReceiverStream::new(rx)).await.unwrap().into_inner();
    tx.send(open("other", 0)).await.unwrap();
    assert_eq!(out.message().await.unwrap_err().code(), Code::FailedPrecondition);

    // The first message is not open.
    let (tx, rx) = mpsc::channel(4);
    let mut out = client.speech_audio(ReceiverStream::new(rx)).await.unwrap().into_inner();
    tx.send(chunk(0, vec![0, 0])).await.unwrap();
    assert_eq!(out.message().await.unwrap_err().code(), Code::InvalidArgument);

    // Offset not aligned to a sample.
    let (tx, rx) = mpsc::channel(4);
    let mut out = client.speech_audio(ReceiverStream::new(rx)).await.unwrap().into_inner();
    tx.send(open("s4", 0)).await.unwrap();
    tx.send(chunk(1, vec![0, 0])).await.unwrap();
    assert_eq!(out.message().await.unwrap_err().code(), Code::InvalidArgument);
}
