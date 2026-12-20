//! Container health check (`HEALTHCHECK` / compose's `healthcheck`).
//!
//! Images do not always have a shell (the Gateway and Wanxiang are `FROM scratch`), so the check is a small binary placed in every image.
//! It starts nothing beyond the runtime: it connects to a Unix socket, calls `GetHealth` once, and exits with a code based on the status,
//! and prints one line for the `podman healthcheck` log, with no recognized text or input content.
//!
//! Exit codes: 0 healthy; 1 unhealthy (unavailable, starting, cannot connect, timed out); 2 invalid arguments.
//! "Healthy" here answers "does restarting this container help", not "can it produce candidates":
//! - Ready and degraded (still usable) count as healthy.
//! - A missing dependency (`DEPENDENCY_MISSING`, e.g. no prefix or scheme data mounted) also counts as 0: the backend is reporting honestly, and a restart will not supply what is missing,
//!   so counting it as unhealthy would only make `--health-on-failure restart` restart forever. The Gateway and the tray panel show this state, and the output says so too.
//! - Starting also counts as 1: failures within podman's `--health-start-period` do not count toward the retry limit, so a slow-starting backend is not killed by mistake.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hyper_util::rt::TokioIo;
use pinshuo_proto::engine::engine_service_client::EngineServiceClient;
use pinshuo_proto::engine::{GetHealthRequest, HealthReason, HealthState};
use pinshuo_proto::postprocess::postprocess_service_client::PostprocessServiceClient;
use tokio::net::UnixStream;
use tonic::transport::{Endpoint, Uri};
use tower::service_fn;

/// Default timeout. The Gateway calls `GetHealth` once a second; a normal reply is far below this value.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);

/// How to check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Call `GetHealth` (engine backends).
    Health,
    /// Call `GetHealth` of the completion service (`pinshuo.postprocess.v1`, the translation container): the same messages and the same verdict, another service path.
    Postprocess,
    /// Only confirm that the socket can be connected to (Gateway: it speaks the client protocol, not the engine protocol).
    ConnectOnly,
}

/// Check result: whether it is healthy, plus a one-line description for humans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub healthy: bool,
    pub line: String,
}

/// Folds the `GetHealth` status into a verdict. Degraded but still usable counts as healthy; everything else does not.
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

/// Strips the optional `unix:` prefix and requires an absolute path.
pub fn parse_socket(text: &str) -> Result<PathBuf, String> {
    let path = text.strip_prefix("unix:").unwrap_or(text);
    if !path.starts_with('/') {
        return Err(format!("socket must be an absolute path or unix:/absolute/path, got: {text}"));
    }
    Ok(PathBuf::from(path))
}

/// Checks one socket. The whole process (connect plus call) is limited by `timeout`.
pub async fn check(socket: &Path, mode: Mode, timeout: Duration) -> Verdict {
    match tokio::time::timeout(timeout, check_inner(socket, mode)).await {
        Ok(verdict) => verdict,
        Err(_) => Verdict { healthy: false, line: format!("no reply within {} ms", timeout.as_millis()) },
    }
}

async fn check_inner(socket: &Path, mode: Mode) -> Verdict {
    if mode == Mode::ConnectOnly {
        return match UnixStream::connect(socket).await {
            Ok(_) => Verdict { healthy: true, line: "socket is connectable".to_string() },
            Err(err) => Verdict { healthy: false, line: format!("cannot connect to {}: {err}", socket.display()) },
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
        Err(err) => return Verdict { healthy: false, line: format!("cannot connect to {}: {err}", socket.display()) },
    };
    let result = if mode == Mode::Postprocess {
        PostprocessServiceClient::new(channel).get_health(GetHealthRequest {}).await
    } else {
        EngineServiceClient::new(channel).get_health(GetHealthRequest {}).await
    };
    match result {
        Ok(response) => {
            let r = response.into_inner();
            judge(r.state, r.reason, &r.detail)
        }
        Err(status) => Verdict { healthy: false, line: format!("GetHealth failed: gRPC {:?}", status.code()) },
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
        for mode in [Mode::Health, Mode::Postprocess, Mode::ConnectOnly] {
            let v = check(&sock, mode, Duration::from_secs(1)).await;
            assert!(!v.healthy, "{mode:?}: {}", v.line);
        }
    }
}
