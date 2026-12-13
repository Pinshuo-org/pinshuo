//! `--engine`:直连一个后端引擎(`protocol/engine`),绕过 Gateway,量引擎自己的逐键耗时。
//!
//! 用来回答"这一路到底慢不慢":Gateway 多路时每个键要等最慢的参与后端,逐键数字混着传输、融合和别的后端,
//! 看不出是哪一路。直连后端的套接字就只剩这一路的往返和引擎的计算。
//!
//! 量两件事:
//! 1. `rtt(GetHealth)`:一次空请求的往返,不进输入法,是下限。
//! 2. `key <拼音>`:每个字母键从发出 `PinyinKey` 到收到应答。分每个键、首键、末键三行。
//!
//! 另外输出每个键应答里的候选数平均值和健康状态。不输出候选文字,只有耗时、数量和状态。
//! 会占用后端一个会话(`latency-engine`),结束时重置。只发字母键,不选词、不上屏,不会写用户词库。

use std::time::Instant;

use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{
    pinyin_key_response, pinyin_reset_response, GetHealthRequest, HealthState, KeyEvent, PinyinKeyRequest,
    PinyinResetRequest,
};
use tonic::transport::Channel;

use super::{connect, vk, within, Args, Report, Samples};

const SESSION: &str = "latency-engine";

async fn reset(client: &mut EngineServiceClient<Channel>, t: u64) -> Result<(), String> {
    let r = within(t, "PinyinReset", client.pinyin_reset(PinyinResetRequest { session_id: SESSION.into() }))
        .await?
        .map_err(|e| format!("PinyinReset: {e}"))?
        .into_inner();
    match r.outcome {
        Some(pinyin_reset_response::Outcome::Error(e)) => Err(format!("PinyinReset 错误 {}", e.message)),
        _ => Ok(()),
    }
}

pub async fn run(args: Args, pinyin: Vec<String>) -> Result<(), String> {
    let t = args.timeout_ms;
    let channel = connect(&args.addr).await.map_err(|e| format!("连接 {}: {e}", args.addr))?;
    let mut client = EngineServiceClient::new(channel);

    let health = within(t, "GetHealth", client.get_health(GetHealthRequest {}))
        .await?
        .map_err(|e| format!("GetHealth: {e}"))?
        .into_inner();
    let state = HealthState::try_from(health.state).map(|s| s.as_str_name()).unwrap_or("UNKNOWN");
    if health.state != HealthState::Ready as i32 {
        return Err(format!("后端还没就绪:{state}(原因 {},说明 {})", health.reason, health.detail));
    }

    let mut report = Report { rows: Vec::new() };
    let mut rtt = Samples::default();
    for i in 0..(args.warmup + args.rounds * 3) {
        let t0 = Instant::now();
        within(t, "GetHealth", client.get_health(GetHealthRequest {}))
            .await?
            .map_err(|e| format!("GetHealth: {e}"))?;
        if i >= args.warmup {
            rtt.push(t0.elapsed());
        }
    }
    report.add("rtt(GetHealth)", rtt);

    // 先清掉可能残留的同名会话,让每串拼音从空组合开始。
    reset(&mut client, t).await?;
    let mut candidates = (0usize, 0usize); // (候选总数, 应答数)
    for p in &pinyin {
        let mut per_key = Samples::default();
        let mut first = Samples::default();
        let mut last = Samples::default();
        for round in 0..(args.warmup + args.rounds) {
            for (i, c) in p.chars().enumerate() {
                let t0 = Instant::now();
                let resp = within(
                    t,
                    "PinyinKey",
                    client.pinyin_key(PinyinKeyRequest {
                        session_id: SESSION.into(),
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
                            candidates.0 += r.candidates.map(|c| c.texts.len()).unwrap_or(0);
                            candidates.1 += 1;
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
                        first.push(dt);
                    }
                    if i + 1 == p.len() {
                        last.push(dt);
                    }
                }
            }
            reset(&mut client, t).await?;
        }
        report.add(format!("key {p} (每个键)"), per_key);
        report.add(format!("key {p} (首键)"), first);
        report.add(format!("key {p} (末键)"), last);
    }

    report.print(&args.addr, args.json);
    if !args.json {
        println!("引擎直连(绕过 Gateway),健康状态 {state}");
        if candidates.1 > 0 {
            println!("每个键应答的候选数平均 {:.0}", candidates.0 as f64 / candidates.1 as f64);
        }
    }
    Ok(())
}
