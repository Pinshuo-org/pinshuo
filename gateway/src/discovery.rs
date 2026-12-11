//! 自动登记(决策 0029):启动时扫描一个目录里的后端套接字,读各自的声明,补全登记表和引擎列表。
//!
//! 只在 `gateway.discover` 写了目录时才跑,在 [`crate::Gateway::start`] 一开始做完,后面的登记、路由、状态计算
//! 看到的就是一份写全了的静态配置,和手写出来的没有区别。规则:
//! - 目录里的 `<id>.sock`(必须是套接字、id 合法、不是 Gateway 自己监听的那个)是候选。同 id 的 `[[backend]]` 已经写了,
//!   以它为准,这个套接字不再登记。
//! - 每个新候选和(需要自动生成列表时的)每个已登记的后端并发探测一次:连上、读声明、断开。
//!   没有答复的新候选被跳过并记下原因,不登记;答复了的登记,包括协议不兼容的(托盘会显示不兼容,而不是装作不存在)。
//! - `speech_engines`、`pinyin_engines` 没写时,按声明的能力生成:协议兼容、声明了该能力的后端,按
//!   `param.pinshuo.dev/<能力>-priority` 从小到大排(没写按 100,并列按 id 的字母序)。写了的以写的为准。

use std::collections::HashSet;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pinshuo_proto::engine::GetCapabilitiesResponse;
use pinshuo_proto::{param, Capability as Declared, ENGINE_PROTOCOL_MAJOR};
use tokio::task::JoinSet;

use crate::backend;
use crate::config::{BackendAddress, BackendConfig, ConfigError, GatewayConfig, valid_id};

/// 自动登记做了什么。启动时用来写日志,和测试用。里面只有后端 id、地址和原因,没有输入内容。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryReport {
    /// 扫描的目录。没开自动登记时为空。
    pub directory: Option<PathBuf>,
    /// 这次新登记的后端 id(不含 `[[backend]]` 里手写的)。
    pub registered: Vec<String>,
    /// 目录里被跳过的套接字和原因(没有答复、没声明任何能力)。
    pub skipped: Vec<(String, String)>,
    /// 自动生成的 `speech_engines`。配置里写了列表,这里为 `None`。
    pub speech_engines: Option<Vec<String>>,
    /// 自动生成的 `pinyin_engines`。配置里写了列表,这里为 `None`。
    pub pinyin_engines: Option<Vec<String>>,
}

/// 一个探测对象。
struct Target {
    id: String,
    address: BackendAddress,
    /// 目录里发现的新候选;为假表示 `[[backend]]` 里写了的。
    new: bool,
}

/// 探测的结果。
struct Probed {
    id: String,
    address: BackendAddress,
    new: bool,
    answer: Result<GetCapabilitiesResponse, String>,
}

/// 展开自动登记:返回写全了的配置和报告。
pub(crate) async fn expand(
    mut config: GatewayConfig,
) -> Result<(GatewayConfig, DiscoveryReport), ConfigError> {
    let Some(directory) = config.gateway.discover.clone() else {
        return Ok((config, DiscoveryReport::default()));
    };
    let directory = PathBuf::from(directory);
    let limit = Duration::from_millis(config.gateway.discover_timeout_ms);
    let hosting = config.gateway.discover_hosting;
    let own_socket = match &config.gateway.listen {
        crate::config::ListenAddress::Unix(path) => Some(path.clone()),
        crate::config::ListenAddress::Tcp(_) => None,
    };
    let want_speech = config.gateway.speech_engines.is_empty();
    let want_pinyin = config.gateway.pinyin_engines.is_empty();

    let configured: HashSet<String> = config.backend.iter().map(|b| b.id.clone()).collect();
    let mut targets: Vec<Target> = scan(&directory, own_socket.as_deref())?
        .into_iter()
        .filter(|(id, _)| !configured.contains(id))
        .map(|(id, socket)| Target {
            id,
            address: BackendAddress::Unix(socket),
            new: true,
        })
        .collect();
    // 手写登记的后端只有在要自动生成列表时才需要知道它们声明了什么。
    if want_speech || want_pinyin {
        targets.extend(config.backend.iter().map(|b| Target {
            id: b.id.clone(),
            address: b.address.clone(),
            new: false,
        }));
    }

    let mut report = DiscoveryReport {
        directory: Some(directory.clone()),
        ..DiscoveryReport::default()
    };
    let mut answered: Vec<Probed> = Vec::new();
    for probed in probe_all(targets, limit).await {
        match (&probed.answer, probed.new) {
            (Err(reason), true) => report.skipped.push((probed.id.clone(), reason.clone())),
            (Ok(response), true) if !declares_anything(response) => report
                .skipped
                .push((probed.id.clone(), "声明里没有拼音或语音能力".to_string())),
            (Err(reason), false) => report.skipped.push((
                probed.id.clone(),
                format!("已登记但这次没有答复,不进自动生成的列表:{reason}"),
            )),
            _ => {}
        }
        answered.push(probed);
    }

    // 登记答复了的新候选。目录扫描按 id 排过序,保证登记顺序稳定。
    for probed in &answered {
        let Ok(response) = &probed.answer else { continue };
        if !probed.new || !declares_anything(response) {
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

    if want_speech {
        let list = engines_for(Declared::Speech, &answered);
        config.gateway.speech_engines = list.clone();
        report.speech_engines = Some(list);
    }
    if want_pinyin {
        let list = engines_for(Declared::Pinyin, &answered);
        config.gateway.pinyin_engines = list.clone();
        report.pinyin_engines = Some(list);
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
                new: target.new,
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

/// 某能力的自动列表:协议兼容、声明了它的后端,按优先级排。
fn engines_for(capability: Declared, answered: &[Probed]) -> Vec<String> {
    ordered(
        answered
            .iter()
            .filter_map(|probed| {
                let response = probed.answer.as_ref().ok()?;
                (response.protocol_major() == ENGINE_PROTOCOL_MAJOR
                    && response.capabilities().contains(&capability))
                .then(|| (probed.id.clone(), response.priority(capability)))
            })
            .collect(),
    )
}

/// 按优先级排:数值小的在前,没写按 [`param::DEFAULT_PRIORITY`],并列按 id 的字母序。
fn ordered(mut candidates: Vec<(String, Option<u32>)>) -> Vec<String> {
    candidates.sort_by(|(a_id, a), (b_id, b)| {
        let a = a.unwrap_or(param::DEFAULT_PRIORITY);
        let b = b.unwrap_or(param::DEFAULT_PRIORITY);
        a.cmp(&b).then_with(|| a_id.cmp(b_id))
    });
    candidates.into_iter().map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    fn ids(candidates: &[(&str, Option<u32>)]) -> Vec<String> {
        ordered(candidates.iter().map(|(id, p)| (id.to_string(), *p)).collect())
    }

    #[test]
    fn smaller_priority_comes_first_and_ties_follow_the_id() {
        assert_eq!(
            ids(&[("b", Some(10)), ("a", Some(20)), ("c", Some(10))]),
            ["b", "c", "a"]
        );
    }

    #[test]
    fn a_missing_priority_counts_as_the_default() {
        // 默认 100:比它小的排前面,比它大的排后面,恰好 100 的和没写的并列。
        assert_eq!(
            ids(&[("z", None), ("a", Some(101)), ("m", Some(5)), ("b", Some(100))]),
            ["m", "b", "z", "a"]
        );
    }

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
}
