//! 引擎定时重启(决策 0051)。
//!
//! 用户在设置面板里定固定时刻,面板只写配置目录里的两个文件(决策 0043);Gateway 只读挂载那个目录(`settings_dir`),
//! 到点后经各引擎容器里的监督程序(`tools/pinshuo-init`)的控制 socket `<id>.ctl` 让它只重启引擎进程、不重建容器。
//!
//! - `engine-restart-times`:逗号或空白分隔的 `H:MM` / `HH:MM`(本地时间),最多 4 个;没有文件或是空的 = 关闭。
//! - `engine-restart-engines`:引擎 id 列表;空 = 所有有控制 socket 的引擎。
//!
//! 约定:
//! - 文件每个周期重读,读不懂的项跳过,读不了就当关闭;改了不用重启 Gateway。
//! - 一个时刻一天只触发一次;Gateway 在那一刻不在运行不补跑。
//! - 逐个重启:一个引擎的健康检查恢复(最多等 60 秒)后才重启下一个,不会让同类引擎同时不可用。
//! - 没有控制 socket 的引擎(旧镜像、还没接入监督程序)不参与。
//! - 日志只记引擎 id 和结果。

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

pub(crate) const MAX_TIMES: usize = 4;
/// 检查是否到点的周期。一个时刻持续一整分钟,10 秒一次不会漏。
const TICK: Duration = Duration::from_secs(10);
/// 等一个引擎重启的最长时间:监督程序先等引擎停下(缺省宽限 10 秒),再拉起。
const RESTART_TIMEOUT: Duration = Duration::from_secs(60);
/// 重启后等引擎的健康检查恢复的最长时间。
const RECOVER_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) const TIMES_FILE: &str = "engine-restart-times";
pub(crate) const ENGINES_FILE: &str = "engine-restart-engines";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Schedule {
    /// 一天里的第几分钟(0..1440),升序、去重。
    pub times: Vec<u16>,
    /// 空 = 全部有控制 socket 的引擎。
    pub engines: Vec<String>,
}

/// 读时刻表:`H:MM` 或 `HH:MM`,逗号或空白分隔。读不懂的项跳过;最多 [`MAX_TIMES`] 个。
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

/// 引擎 id 列表:逗号、加号或空白分隔;不合法的 id 跳过,重复的只留一个。
pub(crate) fn parse_engines(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for item in text.split(|c: char| c == ',' || c == '+' || c.is_whitespace()) {
        if valid_id(item) && !ids.iter().any(|id| id == item) {
            ids.push(item.to_string());
        }
    }
    ids
}

/// 读设置目录里的两个文件。文件不存在或读不了都按"没有设置"。
pub(crate) fn read_schedule(dir: &Path) -> Schedule {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    Schedule {
        times: parse_times(&read(TIMES_FILE)),
        engines: parse_engines(&read(ENGINES_FILE)),
    }
}

/// 本地时间里的"哪一天、一天里的第几分钟"。`day` 只用来区分不同的日子。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalMinute {
    pub day: i64,
    pub minute: u16,
}

/// 现在的本地时间。时区由容器的 `/etc/localtime` 决定(编排给 Gateway 加 `--tz=local`),夏令时由系统处理。
pub(crate) fn local_now() -> LocalMinute {
    // SAFETY: time 的参数可以是空指针;localtime_r 写入我们给的 tm,不用静态缓冲。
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

/// 一个时刻一天只触发一次。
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

/// 目录里有控制 socket 的引擎 id,升序。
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
    /// 没有控制 socket 或连不上:引擎没有接入监督程序,或容器没在运行。
    Unsupervised,
    /// 监督程序回了 `err …`,或超时、读不到回复。
    Failed(String),
}

/// 向监督程序发一条指令,返回 `ok` 之后的内容。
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
            .map_err(|e| ControlError::Failed(format!("写指令失败: {}", e.kind())))?;
        let mut reply = String::new();
        BufReader::new(stream)
            .read_line(&mut reply)
            .await
            .map_err(|e| ControlError::Failed(format!("读回复失败: {}", e.kind())))?;
        let reply = reply.trim();
        match reply.strip_prefix("ok") {
            Some(rest) => Ok(rest.trim().to_string()),
            None => Err(ControlError::Failed(
                reply
                    .strip_prefix("err")
                    .unwrap_or("没有回复")
                    .trim()
                    .to_string(),
            )),
        }
    };
    tokio::time::timeout(timeout, attempt)
        .await
        .unwrap_or_else(|_| Err(ControlError::Failed("超时".to_string())))
}

/// 重启一个引擎(定时和管理服务共用)。
pub(crate) async fn restart_engine(dir: &Path, id: &str) -> Result<String, ControlError> {
    control(&control_path(dir, id), "restart", RESTART_TIMEOUT).await
}

/// 到点后的一轮:按顺序逐个重启,等每个引擎恢复再下一个。`healthy(id)` 回答该引擎现在是否可用。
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
                eprintln!("定时重启:引擎 {id} 已重启");
                // 刚重启时健康检查还留着旧结果,先让它有机会发现。
                tokio::time::sleep(Duration::from_millis(1500).min(recover_timeout)).await;
                let deadline = tokio::time::Instant::now() + recover_timeout;
                while !healthy(&id) && tokio::time::Instant::now() < deadline {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                if !healthy(&id) {
                    eprintln!(
                        "定时重启:引擎 {id} 重启后 {}秒内没有恢复,继续下一个",
                        recover_timeout.as_secs()
                    );
                }
            }
            Err(ControlError::Unsupervised) => {
                eprintln!("定时重启:引擎 {id} 没有接入监督程序,跳过");
            }
            Err(ControlError::Failed(reason)) => {
                eprintln!("定时重启:引擎 {id} 重启失败({reason})");
            }
        }
    }
}

/// 后台任务:每个周期重读设置,到点就跑一轮。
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
        eprintln!("定时重启:到点,开始一轮");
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
        // 设置面板和命令行按 pinshuo-config 的规则写文件,Gateway 按这里的规则读:两边对同一段文字要得出同一组时刻。
        use pinshuo_config::settings::find;
        let setting = find(TIMES_FILE).expect("设置表里有它");
        for input in ["4:00", "16:30, 04:00", "00:00,23:59", "09:05 21:45"] {
            let written = setting.normalize(input).unwrap();
            let read = parse_times(&written);
            assert_eq!(read, parse_times(input), "{input:?} → {written:?}");
            assert!(!read.is_empty());
        }
        let engines = find(ENGINES_FILE).expect("设置表里有它");
        let written = engines.normalize("wanxiang + sensevoice").unwrap();
        assert_eq!(parse_engines(&written), vec!["wanxiang", "sensevoice"]);
    }

    #[test]
    fn parses_engines() {
        assert_eq!(
            parse_engines("wanxiang, sensevoice+funasr wanxiang"),
            vec!["wanxiang", "sensevoice", "funasr"]
        );
        // 不合法的写法(含标点的)跳过,不会被拆开后留下一半。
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
        // 同一分钟里的后续检查不再触发。
        assert!(!trigger.due(&schedule, at(1, 240)));
        assert!(trigger.due(&schedule, at(1, 600)));
        // 第二天同一时刻再触发;跨午夜按日子区分。
        assert!(trigger.due(&schedule, at(2, 240)));
        assert!(!trigger.due(&schedule, at(2, 241)));
        assert!(!trigger.due(&Schedule::default(), at(3, 240)));
    }

    #[test]
    fn local_now_is_sane() {
        let now = local_now();
        assert!(now.minute < 1440);
    }

    /// 假监督程序:收到 restart 回 ok,把 id 记进 log;`status` 之外的指令回 err。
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
        // 空列表:全部有控制 socket 的引擎,按 id 升序。
        restart_round(dir.path(), &[], &healthy, Duration::from_millis(50)).await;
        assert_eq!(*log.lock().unwrap(), vec!["a", "b"]);
        log.lock().unwrap().clear();
        // 指定列表:只重启列出的;没接入的(ghost)跳过,不影响后面的。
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
        // a 一直不健康:等满恢复时间后才轮到 b。
        let unhealthy = |id: &str| id != "a";
        let started = tokio::time::Instant::now();
        restart_round(dir.path(), &[], &unhealthy, Duration::from_secs(2)).await;
        assert!(started.elapsed() >= Duration::from_secs(2));
        assert_eq!(*log.lock().unwrap(), vec!["a", "b"]);
    }
}
