//! 拼说延迟测量程序。
//!
//! 经客户端协议(`protocol/client`)连上 Gateway,量三件事,每件重复多轮后输出 p50、p95、最大值:
//!
//! 1. `rtt`:`GetCapabilities` 的往返,只含传输和 Gateway 的最小处理,是下限。
//! 2. `key`:同步组合里,每个字母键从发出 `PinyinKey` 到收到应答的耗时(前端等它才能画预编辑和候选)。
//! 3. `resolve`:分段流式输入里,从 `PinyinResolve` 发出到 `PinyinEvents` 推来第一次结果、最后一次结果(`done`)的耗时。
//!
//! `--engine` 直连一个后端引擎(`protocol/engine`),绕过 Gateway,只量 `rtt(GetHealth)` 和逐键(`engine.rs`)。
//! 用来分清"这一路自己慢"还是"组合里别的路或融合慢"。
//!
//! 不输出候选文字,只输出耗时和数量(协议的隐私约定)。拼音是固定的几串,不涉及用户输入。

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
#[command(name = "pinshuo-latency", about = "拼说 Gateway 的延迟测量")]
struct Args {
    /// Gateway 地址(加 `--engine` 时是后端引擎的地址):`unix:/绝对路径` 或 `tcp:主机:端口`
    #[arg(value_name = "ADDR")]
    addr: Target,
    /// 直连后端引擎而不是 Gateway:地址是后端的套接字(如 `unix:/run/user/1000/pinshuo/wanxiang.sock`),
    /// 只量 GetHealth 往返和逐键,不量分段解析
    #[arg(long)]
    engine: bool,
    /// 每串拼音重复的轮数
    #[arg(long, default_value_t = 30)]
    rounds: usize,
    /// 丢弃的预热轮数(不计入统计)
    #[arg(long, default_value_t = 5)]
    warmup: usize,
    /// 测量用的拼音串,可重复;缺省是 nihao、zhongwenshuru、jintiantianqihenhao
    #[arg(long = "pinyin", value_name = "LETTERS")]
    pinyin: Vec<String>,
    /// 单个请求的等待上限(毫秒)
    #[arg(long, default_value_t = 15000)]
    timeout_ms: u64,
    /// 输出 json 而不是文本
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
        println!("目标 {addr}");
        println!("{:<34}{:>6}{:>10}{:>10}{:>10}", "项目", "n", "p50 ms", "p95 ms", "max ms");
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
        .map_err(|_| format!("{what} 超时 {ms} ms"))
}

async fn open(client: &mut ClientServiceClient<Channel>) -> Result<String, String> {
    let r = client
        .open_session(OpenSessionRequest { frontend_id: "latency".into() })
        .await
        .map_err(|e| format!("OpenSession: {e}"))?
        .into_inner();
    match r.outcome {
        Some(open_session_response::Outcome::Result(r)) => Ok(r.session_id),
        other => Err(format!("OpenSession 失败: {other:?}")),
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
            return Err(format!("拼音串只能含 a 到 z,长度 1 到 64: {p}"));
        }
    }
    if args.engine {
        return engine::run(args, pinyin).await;
    }
    let t = args.timeout_ms;
    let channel = connect(&args.addr).await.map_err(|e| format!("连接 {}: {e}", args.addr))?;
    let mut client = ClientServiceClient::new(channel);
    let mut report = Report { rows: Vec::new() };

    // 1. 往返下限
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
    // 每个拼音后端在逐键应答里"参与"的次数(ACTIVE / 出现次数)。只含引擎 id,不含内容。
    let mut lanes: std::collections::BTreeMap<String, (usize, usize)> = std::collections::BTreeMap::new();

    // 2. 同步组合:逐键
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
                        return Err(format!("PinyinKey 返回错误 code={} {}", e.code, e.message));
                    }
                    None => return Err("PinyinKey 应答为空".into()),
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
                return Err(format!("PinyinReset 错误 {}", e.message));
            }
        }
        report.add(format!("key {p} (每个键)"), per_key);
        report.add(format!("key {p} (首键)"), first_page);
        report.add(format!("key {p} (末键)"), last_key);
    }

    // 3. 分段解析:PinyinResolve → PinyinEvents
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
            // 流在 Gateway 一侧登记有延迟,没开好时返回 INVALID_REQUEST,稍等再试(协议说明)。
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
                    other => return Err(format!("PinyinResolve 失败: {other:?}")),
                }
            }
            let t_sent = t0; // 含重试等待也算,但正常时只有一次
            let mut t_first = None;
            loop {
                let ev = within(t, "PinyinEvents", tokio_stream::StreamExt::next(&mut events))
                    .await?
                    .ok_or("PinyinEvents 流已结束")?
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
                    Some(pinyin_event::Event::Error(e)) => return Err(format!("PinyinEvents 错误 {}", e.message)),
                    _ => {}
                }
            }
        }
        report.add(format!("resolve {p} (首个结果)"), first);
        report.add(format!("resolve {p} (done)"), done);
    }

    let _ = client.close_session(CloseSessionRequest { session_id: session }).await;
    report.print(&args.addr, args.json);
    if !args.json {
        println!("逐键应答里各拼音后端的参与率(ACTIVE/出现):");
        if lanes.is_empty() {
            println!("  (应答没有带 lanes,单后端配置)");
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
            eprintln!("错误: {e}");
            ExitCode::from(1)
        }
    }
}
