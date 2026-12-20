//! Automatic registration (decisions 0029, 0035): scans the backend sockets in a directory, reads each one's declaration, and registers the backends that answered into the registry.
//!
//! Candidate rule: `<id>.sock` in the directory (it must be a socket, have a valid id, and not be the one the Gateway itself listens on). If a `[[backend]]` with the same id
//! is already written, it takes precedence and this socket is not registered. Each candidate is probed once: connect, read the declaration, disconnect. Candidates that do not answer, or declare no capability, are skipped
//! with the reason recorded. Those that answered are registered, including protocol-incompatible ones (the tray shows them as incompatible rather than pretending they do not exist).
//!
//! Two moments:
//! - At startup, [`expand`] scans once and registers the ones that answered into the config. It no longer writes engine lists into the config: the lists are
//!   derived from the registry by [`crate::route::engine_list`] (decision 0035).
//! - After startup, [`rescan`] rescans periodically per `gateway.discover_interval_ms`. It probes only candidates not yet registered; those that answer and declare a capability are added to the registry,
//!   and their supervision task is started. Registered backends are not removed or moved; when a socket disappears, the backend is kept and shown as unavailable.
//!   The log is written only on state changes, so an old socket file that never answers logs just one line.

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
use crate::status::Hosting;

/// What automatic registration did. Used to write the log at startup, and by tests. It holds only backend ids, addresses and reasons, never input content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryReport {
    /// The directory scanned. Empty when automatic registration is off.
    pub directory: Option<PathBuf>,
    /// Backend ids newly registered at startup (not including those written by hand in `[[backend]]`).
    pub registered: Vec<String>,
    /// Sockets in the directory that were skipped, and the reasons (no answer, or no declared capabilities).
    pub skipped: Vec<(String, String)>,
    /// The `speech_engines` derived at the moment of startup. `Some` when automatic registration is on and no list is written; `None` when a list is written or automatic registration is off.
    /// Backends registered later do not change this; the current list comes from `Gateway::engine_list`.
    pub speech_engines: Option<Vec<String>>,
    /// The `pinyin_engines` derived at the moment of startup. Same rules as `speech_engines`.
    pub pinyin_engines: Option<Vec<String>>,
}

/// One probe target.
struct Target {
    id: String,
    address: BackendAddress,
}

/// Result of a probe.
struct Probed {
    id: String,
    address: BackendAddress,
    answer: Result<GetCapabilitiesResponse, String>,
}

/// Settings for periodic rescan. Present only when `discover` is written and `discover_interval_ms > 0`; see [`rescan_settings`].
#[derive(Debug, Clone)]
pub(crate) struct RescanSettings {
    pub directory: PathBuf,
    /// The sockets the Gateway itself listens on (the frontend service and decision export); skipped when scanning.
    pub own_sockets: Vec<PathBuf>,
    pub hosting: Option<Hosting>,
    pub probe_timeout: Duration,
    pub interval: Duration,
}

/// Reads the periodic-rescan settings from the config. `None` when automatic registration is off, or when the interval is 0 (periodic rescan disabled).
pub(crate) fn rescan_settings(config: &GatewayConfig) -> Option<RescanSettings> {
    let directory = config.gateway.discover.as_ref()?;
    if config.gateway.discover_interval_ms == 0 {
        return None;
    }
    Some(RescanSettings {
        directory: PathBuf::from(directory),
        own_sockets: own_sockets(config),
        hosting: config.gateway.discover_hosting,
        probe_timeout: Duration::from_millis(config.gateway.discover_timeout_ms),
        interval: Duration::from_millis(config.gateway.discover_interval_ms),
    })
}

/// The Unix sockets in the directory that are not engines (to be skipped when scanning): the ones the Gateway itself listens on (the frontend service, and the decision export placed in the same directory, decision 0049),
/// and the completion service of the translation container (decision 0066), which speaks `pinshuo.postprocess.v1`, not the engine protocol, and is reached through `voice_translate_service`. TCP addresses are not included.
fn own_sockets(config: &GatewayConfig) -> Vec<PathBuf> {
    let listens = [Some(&config.gateway.listen), config.gateway.export_listen.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|address| match address {
            crate::config::ListenAddress::Unix(path) => Some(path.clone()),
            crate::config::ListenAddress::Tcp(_) => None,
        });
    let completion = match &config.gateway.voice_translate_service {
        Some(BackendAddress::Unix(path)) => Some(path.clone()),
        _ => None,
    };
    listens.chain(completion).collect()
}

/// Automatic registration at startup: returns the config and report of the backends that answered and were registered.
pub(crate) async fn expand(
    mut config: GatewayConfig,
) -> Result<(GatewayConfig, DiscoveryReport), ConfigError> {
    let Some(directory) = config.gateway.discover.clone() else {
        return Ok((config, DiscoveryReport::default()));
    };
    let directory = PathBuf::from(directory);
    let limit = Duration::from_millis(config.gateway.discover_timeout_ms);
    let hosting = config.gateway.discover_hosting;

    // Probe only candidates not yet written by hand; hand-written ones need not be probed for what they declare, since the list is derived from the registry.
    let configured: HashSet<String> = config.backend.iter().map(|b| b.id.clone()).collect();
    let targets: Vec<Target> = scan(&directory, &own_sockets(&config))?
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
                .push((probed.id.clone(), "declaration has no pinyin or speech capability".to_string())),
            Ok(_) => {}
        }
    }

    // Register the candidates that answered. Probe results are sorted by id, so the registration order is stable.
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
                "directory {} has no answering backend, and no [[backend]] is written ({})",
                directory.display(),
                describe_skipped(&report.skipped)
            ),
        });
    }
    config.validate_with(true)?;
    Ok((config, report))
}

/// Periodic rescan loop (decision 0035). After each scan ends it waits `interval` before scanning again, so scans never overlap.
///
/// The state of each candidate is kept in `seen`, and the log is written only on state changes (see [`note`] and [`after_scan`]).
/// Registered backends stay in the registry; when a socket disappears the backend merely shows as unavailable, and when the socket comes back it is not registered again.
pub(crate) async fn rescan(inner: Arc<Inner>, tasks: TaskList, settings: RescanSettings) {
    let mut seen: BTreeMap<String, Seen> = BTreeMap::new();
    let mut scan_failure: Option<String> = None;
    loop {
        tokio::time::sleep(settings.interval).await;

        let found = match scan(&settings.directory, &settings.own_sockets) {
            Ok(found) => {
                scan_failure = None;
                found
            }
            Err(error) => {
                // Failing to read the directory while running is not fatal: try again next time; the same reason is logged only once.
                let text = error.to_string();
                if scan_failure.as_deref() != Some(text.as_str()) {
                    eprintln!("periodic rescan failed, will retry: {text}");
                    scan_failure = Some(text);
                }
                continue;
            }
        };

        // Backends it registered itself: log once when the socket disappears or comes back.
        let present: HashSet<&str> = found.iter().map(|(id, _)| id.as_str()).collect();
        for (id, state) in seen.iter_mut() {
            if let Some(next) = after_scan(*state, present.contains(id.as_str())) {
                *state = next;
                match next {
                    Seen::SocketGone => eprintln!(
                        "backend {id}'s socket is gone: registration kept, shown as unavailable, will keep reconnecting"
                    ),
                    _ => eprintln!("backend {id}'s socket came back"),
                }
            }
        }

        // Candidates not yet registered: probe. Registered ones are not probed again (their supervision tasks reconnect on their own).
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
                            "auto-registration: socket {} has not answered yet, later scans will try again: {reason}",
                            probed.id
                        );
                    }
                }
                Ok(response) if !declares_anything(response) => {
                    if note(&mut seen, &probed.id, Seen::NoCapability) {
                        eprintln!(
                            "auto-registration: socket {} answered but declares no pinyin or speech capability; later scans will try again",
                            probed.id
                        );
                    }
                }
                Ok(_) => {
                    let BackendAddress::Unix(socket) = probed.address.clone() else {
                        continue;
                    };
                    let config = BackendConfig::discovered(probed.id.clone(), socket, settings.hosting);
                    let Some(index) = inner.register(config) else {
                        continue;
                    };
                    note(&mut seen, &probed.id, Seen::Registered);
                    eprintln!("auto-registration: backend {} registered, connecting", probed.id);
                    // Nobody is waiting for the result of its first attempt, so the receiver is simply dropped.
                    let (ready, _) = oneshot::channel();
                    spawn_into(&inner, &tasks, backend::supervise(inner.clone(), index, ready));
                }
            }
        }
    }
}

/// The state of one candidate, remembered by the periodic rescan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Seen {
    /// Has a socket, but the probe got no answer.
    Unanswered,
    /// Answered, but declared no capability at all.
    NoCapability,
    /// Registered; socket present.
    Registered,
    /// Registered; socket file gone. Registration kept.
    SocketGone,
}

/// Records the new state of one candidate. Returns `true` if the state changed (a log line is due), `false` if it did not change.
pub(crate) fn note(seen: &mut BTreeMap<String, Seen>, id: &str, now: Seen) -> bool {
    seen.insert(id.to_string(), now) != Some(now)
}

/// After a scan, the state changes of registered candidates: a missing socket is recorded as `SocketGone`, and a returning one as `Registered` again.
/// Other cases do not change and return `None`.
pub(crate) fn after_scan(state: Seen, present: bool) -> Option<Seen> {
    match (state, present) {
        (Seen::Registered, false) => Some(Seen::SocketGone),
        (Seen::SocketGone, true) => Some(Seen::Registered),
        _ => None,
    }
}

fn describe_skipped(skipped: &[(String, String)]) -> String {
    if skipped.is_empty() {
        "no <id>.sock socket in the directory".to_string()
    } else {
        skipped
            .iter()
            .map(|(id, reason)| format!("{id}: {reason}"))
            .collect::<Vec<_>>()
            .join(";")
    }
}

/// Scans the directory and returns `(id, socket path)`, sorted by id.
/// Accepts only entries whose file type is socket, whose extension is `.sock`, and whose stem is a valid backend id; `skip` holds those the Gateway itself listens on.
fn scan(directory: &Path, skip: &[PathBuf]) -> Result<Vec<(String, PathBuf)>, ConfigError> {
    let entries = std::fs::read_dir(directory).map_err(|source| ConfigError::Invalid {
        field: "gateway.discover".to_string(),
        message: format!("failed to read directory {}: {source}", directory.display()),
    })?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if skip.contains(&path) {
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

/// Probes concurrently. Results are sorted by id, regardless of the order in which the probes complete.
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
        // A probe task can only fail by being cancelled or panicking; then that backend is treated as not having answered, so it does not block startup.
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
    fn scan_keeps_only_sockets_with_valid_ids_and_skips_the_gateways_own_sockets() {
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

        let export = dir.path().join("export.sock");
        let _export = UnixListener::bind(&export).unwrap();

        let found = scan(dir.path(), &[own, export]).unwrap();
        let ids: Vec<_> = found.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["alpha", "beta"]);
        assert_eq!(found[0].1, dir.path().join("alpha.sock"));
    }

    #[test]
    fn the_translation_containers_socket_is_not_probed_as_an_engine() {
        let config = GatewayConfig::from_toml_str(
            "[gateway]\nlisten = \"unix:/run/pinshuo/gateway.sock\"\nvoice_translate = true\nvoice_translate_service = \"unix:/run/pinshuo/translate.sock\"\n[[backend]]\nid = \"a\"\naddress = \"unix:/run/pinshuo/a.sock\"\n",
        )
        .unwrap();
        let own = own_sockets(&config);
        assert!(own.contains(&PathBuf::from("/run/pinshuo/translate.sock")) && own.contains(&PathBuf::from("/run/pinshuo/gateway.sock")), "{own:?}");
        // A service on the network is not a file in the directory.
        let config = GatewayConfig::from_toml_str(
            "[gateway]\nlisten = \"unix:/run/pinshuo/gateway.sock\"\nvoice_translate = true\nvoice_translate_service = \"tcp:translate:50061\"\n[[backend]]\nid = \"a\"\naddress = \"unix:/run/pinshuo/a.sock\"\n",
        )
        .unwrap();
        assert_eq!(own_sockets(&config), [PathBuf::from("/run/pinshuo/gateway.sock")]);
    }

    #[test]
    fn scanning_a_missing_directory_is_a_config_error() {
        let error = scan(Path::new("/nonexistent/pinshuo-discover"), &[]).unwrap_err();
        assert!(error.to_string().contains("gateway.discover"), "{error}");
    }

    #[test]
    fn the_state_table_logs_only_when_a_candidate_changes_state() {
        let mut seen = BTreeMap::new();
        let mut logged = Vec::new();
        // A socket file that never answers: logged the first time, not on every scan after.
        for _ in 0..3 {
            logged.push(note(&mut seen, "stale", Seen::Unanswered));
        }
        // It answered later: log the registration once.
        logged.push(note(&mut seen, "stale", Seen::Registered));
        // Registered, then the socket disappeared and came back: log only on changes.
        for present in [true, false, false, true, true] {
            let next = after_scan(seen["stale"], present);
            if let Some(next) = next {
                seen.insert("stale".to_string(), next);
                logged.push(true);
            } else {
                logged.push(false);
            }
        }
        // First three unanswered: logged once. Registration: logged. Afterwards socket present, gone, gone, back, back: only "gone" and "back" are logged.
        assert_eq!(
            logged,
            [true, false, false, true, false, true, false, true, false],
            "only the steps where the state changes log"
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
