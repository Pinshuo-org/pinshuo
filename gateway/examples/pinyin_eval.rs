//! Multi-pinyin-backend fusion evaluation (single engine vs multi-engine fusion). Two steps:
//!
//! 1. `collect`: connects directly to each pinyin backend, types every input in the corpus (only a to z) key by key, and records the last preedit, candidate table and `consumed_lens`,
//!    appending them to the raw results file (JSONL). It can be interrupted and rerun; existing (backend, input) pairs are skipped.
//!    Before starting, it also reads each backend's own reported input-method software version (capability declaration `software.pinshuo.dev/*`) and appends it to `<raw results file>.software.jsonl`,
//!    one line per engine per collection; fields not reported are null.
//! 2. `fuse`: reads the raw results and, using the **production code** `pinyin_merge` (the same source file pulled in via `#[path]`; `--strategy` picks one of the built-in fusion strategies of decision 0072), offline-fuses any subset of backends,
//!    records for each input the rank of the reference answer in the fused result, the character error rate of the top candidate and whether the first character is right, writes JSON, and statistics are in `tools/pinyin-eval/analyze.py`.
//!
//! 3. `replay` (decision 0037): hands a file of selection records to the Gateway's personal lexicon in time order, and compares where the chosen word ranks under three orderings:
//!    only the first backend (the first of `--backends`), fusion without the lexicon, and fusion with the lexicon. It uses production code (`replay_selections`),
//!    reads only the raw results of `collect` and does not connect to backends. Each record line is `{"letters":"xiyou","text":"洗油"}` (optional `"consumed":5`, default is the whole segment),
//!    letters must be in the corpus; if there are no records, `--synth <count>` generates one from the corpus with a Zipf distribution (only for trial runs and rough tuning, not real use).
//!
//! Why offline fusion: each backend is connected to once, and all subsets (each single engine, each combination, each with one path removed) share the same backend answers,
//! so comparisons are paired (same input, same answers), and they are not affected by the Gateway's timed path dropping; what is measured is the quality of the ranking algorithm itself.
//!
//! ```text
//! cargo run --release -p pinshuo-gateway --example pinyin_eval -- collect \
//!     --corpus corpus.jsonl --out raw.jsonl --backends wanxiang,doubao,sogou
//! cargo run --release -p pinshuo-gateway --example pinyin_eval -- fuse \
//!     --corpus corpus.jsonl --raw raw.jsonl --subsets subsets.txt --out fused.json
//! ```
//!
//! ```text
//! cargo run --release -p pinshuo-gateway --example pinyin_eval -- replay \
//!     --corpus corpus.jsonl --raw raw.jsonl --backends wanxiang,libime,rime-ice --log selections.jsonl
//! ```
//!
//! Corpus line: `{"id":"chat-00001","scenario":"chat","text":"你好吗","letters":"nihaoma"}`.
//! Run it when nobody is using the input method: single-instance backends (Sogou, Doubao) are held while it runs, and the session id is `eval-<backend>-<sequence>`.

#![allow(dead_code)]

#[path = "../src/frontend/pinyin_merge.rs"]
mod pinyin_merge;

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use hyper_util::rt::TokioIo;
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{
    pinyin_key_response, GetCapabilitiesRequest, KeyEvent, PinyinKeyRequest, PinyinResetRequest,
};
use pinshuo_proto::feature;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::UnixStream;
use tokio::sync::Mutex;
use tonic::transport::{Channel, Endpoint, Uri};
use tower::service_fn;

use pinyin_merge::{merge, normalize_consumed, LaneList};

/// Same as `pinyin::PAGE_SIZE` and `pinyin_multi::MERGED_PAGES`.
const PAGE_SIZE: usize = 5;
const MERGED_PAGES: usize = 3;
/// Maximum number of candidates kept per backend per input (fusion only looks at the first 15 items; the rest is kept for deep pages used in coverage-level judgment).
const KEEP: usize = 30;

#[derive(Debug, Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    Collect {
        #[arg(long)]
        corpus: std::path::PathBuf,
        #[arg(long)]
        out: std::path::PathBuf,
        #[arg(long, default_value = "/run/user/1000/pinshuo")]
        run_dir: String,
        #[arg(long, value_delimiter = ',')]
        backends: Vec<String>,
        /// Concurrent sessions per backend, written as `wanxiang=4,doubao=1`; default is 1.
        #[arg(long, value_delimiter = ',')]
        workers: Vec<String>,
        /// Only process the first n inputs (for a trial run).
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long, default_value_t = 3000)]
        timeout_ms: u64,
        /// Send one request per input (`more_keys`, decision 0033). Only applies to backends that declare key-batch; the rest still go key by key.
        #[arg(long)]
        batch: bool,
        /// The preedit of these backends must equal the input letters (ignoring apostrophes and case), otherwise this item counts as a failure and is retried.
        /// Bridges to commercial input methods sometimes drop keys (preedit missing the start or only keeping the end); candidates with dropped keys are not the engine's answer to this input and must not be stored.
        #[arg(long, value_delimiter = ',')]
        strict: Vec<String>,
    },
    /// Compare key-by-key and batch: for each backend, type the first `limit` inputs twice each, compare whether preedit and first-page candidates match, and report the average time of both methods.
    BatchCheck {
        #[arg(long)]
        corpus: std::path::PathBuf,
        #[arg(long, default_value = "/run/user/1000/pinshuo")]
        run_dir: String,
        #[arg(long, value_delimiter = ',')]
        backends: Vec<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    /// Measure latency key by key: for each backend, type the first `limit` inputs in turn and record the RPC time of every key (only used to locate where the slowness is).
    Latency {
        #[arg(long)]
        corpus: std::path::PathBuf,
        #[arg(long)]
        out: std::path::PathBuf,
        #[arg(long, default_value = "/run/user/1000/pinshuo")]
        run_dir: String,
        #[arg(long, value_delimiter = ',')]
        backends: Vec<String>,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    /// Personal lexicon replay (decision 0037): see the file header.
    Replay {
        #[arg(long)]
        corpus: std::path::PathBuf,
        #[arg(long)]
        raw: std::path::PathBuf,
        /// Backends taking part in fusion; the order is the priority, and the first one is the backend of the "use only it" row.
        #[arg(long, value_delimiter = ',')]
        backends: Vec<String>,
        /// Selection records (JSONL). Without this, `--synth` must be given.
        #[arg(long)]
        log: Option<std::path::PathBuf>,
        /// Generate this many selection records from the corpus (entries of 2 to 8 characters whose first path answered, repeated by a Zipf distribution).
        #[arg(long)]
        synth: Option<usize>,
        /// Number of distinct words when generating records.
        #[arg(long, default_value_t = 60)]
        pool: usize,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Simulated interval between two adjacent records (seconds); lexicon decay is computed from it.
        #[arg(long, default_value_t = 120)]
        gap_secs: u64,
        /// Config line appended to the `[gateway]` table, e.g. `--set 'lexicon_first_threshold = 3.0'`; may be repeated.
        #[arg(long = "set")]
        set: Vec<String>,
        /// Self-learning backends (their candidates only get a reduced personal bonus).
        #[arg(long, value_delimiter = ',')]
        self_learning: Vec<String>,
    },
    Fuse {
        #[arg(long)]
        corpus: std::path::PathBuf,
        #[arg(long)]
        raw: std::path::PathBuf,
        /// Subset file: one subset per line, backends separated by commas; the order is the priority (the first is the anchor engine).
        #[arg(long)]
        subsets: std::path::PathBuf,
        #[arg(long)]
        out: std::path::PathBuf,
        /// Only use the first n inputs of the corpus. The corpus interleaves scenarios, so the first n are balanced across scenarios.
        #[arg(long)]
        limit: Option<usize>,
        /// Write the first `--dump-top` items of the fusion result (text, letters consumed, the backend that gave it) into this JSONL, for analyzing other questions later.
        /// Only write the single-engine subsets and the largest subset (the full set), one line per input per subset.
        #[arg(long)]
        dump: Option<std::path::PathBuf>,
        #[arg(long, default_value_t = 3)]
        dump_top: usize,
        /// The fusion strategy (decision 0072): `coverage-majority` (the production default), `rrf`, `anchor` or `majority`. The lane order of a subset is its priority, which `anchor` follows.
        #[arg(long, default_value = "coverage-majority")]
        strategy: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
struct Item {
    id: String,
    scenario: String,
    text: String,
    letters: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Raw {
    e: String,
    id: String,
    ok: bool,
    #[serde(default)]
    err: String,
    #[serde(default)]
    preedit: String,
    #[serde(default)]
    page_size: u32,
    #[serde(default)]
    texts: Vec<String>,
    #[serde(default)]
    consumed: Vec<u32>,
    #[serde(default)]
    ms: f64,
}

fn read_corpus(path: &std::path::Path) -> Vec<Item> {
    std::fs::read_to_string(path)
        .expect("read corpus")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("corpus line"))
        .collect()
}

async fn connect(path: String) -> Result<EngineServiceClient<Channel>, String> {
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

async fn reset(client: &mut EngineServiceClient<Channel>, session: &str, timeout: Duration) {
    let _ = tokio::time::timeout(
        timeout,
        client.pinyin_reset(PinyinResetRequest {
            session_id: session.to_string(),
        }),
    )
    .await;
}

async fn type_one(
    client: &mut EngineServiceClient<Channel>,
    session: &str,
    engine: &str,
    item: &Item,
    timeout: Duration,
    batch: bool,
) -> Raw {
    let failed = |err: String, ms: f64| Raw {
        e: engine.to_string(),
        id: item.id.clone(),
        ok: false,
        err,
        preedit: String::new(),
        page_size: 0,
        texts: Vec::new(),
        consumed: Vec::new(),
        ms,
    };
    reset(client, session, timeout).await;
    let started = Instant::now();
    let mut last = None;
    let key_of = |ch: char| KeyEvent {
        virtual_key: ch.to_ascii_uppercase() as u32,
        modifiers: None,
    };
    let letters: Vec<char> = item.letters.chars().collect();
    // Batch: the first letter goes in `key`, the rest in `more_keys`; one request reads the candidates only once (decision 0033).
    let groups: Vec<&[char]> = if batch {
        vec![&letters[..]]
    } else {
        letters.chunks(1).collect()
    };
    for (i, group) in groups.iter().enumerate() {
        let request = PinyinKeyRequest {
            session_id: session.to_string(),
            key: Some(key_of(group[0])),
            candidate_page_size: PAGE_SIZE as u32,
            more_keys: group[1..].iter().map(|c| key_of(*c)).collect(),
        };
        let reply = match tokio::time::timeout(timeout, client.pinyin_key(request)).await {
            Ok(Ok(reply)) => reply.into_inner(),
            Ok(Err(status)) => {
                reset(client, session, timeout).await;
                return failed(
                    format!("key {} RPC failed: {}", i + 1, status.message()),
                    started.elapsed().as_secs_f64() * 1000.0,
                );
            }
            Err(_) => {
                reset(client, session, timeout).await;
                return failed(
                    format!("key {} timed out", i + 1),
                    started.elapsed().as_secs_f64() * 1000.0,
                );
            }
        };
        match reply.outcome {
            Some(pinyin_key_response::Outcome::Result(r)) => last = Some(r),
            Some(pinyin_key_response::Outcome::Error(e)) => {
                reset(client, session, timeout).await;
                return failed(
                    format!("key {} backend error: {:?}", i + 1, e.code()),
                    started.elapsed().as_secs_f64() * 1000.0,
                );
            }
            None => {
                return failed(
                    format!("no result for key {}", i + 1),
                    started.elapsed().as_secs_f64() * 1000.0,
                )
            }
        }
    }
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    reset(client, session, timeout).await;
    let Some(result) = last else {
        return failed("empty input".into(), ms);
    };
    let list = result.candidates.unwrap_or_default();
    Raw {
        e: engine.to_string(),
        id: item.id.clone(),
        ok: true,
        err: String::new(),
        preedit: result.preedit,
        page_size: list.page_size,
        texts: list.texts.iter().take(KEEP).cloned().collect(),
        consumed: if list.consumed_lens.len() == list.texts.len() {
            list.consumed_lens.iter().take(KEEP).copied().collect()
        } else {
            Vec::new()
        },
        ms,
    }
}

async fn supports_batch(client: &mut EngineServiceClient<Channel>) -> bool {
    match client.get_capabilities(GetCapabilitiesRequest {}).await {
        Ok(r) => r.into_inner().feature_enabled(feature::KEY_BATCH),
        Err(_) => false,
    }
}

async fn batch_check(
    corpus: std::path::PathBuf,
    run_dir: String,
    backends: Vec<String>,
    limit: usize,
    timeout_ms: u64,
) {
    let items = read_corpus(&corpus);
    let timeout = Duration::from_millis(timeout_ms);
    for engine in &backends {
        let mut client = connect(format!("{run_dir}/{engine}.sock")).await.expect("connect to backend");
        if !supports_batch(&mut client).await {
            println!("{engine}: did not declare key-batch, skipping");
            continue;
        }
        let (mut n, mut same_pre, mut same_page, mut same_top1) = (0, 0, 0, 0);
        // Control group: type key by key once more, to see how unstable the engine is between its two runs (cloud candidates and timing both make it unstable).
        let (mut ctl_pre, mut ctl_page, mut ctl_top1) = (0, 0, 0);
        let (mut ms_seq, mut ms_batch) = (0.0, 0.0);
        let mut failed = 0;
        for item in items.iter().take(limit) {
            let a = type_one(&mut client, "chk-seq", engine, item, timeout, false).await;
            let b = type_one(&mut client, "chk-bat", engine, item, timeout, true).await;
            let c = type_one(&mut client, "chk-seq2", engine, item, timeout, false).await;
            if !a.ok || !b.ok || !c.ok {
                failed += 1;
                continue;
            }
            n += 1;
            ms_seq += a.ms;
            ms_batch += b.ms;
            same_pre += (a.preedit == b.preedit) as u32;
            let page = |r: &Raw| r.texts.iter().take(PAGE_SIZE).cloned().collect::<Vec<_>>();
            same_page += (page(&a) == page(&b)) as u32;
            same_top1 += (a.texts.first() == b.texts.first()) as u32;
            ctl_pre += (a.preedit == c.preedit) as u32;
            ctl_page += (page(&a) == page(&c)) as u32;
            ctl_top1 += (a.texts.first() == c.texts.first()) as u32;
            if a.preedit != b.preedit || a.texts.first() != b.texts.first() {
                println!(
                    "  diff {}: key-by-key {:?} {:?} | batch {:?} {:?} | key-by-key again {:?} {:?}",
                    item.id,
                    a.preedit,
                    a.texts.first(),
                    b.preedit,
                    b.texts.first(),
                    c.preedit,
                    c.texts.first()
                );
            }
        }
        let pct = |x: u32| 100.0 * x as f64 / n.max(1) as f64;
        println!(
            "{engine}: valid {n} (failed {failed}); preedit match {:.1}%, top match {:.1}%, first-page 5 match {:.1}%; average time key-by-key {:.0} ms -> batch {:.0} ms",
            pct(same_pre),
            pct(same_top1),
            pct(same_page),
            ms_seq / n.max(1) as f64,
            ms_batch / n.max(1) as f64
        );
        println!(
            "{engine}: control (key-by-key vs key-by-key again) preedit match {:.1}%, top match {:.1}%, first-page 5 match {:.1}%",
            pct(ctl_pre),
            pct(ctl_top1),
            pct(ctl_page)
        );
    }
}

/// Records the input-method software info each backend reports about itself, appended to `<out>.software.jsonl`, one line per engine per collection.
/// The versions are read by the backend at startup from the installed program, package database or scheme files (`software.pinshuo.dev/*`), not guessed by the evaluation program;
/// fields a backend did not report are null and are not filled in. Only values taken at collection time count; a version looked up afterwards cannot prove which one was in use at the time.
async fn record_software(out: &std::path::Path, run_dir: &str, backends: &[String]) {
    let mut name = out.as_os_str().to_owned();
    name.push(".software.jsonl");
    let path = std::path::PathBuf::from(name);
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else {
        eprintln!("cannot open {}, software version not recorded", path.display());
        return;
    };
    let recorded_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for engine in backends {
        let line = match connect(format!("{run_dir}/{engine}.sock")).await {
            Ok(mut client) => match client.get_capabilities(GetCapabilitiesRequest {}).await {
                Ok(r) => {
                    let caps = r.into_inner();
                    eprintln!(
                        "[{engine}] software version: {} (data {}, source {})",
                        caps.software_version().unwrap_or("not reported"),
                        caps.software_data_version().unwrap_or("not reported"),
                        caps.software_source().unwrap_or("not reported"),
                    );
                    json!({
                        "recorded_unix": recorded_unix,
                        "engine": engine,
                        "engine_id": caps.engine_id,
                        "engine_version": caps.engine_version,
                        "software_version": caps.software_version(),
                        "software_data_version": caps.software_data_version(),
                        "software_source": caps.software_source(),
                    })
                }
                Err(e) => json!({ "recorded_unix": recorded_unix, "engine": engine, "error": format!("failed to read declaration: {}", e.code()) }),
            },
            Err(e) => json!({ "recorded_unix": recorded_unix, "engine": engine, "error": format!("cannot connect: {e}") }),
        };
        let _ = writeln!(file, "{line}");
    }
}

async fn collect(
    batch: bool,
    strict: Vec<String>,
    corpus: std::path::PathBuf,
    out: std::path::PathBuf,
    run_dir: String,
    backends: Vec<String>,
    workers: Vec<String>,
    limit: Option<usize>,
    timeout_ms: u64,
) {
    let mut items = read_corpus(&corpus);
    if let Some(n) = limit {
        items.truncate(n);
    }
    let timeout = Duration::from_millis(timeout_ms);
    let worker_count: HashMap<String, usize> = workers
        .iter()
        .filter_map(|w| w.split_once('='))
        .filter_map(|(k, v)| v.parse().ok().map(|v| (k.to_string(), v)))
        .collect();
    let mut done: HashSet<(String, String)> = HashSet::new();
    if let Ok(text) = std::fs::read_to_string(&out) {
        for line in text.lines() {
            // Only successes count as done; failures (backend temporarily unavailable, timeouts) are retried on rerun, and `fuse` reads the last record for the same input.
            if let Ok(r) = serde_json::from_str::<Raw>(line) {
                if r.ok {
                    done.insert((r.e, r.id));
                }
            }
        }
    }
    let sink = Arc::new(Mutex::new(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&out)
            .expect("open output"),
    ));
    record_software(&out, &run_dir, &backends).await;
    let started = Instant::now();
    let mut handles = Vec::new();
    for engine in backends {
        let todo: Vec<Item> = items
            .iter()
            .filter(|i| !done.contains(&(engine.clone(), i.id.clone())))
            .cloned()
            .collect();
        eprintln!("[{engine}] to process {} / {}", todo.len(), items.len());
        let queue = Arc::new(Mutex::new(todo.into_iter().rev().collect::<Vec<_>>()));
        let n = worker_count.get(&engine).copied().unwrap_or(1).max(1);
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for w in 0..n {
            let path = format!("{run_dir}/{engine}.sock");
            let strict_engine = strict.contains(&engine);
            let engine = engine.clone();
            let queue = queue.clone();
            let sink = sink.clone();
            let counter = counter.clone();
            handles.push(tokio::spawn(async move {
                let mut client = match connect(path).await {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("[{engine}] cannot connect: {e}");
                        return;
                    }
                };
                let session = format!("eval-{engine}-{w}");
                let use_batch = batch && supports_batch(&mut client).await;
                if batch && !use_batch {
                    eprintln!("[{engine}] did not declare key-batch, collecting key by key");
                }
                let mut consecutive_failures = 0u32;
                loop {
                    let item = { queue.lock().await.pop() };
                    let Some(item) = item else { break };
                    // When the backend is temporarily unavailable (e.g. restarting the bridge), wait a while and retry, up to 3 times; if it still fails, record one failure, and the next rerun fills it in.
                    // Strict mode: a preedit that does not match the input means keys were dropped; treat it as a failure (also retried).
                    let check = |mut raw: Raw| {
                        if strict_engine && raw.ok {
                            let got = raw.preedit.replace('\'', "").to_lowercase();
                            let want = item.letters.to_lowercase();
                            // iFlytek's composition string is at most about 60 letters; longer inputs only accept the first 60. This is the engine's own behavior, not dropped keys.
                            let capped = want.starts_with(&got) && got.len() >= 55;
                            if got != want && !capped {
                                raw.err = format!("preedit does not match input: {got}");
                                raw.ok = false;
                            }
                        }
                        raw
                    };
                    let mut raw = check(type_one(&mut client, &session, &engine, &item, timeout, use_batch).await);
                    for _ in 0..4 {
                        if raw.ok {
                            break;
                        }
                        // The preedit from the batch does not match (for long inputs iFlytek drops the last few keys): this item is retyped key by key instead.
                        let mismatch = raw.err.starts_with("preedit");
                        tokio::time::sleep(Duration::from_secs(if mismatch { 1 } else { 3 })).await;
                        raw = check(type_one(&mut client, &session, &engine, &item, timeout, use_batch && !mismatch).await);
                        if mismatch && !raw.ok {
                            // Only a key-by-key mismatch counts as a real failure; later retries continue key by key.
                            raw = check(type_one(&mut client, &session, &engine, &item, timeout, false).await);
                        }
                    }
                    if raw.ok {
                        consecutive_failures = 0;
                    } else {
                        consecutive_failures += 1;
                    }
                    {
                        let mut f = sink.lock().await;
                        let _ = writeln!(f, "{}", serde_json::to_string(&raw).unwrap());
                    }
                    let c = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    if c % 500 == 0 {
                        eprintln!(
                            "[{engine}] done {c}, took {:.0}s",
                            started.elapsed().as_secs_f64()
                        );
                    }
                    if consecutive_failures >= 30 {
                        eprintln!("[{engine}] 30 inputs failed in a row (each tried 3 times), stopping this session; after the backend recovers, rerun the same command to resume");
                        break;
                    }
                }
            }));
        }
    }
    for h in handles {
        let _ = h.await;
    }
    eprintln!("done, took {:.0}s", started.elapsed().as_secs_f64());
}

/// Same as `pinyin_multi::is_pinyin_letter`: `ü` counts as a letter (key `v`).
fn is_pinyin_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, 'ü' | 'Ü')
}

/// Same as `pinyin_multi::letters_before`.
fn letters_before(preedit: &str, len: u32) -> u32 {
    preedit
        .char_indices()
        .take_while(|(at, _)| (*at as u32) < len)
        .filter(|(_, c)| is_pinyin_letter(*c))
        .count() as u32
}

fn edit_distance(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Converts one backend's raw answer into a fusion path; ones that do not qualify (failed, no candidates, wrong page size, preedit letter count not matching the input) return `None`, consistent with `fuse`.
fn lane_of(r: &Raw, total: u32) -> Option<pinshuo_gateway::ReplayLane> {
    if !r.ok || r.texts.is_empty() || r.page_size as usize != PAGE_SIZE {
        return None;
    }
    if r.preedit.chars().filter(|c| is_pinyin_letter(*c)).count() as u32 != total {
        return None;
    }
    let plen = r.preedit.len() as u32;
    let consumed = normalize_consumed(&r.consumed, r.texts.len(), plen)
        .into_iter()
        .map(|n| letters_before(&r.preedit, n))
        .collect();
    Some(pinshuo_gateway::ReplayLane { texts: r.texts.clone(), consumed })
}

#[allow(clippy::too_many_arguments)]
fn replay(
    corpus: std::path::PathBuf,
    raw: std::path::PathBuf,
    backends: Vec<String>,
    log: Option<std::path::PathBuf>,
    synth: Option<usize>,
    pool: usize,
    seed: u64,
    gap_secs: u64,
    set: Vec<String>,
    self_learning: Vec<String>,
) {
    assert!(!backends.is_empty(), "at least one --backends is required");
    let items = read_corpus(&corpus);
    let mut by_engine: HashMap<String, HashMap<String, Raw>> = HashMap::new();
    for line in std::fs::read_to_string(&raw).expect("read raw results").lines() {
        if let Ok(r) = serde_json::from_str::<Raw>(line) {
            if backends.contains(&r.e) {
                by_engine.entry(r.e.clone()).or_default().insert(r.id.clone(), r);
            }
        }
    }
    let lanes_of = |item: &Item| -> Vec<pinshuo_gateway::ReplayLane> {
        let total = item.letters.len() as u32;
        backends
            .iter()
            .filter_map(|e| by_engine.get(e).and_then(|m| m.get(&item.id)).and_then(|r| lane_of(r, total)))
            .collect()
    };
    // Entries the first path did not answer cannot be compared with "first path only", so they are not recorded.
    let first_answers = |item: &Item| {
        by_engine
            .get(&backends[0])
            .and_then(|m| m.get(&item.id))
            .and_then(|r| lane_of(r, item.letters.len() as u32))
            .is_some()
    };

    // Selection records: (letters, text, consumed).
    let mut chosen: Vec<(Item, u32)> = Vec::new();
    if let Some(path) = &log {
        let by_letters: HashMap<&str, &Item> = items.iter().map(|i| (i.letters.as_str(), i)).collect();
        let mut skipped = 0;
        for line in std::fs::read_to_string(path).expect("read selection records").lines().filter(|l| !l.trim().is_empty()) {
            let v: serde_json::Value = serde_json::from_str(line).expect("record line");
            let letters = v["letters"].as_str().expect("letters");
            let text = v["text"].as_str().expect("text");
            let Some(item) = by_letters.get(letters).filter(|i| first_answers(i)) else {
                skipped += 1;
                continue;
            };
            let consumed = v["consumed"].as_u64().map_or(letters.len() as u32, |n| n as u32);
            chosen.push((Item { text: text.to_string(), ..(*item).clone() }, consumed));
        }
        if skipped > 0 {
            eprintln!("{skipped} records not found in the corpus or the first path, skipped");
        }
    } else if let Some(n) = synth {
        let mut candidates: Vec<&Item> = items
            .iter()
            .filter(|i| (2..=8).contains(&i.text.chars().count()) && first_answers(i))
            .collect();
        let mut rng = seed.max(1);
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        // After shuffling, take the first pool as "common words", then draw n times by Zipf (1/rank).
        for i in (1..candidates.len()).rev() {
            candidates.swap(i, (next() % (i as u64 + 1)) as usize);
        }
        candidates.truncate(pool.max(1));
        let weights: Vec<f64> = (1..=candidates.len()).map(|r| 1.0 / r as f64).collect();
        let sum: f64 = weights.iter().sum();
        for _ in 0..n {
            let mut x = (next() % 1_000_000) as f64 / 1_000_000.0 * sum;
            let mut at = 0;
            while at + 1 < weights.len() && x >= weights[at] {
                x -= weights[at];
                at += 1;
            }
            let item = candidates[at];
            chosen.push((item.clone(), item.letters.len() as u32));
        }
    } else {
        panic!("--log or --synth is required");
    }
    assert!(!chosen.is_empty(), "no selection records to replay");

    let extra = set.join("\n");
    let config = pinshuo_gateway::GatewayConfig::from_toml_str(&format!(
        "[gateway]\nlisten = \"unix:/tmp/pinshuo-eval.sock\"\nlexicon = true\nlexicon_path = \"off\"\n{extra}\n[[backend]]\nid = \"eval\"\naddress = \"unix:/tmp/eval.sock\"\n"
    ))
    .expect("config");
    let learning: Vec<bool> = backends.iter().map(|b| self_learning.contains(b)).collect();
    let entries: Vec<pinshuo_gateway::ReplayEntry> = chosen
        .iter()
        .map(|(item, consumed)| pinshuo_gateway::ReplayEntry {
            letters: item.letters.clone(),
            chosen: item.text.clone(),
            consumed: *consumed,
            lanes: lanes_of(item),
        })
        .collect();
    let ranks = pinshuo_gateway::replay_selections(&config.gateway, &learning, &entries, gap_secs);

    let row = |name: &str, pick: &dyn Fn(&pinshuo_gateway::ReplayRanks) -> Option<usize>, filter: &dyn Fn(&pinshuo_gateway::ReplayRanks) -> bool| {
        let sel: Vec<_> = ranks.iter().filter(|r| filter(r)).collect();
        let n = sel.len().max(1) as f64;
        let top1 = sel.iter().filter(|r| pick(r) == Some(0)).count() as f64;
        let top5 = sel.iter().filter(|r| pick(r).is_some_and(|k| k < 5)).count() as f64;
        println!("  {name:<28} top-1 {:>6.1}%  top-5 {:>6.1}%  (n={})", top1 / n * 100.0, top5 / n * 100.0, sel.len());
    };
    println!("selection records {}, backends {}, interval {} s, config {:?}", ranks.len(), backends.join(","), gap_secs, set);
    let groups: [(&str, Box<dyn Fn(&pinshuo_gateway::ReplayRanks) -> bool>); 3] = [
        ("all", Box::new(|_| true)),
        ("first time seen (chosen 0 times before)", Box::new(|r| r.seen_before == 0)),
        ("repeated (chosen 3+ times before)", Box::new(|r| r.seen_before >= 3)),
    ];
    for (title, filter) in &groups {
        println!("{title}:");
        row(&format!("only {}", backends[0]), &|r| r.alone, filter.as_ref());
        row("fusion, lexicon off", &|r| r.off, filter.as_ref());
        row("fusion, lexicon on", &|r| r.on, filter.as_ref());
    }
}

fn fuse(
    corpus: std::path::PathBuf,
    raw: std::path::PathBuf,
    subsets: std::path::PathBuf,
    out: std::path::PathBuf,
    limit: Option<usize>,
    dump: Option<std::path::PathBuf>,
    dump_top: usize,
    strategy: &str,
) {
    let strategy = pinyin_merge::FusionStrategy::from_id(strategy).unwrap_or_else(|| {
        let known: Vec<&str> = pinyin_merge::FusionStrategy::ALL.iter().map(|s| s.id()).collect();
        panic!("unknown strategy {strategy:?}; the built-in ones are {known:?}")
    });
    let mut items = read_corpus(&corpus);
    if let Some(n) = limit {
        items.truncate(n);
    }
    let mut by_engine: HashMap<String, HashMap<String, Raw>> = HashMap::new();
    for line in std::fs::read_to_string(&raw).expect("read raw results").lines() {
        if let Ok(r) = serde_json::from_str::<Raw>(line) {
            by_engine.entry(r.e.clone()).or_default().insert(r.id.clone(), r);
        }
    }
    let subset_list: Vec<Vec<String>> = std::fs::read_to_string(&subsets)
        .expect("read subsets")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split(',').map(|s| s.trim().to_string()).collect())
        .collect();

    let largest = subset_list.iter().map(Vec::len).max().unwrap_or(0);
    let mut dump_file = dump.map(|p| std::io::BufWriter::new(std::fs::File::create(p).expect("create dump")));
    let mut results = Vec::new();
    for subset in &subset_list {
        let dump_this = subset.len() == 1 || subset.len() == largest;
        let mut ranks = Vec::with_capacity(items.len());
        let mut cers = Vec::with_capacity(items.len());
        let mut firsts = Vec::with_capacity(items.len());
        let mut lanes_used = Vec::with_capacity(items.len());
        for item in &items {
            let total = item.letters.len() as u32;
            let truth: Vec<char> = item.text.chars().collect();
            let mut lists = Vec::new();
            for (lane, engine) in subset.iter().enumerate() {
                let Some(r) = by_engine.get(engine).and_then(|m| m.get(&item.id)) else {
                    continue;
                };
                // Consistent with `pinyin_multi::install`: paths with no candidates, page size not 5, or preedit letter count not matching the input do not take part.
                if !r.ok || r.texts.is_empty() || r.page_size as usize != PAGE_SIZE {
                    continue;
                }
                let letters = r.preedit.chars().filter(|c| is_pinyin_letter(*c)).count() as u32;
                if letters != total {
                    continue;
                }
                let plen = r.preedit.len() as u32;
                let consumed: Vec<u32> = normalize_consumed(&r.consumed, r.texts.len(), plen)
                    .into_iter()
                    .map(|n| letters_before(&r.preedit, n))
                    .collect();
                lists.push(LaneList {
                    lane,
                    weight: 1.0,
                    texts: r.texts.clone(),
                    consumed,
                });
            }
            lanes_used.push(lists.len() as u32);
            let merged = strategy.merge(&lists, total, MERGED_PAGES * PAGE_SIZE);
            if dump_this {
                if let Some(f) = dump_file.as_mut() {
                    let top: Vec<_> = merged
                        .iter()
                        .take(dump_top)
                        .map(|m| {
                            let src: Vec<&str> =
                                m.sources.iter().map(|s| subset[s.lane].as_str()).collect();
                            json!({"t": m.text, "c": m.consumed, "src": src})
                        })
                        .collect();
                    let line = json!({"id": item.id, "subset": subset.join(","), "top": top});
                    let _ = writeln!(f, "{line}");
                }
            }
            // Rank: position in the fusion result of the candidate committed for the whole segment (text equals the answer and consumes all letters), starting at 1; 0 if absent.
            let rank = merged
                .iter()
                .position(|m| m.text == item.text && m.consumed >= total)
                .map(|p| p + 1)
                .unwrap_or(0);
            ranks.push(rank as u32);
            match merged.first() {
                Some(top) => {
                    let chars: Vec<char> = top.text.chars().collect();
                    firsts.push(u32::from(chars.first() == truth.first()));
                    if top.consumed >= total {
                        let d = edit_distance(&chars, &truth);
                        cers.push(((d as f64 / truth.len() as f64) * 1000.0).round() as i64);
                    } else {
                        cers.push(-1);
                    }
                }
                None => {
                    firsts.push(0);
                    cers.push(-2);
                }
            }
        }
        results.push(json!({
            "subset": subset,
            "rank": ranks,
            "cer_milli": cers,
            "first_char_ok": firsts,
            "lanes": lanes_used,
        }));
    }
    let scenarios: Vec<&str> = items.iter().map(|i| i.scenario.as_str()).collect();
    let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let lens: Vec<usize> = items.iter().map(|i| i.text.chars().count()).collect();
    // Coverage: whether a backend has a record for an input (none = not run, not a failure). Analysis only compares inputs that all participating backends ran.
    let mut coverage = serde_json::Map::new();
    let mut engines: Vec<&String> = by_engine.keys().collect();
    engines.sort();
    for engine in engines {
        let have: Vec<u8> = items
            .iter()
            .map(|i| u8::from(by_engine[engine].contains_key(&i.id)))
            .collect();
        coverage.insert(engine.clone(), json!(have));
    }
    let doc = json!({
        "ids": ids, "scenarios": scenarios, "chars": lens,
        "coverage": coverage, "results": results,
    });
    std::fs::write(&out, serde_json::to_string(&doc).unwrap()).expect("write result");
    eprintln!("wrote {}: {} subsets, {} inputs", out.display(), subset_list.len(), items.len());
}

async fn latency(
    corpus: std::path::PathBuf,
    out: std::path::PathBuf,
    run_dir: String,
    backends: Vec<String>,
    limit: usize,
    timeout_ms: u64,
) {
    let items = read_corpus(&corpus);
    let timeout = Duration::from_millis(timeout_ms);
    let mut file = std::io::BufWriter::new(std::fs::File::create(&out).expect("create output"));
    for engine in &backends {
        let mut client = connect(format!("{run_dir}/{engine}.sock")).await.expect("connect to backend");
        for item in items.iter().take(limit) {
            let started = Instant::now();
            reset(&mut client, "lat", timeout).await;
            let reset_ms = started.elapsed().as_secs_f64() * 1000.0;
            let total = item.letters.chars().count();
            for (i, ch) in item.letters.chars().enumerate() {
                let request = PinyinKeyRequest {
                    session_id: "lat".to_string(),
                    key: Some(KeyEvent {
                        virtual_key: ch.to_ascii_uppercase() as u32,
                        modifiers: None,
                    }),
                    candidate_page_size: PAGE_SIZE as u32,
                    more_keys: Vec::new(),
                };
                let t = Instant::now();
                let r = tokio::time::timeout(timeout, client.pinyin_key(request)).await;
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                let ok = matches!(r, Ok(Ok(_)));
                let line = json!({"e": engine, "id": item.id, "pos": i + 1, "len": total,
                    "ms": ms, "reset_ms": if i == 0 { reset_ms } else { -1.0 }, "ok": ok});
                let _ = writeln!(file, "{line}");
                if !ok {
                    break;
                }
            }
            reset(&mut client, "lat", timeout).await;
        }
        let _ = file.flush();
        eprintln!("{engine} done");
    }
}

#[tokio::main]
async fn main() {
    match Cli::parse().command {
        Command::Latency {
            corpus,
            out,
            run_dir,
            backends,
            limit,
            timeout_ms,
        } => latency(corpus, out, run_dir, backends, limit, timeout_ms).await,
        Command::Collect {
            corpus,
            out,
            run_dir,
            backends,
            workers,
            limit,
            timeout_ms,
            batch,
            strict,
        } => collect(batch, strict, corpus, out, run_dir, backends, workers, limit, timeout_ms).await,
        Command::BatchCheck {
            corpus,
            run_dir,
            backends,
            limit,
            timeout_ms,
        } => batch_check(corpus, run_dir, backends, limit, timeout_ms).await,
        Command::Fuse {
            corpus,
            raw,
            subsets,
            out,
            limit,
            dump,
            dump_top,
            strategy,
        } => fuse(corpus, raw, subsets, out, limit, dump, dump_top, &strategy),
        Command::Replay {
            corpus,
            raw,
            backends,
            log,
            synth,
            pool,
            seed,
            gap_secs,
            set,
            self_learning,
        } => replay(corpus, raw, backends, log, synth, pool, seed, gap_secs, set, self_learning),
    }
}
