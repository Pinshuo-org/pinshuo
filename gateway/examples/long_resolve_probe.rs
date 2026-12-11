//! 经 Gateway 量"整段解析"的端到端效果:一段 n 个字母(流式分段,`PinyinResolve`)要多久出第一个结果、多久全部返回,
//! 各后端哪些赶上了(`lanes` 里的状态),首选候选有多长。和 `long_input_probe`(直连后端)互补:这里看的是 Gateway 的限时、排队和融合。
//!
//! ```text
//! cargo run --release -p pinshuo-gateway --example long_resolve_probe -- \
//!     --addr unix:/run/user/1000/pinshuo/gateway.sock --rounds 3
//! ```
//!
//! 输入是一句固定的测试拼音(`--text` 可改),按 `--lengths` 取前 n 个字母(上限 64,Gateway 拒绝更长的)。
//! 每个长度每轮发一次请求,等到 `done` 或超时。输出只含时间、状态和测试句的候选。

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
    /// 每个请求等多久(毫秒)
    #[arg(long, default_value_t = 6000)]
    wait_ms: u64,
    /// 像打字那样逐个字母追加:同一段、修订递增、字母从 1 个长到 `--lengths` 里最大的那个,每次等到 `done` 再发下一个。
    /// 只打印 `--lengths` 里的长度。不加这个参数时每个长度是独立的一段(各自从头解析)。
    #[arg(long)]
    typing: bool,
    /// 请求之间停多久(毫秒)
    #[arg(long, default_value_t = 800)]
    gap_ms: u64,
}

async fn connect(addr: &str) -> Result<Channel, String> {
    let path = addr
        .strip_prefix("unix:")
        .ok_or("只支持 unix:/绝对路径")?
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
        "{:>5} {:>3} {:>9} {:>9} {:>5} {:>5}  各路状态(.=到 x=被放弃 ?=其他)",
        "字母", "轮", "首结果ms", "全部ms", "候选", "首选字"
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
                println!("{n:>5} {round:>3}  被拒绝:{:?}", reply.outcome);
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
                None => (0, 0, "无事件".to_string()),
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
