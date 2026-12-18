//! Long-input probe: for a running pinyin backend, measures "the longer a pinyin segment, the longer per-key replay takes, and whether the top candidate is still right".
//!
//! Streaming segment parsing (`pinyin_segments.rs`) does this for each backend: reset, send the letters of the segment one by one, read the last candidates, then reset again.
//! So parsing a segment of n letters takes about the sum of the times of the first n key presses. The Gateway limits secondary backends by `pinyin_segment_deadline_ms` (default 600 ms),
//! and pre-judges with "time per letter × letter count", skipping the backend if it would exceed the limit. This probe connects directly to the backend's Unix socket, bypassing the Gateway, so it is not subject to the 64-letter limit.
//!
//! ```text
//! cargo run --release -p pinshuo-gateway --example long_input_probe -- \
//!     --run-dir /run/user/1000/pinshuo --backends wanxiang,doubao --rounds 3 --json out.json
//! ```
//!
//! For each backend: each round resets, types the same sentence key by key (`--text`, only a to z), and records at the checkpoints (`--checkpoints`)
//! the cumulative time, the last key's time, whether the top candidate covers the whole segment (`consumed_lens`), and the top 3 candidates. The output contains only the test sentence, no user content.
//! The session id is `long-probe-<backend>`, reset at the end of each round. When a backend is single-instance (Sogou, iFlytek, Doubao), the probe holds it while running, so run it when nobody is typing.

use std::time::{Duration, Instant};

use clap::Parser;
use hyper_util::rt::TokioIo;
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{pinyin_key_response, KeyEvent, PinyinKeyRequest, PinyinResetRequest};
use serde_json::json;
use tokio::net::UnixStream;
use tonic::transport::{Endpoint, Uri};
use tower::service_fn;

/// Test sentence (no spaces, no tones): about 190 letters, everyday spoken language.
const TEXT: &str = "jintiantianqihenhaowomenyiqiqugongyuanwanerhoudaokafeidianhekafeiranhouhuijiazuofanchiwanfanyihoukanyibuxindedianyingzaishuijiaoqianduyiduanshuhenkuaijiuguoqulejintianshiyigehenyoukuailedeyitianxiwangmingtianyeshi";

#[derive(Debug, Parser)]
struct Cli {
    /// Directory of the backend sockets; it contains <backend>.sock files
    #[arg(long, default_value = "/run/user/1000/pinshuo")]
    run_dir: String,
    #[arg(
        long,
        default_value = "wanxiang,doubao,sogou,xunfei,qqpinyin,baidu,wetype",
        value_delimiter = ','
    )]
    backends: Vec<String>,
    #[arg(long, default_value_t = 3)]
    rounds: u32,
    /// Test sentence, only a to z
    #[arg(long, default_value = TEXT)]
    text: String,
    #[arg(
        long,
        default_value = "8,16,24,32,48,64,80,96,128,160,190",
        value_delimiter = ','
    )]
    checkpoints: Vec<usize>,
    /// Timeout of each RPC (milliseconds); on timeout this backend is given up
    #[arg(long, default_value_t = 3000)]
    timeout_ms: u64,
    #[arg(long)]
    json: Option<std::path::PathBuf>,
}

struct Checkpoint {
    n: usize,
    cumulative_ms: f64,
    last_key_ms: f64,
    /// Number of letters consumed by the top candidate (0 or no `consumed_lens` means the whole segment; without `consumed_lens` this column carries no information).
    top_consumed: usize,
    /// Number of letters in the preedit reported by the backend: fewer than typed means the backend silently dropped letters.
    preedit_letters: usize,
    /// Number of Chinese characters in the top candidate.
    top_chars: usize,
    candidates: usize,
    top3: Vec<String>,
}

async fn connect(path: String) -> Result<EngineServiceClient<tonic::transport::Channel>, String> {
    let channel = Endpoint::try_from("http://[::]:50051")
        .map_err(|e| e.to_string())?
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path).await.map(TokioIo::new) }
        }))
        .await
        .map_err(|e| e.to_string())?;
    Ok(EngineServiceClient::new(channel))
}

async fn reset(
    client: &mut EngineServiceClient<tonic::transport::Channel>,
    session: &str,
    timeout: Duration,
) {
    let _ = tokio::time::timeout(
        timeout,
        client.pinyin_reset(PinyinResetRequest {
            session_id: session.to_string(),
        }),
    )
    .await;
}

/// Run one round: returns the checkpoints and the time of each key (milliseconds). If it fails midway, returns the parts so far and the reason.
async fn one_round(
    client: &mut EngineServiceClient<tonic::transport::Channel>,
    session: &str,
    text: &str,
    checkpoints: &[usize],
    timeout: Duration,
) -> (Vec<Checkpoint>, Vec<f64>, Option<String>) {
    reset(client, session, timeout).await;
    let mut points = Vec::new();
    let mut per_key = Vec::new();
    let started = Instant::now();
    for (i, ch) in text.chars().enumerate() {
        let n = i + 1;
        let t = Instant::now();
        let request = PinyinKeyRequest {
            session_id: session.to_string(),
            key: Some(KeyEvent {
                virtual_key: ch.to_ascii_uppercase() as u32,
                modifiers: None,
            }),
            candidate_page_size: 5,
            more_keys: Vec::new(),
        };
        let reply = match tokio::time::timeout(timeout, client.pinyin_key(request)).await {
            Ok(Ok(reply)) => reply.into_inner(),
            Ok(Err(status)) => {
                return (
                    points,
                    per_key,
                    Some(format!("key {n} RPC failed: {}", status.message())),
                )
            }
            Err(_) => return (points, per_key, Some(format!("key {n} timed out"))),
        };
        let last = t.elapsed();
        per_key.push(last.as_secs_f64() * 1000.0);
        let result = match reply.outcome {
            Some(pinyin_key_response::Outcome::Result(r)) => r,
            Some(pinyin_key_response::Outcome::Error(e)) => {
                return (points, per_key, Some(format!("key {n} backend error: {e:?}")))
            }
            None => return (points, per_key, Some(format!("no result for key {n}"))),
        };
        if checkpoints.contains(&n) {
            let list = result.candidates.unwrap_or_default();
            let top_consumed = match list.consumed_lens.first().copied() {
                Some(0) | None => n,
                Some(c) => c as usize,
            };
            points.push(Checkpoint {
                n,
                cumulative_ms: started.elapsed().as_secs_f64() * 1000.0,
                last_key_ms: last.as_secs_f64() * 1000.0,
                top_consumed,
                preedit_letters: result
                    .preedit
                    .chars()
                    .filter(|c| c.is_ascii_alphabetic() || matches!(c, 'ü' | 'Ü'))
                    .count(),
                top_chars: list.texts.first().map(|t| t.chars().count()).unwrap_or(0),
                candidates: list.texts.len(),
                top3: list.texts.iter().take(3).cloned().collect(),
            });
        }
    }
    (points, per_key, None)
}

fn median(v: &mut [f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    if cli.text.is_empty() || !cli.text.chars().all(|c| c.is_ascii_lowercase()) {
        eprintln!("--text may only contain lowercase letters");
        return std::process::ExitCode::from(2);
    }
    let timeout = Duration::from_millis(cli.timeout_ms);
    let mut report = Vec::new();
    for id in &cli.backends {
        let path = format!("{}/{id}.sock", cli.run_dir);
        let mut client = match connect(path).await {
            Ok(c) => c,
            Err(e) => {
                println!("== {id}: cannot connect ({e})");
                report.push(json!({"backend": id, "error": e}));
                continue;
            }
        };
        let session = format!("long-probe-{id}");
        let mut rounds: Vec<(Vec<Checkpoint>, Vec<f64>)> = Vec::new();
        let mut failure = None;
        for _ in 0..cli.rounds {
            let (points, per_key, err) =
                one_round(&mut client, &session, &cli.text, &cli.checkpoints, timeout).await;
            if let Some(e) = err {
                failure = Some(e);
                if points.is_empty() {
                    break;
                }
            }
            rounds.push((points, per_key));
            if failure.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        reset(&mut client, &session, timeout).await;

        println!(
            "== {id}{}",
            failure
                .as_ref()
                .map(|f| format!("  (interrupted: {f})"))
                .unwrap_or_default()
        );
        println!(
            "{:>5} {:>8} {:>7} {:>8} {:>5} {:>5}  top candidate",
            "letters", "cum ms", "last ms", "preedit", "top chars", "cands"
        );
        let mut rows = Vec::new();
        for &n in &cli.checkpoints {
            let hits: Vec<&Checkpoint> = rounds
                .iter()
                .filter_map(|(p, _)| p.iter().find(|c| c.n == n))
                .collect();
            if hits.is_empty() {
                continue;
            }
            let cumulative = median(&mut hits.iter().map(|c| c.cumulative_ms).collect::<Vec<_>>());
            let last = median(&mut hits.iter().map(|c| c.last_key_ms).collect::<Vec<_>>());
            let first = hits[0];
            println!(
                "{:>5} {:>8.0} {:>7.0} {:>8} {:>5} {:>5}  {}",
                n,
                cumulative,
                last,
                first.preedit_letters,
                first.top_chars,
                first.candidates,
                first.top3.join(" | ")
            );
            rows.push(json!({
                "letters": n, "cumulative_ms_p50": cumulative, "last_key_ms_p50": last,
                "top_consumed": first.top_consumed, "preedit_letters": first.preedit_letters, "top_chars": first.top_chars, "candidates": first.candidates, "top3": first.top3,
            }));
        }
        let mut all: Vec<f64> = rounds.iter().flat_map(|(_, k)| k.iter().copied()).collect();
        let keys = all.len();
        let p50 = median(&mut all);
        let p95 = if all.is_empty() {
            f64::NAN
        } else {
            all[((all.len() - 1) as f64 * 0.95).round() as usize]
        };
        let max = all.last().copied().unwrap_or(f64::NAN);
        println!("   per key: p50 {p50:.1} ms, p95 {p95:.1} ms, max {max:.1} ms ({keys} samples)");
        report.push(json!({
            "backend": id, "failure": failure, "key_p50_ms": p50, "key_p95_ms": p95, "key_max_ms": max, "checkpoints": rows,
        }));
    }
    if let Some(path) = &cli.json {
        let _ = std::fs::write(
            path,
            serde_json::to_string_pretty(&json!({"text_len": cli.text.len(), "backends": report}))
                .unwrap(),
        );
    }
    std::process::ExitCode::SUCCESS
}
