//! 延迟探针:对运行中的 Gateway 量拼音按键的往返时间,比较"Gateway 在本机"和"Gateway 在别的机器(NAS)"。
//!
//! ```text
//! # 本机 Unix socket
//! cargo run --release -p pinshuo-gateway --example latency_probe -- \
//!     --addr unix:/run/user/1000/pinshuo/gateway.sock --label local
//! # 经隧道或转发的 TCP(Gateway 自己只监听回环,别的机器要靠 SSH 隧道或转发)
//! cargo run --release -p pinshuo-gateway --example latency_probe -- \
//!     --addr tcp:127.0.0.1:50151 --label nas-tunnel --json out.json
//! ```
//!
//! 量三样东西(都是前端能感觉到的):
//! - `transport`:`GetCapabilities` 往返。只走传输和 Gateway 的内存快照,不问任何后端,等于"这条通路本身有多慢"。
//! - `key_first`:一次组合的第一个按键(`PinyinKey`)往返。
//! - `key_next`:组合里后续按键的往返。后端的时间主要体现在这两项。
//! - `settle`(`--settle-ms` 大于 0 才测):最后一个按键之后,到最后一次"候选更新"事件到达的时间。
//!
//! 每轮对每个词:重置,逐个字母按键,计时。所有计时用单调时钟,在探针这一端量,所以包含网络来回,不依赖两台机器的时钟。
//! 输出里不含候选文字,只有时间。退出码:0 完成;1 失败;2 参数无效。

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
    /// Gateway 地址:unix:/绝对路径 或 tcp:主机:端口
    #[arg(long)]
    addr: String,
    /// 这次测量的名字,写进输出,比如 local、nas-lan、nas-wifi
    #[arg(long, default_value = "run")]
    label: String,
    /// 轮数:每轮把所有词各输一遍
    #[arg(long, default_value_t = 100)]
    rounds: u32,
    /// 要输入的拼音词,逗号分隔
    #[arg(long, default_value = "nihao,zhongguo,shurufa,women,jintiantianqihenhao", value_delimiter = ',')]
    words: Vec<String>,
    /// 每次 RPC 的超时(毫秒)。超时的按键记为失败,不进统计
    #[arg(long, default_value_t = 3000)]
    timeout_ms: u64,
    /// 每个词之间停多久(毫秒),避免后端的慢路淘汰被突发请求触发
    #[arg(long, default_value_t = 300)]
    gap_ms: u64,
    /// 预热的词数(不计入统计),让连接、后端缓存先热起来
    #[arg(long, default_value_t = 5)]
    warmup: u32,
    /// 大于 0 时测"最后一个按键到最后一次候选更新事件"(毫秒窗口)
    #[arg(long, default_value_t = 0)]
    settle_ms: u64,
    /// 传输基线的次数(GetCapabilities)
    #[arg(long, default_value_t = 300)]
    transport_samples: u32,
    /// 只打印 Gateway 报告的能力和后端状态(原因、说明),然后退出;部署后查"为什么按键失败"用
    #[arg(long)]
    status: bool,
    /// 把结果写成 JSON 文件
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
        eprintln!("--rounds 要大于 0,--words 只能是小写字母组成的词");
        return std::process::ExitCode::from(2);
    }
    match run(&cli).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("失败:{message}");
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
            .map_err(|e| format!("连接 Gateway:{e}"))
    } else if let Some(hostport) = addr.strip_prefix("tcp:") {
        Endpoint::from_shared(format!("http://{hostport}"))
            .map_err(|e| e.to_string())?
            .tcp_nodelay(true)
            .connect()
            .await
            .map_err(|e| format!("连接 Gateway:{e}"))
    } else {
        Err("--addr 只支持 unix:/绝对路径 和 tcp:主机:端口".into())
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
            println!("能力 {:?} state={:?} reason={:?} usable={} {}", c.capability(), c.state(), c.reason(), c.usable, c.detail);
        }
        for b in &caps.backends {
            println!(
                "后端 {} engine={} connected={} state={:?} reason={:?} location={:?} {}",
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

    // 传输基线:不问后端的最小 RPC。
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
        // 预热:前 warmup 轮每轮只输一个词,不计入统计。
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
                        Err(_) => "超时".to_string(),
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
                // 窗口内没有更新事件:这个词没有后台读深,记为失败计数,不进统计。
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
            println!("{name:<10} 没有有效样本(失败 {})", s.failures);
            continue;
        }
        println!(
            "{name:<10} n={:<5} 失败={:<3} min {:>7.2}  p50 {:>7.2}  p95 {:>7.2}  p99 {:>7.2}  max {:>7.2}  (ms)",
            v["n"], v["failures"],
            v["min_ms"].as_f64().unwrap(), v["p50_ms"].as_f64().unwrap(), v["p95_ms"].as_f64().unwrap(),
            v["p99_ms"].as_f64().unwrap(), v["max_ms"].as_f64().unwrap(),
        );
    }
    if let Some(e) = &first_error {
        println!("第一个按键失败的原因:{e}");
    }
    if let Some(path) = &cli.json {
        std::fs::write(path, serde_json::to_string_pretty(&report).unwrap()).map_err(|e| format!("写 {}:{e}", path.display()))?;
    }
    let _ = client.close_session(pinshuo_proto::client::CloseSessionRequest { session_id }).await;
    Ok(())
}
