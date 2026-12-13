//! 容器健康检查(`HEALTHCHECK` / compose 的 `healthcheck`)。
//!
//! 镜像里不一定有 shell(Gateway、万象是 `FROM scratch`),所以检查做成一个小二进制,放进每个镜像。
//! 它不起运行时以外的任何东西:连 Unix socket,调一次 `GetHealth`,按状态给退出码,
//! 不带识别文字或输入内容,输出一行给 `podman healthcheck` 的日志看。
//!
//! 退出码:0 健康;1 不健康(不可用、启动中、连不上、超时);2 参数无效。
//! 这里的"健康"回答的是"重启这个容器有没有用",不是"能不能出候选":
//! - 就绪、降级(仍可用)是健康。
//! - 缺依赖(`DEPENDENCY_MISSING`,例如没挂前缀或方案数据)也算 0:后端在如实报告,重启不会补上缺的东西,
//!   算不健康只会让 `--health-on-failure restart` 无限重启。这个状态 Gateway 和托盘面板里看得到,输出里也写明。
//! - 启动中也算 1:podman 的 `--health-start-period` 内的失败不计入重试次数,所以启动慢的后端不会被误杀。

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyper_util::rt::TokioIo;
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{GetHealthRequest, HealthReason, HealthState};
use tokio::net::UnixStream;
use tonic::transport::{Endpoint, Uri};
use tower::service_fn;

/// 默认超时。Gateway 每秒调一次 `GetHealth`,正常应答远小于这个值。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);

/// 检查方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 调 `GetHealth`(引擎后端)。
    Health,
    /// 只确认 socket 能连上(Gateway:它说的是客户端协议,不是引擎协议)。
    ConnectOnly,
}

/// 检查结果:是否健康,加给人看的一行说明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub healthy: bool,
    pub line: String,
}

/// 把 `GetHealth` 的状态折成结论。降级仍可用,算健康;其余都不算。
pub fn judge(state: i32, reason: i32, detail: &str) -> Verdict {
    let state = HealthState::try_from(state).unwrap_or(HealthState::Unspecified);
    let reason = HealthReason::try_from(reason).unwrap_or(HealthReason::Unspecified);
    let healthy = matches!(state, HealthState::Ready | HealthState::Degraded)
        || (state == HealthState::Unavailable && reason == HealthReason::DependencyMissing);
    let line = if detail.is_empty() {
        format!("{state:?}/{reason:?}")
    } else {
        format!("{state:?}/{reason:?}: {detail}")
    };
    Verdict { healthy, line }
}

/// 去掉可选的 `unix:` 前缀,要求绝对路径。
pub fn parse_socket(text: &str) -> Result<PathBuf, String> {
    let path = text.strip_prefix("unix:").unwrap_or(text);
    if !path.starts_with('/') {
        return Err(format!("socket 要写成绝对路径或 unix:/绝对路径,收到: {text}"));
    }
    Ok(PathBuf::from(path))
}

/// 检查一个 socket。整个过程(连接加调用)受 `timeout` 限制。
pub async fn check(socket: &Path, mode: Mode, timeout: Duration) -> Verdict {
    match tokio::time::timeout(timeout, check_inner(socket, mode)).await {
        Ok(verdict) => verdict,
        Err(_) => Verdict { healthy: false, line: format!("超过 {} 毫秒没有应答", timeout.as_millis()) },
    }
}

async fn check_inner(socket: &Path, mode: Mode) -> Verdict {
    if mode == Mode::ConnectOnly {
        return match UnixStream::connect(socket).await {
            Ok(_) => Verdict { healthy: true, line: "socket 可连".to_string() },
            Err(err) => Verdict { healthy: false, line: format!("连不上 {}: {err}", socket.display()) },
        };
    }
    let path = socket.to_path_buf();
    let channel = match Endpoint::from_static("http://pinshuo.healthcheck")
        .connect_with_connector(service_fn(move |_: Uri| {
            let path = path.clone();
            async move { UnixStream::connect(path).await.map(TokioIo::new) }
        }))
        .await
    {
        Ok(channel) => channel,
        Err(err) => return Verdict { healthy: false, line: format!("连不上 {}: {err}", socket.display()) },
    };
    let mut client = EngineServiceClient::new(channel);
    match client.get_health(GetHealthRequest {}).await {
        Ok(response) => {
            let r = response.into_inner();
            judge(r.state, r.reason, &r.detail)
        }
        Err(status) => Verdict { healthy: false, line: format!("GetHealth 失败: gRPC {:?}", status.code()) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_and_degraded_are_healthy() {
        assert!(judge(HealthState::Ready as i32, HealthReason::None as i32, "").healthy);
        assert!(judge(HealthState::Degraded as i32, HealthReason::SlowResponse as i32, "慢").healthy);
    }

    #[test]
    fn unavailable_and_unknown_are_not_healthy() {
        assert!(!judge(HealthState::Unavailable as i32, HealthReason::Starting as i32, "").healthy);
        assert!(!judge(HealthState::Unavailable as i32, HealthReason::Failed as i32, "x").healthy);
        assert!(!judge(HealthState::Unavailable as i32, HealthReason::Restarting as i32, "").healthy);
        assert!(!judge(HealthState::Unspecified as i32, 0, "").healthy);
        assert!(!judge(99, 99, "").healthy);
    }

    #[test]
    fn missing_dependency_is_reported_but_not_restarted() {
        let v = judge(HealthState::Unavailable as i32, HealthReason::DependencyMissing as i32, "没有方案数据");
        assert!(v.healthy, "重启补不上缺的依赖,不能算不健康");
        assert!(v.line.contains("DependencyMissing") && v.line.contains("没有方案数据"), "{}", v.line);
    }

    #[test]
    fn detail_goes_into_the_line() {
        let v = judge(HealthState::Unavailable as i32, HealthReason::DependencyMissing as i32, "缺前缀");
        assert!(v.line.contains("缺前缀") && v.line.contains("DependencyMissing"), "{}", v.line);
    }

    #[test]
    fn socket_forms() {
        assert_eq!(parse_socket("unix:/run/pinshuo/a.sock"), Ok(PathBuf::from("/run/pinshuo/a.sock")));
        assert_eq!(parse_socket("/run/pinshuo/a.sock"), Ok(PathBuf::from("/run/pinshuo/a.sock")));
        assert!(parse_socket("a.sock").is_err());
        assert!(parse_socket("unix:a.sock").is_err());
    }

    #[tokio::test]
    async fn missing_socket_is_unhealthy_in_both_modes() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("none.sock");
        for mode in [Mode::Health, Mode::ConnectOnly] {
            let v = check(&sock, mode, Duration::from_secs(1)).await;
            assert!(!v.healthy, "{mode:?}: {}", v.line);
        }
    }
}
