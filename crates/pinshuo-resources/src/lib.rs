//! The backend reads its own resource usage for the health check's `resources` (decision 0026, feature `resource-usage`).
//!
//! It reads the process's own cgroup (v2), found from the `0::<path>` line of `/proc/self/cgroup` under `/sys/fs/cgroup`: inside a container
//! with its own cgroup namespace the path is `/`, so this is `/sys/fs/cgroup` itself; under a systemd unit on the host (decision 0076) it is the
//! unit's own directory, not the root of the whole machine. No podman socket and no privileges are needed. When the path cannot be found or does not exist
//! under `/sys/fs/cgroup` (for example a container that sees the host's cgroup paths), `/sys/fs/cgroup` is used as before.
//! For cgroup v1, or when a file cannot be read, the corresponding fields are filled with 0, meaning "unknown".
//!
//! The size of the data directory is measured by a background thread every [`DISK_REFRESH`]; the health check only reads the cache. Walking a large directory takes hundreds of milliseconds,
//! so it must not run in the health check that runs once a second, let alone block the async runtime.
//!
//! Environment variable `PINSHUO_RESOURCE_DISK_DIRS`: directories whose size to measure, separated by colons. If unset, nothing is measured and `disk_bytes` is 0.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use pinshuo_proto::engine::ResourceUsage;

/// Refresh interval for the data directory size.
pub const DISK_REFRESH: Duration = Duration::from_secs(60);

/// Maximum number of entries one walk looks at, to stop a walk over a huge directory tree from keeping the thread busy for long. Beyond that it stops and reports the part measured so far.
const MAX_ENTRIES: u64 = 500_000;

const ENV_DISK_DIRS: &str = "PINSHUO_RESOURCE_DISK_DIRS";
const CGROUP_ROOT: &str = "/sys/fs/cgroup";
const PROC_SELF_CGROUP: &str = "/proc/self/cgroup";

/// Handle for reading resource usage. Cloning is cheap; the background thread is started by the first instance created and ends when the process exits.
#[derive(Clone)]
pub struct ResourceReader {
    cgroup: PathBuf,
    disk: Arc<AtomicU64>,
}

impl ResourceReader {
    /// Reads this process's own cgroup (see the module notes); data directories come from the environment variable `PINSHUO_RESOURCE_DISK_DIRS`.
    pub fn from_env() -> Self {
        let dirs = std::env::var(ENV_DISK_DIRS)
            .map(|value| parse_dirs(&value))
            .unwrap_or_default();
        let membership = fs::read_to_string(PROC_SELF_CGROUP).unwrap_or_default();
        Self::new(own_cgroup(Path::new(CGROUP_ROOT), &membership), dirs)
    }

    /// Specifies the cgroup directory and the data directories to measure. A background thread starts if the directories are non-empty.
    pub fn new(cgroup: impl Into<PathBuf>, disk_dirs: Vec<PathBuf>) -> Self {
        let disk = Arc::new(AtomicU64::new(0));
        if !disk_dirs.is_empty() {
            let cell = disk.clone();
            // If the thread cannot start, nothing is measured; the backend is not affected.
            let _ = thread::Builder::new()
                .name("resource-disk".into())
                .spawn(move || loop {
                    let total: u64 = disk_dirs.iter().map(|dir| dir_size(dir)).sum();
                    cell.store(total, Ordering::Relaxed);
                    thread::sleep(DISK_REFRESH);
                });
        }
        Self {
            cgroup: cgroup.into(),
            disk,
        }
    }

    /// The current reading. Fields that cannot be read are 0. Non-blocking: it only reads a few very small cgroup files and the cached directory size.
    pub fn read(&self) -> ResourceUsage {
        ResourceUsage {
            sampled_at_unix_ms: now_ms(),
            cpu_usage_usec: read_cpu_usec(&self.cgroup),
            memory_bytes: read_u64(&self.cgroup.join("memory.current")),
            // "max" means no limit; if it cannot be parsed as a number it is 0, which is exactly "no limit".
            memory_limit_bytes: read_u64(&self.cgroup.join("memory.max")),
            pids: read_u64(&self.cgroup.join("pids.current")).min(u32::MAX as u64) as u32,
            disk_bytes: self.disk.load(Ordering::Relaxed),
        }
    }
}

/// The process's own cgroup v2 directory: the path of the `0::<path>` line of `/proc/self/cgroup`, under `root`.
/// `/`, no such line (cgroup v1), a path with `..`, or a directory that does not exist under `root` all give `root`.
fn own_cgroup(root: &Path, membership: &str) -> PathBuf {
    let Some(path) = membership.lines().find_map(|line| line.strip_prefix("0::")) else {
        return root.to_path_buf();
    };
    let relative = path.trim().trim_start_matches('/');
    if relative.is_empty() || relative.split('/').any(|part| part == "..") {
        return root.to_path_buf();
    }
    let dir = root.join(relative);
    if dir.is_dir() {
        dir
    } else {
        root.to_path_buf()
    }
}

fn parse_dirs(value: &str) -> Vec<PathBuf> {
    value
        .split(':')
        .filter(|part| !part.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_u64(path: &Path) -> u64 {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// The `usage_usec <number>` line in `cpu.stat`.
fn read_cpu_usec(cgroup: &Path) -> u64 {
    let Ok(text) = fs::read_to_string(cgroup.join("cpu.stat")) else {
        return 0;
    };
    text.lines()
        .find_map(|line| line.strip_prefix("usage_usec "))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
}

/// Sum of the sizes of all regular files under the directory. Does not follow symbolic links, does not cross out of the directory, and skips entries that cannot be read.
fn dir_size(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut seen = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                return total;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn fake_cgroup(dir: &Path) {
        fs::write(
            dir.join("cpu.stat"),
            "usage_usec 1234567\nuser_usec 1000000\nsystem_usec 234567\nnr_periods 0\n",
        )
        .unwrap();
        fs::write(dir.join("memory.current"), "104857600\n").unwrap();
        fs::write(dir.join("memory.max"), "max\n").unwrap();
        fs::write(dir.join("pids.current"), "17\n").unwrap();
    }

    #[test]
    fn reads_cgroup_v2_files() {
        let dir = tempfile::tempdir().unwrap();
        fake_cgroup(dir.path());
        let usage = ResourceReader::new(dir.path(), vec![]).read();
        assert_eq!(usage.cpu_usage_usec, 1_234_567);
        assert_eq!(usage.memory_bytes, 104_857_600);
        assert_eq!(usage.memory_limit_bytes, 0, "max means no limit");
        assert_eq!(usage.pids, 17);
        assert_eq!(usage.disk_bytes, 0);
        assert!(usage.sampled_at_unix_ms > 0);
    }

    #[test]
    fn numeric_memory_limit_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        fake_cgroup(dir.path());
        fs::write(dir.path().join("memory.max"), "2147483648\n").unwrap();
        assert_eq!(
            ResourceReader::new(dir.path(), vec![])
                .read()
                .memory_limit_bytes,
            2_147_483_648
        );
    }

    #[test]
    fn missing_cgroup_gives_zeros() {
        let dir = tempfile::tempdir().unwrap();
        let usage = ResourceReader::new(dir.path().join("nope"), vec![]).read();
        assert_eq!(
            (
                usage.cpu_usage_usec,
                usage.memory_bytes,
                usage.memory_limit_bytes,
                usage.pids
            ),
            (0, 0, 0, 0)
        );
    }

    #[test]
    fn data_dir_size_is_counted_in_background() {
        let cgroup = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        fs::create_dir(data.path().join("sub")).unwrap();
        fs::write(data.path().join("a"), vec![0u8; 1000]).unwrap();
        fs::write(data.path().join("sub/b"), vec![0u8; 2000]).unwrap();
        let reader = ResourceReader::new(cgroup.path(), vec![data.path().to_path_buf()]);
        let started = Instant::now();
        while reader.read().disk_bytes == 0 && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(reader.read().disk_bytes, 3000);
    }

    #[test]
    fn container_namespace_uses_the_root() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(own_cgroup(root.path(), "0::/\n"), root.path());
    }

    #[test]
    fn systemd_unit_uses_its_own_directory() {
        let root = tempfile::tempdir().unwrap();
        let unit =
            "user.slice/user-1000.slice/user@1000.service/app.slice/pinshuo-wanxiang.service";
        fs::create_dir_all(root.path().join(unit)).unwrap();
        fake_cgroup(&root.path().join(unit));
        let membership = format!("0::/{unit}\n");
        let dir = own_cgroup(root.path(), &membership);
        assert_eq!(dir, root.path().join(unit));
        assert_eq!(ResourceReader::new(dir, vec![]).read().pids, 17);
    }

    #[test]
    fn unknown_or_odd_paths_fall_back_to_the_root() {
        let root = tempfile::tempdir().unwrap();
        // A container without its own cgroup namespace sees the host's path, which is not under its /sys/fs/cgroup.
        assert_eq!(
            own_cgroup(root.path(), "0::/machine.slice/libpod-abc.scope\n"),
            root.path()
        );
        // cgroup v1 only: no `0::` line.
        assert_eq!(
            own_cgroup(
                root.path(),
                "12:pids:/user.slice\n1:name=systemd:/user.slice\n"
            ),
            root.path()
        );
        assert_eq!(own_cgroup(root.path(), ""), root.path());
        fs::create_dir(root.path().join("a")).unwrap();
        assert_eq!(
            own_cgroup(&root.path().join("a"), "0::/../a\n"),
            root.path().join("a")
        );
    }

    #[test]
    fn parses_dir_list() {
        assert_eq!(
            parse_dirs("/a::/b/c:"),
            vec![PathBuf::from("/a"), PathBuf::from("/b/c")]
        );
        assert!(parse_dirs("").is_empty());
    }
}
