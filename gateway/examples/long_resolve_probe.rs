//! End-to-end effect of whole-buffer resolution through the Gateway: for a run of n letters (streamed in segments, `PinyinResolve`), how long until the first result and how long until everything returns,
//! which backends kept up (the states in `lanes`), and how long the top candidate is. Complements `long_input_probe` (direct to backends): this one shows the Gateway's deadlines, queueing and fusion.
//!
//! ```text
//! cargo run --release -p pinshuo-gateway --example long_resolve_probe -- \
//!     --addr unix:/run/user/1000/pinshuo/gateway.sock --rounds 3
//! ```
//!
//! The input is a fixed test pinyin sentence (`--text` can change it); `--lengths` takes the first n letters (cap 64; the Gateway rejects longer ones).
//! Each length sends one request per round and waits for `done` or a timeout. Output only has times, status and candidates for the test sentence.

use std::time::{Duration, Instant};

use clap::Parser;
use hyper_util::rt::TokioIo;
use pinshuo_proto::client::client_service_client::ClientServiceClient;
use pinshuo_proto::client::{
    open_session_response, pinyin_event, pinyin_resolve_response, OpenSessionRequest,
    PinyinEventsRequest, PinyinLaneState, PinyinResolveRequest,
};
use tokio::net::UnixStream;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

const TEXT: &str =
    "jintiantianqihenhaowomenyiqiqugongyuanwanerhoudaokafeidianhekafeiranhouhuijiazuofan";

#[derive(Debug, Parser)]
struct Cli {
    #[arg(long, default_value = "unix:/run/user/1000/pinshuo/gateway.sock")]
    addr: String,
    #[arg(long, default_value_t = 3)]
    rounds: u32,
    #[arg(long, default_value = TEXT)]
    text: String,
    #[arg(long, default_value = "8,16,24,32,40,48,56,64", value_delimiter = ',')]
    lengths: Vec<usize>,
    /// How long to wait for each request (milliseconds)
    #[arg(long, default_value_t = 6000)]
    wait_ms: u64,
    /// Appends letters one at a time as if typing: same segment, revision increasing, letters growing from 1 up to the largest in `--lengths`, waiting for `done` before sending the next.
    /// Only prints the lengths in `--lengths`. Without this flag each length is independent (each parses from scratch).
    #[arg(long)]
    typing: bool,
    /// How long to pause between requests (milliseconds)
    #[arg(long, default_value_t = 800)]
    gap_ms: u64,
}

async fn connect(addr: &str) -> Result<Channel, String> {
    let path = addr
        .strip_prefix("unix:")
        .ok_or("only unix:/absolute paths are supported")?
        .to_string();
    Endpoint::try_from("http://[::]:50051")
        .map_err(|e| e.to_string())?
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path).await.map(TokioIo::new) }
        }))
        .await
        .map_err(|e| e.to_string())
}

#[tokio::main]
async fn main() -> Result<(), String> {
    let cli = Cli::parse();
    let mut client = ClientServiceClient::new(connect(&cli.addr).await?);
    let opened = client
        .open_session(OpenSessionRequest {
            frontend_id: "long-resolve-probe".into(),
        })
        .await
        .map_err(|e| e.to_string())?
        .into_inner();
    let session_id = match opened.outcome {
        Some(open_session_response::Outcome::Result(r)) => r.session_id,
        other => return Err(format!("OpenSession:{other:?}")),
    };
    let mut events = client
        .pinyin_events(PinyinEventsRequest {
            session_id: session_id.clone(),
        })
        .await
        .map_err(|e| e.to_string())?
        .into_inner();

    println!(
        "{:>5} {:>3} {:>9} {:>9} {:>5} {:>5}  lane states (.=done x=dropped ?=other)",
        "letters", "round", "first_ms", "all_ms", "cands", "top"
    );
    let mut revision = 0u64;
    for round in 1..=cli.rounds {
        let sequence: Vec<(usize, bool)> = if cli.typing {
            let top = cli
                .lengths
                .iter()
                .copied()
                .max()
                .unwrap_or(1)
                .min(cli.text.len());
            (1..=top).map(|n| (n, cli.lengths.contains(&n))).collect()
        } else {
            cli.lengths
                .iter()
                .map(|&n| (n.min(cli.text.len()), true))
                .collect()
        };
        let mut previous = 0u64;
        for (n, show) in sequence {
            revision += 1;
            let segment_id = if cli.typing { round as u64 } else { revision };
            let started = Instant::now();
            let reply = client
                .pinyin_resolve(PinyinResolveRequest {
                    session_id: session_id.clone(),
                    segment_id,
                    revision,
                    letters: cli.text[..n].to_string(),
                    supersedes: if cli.typing { previous } else { 0 },
                    pinyin_engines: Vec::new(),
                })
                .await
                .map_err(|e| e.to_string())?
                .into_inner();
            if !matches!(
                reply.outcome,
                Some(pinyin_resolve_response::Outcome::Accepted(_))
            ) {
                println!("{n:>5} {round:>3}  rejected: {:?}", reply.outcome);
                continue;
            }
            previous = revision;
            let mut first: Option<Duration> = None;
            let mut last: Option<pinshuo_proto::client::PinyinSegmentResolved> = None;
            let deadline = Instant::now() + Duration::from_millis(cli.wait_ms);
            let mut done_at = None;
            while Instant::now() < deadline {
                let left = deadline - Instant::now();
                match tokio::time::timeout(left, events.message()).await {
                    Ok(Ok(Some(event))) => {
                        if let Some(pinyin_event::Event::SegmentResolved(r)) = event.event {
                            if r.segment_id != segment_id || r.revision != revision {
                                continue;
                            }
                            if first.is_none() && !r.texts.is_empty() {
                                first = Some(started.elapsed());
                            }
                            let done = r.done;
                            last = Some(r);
                            if done {
                                done_at = Some(started.elapsed());
                                break;
                            }
                        }
                    }
                    _ => break,
                }
            }
            let fmt = |d: Option<Duration>| {
                d.map(|d| format!("{:.0}", d.as_secs_f64() * 1000.0))
                    .unwrap_or_else(|| "-".into())
            };
            let (texts, top, lanes) = match &last {
                Some(r) => {
                    let lanes: Vec<String> = r
                        .lanes
                        .iter()
                        .map(|l| {
                            let mark = match l.state() {
                                PinyinLaneState::Active => ".",
                                PinyinLaneState::Dropped => "x",
                                _ => "?",
                            };
                            format!("{}{}", l.engine_id, mark)
                        })
                        .collect();
                    (
                        r.texts.len(),
                        r.texts.first().map(|t| t.chars().count()).unwrap_or(0),
                        lanes.join(" "),
                    )
                }
                None => (0, 0, "no events".to_string()),
            };
            if show {
                println!(
                    "{:>5} {:>3} {:>9} {:>9} {:>5} {:>5}  {}",
                    n,
                    round,
                    fmt(first),
                    fmt(done_at),
                    texts,
                    top,
                    lanes
                );
            }
            tokio::time::sleep(Duration::from_millis(if cli.typing { 60 } else { cli.gap_ms })).await;
        }
    }
    Ok(())
}
