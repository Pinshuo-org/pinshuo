//! 引擎命令(决策 0051):列出引擎、立即重启一个引擎的进程。
//!
//! 和个人拼音词库不同,这里没有"直接改文件"的退路:引擎的监督程序只有 Gateway 去连(控制 socket 是 0600,
//! 路径在 Gateway 的运行目录里),所以连不上 Gateway 就直接说连不上。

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
            "引擎命令要连运行中的 Gateway,不能和 --offline 一起用".into(),
        ));
    }
    let target = remote::target(ctx.gateway.as_deref())
        .map_err(Failure)?
        .ok_or_else(|| {
            Failure(
                "找不到 Gateway 的地址:用 --gateway 或环境变量 PINSHUO_GATEWAY_ADDR 指定".into(),
            )
        })?;
    Remote::connect(&target).ok_or_else(|| {
        Failure("连不上 Gateway(没在运行,或地址不对)。引擎命令只能经 Gateway 做".into())
    })
}

fn status(s: tonic::Status) -> Failure {
    if s.code() == tonic::Code::Unimplemented {
        Failure("这个 Gateway 太旧,还没有引擎管理(决策 0051),更新后再试".into())
    } else {
        Failure(format!("Gateway 管理接口失败:{}", s.code()))
    }
}

fn admin_error(e: AdminError) -> Failure {
    let hint = if e.code == AdminErrorCode::EngineUnsupervised as i32 {
        "(旧镜像或还没接入监督程序的引擎要重建镜像才能重启)"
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
        None => return Err(Failure("Gateway 的应答是空的".into())),
    };
    let yes = |b: bool| if b { "是" } else { "否" };
    let mut text = String::from("引擎\t登记\t健康\t监督\t重启次数\t已运行");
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
        text = "没有引擎".into();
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
        return Err(Failure("要给引擎 id,可先用 engine list 看".into()));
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
                "已重启 {id}(累计 {} 次)。新进程已拉起,就绪要等一会儿",
                r.restarts
            ),
        )),
        Some(engine_restart_response::Outcome::Error(e)) => Err(admin_error(e)),
        None => Err(Failure("Gateway 的应答是空的".into())),
    }
}

/// 秒数写成人看得懂的样子:`45 秒`、`12 分`、`3 小时 5 分`、`2 天 4 小时`。
fn uptime(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} 秒"),
        60..=3599 => format!("{} 分", secs / 60),
        3600..=86_399 => format!("{} 小时 {} 分", secs / 3600, secs % 3600 / 60),
        _ => format!("{} 天 {} 小时", secs / 86_400, secs % 86_400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::uptime;

    #[test]
    fn uptime_is_written_in_the_largest_useful_unit() {
        assert_eq!(uptime(0), "0 秒");
        assert_eq!(uptime(59), "59 秒");
        assert_eq!(uptime(60), "1 分");
        assert_eq!(uptime(3 * 3600 + 5 * 60 + 9), "3 小时 5 分");
        assert_eq!(uptime(2 * 86_400 + 4 * 3600 + 59), "2 天 4 小时");
    }
}
