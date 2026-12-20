//! The `postprocess` profile against the real adapter service (backends/translate) with a very small stand-in for `llama-server`.

use std::net::SocketAddr;
use std::time::Duration;

use pinshuo_backend_translate::{Config, Service};
use pinshuo_probe::{connect, run, Options, Profile, Report, Status, Target};
use pinshuo_proto::postprocess::postprocess_service_server::PostprocessServiceServer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener};
use tokio_stream::wrappers::UnixListenerStream;

/// A stand-in model server: `/health` is 200, a chat request gets `body` (or nothing when `body` is None).
async fn llama(body: Option<&'static str>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { return };
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase();
                        let length = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
                        if raw.len() >= pos + 4 + length {
                            break;
                        }
                    }
                }
                let reply = if raw.starts_with(b"GET /health") {
                    r#"{"status":"ok"}"#
                } else {
                    match body {
                        Some(body) => body,
                        None => return,
                    }
                };
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len()).as_bytes()).await;
            });
        }
    });
    addr
}

async fn probe(config: Config) -> Report {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("translate.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let service = Service::new(config);
    tokio::spawn(async move { tonic::transport::Server::builder().add_service(PostprocessServiceServer::new(service)).serve_with_incoming(UnixListenerStream::new(listener)).await });
    let target: Target = format!("unix:{}", path.display()).parse().unwrap();
    let channel = connect(&target).await.expect("connect");
    let options = Options { profile: Profile::Postprocess, timeout: Duration::from_secs(3), ..Options::default() };
    run(channel, &target.to_string(), &options).await
}

fn status(report: &Report, id: &str) -> Status {
    report.find(id).unwrap_or_else(|| panic!("missing check {id}:\n{}", report.render_text())).status
}

const ANSWER: &str = r#"{"choices":[{"message":{"content":"Hello, the weather is nice today."}}]}"#;

#[tokio::test]
async fn the_adapter_with_a_model_that_answers_passes_every_check() {
    let report = probe(Config::new("translate", llama(Some(ANSWER)).await)).await;
    assert!(report.passed(false), "{}", report.render_text());
    for id in ["D1", "D2", "D3", "D5", "D6", "H1", "C1", "C2", "C3", "C4"] {
        assert_eq!(status(&report, id), Status::Pass, "{id}:\n{}", report.render_text());
    }
    assert_eq!(report.engine_id, "translate");
    // The text of the answer is not in the report unless asked for.
    assert!(!report.render_text().contains("Hello, the weather"), "{}", report.render_text());
}

#[tokio::test]
async fn a_model_that_gives_nothing_fails_the_translation_check() {
    let report = probe(Config::new("translate", llama(Some(r#"{"choices":[{"message":{"content":""}}]}"#)).await)).await;
    assert_eq!(status(&report, "C1"), Status::Fail, "{}", report.render_text());
    assert!(!report.passed(false));
}

#[tokio::test]
async fn a_container_whose_model_is_missing_does_not_get_to_the_behavior_checks() {
    let mut config = Config::new("translate", llama(Some(ANSWER)).await);
    config.model = Some("/no/such/model.gguf".into());
    let report = probe(config).await;
    assert_eq!(status(&report, "C0"), Status::Skip, "{}", report.render_text());
    assert_eq!(status(&report, "H2"), Status::Warn);
}

#[tokio::test]
async fn an_engine_backend_is_not_a_completion_container() {
    use pinshuo_backend_fake::{start, FakeConfig, ListenAddr};
    let server = start(ListenAddr::Tcp("127.0.0.1:0".parse().unwrap()), FakeConfig::default()).await.expect("start fake backend");
    let ListenAddr::Tcp(addr) = server.addr().clone() else { panic!("tcp") };
    let target: Target = format!("tcp:{addr}").parse().unwrap();
    let channel = connect(&target).await.unwrap();
    let options = Options { profile: Profile::Postprocess, timeout: Duration::from_secs(2), ..Options::default() };
    let report = run(channel, &target.to_string(), &options).await;
    assert_eq!(status(&report, "D1"), Status::Fail, "{}", report.render_text());
    server.shutdown().await.expect("shutdown");
}
