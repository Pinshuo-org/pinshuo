//! 后端资源占用的折算(决策 0026)。
//!
//! 后端在 `GetHealthResponse.resources` 里报告原始读数(CPU 累计时间、内存、进程数、数据目录大小)。
//! 这里把它折算成展示用的 [`Resources`],并控制发布频率:
//!
//! - CPU 占用用两次读数的差折算,窗口至少 [`WINDOW_MS`],比逐秒的值平稳。
//! - 读数每个窗口只发布一次。健康检查是一秒一次,但状态每次变化都会推给前端,
//!   不限频的话托盘每秒都会收到一条状态。
//! - 数值按展示粒度取整(内存和磁盘 1 MiB),不在窗口内抖动。
//!
//! 每条连接一个 [`ResourceSampler`]。连接重建就重新开始,旧读数不带到新连接上。

use pinshuo_proto::engine::ResourceUsage;

use crate::status::Resources;

/// 两次发布之间的最短间隔,也是折算 CPU 速率的最短窗口(毫秒,按后端报告的读数时刻算)。
pub(crate) const WINDOW_MS: u64 = 5_000;

const MIB: u64 = 1024 * 1024;

#[derive(Debug)]
pub(crate) struct ResourceSampler {
    /// 后端是否声明了特性 `resource-usage`。没声明就忽略 `resources`。
    enabled: bool,
    /// 上一次发布时的读数时刻和 CPU 累计时间。
    base: Option<(u64, u64)>,
    published: Option<Resources>,
}

impl ResourceSampler {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            base: None,
            published: None,
        }
    }

    /// 喂入一次健康检查带回的读数,返回此刻应该展示的资源占用。
    /// 没声明特性或这次没有读数时是 `None`;窗口没到时沿用上一次发布的值。
    pub(crate) fn observe(&mut self, usage: Option<&ResourceUsage>) -> Option<Resources> {
        let usage = match (self.enabled, usage) {
            (true, Some(usage)) => usage,
            _ => {
                self.base = None;
                self.published = None;
                return None;
            }
        };
        let now = usage.sampled_at_unix_ms;
        let due = match self.base {
            None => true,
            Some((at, _)) => now >= at.saturating_add(WINDOW_MS),
        };
        if !due {
            return self.published.clone();
        }
        let cpu_percent = match self.base {
            Some((at, cpu)) if usage.cpu_usage_usec >= cpu && usage.cpu_usage_usec > 0 => {
                let wall_usec = (now - at).saturating_mul(1000);
                let used = usage.cpu_usage_usec - cpu;
                // 四舍五入;以单个核为 100。
                Some(((used.saturating_mul(100) + wall_usec / 2) / wall_usec) as u32)
            }
            _ => None,
        };
        // cpu_usage_usec 为 0 表示后端读不到,不当作基准,免得下一次折算出虚高的速率。
        self.base = (usage.cpu_usage_usec > 0).then_some((now, usage.cpu_usage_usec));
        let resources = Resources {
            cpu_percent,
            memory_bytes: (usage.memory_bytes > 0).then(|| round_mib(usage.memory_bytes)),
            memory_limit_bytes: usage.memory_limit_bytes,
            pids: usage.pids,
            disk_bytes: (usage.disk_bytes > 0).then(|| round_mib(usage.disk_bytes)),
        };
        self.published = Some(resources.clone());
        Some(resources)
    }
}

fn round_mib(bytes: u64) -> u64 {
    (bytes.saturating_add(MIB / 2) / MIB) * MIB
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(at: u64, cpu_usec: u64, memory: u64) -> ResourceUsage {
        ResourceUsage {
            sampled_at_unix_ms: at,
            cpu_usage_usec: cpu_usec,
            memory_bytes: memory,
            memory_limit_bytes: 0,
            pids: 3,
            disk_bytes: 0,
        }
    }

    #[test]
    fn ignored_when_feature_not_declared() {
        let mut sampler = ResourceSampler::new(false);
        assert_eq!(sampler.observe(Some(&usage(1_000, 1, 10 * MIB))), None);
    }

    #[test]
    fn first_reading_has_memory_but_no_cpu() {
        let mut sampler = ResourceSampler::new(true);
        let resources = sampler.observe(Some(&usage(1_000, 500_000, 100 * MIB + 10))).unwrap();
        assert_eq!(resources.cpu_percent, None);
        assert_eq!(resources.memory_bytes, Some(100 * MIB));
        assert_eq!(resources.disk_bytes, None);
        assert_eq!(resources.pids, 3);
    }

    #[test]
    fn cpu_rate_over_the_window_and_one_core_is_one_hundred() {
        let mut sampler = ResourceSampler::new(true);
        sampler.observe(Some(&usage(0, 1_000_000, MIB)));
        // 5 秒墙钟时间里用了 2.5 秒 CPU:50%。
        let resources = sampler.observe(Some(&usage(5_000, 3_500_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, Some(50));
        // 两个核满载:200%。
        let resources = sampler.observe(Some(&usage(10_000, 13_500_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, Some(200));
    }

    #[test]
    fn publishes_once_per_window() {
        let mut sampler = ResourceSampler::new(true);
        let first = sampler.observe(Some(&usage(0, 1_000_000, 10 * MIB)));
        // 窗口内读数变了也不发布新值。
        let within = sampler.observe(Some(&usage(2_000, 9_000_000, 90 * MIB)));
        assert_eq!(first, within);
        let after = sampler.observe(Some(&usage(5_000, 3_000_000, 90 * MIB))).unwrap();
        assert_eq!(after.memory_bytes, Some(90 * MIB));
    }

    #[test]
    fn counter_going_backwards_after_restart_gives_no_cpu() {
        let mut sampler = ResourceSampler::new(true);
        sampler.observe(Some(&usage(0, 9_000_000, MIB)));
        let resources = sampler.observe(Some(&usage(5_000, 100_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, None);
        // 下一个窗口以重启后的读数为基准,恢复折算。
        let resources = sampler.observe(Some(&usage(10_000, 2_600_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, Some(50));
    }

    #[test]
    fn unreadable_cpu_is_not_a_baseline() {
        let mut sampler = ResourceSampler::new(true);
        sampler.observe(Some(&usage(0, 0, MIB)));
        let resources = sampler.observe(Some(&usage(5_000, 4_000_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, None);
    }

    #[test]
    fn missing_reading_clears_the_value() {
        let mut sampler = ResourceSampler::new(true);
        sampler.observe(Some(&usage(0, 1_000_000, MIB)));
        assert_eq!(sampler.observe(None), None);
        // 之后重新开始,不用清掉之前的基准折算出长窗口的速率。
        let resources = sampler.observe(Some(&usage(60_000, 90_000_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, None);
    }
}
