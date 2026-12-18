//! Conversion of backend resource usage (decision 0026).
//!
//! The backend reports raw readings in `GetHealthResponse.resources` (cumulative CPU time, memory, process count, data directory size).
//! Here they are converted into the display-ready [`Resources`], and publishing frequency is controlled:
//!
//! - CPU usage is computed from the difference of two readings, over a window of at least [`WINDOW_MS`], which is steadier than per-second values.
//! - Readings are published only once per window. The health check runs once a second, but the status is pushed to the frontend on every change,
//!   so without rate-limiting the tray would receive a status every second.
//! - Values are rounded to the display granularity (memory and disk 1 MiB), so they do not jitter within a window.
//!
//! One [`ResourceSampler`] per connection. A reconnection starts over, and old readings are not carried onto the new connection.

use pinshuo_proto::engine::ResourceUsage;

use crate::status::Resources;

/// Minimum interval between two publishes, and also the minimum window for computing the CPU rate (milliseconds, measured by the backend's reported reading times).
pub(crate) const WINDOW_MS: u64 = 5_000;

const MIB: u64 = 1024 * 1024;

#[derive(Debug)]
pub(crate) struct ResourceSampler {
    /// Whether the backend declared the feature `resource-usage`. If not declared, `resources` is ignored.
    enabled: bool,
    /// The reading time and CPU cumulative time at the last publish.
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

    /// Feeds in one reading returned by a health check, and returns the resource usage that should be shown now.
    /// None when the feature is not declared or there is no reading this time; while the window has not elapsed, the value published last time is kept.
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
                // Round half up; one core counts as 100.
                Some(((used.saturating_mul(100) + wall_usec / 2) / wall_usec) as u32)
            }
            _ => None,
        };
        // cpu_usage_usec of 0 means the backend could not read it: do not use it as a baseline, to avoid computing an inflated rate next time.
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
        // 2.5 seconds of CPU in 5 seconds of wall-clock time: 50%.
        let resources = sampler.observe(Some(&usage(5_000, 3_500_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, Some(50));
        // Two cores fully loaded: 200%.
        let resources = sampler.observe(Some(&usage(10_000, 13_500_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, Some(200));
    }

    #[test]
    fn publishes_once_per_window() {
        let mut sampler = ResourceSampler::new(true);
        let first = sampler.observe(Some(&usage(0, 1_000_000, 10 * MIB)));
        // A reading that changes within the window does not publish a new value.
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
        // The next window uses the post-restart reading as its baseline, and conversion resumes.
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
        // Afterwards it starts over, rather than using the earlier baseline to compute a long-window rate.
        let resources = sampler.observe(Some(&usage(60_000, 90_000_000, MIB))).unwrap();
        assert_eq!(resources.cpu_percent, None);
    }
}
