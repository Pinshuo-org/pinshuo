//! `--engine`: connects directly to one backend engine (`protocol/engine`), bypassing the Gateway, and measures the engine's own per-key timing.
//!
//! Used to answer "is this lane actually slow": with several lanes, the Gateway makes each key wait for the slowest participating backend, so per-key numbers mix transport, fusion and other backends,
//! and you cannot tell which lane is slow. A direct backend socket leaves only this lane's round trip and the engine's computation.
//!
//! It measures two things:
//! 1. `rtt(GetHealth)`: the round trip of an empty request; it does not go through the input method, and is the lower bound.
//! 2. `key <pinyin>`: each letter key from sending `PinyinKey` to receiving the reply. Reported in three rows: each key, first key and last key.
//!
//! It also prints the average candidate count in the per-key replies and the health status. Candidate text is never printed, only timings, counts and status.
//! It occupies one backend session (`latency-engine`) and resets it at the end. Only letter keys are sent: no word selection, no commit, and the user lexicon is never written.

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
        Some(pinyin_reset_response::Outcome::Error(e)) => Err(format!("PinyinReset error {}", e.message)),
        _ => Ok(()),
    }
}

pub async fn run(args: Args, pinyin: Vec<String>) -> Result<(), String> {
    let t = args.timeout_ms;
    let channel = connect(&args.addr).await.map_err(|e| format!("connect {}: {e}", args.addr))?;
    let mut client = EngineServiceClient::new(channel);

    let health = within(t, "GetHealth", client.get_health(GetHealthRequest {}))
        .await?
        .map_err(|e| format!("GetHealth: {e}"))?
        .into_inner();
    let state = HealthState::try_from(health.state).map(|s| s.as_str_name()).unwrap_or("UNKNOWN");
    if health.state != HealthState::Ready as i32 {
        return Err(format!("backend is not ready yet: {state} (reason {}, detail {})", health.reason, health.detail));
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

    // First clear any leftover session with the same name, so each pinyin string starts from an empty composition.
    reset(&mut client, t).await?;
    let mut candidates = (0usize, 0usize); // (total candidates, replies)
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
                        return Err(format!("PinyinKey returned error code={} {}", e.code, e.message));
                    }
                    None => return Err("PinyinKey reply is empty".into()),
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
        report.add(format!("key {p} (each key)"), per_key);
        report.add(format!("key {p} (first key)"), first);
        report.add(format!("key {p} (last key)"), last);
    }

    report.print(&args.addr, args.json);
    if !args.json {
        println!("engine direct (bypassing the Gateway), health status {state}");
        if candidates.1 > 0 {
            println!("average candidates per key reply {:.0}", candidates.0 as f64 / candidates.1 as f64);
        }
    }
    Ok(())
}
