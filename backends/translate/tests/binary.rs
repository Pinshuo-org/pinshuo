//! The program itself: it serves, it does not log the text, it reports a missing model, and it ends when the model server it started ends.

mod common;

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{closed_port, Fake, Mode, TRANSLATE_TO_ENGLISH};
use pinshuo_proto::engine::{GetHealthRequest, HealthReason, HealthState};
use pinshuo_proto::postprocess::postprocess_service_client::PostprocessServiceClient;
use pinshuo_proto::postprocess::{CompleteRequest, CompleteStatus};
use tonic::transport::Channel;

const BIN: &str = env!("CARGO_BIN_EXE_pinshuo-backend-translate");

async fn connect(port: u16) -> PostprocessServiceClient<Channel> {
    for _ in 0..100 {
        if let Ok(channel) = Channel::from_shared(format!("http://127.0.0.1:{port}")).unwrap().connect().await {
            return PostprocessServiceClient::new(channel);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the adapter did not start listening");
}

#[tokio::test]
async fn it_serves_and_its_log_has_no_text_in_it() {
    let fake = Fake::start(Mode::Answer("A secret answer sentinel-out".into())).await;
    let listen = closed_port().await;
    let mut child = Command::new(BIN)
        .args(["--listen", &format!("tcp:{listen}"), "--llama-addr", &fake.addr.to_string()])
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut client = connect(listen.port()).await;
    let r = client
        .complete(CompleteRequest { instruction: TRANSLATE_TO_ENGLISH.into(), text: "秘密句子 sentinel-in".into(), deadline_ms: 2000 })
        .await
        .unwrap()
        .into_inner();
    assert_eq!((r.status, r.text.as_str()), (CompleteStatus::Done as i32, "A secret answer sentinel-out"));
    // The paths that do log: a refusal, a failure, a deadline.
    let _ = client.complete(CompleteRequest { instruction: "Do something else.".into(), text: "sentinel-in".into(), deadline_ms: 2000 }).await;
    fake.set(Mode::Garbage);
    let _ = client.complete(CompleteRequest { instruction: TRANSLATE_TO_ENGLISH.into(), text: "sentinel-in".into(), deadline_ms: 2000 }).await;
    fake.set(Mode::Stall);
    let _ = client.complete(CompleteRequest { instruction: TRANSLATE_TO_ENGLISH.into(), text: "sentinel-in".into(), deadline_ms: 200 }).await;
    child.kill().unwrap();
    let mut log = String::new();
    child.stderr.take().unwrap().read_to_string(&mut log).unwrap();
    child.wait().unwrap();
    assert!(log.contains("listening on"), "{log}");
    assert!(log.contains("refused") && log.contains("failed") && log.contains("deadline passed"), "the outcomes are logged: {log}");
    assert!(!log.contains("sentinel") && !log.contains("秘密"), "no text in the log: {log}");
}

#[tokio::test]
async fn a_missing_model_file_is_served_and_reported_and_no_server_is_started() {
    let dir = tempfile::tempdir().unwrap();
    let listen = closed_port().await;
    // A program that would leave a mark if it were started.
    let mark = dir.path().join("started");
    let script = dir.path().join("llama-server");
    std::fs::write(&script, format!("#!/bin/sh\ntouch {}\nsleep 60\n", mark.display())).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(BIN)
        .args(["--listen", &format!("tcp:{listen}"), "--llama-server", script.to_str().unwrap(), "--model", dir.path().join("no-model.gguf").to_str().unwrap()])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut client = connect(listen.port()).await;
    let r = client.get_health(GetHealthRequest {}).await.unwrap().into_inner();
    assert_eq!((HealthState::try_from(r.state).unwrap(), HealthReason::try_from(r.reason).unwrap()), (HealthState::Unavailable, HealthReason::DependencyMissing));
    assert!(!mark.exists(), "the model server must not be started without a model");
    child.kill().unwrap();
    child.wait().unwrap();
}

#[tokio::test]
async fn the_adapter_ends_with_failure_when_the_model_server_it_started_ends() {
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("m.gguf");
    std::fs::write(&model, b"x").unwrap();
    let listen = closed_port().await;
    // `true` ignores its arguments and exits at once.
    let mut child = Command::new(BIN)
        .args(["--listen", &format!("tcp:{listen}"), "--llama-server", "/usr/bin/true", "--model", model.to_str().unwrap()])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(began.elapsed() < Duration::from_secs(10), "the adapter must end when the model server has ended");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(status.code(), Some(1));
}

#[tokio::test]
async fn invalid_arguments_do_not_start_it() {
    for args in [
        vec!["--listen", "tcp:0.0.0.0:5000"],
        vec!["--listen", "unix:/run/x.sock", "--llama-addr", "10.0.0.1:80"],
        vec!["--listen", "unix:/tmp", "--llama-server", "/usr/bin/true"],
    ] {
        let out = Command::new(BIN).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}
