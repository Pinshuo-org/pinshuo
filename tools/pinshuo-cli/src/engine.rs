//! Engine commands (decision 0051): list engines, and restart an engine's process immediately.
//!
//! Unlike the personal pinyin lexicon, there is no "edit the file directly" fallback here: only the Gateway connects to an engine's supervisor (the control socket is 0600,
//! its path is in the Gateway's run directory), so when the Gateway cannot be reached, the command says so directly.

use pinshuo_proto::admin::{
    engine_list_response, engine_restart_response, AdminError, AdminErrorCode, EngineListRequest,
    EngineRestartRequest,
};
use serde_json::{json, Value};

use crate::remote::{self, Remote};
use crate::{Ctx, Failure, Output};

fn connect(ctx: &Ctx) -> Result<Remote, Failure> {
    if ctx.offline {
        return Err(Failure(
            "engine commands need a running Gateway and cannot be used with --offline".into(),
        ));
    }
    let target = remote::target(ctx.gateway.as_deref())
        .map_err(Failure)?
        .ok_or_else(|| {
            Failure(
                "cannot find the Gateway address: specify it with --gateway or the PINSHUO_GATEWAY_ADDR environment variable".into(),
            )
        })?;
    Remote::connect(&target).ok_or_else(|| {
        Failure("cannot connect to the Gateway (not running, or wrong address). Engine commands can only be done through the Gateway".into())
    })
}

fn status(s: tonic::Status) -> Failure {
    if s.code() == tonic::Code::Unimplemented {
        Failure("this Gateway is too old and has no engine management yet (decision 0051); update it and try again".into())
    } else {
        Failure(format!("Gateway management interface failed: {}", s.code()))
    }
}

fn admin_error(e: AdminError) -> Failure {
    let hint = if e.code == AdminErrorCode::EngineUnsupervised as i32 {
        "(an engine from an old image, or one not yet wired to the supervisor, needs its image rebuilt before it can restart)"
    } else {
        ""
    };
    Failure(format!("{}{hint}", e.message))
}

pub fn list(ctx: &Ctx) -> Output {
    let remote = connect(ctx)?;
    let mut client = remote.client.clone();
    let response = remote
        .rt
        .block_on(client.engine_list(EngineListRequest {}))
        .map_err(status)?
        .into_inner();
    let engines = match response.outcome {
        Some(engine_list_response::Outcome::Result(r)) => r.engines,
        Some(engine_list_response::Outcome::Error(e)) => return Err(admin_error(e)),
        None => return Err(Failure("the Gateway's reply is empty".into())),
    };
    let yes = |b: bool| if b { "yes" } else { "no" };
    let mut text = String::from("engine\tregistered\thealthy\tsupervised\trestarts\tuptime");
    for e in &engines {
        text.push_str(&format!(
            "\n{}\t{}\t{}\t{}\t{}\t{}",
            e.id,
            yes(e.registered),
            yes(e.healthy),
            yes(e.supervised),
            if e.supervised {
                e.restarts.to_string()
            } else {
                "-".into()
            },
            if e.supervised {
                uptime(e.uptime_s)
            } else {
                "-".into()
            },
        ));
    }
    if engines.is_empty() {
        text = "no engines".into();
    }
    let rows = engines
        .iter()
        .map(|e| {
            json!({
                "id": e.id,
                "registered": e.registered,
                "healthy": e.healthy,
                "supervised": e.supervised,
                "restarts": e.restarts,
                "uptime_s": e.uptime_s,
            })
        })
        .collect();
    Ok((Value::Array(rows), text))
}

pub fn restart(ctx: &Ctx, id: &str) -> Output {
    if id.trim().is_empty() {
        return Err(Failure("an engine id is required; run engine list to see them".into()));
    }
    let remote = connect(ctx)?;
    let mut client = remote.client.clone();
    let response = remote
        .rt
        .block_on(client.engine_restart(EngineRestartRequest { id: id.to_string() }))
        .map_err(status)?
        .into_inner();
    match response.outcome {
        Some(engine_restart_response::Outcome::Result(r)) => Ok((
            json!({"id": id, "restarted": true, "restarts": r.restarts}),
            format!(
                "restarted {id} ({} restarts so far). The new process is started; it may take a moment to become ready",
                r.restarts
            ),
        )),
        Some(engine_restart_response::Outcome::Error(e)) => Err(admin_error(e)),
        None => Err(Failure("the Gateway's reply is empty".into())),
    }
}

/// Formats seconds in a readable way: `45 s`, `12 min`, `3 h 5 min`, `2 d 4 h`.
fn uptime(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} s"),
        60..=3599 => format!("{} min", secs / 60),
        3600..=86_399 => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
        _ => format!("{} d {} h", secs / 86_400, secs % 86_400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::uptime;

    #[test]
    fn uptime_is_written_in_the_largest_useful_unit() {
        assert_eq!(uptime(0), "0 s");
        assert_eq!(uptime(59), "59 s");
        assert_eq!(uptime(60), "1 min");
        assert_eq!(uptime(3 * 3600 + 5 * 60 + 9), "3 h 5 min");
        assert_eq!(uptime(2 * 86_400 + 4 * 3600 + 59), "2 d 4 h");
    }
}
