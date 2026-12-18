//! Scheduled engine restarts (decision 0051).
//!
//! The user sets fixed times in the settings panel; the panel only writes two files in the config directory (decision 0043). The Gateway mounts that directory read-only (`settings_dir`),
//! and at a set time it restarts only the engine process, not the container, through the control socket `<id>.ctl` of the supervisor (`tools/pinshuo-init`) in each engine container.
//!
//! - `engine-restart-times`: `H:MM` / `HH:MM` separated by commas or whitespace (local time), up to 4; no file or an empty file = off.
//! - `engine-restart-engines`: list of engine ids; empty = all engines that have a control socket.
//!
//! Conventions:
//! - The files are re-read every cycle; unreadable items are skipped, and an unreadable file counts as off. Changes take effect without restarting the Gateway.
//! - A time fires only once per day; if the Gateway is not running at that moment, it is not run later.
//! - Restarts happen one engine at a time: the next engine is restarted only after the previous one's health check has recovered (waiting up to 60 seconds), so engines of the same kind are never unavailable together.
//! - Engines without a control socket (old images, not yet attached to a supervisor) do not take part.
//! - Logs record only engine ids and results.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub(crate) const MAX_TIMES: usize = 4;
/// Period for checking whether a time has come. A time lasts a whole minute, so checking every 10 seconds never misses it.
const TICK: Duration = Duration::from_secs(10);
/// Maximum time to wait for an engine to restart: the supervisor first waits for the engine to stop (default grace 10 seconds), then starts it.
const RESTART_TIMEOUT: Duration = Duration::from_secs(60);
/// Maximum time to wait, after a restart, for the engine's health check to recover.
const RECOVER_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) const TIMES_FILE: &str = "engine-restart-times";
pub(crate) const ENGINES_FILE: &str = "engine-restart-engines";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Schedule {
    /// Minute of the day (0..1440), ascending, de-duplicated.
    pub times: Vec<u16>,
    /// Empty = all engines that have a control socket.
    pub engines: Vec<String>,
}

/// Reads the time table: `H:MM` or `HH:MM`, separated by commas or whitespace. Unreadable items are skipped; at most [`MAX_TIMES`].
pub(crate) fn parse_times(text: &str) -> Vec<u16> {
    let mut times: Vec<u16> = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter_map(|item| {
            let (hour, minute) = item.split_once(':')?;
            if hour.is_empty() || hour.len() > 2 || minute.len() != 2 {
                return None;
            }
            let (hour, minute) = (hour.parse::<u16>().ok()?, minute.parse::<u16>().ok()?);
            (hour < 24 && minute < 60).then_some(hour * 60 + minute)
        })
        .collect();
    times.sort_unstable();
    times.dedup();
    times.truncate(MAX_TIMES);
    times
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Engine id list: separated by commas, plus signs or whitespace; invalid ids are skipped, and duplicates are kept once.
pub(crate) fn parse_engines(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for item in text.split(|c: char| c == ',' || c == '+' || c.is_whitespace()) {
        if valid_id(item) && !ids.iter().any(|id| id == item) {
            ids.push(item.to_string());
        }
    }
    ids
}

/// Reads the two files in the settings directory. A file that does not exist or cannot be read counts as "no setting".
pub(crate) fn read_schedule(dir: &Path) -> Schedule {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    Schedule {
        times: parse_times(&read(TIMES_FILE)),
        engines: parse_engines(&read(ENGINES_FILE)),
    }
}

/// The local time as "which day, and which minute of the day". `day` is used only to tell different days apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalMinute {
    pub day: i64,
    pub minute: u16,
}

/// The current local time. The time zone is decided by the container's `/etc/localtime` (the orchestration passes `--tz=local` to the Gateway); daylight saving is handled by the system.
pub(crate) fn local_now() -> LocalMinute {
    // SAFETY: time's argument may be a null pointer; localtime_r writes into the tm we pass and uses no static buffer.
    let (year, yday, hour, minute) = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        (
            tm.tm_year as i64,
            tm.tm_yday as i64,
            tm.tm_hour as u16,
            tm.tm_min as u16,
        )
    };
    LocalMinute {
        day: year * 400 + yday,
        minute: hour * 60 + minute,
    }
}

/// A time fires only once per day.
#[derive(Debug, Default)]
pub(crate) struct Trigger {
    last: Option<(i64, u16)>,
}

impl Trigger {
    pub fn due(&mut self, schedule: &Schedule, now: LocalMinute) -> bool {
        if !schedule.times.contains(&now.minute) || self.last == Some((now.day, now.minute)) {
            return false;
        }
        self.last = Some((now.day, now.minute));
        true
    }
}

pub(crate) fn control_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.ctl"))
}

/// Engine ids in the directory that have a control socket, ascending.
pub(crate) fn supervised_ids(dir: &Path) -> Vec<String> {
    use std::os::unix::fs::FileTypeExt;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|t| t.is_socket()).unwrap_or(false))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(".ctl")?;
            valid_id(id).then(|| id.to_string())
        })
        .collect();
    ids.sort();
    ids
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ControlError {
    /// No control socket or cannot connect: the engine is not attached to a supervisor, or its container is not running.
    Unsupervised,
    /// The supervisor replied `err …`, or timed out, or no reply could be read.
    Failed(String),
}

/// Sends one command to the supervisor; returns the content after `ok`.
pub(crate) async fn control(
    path: &Path,
    command: &str,
    timeout: Duration,
) -> Result<String, ControlError> {
    let attempt = async {
        let mut stream = UnixStream::connect(path)
            .await
            .map_err(|_| ControlError::Unsupervised)?;
        stream
            .write_all(format!("{command}\n").as_bytes())
            .await
            .map_err(|e| ControlError::Failed(format!("failed to write command: {}", e.kind())))?;
        let mut reply = String::new();
        BufReader::new(stream)
            .read_line(&mut reply)
            .await
            .map_err(|e| ControlError::Failed(format!("failed to read reply: {}", e.kind())))?;
        let reply = reply.trim();
        match reply.strip_prefix("ok") {
            Some(rest) => Ok(rest.trim().to_string()),
            None => Err(ControlError::Failed(
                reply
                    .strip_prefix("err")
                    .unwrap_or("no reply")
                    .trim()
                    .to_string(),
            )),
        }
    };
    tokio::time::timeout(timeout, attempt)
        .await
        .unwrap_or_else(|_| Err(ControlError::Failed("timed out".to_string())))
}

/// Restarts one engine (shared by the scheduled path and the management service).
pub(crate) async fn restart_engine(dir: &Path, id: &str) -> Result<String, ControlError> {
    control(&control_path(dir, id), "restart", RESTART_TIMEOUT).await
}

/// One round after a time comes: restarts engines one at a time, in order, waiting for each to recover before the next. `healthy(id)` answers whether that engine is currently available.
pub(crate) async fn restart_round(
    dir: &Path,
    engines: &[String],
    healthy: &(dyn Fn(&str) -> bool + Send + Sync),
    recover_timeout: Duration,
) {
    let targets: Vec<String> = if engines.is_empty() {
        supervised_ids(dir)
    } else {
        engines.to_vec()
    };
    for id in targets {
        match restart_engine(dir, &id).await {
            Ok(_) => {
                eprintln!("scheduled restart: engine {id} restarted");
                // Right after a restart the health check still holds the old result; give it a chance to notice first.
                tokio::time::sleep(Duration::from_millis(1500).min(recover_timeout)).await;
                let deadline = tokio::time::Instant::now() + recover_timeout;
                while !healthy(&id) && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                if !healthy(&id) {
                    eprintln!(
                        "scheduled restart: engine {id} did not recover within {}s after restart, moving on to the next",
                        recover_timeout.as_secs()
                    );
                }
            }
            Err(ControlError::Unsupervised) => {
                eprintln!("scheduled restart: engine {id} has no supervisor attached, skipped");
            }
            Err(ControlError::Failed(reason)) => {
                eprintln!("scheduled restart: engine {id} restart failed ({reason})");
            }
        }
    }
}

/// Background task: re-reads the settings every cycle, and runs a round when a time comes.
pub(crate) async fn run(
    settings_dir: PathBuf,
    run_dir: PathBuf,
    healthy: impl Fn(&str) -> bool + Send + Sync + 'static,
) {
    let mut trigger = Trigger::default();
    loop {
        tokio::time::sleep(TICK).await;
        let schedule = read_schedule(&settings_dir);
        if schedule.times.is_empty() || !trigger.due(&schedule, local_now()) {
            continue;
        }
        eprintln!("scheduled restart: time reached, starting a round");
        restart_round(&run_dir, &schedule.engines, &healthy, RECOVER_TIMEOUT).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    #[test]
    fn parses_times_leniently() {
        assert_eq!(parse_times("04:00"), vec![240]);
        assert_eq!(parse_times("4:05, 23:59 12:00"), vec![245, 720, 1439]);
        assert_eq!(
            parse_times("24:00,12:60,ab,12:5,:30,,03:00,03:00"),
            vec![180]
        );
        assert_eq!(parse_times(""), Vec::<u16>::new());
        assert_eq!(
            parse_times("01:00,02:00,03:00,04:00,05:00").len(),
            MAX_TIMES
        );
    }

    #[test]
    fn reads_what_the_settings_library_writes() {
        // The settings panel and the command line write files by the pinshuo-config rules, and the Gateway reads them by the rules here: for the same text both must produce the same set of times.
        use pinshuo_config::settings::find;
        let setting = find(TIMES_FILE).expect("settings table has it");
        for input in ["4:00", "16:30, 04:00", "00:00,23:59", "09:05 21:45"] {
            let written = setting.normalize(input).unwrap();
            let read = parse_times(&written);
            assert_eq!(read, parse_times(input), "{input:?} → {written:?}");
            assert!(!read.is_empty());
        }
        let engines = find(ENGINES_FILE).expect("settings table has it");
        let written = engines.normalize("wanxiang + sensevoice").unwrap();
        assert_eq!(parse_engines(&written), vec!["wanxiang", "sensevoice"]);
    }

    #[test]
    fn parses_engines() {
        assert_eq!(
            parse_engines("wanxiang, sensevoice+funasr wanxiang"),
            vec!["wanxiang", "sensevoice", "funasr"]
        );
        // Invalid forms (containing punctuation) are skipped, so they are not split and left half-read.
        assert_eq!(parse_engines("bad id!,ok_1"), vec!["bad", "ok_1"]);
        assert!(parse_engines("").is_empty());
    }

    #[test]
    fn reads_the_two_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_schedule(dir.path()), Schedule::default());
        std::fs::write(dir.path().join(TIMES_FILE), "04:00\n").unwrap();
        std::fs::write(dir.path().join(ENGINES_FILE), "wanxiang\n").unwrap();
        let schedule = read_schedule(dir.path());
        assert_eq!(schedule.times, vec![240]);
        assert_eq!(schedule.engines, vec!["wanxiang"]);
    }

    #[test]
    fn fires_once_per_day_per_time() {
        let schedule = Schedule {
            times: vec![240, 600],
            engines: vec![],
        };
        let mut trigger = Trigger::default();
        let at = |day, minute| LocalMinute { day, minute };
        assert!(!trigger.due(&schedule, at(1, 239)));
        assert!(trigger.due(&schedule, at(1, 240)));
        // Later checks within the same minute do not fire again.
        assert!(!trigger.due(&schedule, at(1, 240)));
        assert!(trigger.due(&schedule, at(1, 600)));
        // The same time on the next day fires again; across midnight, days are told apart.
        assert!(trigger.due(&schedule, at(2, 240)));
        assert!(!trigger.due(&schedule, at(2, 241)));
        assert!(!trigger.due(&Schedule::default(), at(3, 240)));
    }

    #[test]
    fn local_now_is_sane() {
        let now = local_now();
        assert!(now.minute < 1440);
    }

    /// Fake supervisor: replies ok to restart and records the id in the log; replies err to any command other than `status`.
    fn fake_supervisor(dir: &Path, id: &str, log: Arc<Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = UnixListener::bind(control_path(dir, id)).unwrap();
        let id = id.to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let reply = if line.trim() == "restart" {
                    log.lock().unwrap().push(id.clone());
                    "ok restarted pid=1 count=1"
                } else {
                    "err unknown command"
                };
                let mut stream = &stream;
                writeln!(stream, "{reply}").unwrap();
            }
        });
    }

    #[test]
    fn lists_only_control_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        fake_supervisor(dir.path(), "beta", log.clone());
        fake_supervisor(dir.path(), "alpha", log);
        let _backend = UnixListener::bind(dir.path().join("alpha.sock")).unwrap();
        std::fs::write(dir.path().join("plain.ctl"), "").unwrap();
        assert_eq!(supervised_ids(dir.path()), vec!["alpha", "beta"]);
        assert!(supervised_ids(&dir.path().join("missing")).is_empty());
    }

    #[tokio::test]
    async fn control_reports_each_outcome() {
        let dir = tempfile::tempdir().unwrap();
        fake_supervisor(dir.path(), "wanxiang", Arc::new(Mutex::new(Vec::new())));
        let path = control_path(dir.path(), "wanxiang");
        assert_eq!(
            control(&path, "restart", Duration::from_secs(2))
                .await
                .unwrap(),
            "restarted pid=1 count=1"
        );
        assert_eq!(
            control(&path, "bogus", Duration::from_secs(2)).await,
            Err(ControlError::Failed("unknown command".into()))
        );
        assert_eq!(
            control(
                &control_path(dir.path(), "nobody"),
                "restart",
                Duration::from_secs(1)
            )
            .await,
            Err(ControlError::Unsupervised)
        );
    }

    #[tokio::test]
    async fn a_round_restarts_engines_one_by_one_and_skips_unsupervised() {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        for id in ["b", "a"] {
            fake_supervisor(dir.path(), id, log.clone());
        }
        let healthy = |_: &str| true;
        // Empty list: all engines that have a control socket, by ascending id.
        restart_round(dir.path(), &[], &healthy, Duration::from_millis(50)).await;
        assert_eq!(*log.lock().unwrap(), vec!["a", "b"]);
        log.lock().unwrap().clear();
        // Explicit list: restarts only those listed; unattached ones (ghost) are skipped without affecting the rest.
        let list = vec!["ghost".to_string(), "b".to_string()];
        restart_round(dir.path(), &list, &healthy, Duration::from_millis(50)).await;
        assert_eq!(*log.lock().unwrap(), vec!["b"]);
    }

    #[tokio::test]
    async fn the_next_engine_waits_for_the_previous_one_to_recover() {
        let dir = tempfile::tempdir().unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        for id in ["a", "b"] {
            fake_supervisor(dir.path(), id, log.clone());
        }
        // a stays unhealthy: only after the full recovery time is b's turn reached.
        let unhealthy = |id: &str| id != "a";
        let started = tokio::time::Instant::now();
        restart_round(dir.path(), &[], &unhealthy, Duration::from_secs(2)).await;
        assert!(started.elapsed() >= Duration::from_secs(2));
        assert_eq!(*log.lock().unwrap(), vec!["a", "b"]);
    }
}
