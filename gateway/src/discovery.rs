//! 自动登记(决策 0029、0035):扫描一个目录里的后端套接字,读各自的声明,把答复了的后端登记进登记表。
//!
//! 候选规则:目录里的 `<id>.sock`(必须是套接字、id 合法、不是 Gateway 自己监听的那个)。同 id 的 `[[backend]]`
//! 已经写了,以它为准,这个套接字不再登记。每个候选探测一次:连上、读声明、断开。没有答复或没有声明能力的被跳过
//! 并记下原因;答复了的登记,包括协议不兼容的(托盘显示不兼容,而不是装作不存在)。
//!
//! 两个时机:
//! - 启动时 [`expand`] 扫一次,把答复了的登记进配置。它不再把引擎列表写进配置:列表由
//!   [`crate::route::engine_list`] 按登记表推导(决策 0035)。
//! - 启动后 [`rescan`] 按 `gateway.discover_interval_ms` 周期重扫。只探测还没登记的候选;答复且声明了能力的追加登记,
//!   并启动它的监督任务。已登记的后端不移除、不换位置;套接字消失后后端保留,显示不可用。
//!   只在状态变化时记日志,所以一个一直不答复的旧套接字文件只记一行。

use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pinshuo_proto::engine::GetCapabilitiesResponse;
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::backend;
use crate::config::{BackendAddress, BackendConfig, ConfigError, GatewayConfig, valid_id};
use crate::gateway::{spawn_into, Inner, TaskList};
use crate::status::{Capability, Hosting};

/// 自动登记做了什么。启动时用来写日志,和测试用。里面只有后端 id、地址和原因,没有输入内容。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryReport {
    /// 扫描的目录。没开自动登记时为空。
    pub directory: Option<PathBuf>,
    /// 启动时新登记的后端 id(不含 `[[backend]]` 里手写的)。
    pub registered: Vec<String>,
    /// 目录里被跳过的套接字和原因(没有答复、没声明任何能力)。
    pub skipped: Vec<(String, String)>,
    /// 启动那一刻推导出的 `speech_engines`。开了自动登记且没写列表时为 `Some`;写了列表或没开自动登记时为 `None`。
    /// 之后登记的后端不改这里,此刻的列表用 `Gateway::engine_list`。
    pub speech_engines: Option<Vec<String>>,
    /// 启动那一刻推导出的 `pinyin_engines`。规则同 `speech_engines`。
    pub pinyin_engines: Option<Vec<String>>,
}

/// 一个探测对象。
struct Target {
    id: String,
    address: BackendAddress,
}

/// 探测的结果。
struct Probed {
    id: String,
    address: BackendAddress,
    answer: Result<GetCapabilitiesResponse, String>,
}

/// 周期重扫的设置。只有写了 `discover` 且 `discover_interval_ms > 0` 时才有,见 [`rescan_settings`]。
#[derive(Debug, Clone)]
pub(crate) struct RescanSettings {
    pub directory: PathBuf,
    /// Gateway 自己监听的套接字,扫描时跳过。
    pub own_socket: Option<PathBuf>,
    pub hosting: Option<Hosting>,
    pub probe_timeout: Duration,
    pub interval: Duration,
}

/// 从配置取周期重扫的设置。没开自动登记,或间隔为 0(关闭周期重扫)时为 `None`。
pub(crate) fn rescan_settings(config: &GatewayConfig) -> Option<RescanSettings> {
    let directory = config.gateway.discover.as_ref()?;
    if config.gateway.discover_interval_ms == 0 {
        return None;
    }
    Some(RescanSettings {
        directory: PathBuf::from(directory),
        own_socket: own_socket(config),
        hosting: config.gateway.discover_hosting,
        probe_timeout: Duration::from_millis(config.gateway.discover_timeout_ms),
        interval: Duration::from_millis(config.gateway.discover_interval_ms),
    })
}

/// Gateway 自己监听的 Unix 套接字(扫描时要跳过)。监听 TCP 时没有。
fn own_socket(config: &GatewayConfig) -> Option<PathBuf> {
    match &config.gateway.listen {
        crate::config::ListenAddress::Unix(path) => Some(path.clone()),
        crate::config::ListenAddress::Tcp(_) => None,
    }
}

/// 启动时的自动登记:返回登记了答复的后端的配置和报告。
pub(crate) async fn expand(
    mut config: GatewayConfig,
) -> Result<(GatewayConfig, DiscoveryReport), ConfigError> {
    let Some(directory) = config.gateway.discover.clone() else {
        return Ok((config, DiscoveryReport::default()));
    };
    let directory = PathBuf::from(directory);
    let limit = Duration::from_millis(config.gateway.discover_timeout_ms);
    let hosting = config.gateway.discover_hosting;

    // 只探测还没有手写登记的候选;手写的不需要知道它声明了什么,列表由登记表推导。
    let configured: HashSet<String> = config.backend.iter().map(|b| b.id.clone()).collect();
    let targets: Vec<Target> = scan(&directory, own_socket(&config).as_deref())?
        .into_iter()
        .filter(|(id, _)| !configured.contains(id))
        .map(|(id, socket)| Target {
            id,
            address: BackendAddress::Unix(socket),
        })
        .collect();

    let mut report = DiscoveryReport {
        directory: Some(directory.clone()),
        ..DiscoveryReport::default()
    };
    let answered = probe_all(targets, limit).await;
    for probed in &answered {
        match &probed.answer {
            Err(reason) => report.skipped.push((probed.id.clone(), reason.clone())),
            Ok(response) if !declares_anything(response) => report
                .skipped
                .push((probed.id.clone(), "声明里没有拼音或语音能力".to_string())),
            Ok(_) => {}
        }
    }

    // 登记答复了的候选。探测结果按 id 排过序,保证登记顺序稳定。
    for probed in &answered {
        let Ok(response) = &probed.answer else { continue };
        if !declares_anything(response) {
            continue;
        }
        let BackendAddress::Unix(socket) = probed.address.clone() else {
            continue;
        };
        config
            .backend
            .push(BackendConfig::discovered(probed.id.clone(), socket, hosting));
        report.registered.push(probed.id.clone());
    }

    if config.backend.is_empty() {
        return Err(ConfigError::Invalid {
            field: "gateway.discover".to_string(),
            message: format!(
                "目录 {} 里没有后端答复,也没有写 [[backend]]({})",
                directory.display(),
                describe_skipped(&report.skipped)
            ),
        });
    }
    config.validate_with(true)?;
    Ok((config, report))
}

/// 周期重扫循环(决策 0035)。每次扫描结束后等 `interval` 再扫,所以扫描不会重叠。
///
/// 每个候选的状态记在 `seen` 里,只在状态变化时记日志(见 [`note`] 和 [`after_scan`])。
/// 登记的后端保留在登记表里,套接字消失时只是显示不可用,套接字回来时不会再登记一次。
pub(crate) async fn rescan(inner: Arc<Inner>, tasks: TaskList, settings: RescanSettings) {
    let mut seen: BTreeMap<String, Seen> = BTreeMap::new();
    let mut scan_failure: Option<String> = None;
    loop {
        tokio::time::sleep(settings.interval).await;

        let found = match scan(&settings.directory, settings.own_socket.as_deref()) {
            Ok(found) => {
                scan_failure = None;
                found
            }
            Err(error) => {
                // 运行中目录读不了不致命,下次再试;同样的原因只记一次。
                let text = error.to_string();
                if scan_failure.as_deref() != Some(text.as_str()) {
                    eprintln!("周期重扫失败,下次再试:{text}");
                    scan_failure = Some(text);
                }
                continue;
            }
        };

        // 自己登记过的后端:套接字消失或回来时记一次。
        let present: HashSet<&str> = found.iter().map(|(id, _)| id.as_str()).collect();
        for (id, state) in seen.iter_mut() {
            if let Some(next) = after_scan(*state, present.contains(id.as_str())) {
                *state = next;
                match next {
                    Seen::SocketGone => eprintln!(
                        "后端 {id} 的套接字不见了:登记保留,显示为不可用,会继续重连"
                    ),
                    _ => eprintln!("后端 {id} 的套接字回来了"),
                }
            }
        }

        // 还没登记的候选:探测。已登记的不再探测(它们的监督任务自己重连)。
        let registered: HashSet<String> = inner.lock().iter().map(|slot| slot.id.clone()).collect();
        let targets: Vec<Target> = found
            .iter()
            .filter(|(id, _)| !registered.contains(id))
            .map(|(id, socket)| Target {
                id: id.clone(),
                address: BackendAddress::Unix(socket.clone()),
            })
            .collect();
        for probed in probe_all(targets, settings.probe_timeout).await {
            match &probed.answer {
                Err(reason) => {
                    if note(&mut seen, &probed.id, Seen::Unanswered) {
                        eprintln!(
                            "自动登记:套接字 {} 还没有答复,之后的扫描会再试:{reason}",
                            probed.id
                        );
                    }
                }
                Ok(response) if !declares_anything(response) => {
                    if note(&mut seen, &probed.id, Seen::NoCapability) {
                        eprintln!(
                            "自动登记:套接字 {} 答复了,但没有声明拼音或语音能力,之后的扫描会再试",
                            probed.id
                        );
                    }
                }
                Ok(_) => {
                    let BackendAddress::Unix(socket) = probed.address.clone() else {
                        continue;
                    };
                    let before = (inner.engine_list(Capability::Speech), inner.engine_list(Capability::Pinyin));
                    let config = BackendConfig::discovered(probed.id.clone(), socket, settings.hosting);
                    let Some(index) = inner.register(config) else {
                        continue;
                    };
                    note(&mut seen, &probed.id, Seen::Registered);
                    eprintln!("自动登记:后端 {} 已登记,开始连接", probed.id);
                    // 没人等它的第一次尝试结果,所以接收端直接丢掉。
                    let (ready, _) = oneshot::channel();
                    spawn_into(&inner, &tasks, backend::supervise(inner.clone(), index, ready));
                    log_changed_lists(&before, &(inner.engine_list(Capability::Speech), inner.engine_list(Capability::Pinyin)));
                }
            }
        }
    }
}

/// 周期重扫记住的一个候选的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// 有套接字,但探测没有答复。
    Unanswered,
    /// 答复了,但没有声明任何能力。
    NoCapability,
    /// 已登记,套接字在。
    Registered,
    /// 已登记,套接字文件不见了。登记保留。
    SocketGone,
}

/// 记下一个候选的新状态。状态变了返回 `true`(要记日志),没变返回 `false`。
pub(crate) fn note(seen: &mut BTreeMap<String, Seen>, id: &str, now: Seen) -> bool {
    seen.insert(id.to_string(), now) != Some(now)
}

/// 一次扫描之后,已登记的候选的状态变化:套接字不见了记为 `SocketGone`,回来了记回 `Registered`。
/// 其他情况不变,返回 `None`。
pub(crate) fn after_scan(state: Seen, present: bool) -> Option<Seen> {
    match (state, present) {
        (Seen::Registered, false) => Some(Seen::SocketGone),
        (Seen::SocketGone, true) => Some(Seen::Registered),
        _ => None,
    }
}

/// 两组引擎列表(语音、拼音)比较,变了的那一组记一行。
fn log_changed_lists(before: &(Vec<String>, Vec<String>), after: &(Vec<String>, Vec<String>)) {
    if before.0 != after.0 {
        eprintln!("自动列表变了:语音 [{}]", after.0.join("、"));
    }
    if before.1 != after.1 {
        eprintln!("自动列表变了:拼音 [{}]", after.1.join("、"));
    }
}

fn describe_skipped(skipped: &[(String, String)]) -> String {
    if skipped.is_empty() {
        "目录里没有 <id>.sock 套接字".to_string()
    } else {
        skipped
            .iter()
            .map(|(id, reason)| format!("{id}: {reason}"))
            .collect::<Vec<_>>()
            .join(";")
    }
}

/// 扫描目录,返回 `(id, 套接字路径)`,按 id 排序。
/// 只收文件类型是套接字、扩展名是 `.sock`、文件名主干是合法后端 id 的条目;`skip` 是 Gateway 自己监听的那个。
fn scan(directory: &Path, skip: Option<&Path>) -> Result<Vec<(String, PathBuf)>, ConfigError> {
    let entries = std::fs::read_dir(directory).map_err(|source| ConfigError::Invalid {
        field: "gateway.discover".to_string(),
        message: format!("读取目录 {} 失败:{source}", directory.display()),
    })?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if skip == Some(path.as_path()) {
            continue;
        }
        if !entry.file_type().is_ok_and(|kind| kind.is_socket()) {
            continue;
        }
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".sock"))
        else {
            continue;
        };
        if valid_id(id) {
            found.push((id.to_string(), path.clone()));
        }
    }
    found.sort();
    Ok(found)
}

/// 并发探测。结果按 id 排序,和探测完成的先后无关。
async fn probe_all(targets: Vec<Target>, limit: Duration) -> Vec<Probed> {
    let mut set = JoinSet::new();
    for target in targets {
        set.spawn(async move {
            let answer = backend::probe(&target.address, limit)
                .await
                .map_err(|failure| failure.detail);
            Probed {
                id: target.id,
                address: target.address,
                answer,
            }
        });
    }
    let mut results = Vec::new();
    while let Some(joined) = set.join_next().await {
        // 探测任务只会因为被取消或 panic 而失败;那样这个后端就当作没有答复,不拖垮启动。
        if let Ok(probed) = joined {
            results.push(probed);
        }
    }
    results.sort_by(|a, b| a.id.cmp(&b.id));
    results
}

fn declares_anything(response: &GetCapabilitiesResponse) -> bool {
    !response.capabilities().is_empty()
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    #[test]
    fn scan_keeps_only_sockets_with_valid_ids_and_skips_the_gateways_own() {
        let dir = tempfile::tempdir().unwrap();
        let keep = |name: &str| UnixListener::bind(dir.path().join(name)).unwrap();
        let _a = keep("beta.sock");
        let _b = keep("alpha.sock");
        let own = dir.path().join("gateway.sock");
        let _own = UnixListener::bind(&own).unwrap();
        let _bad_id = keep("has space.sock");
        let _bad_ext = keep("other.socket");
        std::fs::write(dir.path().join("plain.sock"), b"not a socket").unwrap();
        std::fs::create_dir(dir.path().join("dir.sock")).unwrap();

        let found = scan(dir.path(), Some(&own)).unwrap();
        let ids: Vec<_> = found.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["alpha", "beta"]);
        assert_eq!(found[0].1, dir.path().join("alpha.sock"));
    }

    #[test]
    fn scanning_a_missing_directory_is_a_config_error() {
        let error = scan(Path::new("/nonexistent/pinshuo-discover"), None).unwrap_err();
        assert!(error.to_string().contains("gateway.discover"), "{error}");
    }

    #[test]
    fn the_state_table_logs_only_when_a_candidate_changes_state() {
        let mut seen = BTreeMap::new();
        let mut logged = Vec::new();
        // 一个套接字文件一直不答复:第一次记,之后每次扫描都不记。
        for _ in 0..3 {
            logged.push(note(&mut seen, "stale", Seen::Unanswered));
        }
        // 后来它答复了:记一次登记。
        logged.push(note(&mut seen, "stale", Seen::Registered));
        // 登记之后套接字不见了、又回来:只在变化时记。
        for present in [true, false, false, true, true] {
            let next = after_scan(seen["stale"], present);
            if let Some(next) = next {
                seen.insert("stale".to_string(), next);
                logged.push(true);
            } else {
                logged.push(false);
            }
        }
        // 前三次未答复:1 次记。登记:记。之后套接字在、不见、不见、回来、回来:只有"不见"和"回来"记。
        assert_eq!(
            logged,
            [true, false, false, true, false, true, false, true, false],
            "只有状态变化那几步记日志"
        );
        assert_eq!(seen["stale"], Seen::Registered);
    }

    #[test]
    fn a_socket_that_stays_away_after_registration_stays_registered_as_gone_once() {
        let mut state = Seen::Registered;
        let mut changes = 0;
        for _ in 0..4 {
            if let Some(next) = after_scan(state, false) {
                state = next;
                changes += 1;
            }
        }
        assert_eq!((state, changes), (Seen::SocketGone, 1));
    }
}
