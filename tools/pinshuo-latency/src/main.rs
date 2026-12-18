//! Pinshuo latency measurement program.
//!
//! Connects to the Gateway over the client protocol (`protocol/client`), measures three things, repeats each for several rounds, then prints p50, p95 and the maximum:
//!
//! 1. `rtt`: the round trip of `GetCapabilities`; it covers only transport and the Gateway's minimal processing, so it is the lower bound.
//! 2. `key`: in synchronous composition, the time for each letter key from sending `PinyinKey` to receiving the reply (the frontend waits for it before drawing the pre-edit and candidates).
//! 3. `resolve`: in segmented streaming input, the time from sending `PinyinResolve` until `PinyinEvents` delivers the first result and the last result (`done`).
//!
//! `--engine` connects directly to one backend engine (`protocol/engine`), bypassing the Gateway, and measures only `rtt(GetHealth)` and per-key timing (`engine.rs`).
//! Use it to tell whether "this lane itself is slow" or "other lanes or fusion in the composition are slow".
//!
//! Candidate text is never printed, only timings and counts (the protocol's privacy rule). The pinyin strings are a fixed set and involve no user input.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Parser;
mod connect;
mod engine;
use connect::{connect, Target};
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    open_session_response, pinyin_event, pinyin_key_response, pinyin_reset_response,
    pinyin_resolve_response, PinyinLaneState, CloseSessionRequest, GetCapabilitiesRequest, KeyEvent,
    OpenSessionRequest, PinyinEventsRequest, PinyinKeyRequest, PinyinResetRequest,
    PinyinResolveRequest,
};
use serde_json::json;
use tonic::transport::Channel;

#[derive(Parser)]
#[command(name = "pinshuo-latency", about = "Pinshuo Gateway latency measurement")]
struct Args {
    /// Gateway address (with `--engine`, the backend engine's address): `unix:/absolute/path` or `tcp:host:port`
    #[arg(value_name = "ADDR")]
    addr: Target,
    /// Connect directly to a backend engine instead of the Gateway: the address is the backend's socket (e.g. `unix:/run/user/1000/pinshuo/wanxiang.sock`),
    /// measure only the GetHealth round trip and per-key timing, not segmented parsing
    #[arg(long)]
    engine: bool,
    /// Number of rounds for each pinyin string
    #[arg(long, default_value_t = 30)]
    rounds: usize,
    /// Number of warm-up rounds to discard (not counted in the statistics)
    #[arg(long, default_value_t = 5)]
    warmup: usize,
    /// Pinyin strings to measure; may be repeated. Default: nihao, zhongwenshuru, jintiantianqihenhao
    #[arg(long = "pinyin", value_name = "LETTERS")]
    pinyin: Vec<String>,
    /// Wait limit for a single request (milliseconds)
    #[arg(long, default_value_t = 15000)]
    timeout_ms: u64,
    /// Output JSON instead of text
    #[arg(long)]
    json: bool,
}

#[derive(Default)]
struct Samples(Vec<f64>);

impl Samples {
    fn push(&mut self, d: Duration) {
        self.0.push(d.as_secs_f64() * 1000.0);
    }
    fn pct(&self, p: f64) -> f64 {
        if self.0.is_empty() {
            return f64::NAN;
        }
        let mut v = self.0.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let idx = ((v.len() as f64 - 1.0) * p).round() as usize;
        v[idx]
    }
}

struct Report {
    rows: Vec<(String, Samples)>,
}

impl Report {
    fn add(&mut self, name: impl Into<String>, s: Samples) {
        self.rows.push((name.into(), s));
    }
    fn print(&self, addr: &Target, as_json: bool) {
        if as_json {
            let rows: Vec<_> = self
                .rows
                .iter()
                .map(|(n, s)| {
                    json!({"name": n, "n": s.0.len(), "p50_ms": s.pct(0.5), "p95_ms": s.pct(0.95), "p99_ms": s.pct(0.99), "max_ms": s.pct(1.0)})
                })
                .collect();
            println!("{}", json!({"addr": addr.to_string(), "results": rows}));
            return;
        }
        println!("target {addr}");
        println!("{:<34}{:>6}{:>10}{:>10}{:>10}", "item", "n", "p50 ms", "p95 ms", "max ms");
        for (n, s) in &self.rows {
            println!("{:<34}{:>6}{:>10.2}{:>10.2}{:>10.2}", n, s.0.len(), s.pct(0.5), s.pct(0.95), s.pct(1.0));
        }
    }
}

fn vk(c: char) -> u32 {
    c.to_ascii_uppercase() as u32
}

async fn within<T>(ms: u64, what: &str, f: impl std::future::Future<Output = T>) -> Result<T, String> {
    tokio::time::timeout(Duration::from_millis(ms), f)
        .await
        .map_err(|_| format!("{what} timed out after {ms} ms"))
}

async fn open(client: &mut ClientServiceClient<Channel>) -> Result<String, String> {
    let r = client
        .open_session(OpenSessionRequest { frontend_id: "latency".into() })
        .await
        .map_err(|e| format!("OpenSession: {e}"))?
        .into_inner();
    match r.outcome {
        Some(open_session_response::Outcome::Result(r)) => Ok(r.session_id),
        other => Err(format!("OpenSession failed: {other:?}")),
    }
}

async fn run(args: Args) -> Result<(), String> {
    let pinyin: Vec<String> = if args.pinyin.is_empty() {
        ["nihao", "zhongwenshuru", "jintiantianqihenhao"].map(String::from).to_vec()
    } else {
        args.pinyin.clone()
    };
    for p in &pinyin {
        if p.is_empty() || p.len() > 64 || !p.chars().all(|c| c.is_ascii_alphabetic()) {
            return Err(format!("pinyin string must contain only a to z, length 1 to 64: {p}"));
        }
    }
    if args.engine {
        return engine::run(args, pinyin).await;
    }
    let t = args.timeout_ms;
    let channel = connect(&args.addr).await.map_err(|e| format!("connect {}: {e}", args.addr))?;
    let mut client = ClientServiceClient::new(channel);
    let mut report = Report { rows: Vec::new() };

    // 1. Round-trip lower bound
    let mut rtt = Samples::default();
    for i in 0..(args.warmup + args.rounds * 3) {
        let t0 = Instant::now();
        within(t, "GetCapabilities", client.get_capabilities(GetCapabilitiesRequest::default()))
            .await?
            .map_err(|e| format!("GetCapabilities: {e}"))?;
        if i >= args.warmup {
            rtt.push(t0.elapsed());
        }
    }
    report.add("rtt(GetCapabilities)", rtt);

    let session = open(&mut client).await?;
    // How often each pinyin backend "took part" in the per-key replies (ACTIVE / appearances). Only engine ids, no content.
    let mut lanes: std::collections::BTreeMap<String, (usize, usize)> = std::collections::BTreeMap::new();

    // 2. Synchronous composition: per key
    for p in &pinyin {
        let mut per_key = Samples::default();
        let mut first_page = Samples::default();
        let mut last_key = Samples::default();
        for round in 0..(args.warmup + args.rounds) {
            for (i, c) in p.chars().enumerate() {
                let t0 = Instant::now();
                let resp = within(
                    t,
                    "PinyinKey",
                    client.pinyin_key(PinyinKeyRequest {
                        session_id: session.clone(),
                        key: Some(KeyEvent { virtual_key: vk(c), modifiers: None }),
                        ..Default::default()
                    }),
                )
                .await?
                .map_err(|e| format!("PinyinKey: {e}"))?
                .into_inner();
                let dt = t0.elapsed();
                match resp.outcome {
                    Some(pinyin_key_response::Outcome::Result(r)) => {
                        if round >= args.warmup {
                            if let Some(page) = &r.page {
                                for l in &page.lanes {
                                    let e = lanes.entry(l.engine_id.clone()).or_insert((0usize, 0usize));
                                    e.1 += 1;
                                    if l.state == PinyinLaneState::Active as i32 {
                                        e.0 += 1;
                                    }
                                }
                            }
                        }
                    }
                    Some(pinyin_key_response::Outcome::Error(e)) => {
                        return Err(format!("PinyinKey returned error code={} {}", e.code, e.message));
                    }
                    None => return Err("PinyinKey reply is empty".into()),
                }
                if round >= args.warmup {
                    per_key.push(dt);
                    if i == 0 {
                        first_page.push(dt);
                    }
                    if i + 1 == p.len() {
                        last_key.push(dt);
                    }
                }
            }
            let r = within(t, "PinyinReset", client.pinyin_reset(PinyinResetRequest { session_id: session.clone(), ..Default::default() }))
                .await?
                .map_err(|e| format!("PinyinReset: {e}"))?
                .into_inner();
            if let Some(pinyin_reset_response::Outcome::Error(e)) = r.outcome {
                return Err(format!("PinyinReset error {}", e.message));
            }
        }
        report.add(format!("key {p} (each key)"), per_key);
        report.add(format!("key {p} (first key)"), first_page);
        report.add(format!("key {p} (last key)"), last_key);
    }

    // 3. Segmented parsing: PinyinResolve → PinyinEvents
    let mut events = client
        .pinyin_events(PinyinEventsRequest { session_id: session.clone() })
        .await
        .map_err(|e| format!("PinyinEvents: {e}"))?
        .into_inner();
    let mut revision = 0u64;
    for p in &pinyin {
        let mut first = Samples::default();
        let mut done = Samples::default();
        for round in 0..(args.warmup + args.rounds) {
            revision += 1;
            let rev = revision;
            let t0 = Instant::now();
            // Stream registration on the Gateway side is delayed; until it is ready, INVALID_REQUEST is returned, so wait and retry (protocol note).
            let mut attempts = 0;
            loop {
                let r = within(
                    t,
                    "PinyinResolve",
                    client.pinyin_resolve(PinyinResolveRequest {
                        session_id: session.clone(),
                        segment_id: rev,
                        revision: rev,
                        letters: p.clone(),
                        supersedes: 0,
                        pinyin_engines: Vec::new(),
                    }),
                )
                .await?
                .map_err(|e| format!("PinyinResolve: {e}"))?
                .into_inner();
                match r.outcome {
                    Some(pinyin_resolve_response::Outcome::Accepted(_)) => break,
                    Some(pinyin_resolve_response::Outcome::Error(e)) if attempts < 20 => {
                        attempts += 1;
                        let _ = e;
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    other => return Err(format!("PinyinResolve failed: {other:?}")),
                }
            }
            let t_sent = t0; // Retry waits are included, but normally there is only one attempt
            let mut t_first = None;
            loop {
                let ev = within(t, "PinyinEvents", tokio_stream::StreamExt::next(&mut events))
                    .await?
                    .ok_or("PinyinEvents stream ended")?
                    .map_err(|e| format!("PinyinEvents: {e}"))?;
                match ev.event {
                    Some(pinyin_event::Event::SegmentResolved(s)) if s.revision == rev => {
                        let now = t_sent.elapsed();
                        if t_first.is_none() && !s.texts.is_empty() {
                            t_first = Some(now);
                        }
                        if s.done {
                            if round >= args.warmup {
                                done.push(now);
                                first.push(t_first.unwrap_or(now));
                            }
                            break;
                        }
                    }
                    Some(pinyin_event::Event::Error(e)) => return Err(format!("PinyinEvents error {}", e.message)),
                    _ => {}
                }
            }
        }
        report.add(format!("resolve {p} (first result)"), first);
        report.add(format!("resolve {p} (done)"), done);
    }

    let _ = client.close_session(CloseSessionRequest { session_id: session }).await;
    report.print(&args.addr, args.json);
    if !args.json {
        println!("Participation of each pinyin backend in the per-key replies (ACTIVE/appearances):");
        if lanes.is_empty() {
            println!("  (replies carry no lanes; single-backend configuration)");
        }
        for (id, (a, n)) in &lanes {
            println!("  {id:<12}{a}/{n}");
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Args::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}
