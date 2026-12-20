//! A fake `llama-server` and a way to run the adapter's service in the test process.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hyper_util::rt::TokioIo;
use pinshuo_backend_translate::{Config, Service};
use pinshuo_proto::postprocess::postprocess_service_client::PostprocessServiceClient;
use pinshuo_proto::postprocess::postprocess_service_server::PostprocessServiceServer;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::{Channel, Endpoint, Server, Uri};
use tower::service_fn;

/// What the fake does with a chat request.
#[derive(Debug, Clone)]
pub enum Mode {
    /// Answers at once with this text.
    Answer(String),
    /// Answers with a chunked body (what a streaming server would send).
    Chunked(String),
    /// Waits this long, then answers.
    Slow(Duration, String),
    /// Never answers; waits for the client to hang up.
    Stall,
    /// Answers with bytes that are not HTTP.
    Garbage,
    /// Answers 200 with a chat answer whose text is empty.
    Empty,
    /// Answers 200 with a body that is not JSON.
    NotJson,
    /// Answers with this status and an error body.
    Status(u16),
}

pub struct Fake {
    pub addr: SocketAddr,
    mode: Arc<Mutex<Mode>>,
    /// Loading: `/health` and chat answer 503.
    loading: Arc<Mutex<bool>>,
    /// The bodies of the chat requests, parsed.
    pub seen: Arc<Mutex<Vec<Value>>>,
    /// How many connections the client closed before the fake had answered.
    pub hung_up: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    pub max_active: Arc<AtomicUsize>,
}

impl Fake {
    pub async fn start(mode: Mode) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake = Fake {
            addr: listener.local_addr().unwrap(),
            mode: Arc::new(Mutex::new(mode)),
            loading: Arc::new(Mutex::new(false)),
            seen: Arc::default(),
            hung_up: Arc::default(),
            active: Arc::default(),
            max_active: Arc::default(),
        };
        let (mode, loading, seen, hung_up, active, max_active) =
            (fake.mode.clone(), fake.loading.clone(), fake.seen.clone(), fake.hung_up.clone(), fake.active.clone(), fake.max_active.clone());
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                let (mode, loading, seen, hung_up, active, max_active) = (mode.clone(), loading.clone(), seen.clone(), hung_up.clone(), active.clone(), max_active.clone());
                tokio::spawn(async move { handle(stream, mode, loading, seen, hung_up, active, max_active).await });
            }
        });
        fake
    }

    pub fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    pub fn set_loading(&self, loading: bool) {
        *self.loading.lock().unwrap() = loading;
    }

    pub fn requests(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

/// A TCP port that nothing listens on.
pub async fn closed_port() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}

async fn handle(
    mut stream: TcpStream,
    mode: Arc<Mutex<Mode>>,
    loading: Arc<Mutex<bool>>,
    seen: Arc<Mutex<Vec<Value>>>,
    hung_up: Arc<AtomicUsize>,
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
) {
    // Read the head and the body.
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let (head_end, length) = loop {
        let n = stream.read(&mut buf).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..pos]).to_ascii_lowercase();
            let length = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
            break (pos + 4, length);
        }
    };
    while raw.len() < head_end + length {
        let n = stream.read(&mut buf).await.unwrap_or(0);
        if n == 0 {
            return;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
    let is_health = head.starts_with("GET /health");
    let is_loading = *loading.lock().unwrap();
    if is_health {
        let (code, text) = if is_loading { (503, "Service Unavailable") } else { (200, "OK") };
        let body = if is_loading { r#"{"error":{"message":"Loading model"}}"# } else { r#"{"status":"ok"}"# };
        let _ = stream.write_all(format!("HTTP/1.1 {code} {text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
        return;
    }
    if let Ok(value) = serde_json::from_slice::<Value>(&raw[head_end..]) {
        seen.lock().unwrap().push(value);
    }
    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
    max_active.fetch_max(now, Ordering::SeqCst);
    let mode = if is_loading { Mode::Status(503) } else { mode.lock().unwrap().clone() };
    match mode {
        Mode::Answer(text) => respond(&mut stream, 200, &chat(&text)).await,
        Mode::Slow(delay, text) => {
            tokio::time::sleep(delay).await;
            respond(&mut stream, 200, &chat(&text)).await
        }
        Mode::Chunked(text) => {
            let body = chat(&text);
            let _ = stream
                .write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n", body.len()).as_bytes())
                .await;
        }
        Mode::Stall => {
            // The client hanging up is what stops a real server's generation.
            loop {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            hung_up.fetch_add(1, Ordering::SeqCst);
        }
        Mode::Garbage => {
            let _ = stream.write_all(b"\x00\x01 this is not http \xff\xfe").await;
        }
        Mode::Empty => respond(&mut stream, 200, &chat("")).await,
        Mode::NotJson => respond(&mut stream, 200, "<html>hello</html>").await,
        Mode::Status(code) => respond(&mut stream, code, r#"{"error":{"message":"boom"}}"#).await,
    }
    active.fetch_sub(1, Ordering::SeqCst);
}

fn chat(text: &str) -> String {
    serde_json::json!({ "choices": [{ "index": 0, "message": { "role": "assistant", "content": text }, "finish_reason": "stop" }], "usage": { "completion_tokens": 3 } }).to_string()
}

async fn respond(stream: &mut TcpStream, code: u16, body: &str) {
    let _ = stream.write_all(format!("HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
}

/// Runs the adapter's service on a Unix socket in `dir` and returns a client.
pub async fn serve(dir: &Path, config: Config) -> PostprocessServiceClient<Channel> {
    let path = dir.join("translate.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let service = Service::new(config);
    tokio::spawn(async move {
        Server::builder().add_service(PostprocessServiceServer::new(service)).serve_with_incoming(UnixListenerStream::new(listener)).await.unwrap();
    });
    let channel = Endpoint::from_static("http://pinshuo.test")
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path).await.map(TokioIo::new) }
        }))
        .await
        .unwrap();
    PostprocessServiceClient::new(channel)
}

pub const TRANSLATE_TO_ENGLISH: &str = "Translate the text into English. Keep the meaning, names and numbers. Answer with the translation only, no explanation.";
