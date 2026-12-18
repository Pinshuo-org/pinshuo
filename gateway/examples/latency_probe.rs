//! Latency probe: measures the round-trip time of pinyin key presses against a running Gateway, comparing "Gateway on this machine" with "Gateway on another machine (NAS)".
//!
//! ```text
//! # Local Unix socket
//! cargo run --release -p pinshuo-gateway --example latency_probe -- \
//!     --addr unix:/run/user/1000/pinshuo/gateway.sock --label local
//! # TCP through a tunnel or forward (the Gateway itself only listens on loopback, so other machines need an SSH tunnel or forward)
//! cargo run --release -p pinshuo-gateway --example latency_probe -- \
//!     --addr tcp:127.0.0.1:50151 --label nas-tunnel --json out.json
//! ```
//!
//! It measures three things (all of them are things the frontend can feel):
//! - `transport`: `GetCapabilities` round trip. Only goes through the transport and the Gateway's in-memory snapshot without asking any backend, so it equals "how slow this path itself is".
//! - `key_first`: round trip of the first key (`PinyinKey`) of a composition.
//! - `key_next`: round trip of the following keys in the composition. The backend's time shows up mainly in these two items.
//! - `settle` (measured only when `--settle-ms` is greater than 0): time from the last key until the last "candidate update" event arrives.
//!
//! Each round, for each word: reset, press the letters one by one, and time it. All timing uses a monotonic clock measured on the probe side, so it includes network round trips and does not depend on the clocks of the two machines.
//! The output contains no candidate text, only times. Exit codes: 0 done; 1 failure; 2 invalid arguments.

use std::time::{Duration, Instant};

use clap::Parser;
use hyper_util::rt::TokioIo;
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    open_session_response, pinyin_event, pinyin_key_response, GetCapabilitiesRequest, KeyEvent, OpenSessionRequest,
    PinyinEventsRequest, PinyinKeyRequest, PinyinResetRequest,
};
use serde_json::json;
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

#[derive(Debug, Parser)]
struct Cli {
    /// Gateway address: unix:/absolute/path or tcp:host:port
    #[arg(long)]
    addr: String,
    /// Name of this measurement, written to the output, e.g. local, nas-lan, nas-wifi
    #[arg(long, default_value = "run")]
    label: String,
    /// Number of rounds: each round types every word once
    #[arg(long, default_value_t = 100)]
    rounds: u32,
    /// Pinyin words to type, comma-separated
    #[arg(long, default_value = "nihao,zhongguo,shurufa,women,jintiantianqihenhao", value_delimiter = ',')]
    words: Vec<String>,
    /// Timeout of each RPC (milliseconds). Keys that time out count as failures and are not in the statistics
    #[arg(long, default_value_t = 3000)]
    timeout_ms: u64,
    /// Pause between words (milliseconds), so that bursts do not trigger the backend's slow-path eviction
    #[arg(long, default_value_t = 300)]
    gap_ms: u64,
    /// Number of warm-up words (not counted in statistics), to warm up connections and backend caches first
    #[arg(long, default_value_t = 5)]
    warmup: u32,
    /// When greater than 0, measure "last key to last candidate-update event" (millisecond window)
    #[arg(long, default_value_t = 0)]
    settle_ms: u64,
    /// Number of transport baseline calls (GetCapabilities)
    #[arg(long, default_value_t = 300)]
    transport_samples: u32,
    /// Only print the capabilities and backend status reported by the Gateway (reason, detail), then exit; used after deployment to check "why key presses fail"
    #[arg(long)]
    status: bool,
    /// Write the results to a JSON file
    #[arg(long)]
    json: Option<std::path::PathBuf>,
}

#[derive(Default)]
struct Samples {
    micros: Vec<u64>,
    failures: u32,
}

impl Samples {
    fn push(&mut self, d: Duration) {
        self.micros.push(d.as_micros() as u64);
    }
    fn stats(&self) -> serde_json::Value {
        let mut v = self.micros.clone();
        v.sort_unstable();
        if v.is_empty() {
            return json!({"n": 0, "failures": self.failures});
        }
        let pct = |p: f64| -> f64 {
            let idx = ((v.len() as f64 - 1.0) * p).round() as usize;
            v[idx] as f64 / 1000.0
        };
        let mean = v.iter().sum::<u64>() as f64 / v.len() as f64 / 1000.0;
        json!({
            "n": v.len(),
            "failures": self.failures,
            "min_ms": v[0] as f64 / 1000.0,
            "mean_ms": mean,
            "p50_ms": pct(0.50),
            "p95_ms": pct(0.95),
            "p99_ms": pct(0.99),
            "max_ms": *v.last().unwrap() as f64 / 1000.0,
        })
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    if cli.rounds == 0 || cli.words.is_empty() || cli.words.iter().any(|w| w.is_empty() || !w.chars().all(|c| c.is_ascii_lowercase())) {
        eprintln!("--rounds must be greater than 0, and --words may only contain lowercase letters");
        return std::process::ExitCode::from(2);
    }
    match run(&cli).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("failed: {message}");
            std::process::ExitCode::from(1)
        }
    }
}

async fn connect(addr: &str) -> Result<Channel, String> {
    if let Some(path) = addr.strip_prefix("unix:") {
        let path = std::path::PathBuf::from(path);
        Endpoint::try_from("http://[::]:50051")
            .map_err(|e| e.to_string())?
            .connect_with_connector(service_fn(move |_: Uri| {
                let path = path.clone();
                async move { UnixStream::connect(path).await.map(TokioIo::new) }
            }))
            .await
            .map_err(|e| format!("connect to Gateway: {e}"))
    } else if let Some(hostport) = addr.strip_prefix("tcp:") {
        Endpoint::from_shared(format!("http://{hostport}"))
            .map_err(|e| e.to_string())?
            .tcp_nodelay(true)
            .connect()
            .await
            .map_err(|e| format!("connect to Gateway: {e}"))
    } else {
        Err("--addr only supports unix:/absolute/path and tcp:host:port".into())
    }
}

async fn run(cli: &Cli) -> Result<(), String> {
    let channel = connect(&cli.addr).await?;
    let mut client = ClientServiceClient::new(channel);
    let timeout = Duration::from_millis(cli.timeout_ms);
    if cli.status {
        let caps = client
            .get_capabilities(GetCapabilitiesRequest::default())
            .await
            .map_err(|e| e.to_string())?
            .into_inner();
        for c in &caps.capabilities {
            println!("capability {:?} state={:?} reason={:?} usable={} {}", c.capability(), c.state(), c.reason(), c.usable, c.detail);
        }
        for b in &caps.backends {
            println!(
                "backend {} engine={} connected={} state={:?} reason={:?} location={:?} {}",
                b.backend_id, b.engine_id, b.connected, b.state(), b.reason(), b.location(), b.detail
            );
        }
        return Ok(());
    }

    let opened = client
        .open_session(OpenSessionRequest { frontend_id: "latency-probe".into() })
        .await
        .map_err(|e| e.to_string())?
        .into_inner();
    let session_id = match opened.outcome {
        Some(open_session_response::Outcome::Result(r)) => r.session_id,
        other => return Err(format!("OpenSession:{other:?}")),
    };

    // Transport baseline: the minimal RPC that does not ask the backend.
    let mut transport = Samples::default();
    for _ in 0..cli.transport_samples {
        let t = Instant::now();
        match tokio::time::timeout(timeout, client.get_capabilities(GetCapabilitiesRequest::default())).await {
            Ok(Ok(_)) => transport.push(t.elapsed()),
            _ => transport.failures += 1,
        }
    }

    let mut events = if cli.settle_ms > 0 {
        Some(
            client
                .pinyin_events(PinyinEventsRequest { session_id: session_id.clone() })
                .await
                .map_err(|e| e.to_string())?
                .into_inner(),
        )
    } else {
        None
    };

    let mut key_first = Samples::default();
    let mut key_next = Samples::default();
    let mut settle = Samples::default();
    let mut first_error: Option<String> = None;
    let started = Instant::now();
    let total_rounds = cli.warmup as usize + cli.rounds as usize;
    for round in 0..total_rounds {
        // Warm-up: the first warmup rounds type only one word each, not counted in statistics.
        let warm = round < cli.warmup as usize;
        let words: Vec<&String> = if warm { vec![&cli.words[round % cli.words.len()]] } else { cli.words.iter().collect() };
        for word in words {
            let _ = tokio::time::timeout(timeout, client.pinyin_reset(PinyinResetRequest { session_id: session_id.clone(), ..Default::default() })).await;
            let mut last_key_at = Instant::now();
            for (i, letter) in word.chars().enumerate() {
                let t = Instant::now();
                let request = PinyinKeyRequest {
                    session_id: session_id.clone(),
                    key: Some(KeyEvent { virtual_key: letter.to_ascii_uppercase() as u32, modifiers: None }),
                    ..Default::default()
                };
                let result = tokio::time::timeout(timeout, client.pinyin_key(request)).await;
                let elapsed = t.elapsed();
                last_key_at = t;
                if warm {
                    continue;
                }
                let ok = matches!(
                    result,
                    Ok(Ok(ref r)) if matches!(r.get_ref().outcome, Some(pinyin_key_response::Outcome::Result(_)))
                );
                if !ok && first_error.is_none() {
                    first_error = Some(match &result {
                        Err(_) => "timeout".to_string(),
                        Ok(Err(status)) => format!("{status}"),
                        Ok(Ok(r)) => format!("{:?}", r.get_ref().outcome),
                    });
                }
                let sink = if i == 0 { &mut key_first } else { &mut key_next };
                if ok {
                    sink.push(elapsed);
                } else {
                    sink.failures += 1;
                }
            }
            if let (Some(stream), false) = (events.as_mut(), warm) {
                let window = tokio::time::Instant::now() + Duration::from_millis(cli.settle_ms);
                let mut last_update: Option<Instant> = None;
                while let Ok(Ok(Some(event))) = tokio::time::timeout_at(window, stream.message()).await {
                    if matches!(event.event, Some(pinyin_event::Event::CandidatesUpdated(_))) {
                        last_update = Some(Instant::now());
                    }
                }
                // No update event within the window: this word got no background deep read, so it is counted as a failure and not in statistics.
                match last_update {
                    Some(at) => settle.push(at.duration_since(last_key_at)),
                    None => settle.failures += 1,
                }
            }
            if cli.gap_ms > 0 {
                tokio::time::sleep(Duration::from_millis(cli.gap_ms)).await;
            }
        }
    }

    let report = json!({
        "label": cli.label,
        "addr": cli.addr,
        "rounds": cli.rounds,
        "words": cli.words.len(),
        "elapsed_s": started.elapsed().as_secs_f64(),
        "transport": transport.stats(),
        "key_first": key_first.stats(),
        "key_next": key_next.stats(),
        "settle": if cli.settle_ms > 0 { settle.stats() } else { serde_json::Value::Null },
    });

    println!("== {} ({}) ==", cli.label, cli.addr);
    for (name, s) in [("transport", &transport), ("key_first", &key_first), ("key_next", &key_next), ("settle", &settle)] {
        if name == "settle" && cli.settle_ms == 0 {
            continue;
        }
        let v = s.stats();
        if v["n"] == 0 {
            println!("{name:<10} no valid samples (failures {})", s.failures);
            continue;
        }
        println!(
            "{name:<10} n={:<5} failed={:<3} min {:>7.2}  p50 {:>7.2}  p95 {:>7.2}  p99 {:>7.2}  max {:>7.2}  (ms)",
            v["n"], v["failures"],
            v["min_ms"].as_f64().unwrap(), v["p50_ms"].as_f64().unwrap(), v["p95_ms"].as_f64().unwrap(),
            v["p99_ms"].as_f64().unwrap(), v["max_ms"].as_f64().unwrap(),
        );
    }
    if let Some(e) = &first_error {
        println!("reason the first key failed: {e}");
    }
    if let Some(path) = &cli.json {
        std::fs::write(path, serde_json::to_string_pretty(&report).unwrap()).map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    let _ = client.close_session(pinshuo_proto::client::CloseSessionRequest { session_id }).await;
    Ok(())
}
