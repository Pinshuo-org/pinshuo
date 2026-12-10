//! 后端读自己的资源占用,供健康检查的 `resources` 使用(决策 0026,特性 `resource-usage`)。
//!
//! 读的是容器自己的 cgroup(v2):容器里 `/sys/fs/cgroup` 就是它自己的那一层,不需要 podman socket,
//! 也不需要任何权限。cgroup v1、读不到文件或不在容器里时,对应的项填 0,表示"未知"。
//!
//! 数据目录的大小由后台线程每 [`DISK_REFRESH`] 量一次,健康检查只读缓存:目录大的时候遍历要几百毫秒,
//! 不能放在每秒一次的健康检查里,更不能卡住异步运行时。
//!
//! 环境变量 `PINSHUO_RESOURCE_DISK_DIRS`:要统计大小的目录,冒号分隔;不设就不统计,`disk_bytes` 为 0。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use pinshuo_proto::engine::ResourceUsage;

/// 数据目录大小的刷新间隔。
pub const DISK_REFRESH: Duration = Duration::from_secs(60);

/// 一次遍历最多看的条目数,防止指到巨大的目录树时线程长时间忙。超过就停,给出已统计的部分。
const MAX_ENTRIES: u64 = 500_000;

const ENV_DISK_DIRS: &str = "PINSHUO_RESOURCE_DISK_DIRS";
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// 读资源占用的句柄。克隆很便宜,后台线程由第一个创建它的实例启动,进程退出时结束。
#[derive(Clone)]
pub struct ResourceReader {
    cgroup: PathBuf,
    disk: Arc<AtomicU64>,
}

impl ResourceReader {
    /// 读本容器的 cgroup,数据目录取自环境变量 `PINSHUO_RESOURCE_DISK_DIRS`。
    pub fn from_env() -> Self {
        let dirs = std::env::var(ENV_DISK_DIRS)
            .map(|value| parse_dirs(&value))
            .unwrap_or_default();
        Self::new(CGROUP_ROOT, dirs)
    }

    /// 指定 cgroup 目录和要统计的数据目录。目录非空时启动后台线程。
    pub fn new(cgroup: impl Into<PathBuf>, disk_dirs: Vec<PathBuf>) -> Self {
        let disk = Arc::new(AtomicU64::new(0));
        if !disk_dirs.is_empty() {
            let cell = disk.clone();
            // 线程起不来就不统计,不影响后端。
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

    /// 此刻的读数。读不到的项是 0。不阻塞:只读几个很小的 cgroup 文件和缓存的目录大小。
    pub fn read(&self) -> ResourceUsage {
        ResourceUsage {
            sampled_at_unix_ms: now_ms(),
            cpu_usage_usec: read_cpu_usec(&self.cgroup),
            memory_bytes: read_u64(&self.cgroup.join("memory.current")),
            // "max" 表示没有上限,读不成数就是 0,正好是"没有上限"。
            memory_limit_bytes: read_u64(&self.cgroup.join("memory.max")),
            pids: read_u64(&self.cgroup.join("pids.current")).min(u32::MAX as u64) as u32,
            disk_bytes: self.disk.load(Ordering::Relaxed),
        }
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

/// `cpu.stat` 里的 `usage_usec <数>` 行。
fn read_cpu_usec(cgroup: &Path) -> u64 {
    let Ok(text) = fs::read_to_string(cgroup.join("cpu.stat")) else {
        return 0;
    };
    text.lines()
        .find_map(|line| line.strip_prefix("usage_usec "))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
}

/// 目录下全部普通文件的大小之和。不跟符号链接,不跨出目录,读不了的条目跳过。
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
        assert_eq!(usage.memory_limit_bytes, 0, "max 是没有上限");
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
    fn parses_dir_list() {
        assert_eq!(
            parse_dirs("/a::/b/c:"),
            vec![PathBuf::from("/a"), PathBuf::from("/b/c")]
        );
        assert!(parse_dirs("").is_empty());
    }
}
