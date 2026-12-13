//! 长输入探针:对运行中的拼音后端,量"一段拼音越长,逐键重放要多久、首选候选还对不对"。
//!
//! 流式分段解析(`pinyin_segments.rs`)对每个后端的做法是:重置,把这一段的字母逐个发进去,读最后一次的候选,再重置。
//! 所以一段 n 个字母的解析耗时约等于前 n 个按键的耗时之和;Gateway 对次要后端按 `pinyin_segment_deadline_ms`(默认 600 ms)限时,
//! 并按"每字母耗时 × 字母数"预判,超了就不问。本探针直接连后端的 Unix socket,不经 Gateway,所以不受 64 字母上限限制。
//!
//! ```text
//! cargo run --release -p pinshuo-gateway --example long_input_probe -- \
//!     --run-dir /run/user/1000/pinshuo --backends wanxiang,doubao --rounds 3 --json out.json
//! ```
//!
//! 每个后端:每轮重置,逐键输入同一句话(`--text`,只含 a 到 z),在检查点(`--checkpoints`)记下
//! 累计耗时、最后一键耗时、首选候选是否覆盖整段(`consumed_lens`)和前 3 个候选。输出只含测试句,不含任何用户内容。
//! 会话号是 `long-probe-<后端>`,每轮结束都重置。后端是单实例时(搜狗、讯飞、豆包),探针运行期间会占着它,请在没人输入时跑。

use std::time::{Duration, Instant};

use clap::Parser;
use hyper_util::rt::TokioIo;
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{pinyin_key_response, KeyEvent, PinyinKeyRequest, PinyinResetRequest};
use serde_json::json;
use tokio::net::UnixStream;
use tonic::transport::{Endpoint, Uri};
use tower::service_fn;

/// 测试句(无空格、无声调):约 190 个字母,日常口语。
const TEXT: &str = "jintiantianqihenhaowomenyiqiqugongyuanwanerhoudaokafeidianhekafeiranhouhuijiazuofanchiwanfanyihoukanyibuxindedianyingzaishuijiaoqianduyiduanshuhenkuaijiuguoqulejintianshiyigehenyoukuailedeyitianxiwangmingtianyeshi";

#[derive(Debug, Parser)]
struct Cli {
    /// 后端 socket 所在目录,里面是 <后端>.sock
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
    /// 测试句,只含 a 到 z
    #[arg(long, default_value = TEXT)]
    text: String,
    #[arg(
        long,
        default_value = "8,16,24,32,48,64,80,96,128,160,190",
        value_delimiter = ','
    )]
    checkpoints: Vec<usize>,
    /// 每次 RPC 的超时(毫秒),超时就放弃这个后端
    #[arg(long, default_value_t = 3000)]
    timeout_ms: u64,
    #[arg(long)]
    json: Option<std::path::PathBuf>,
}

struct Checkpoint {
    n: usize,
    cumulative_ms: f64,
    last_key_ms: f64,
    /// 首选候选消耗的字母数(0 或没有 `consumed_lens` 表示整段;没有 `consumed_lens` 时这一列没有信息量)。
    top_consumed: usize,
    /// 后端回报的预编辑里的字母数:比输入的少,说明后端悄悄丢了字母。
    preedit_letters: usize,
    /// 首选候选的汉字数。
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

/// 跑一轮:返回各检查点,以及每个键的耗时(毫秒)。中途失败返回已有的部分和原因。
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
                    Some(format!("第 {n} 键 RPC 失败:{}", status.message())),
                )
            }
            Err(_) => return (points, per_key, Some(format!("第 {n} 键超时"))),
        };
        let last = t.elapsed();
        per_key.push(last.as_secs_f64() * 1000.0);
        let result = match reply.outcome {
            Some(pinyin_key_response::Outcome::Result(r)) => r,
            Some(pinyin_key_response::Outcome::Error(e)) => {
                return (points, per_key, Some(format!("第 {n} 键后端错误:{e:?}")))
            }
            None => return (points, per_key, Some(format!("第 {n} 键没有结果"))),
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
        eprintln!("--text 只能是小写字母");
        return std::process::ExitCode::from(2);
    }
    let timeout = Duration::from_millis(cli.timeout_ms);
    let mut report = Vec::new();
    for id in &cli.backends {
        let path = format!("{}/{id}.sock", cli.run_dir);
        let mut client = match connect(path).await {
            Ok(c) => c,
            Err(e) => {
                println!("== {id}:连不上({e})");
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
                .map(|f| format!("  (中断:{f})"))
                .unwrap_or_default()
        );
        println!(
            "{:>5} {:>8} {:>7} {:>8} {:>5} {:>5}  首选候选",
            "字母", "累计ms", "末键ms", "预编辑", "首选字", "候选"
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
        println!("   每键:p50 {p50:.1} ms,p95 {p95:.1} ms,max {max:.1} ms({keys} 个样本)");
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
