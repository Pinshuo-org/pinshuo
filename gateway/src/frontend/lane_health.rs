//! 拼音后端各路的健康记录和淘汰策略(决策 0021 第 10 条)。纯逻辑:没有 I/O、没有时钟(时间由调用方传入)。
//!
//! 为什么需要:0009 的规则只管"这一段组合"——次要路超过 `pinyin_lane_wait_ms` 就退出这一段,下一段又被叫回来、
//! 重置、再超时,没有跨组合的记忆。后端多数是单实例的串行引擎,被放弃的慢请求仍占着它,后面的请求排在它后面,
//! 这一路就会一直慢下去。流式输入(按键不等应答)里这个代价更大:每个字母都多一个注定超时的请求。
//!
//! 做法(三层,由轻到重):
//!
//! 1. **发之前就判断赶不赶得上。** 记每一路"每个字母的耗时"(指数滑动平均)。一个请求要发 `n` 个字母(整段重放)、
//!    期限是 `deadline` 时,预计耗时 `n × 每字母耗时` 超过期限就不发(`SkipTooSlow`),不占后端、不算失败。
//!    所以慢路不会被整个踢掉,只是不参与它赶不上的长段:搜狗(约 137 毫秒每字母)在 600 毫秒期限下仍参与 4 个字母以内的段。
//! 2. **连续没赶上就淘汰出队。** 连续 `evict_after_misses` 次超时或出错,这一路进入"淘汰"(`Benched`):
//!    冷却期内不发任何请求。
//! 3. **冷却后试探,不成功就加长冷却。** 冷却到期,只放一个试探请求(`Probe`)。赶上了,恢复参与;没赶上,
//!    冷却翻倍(有上限)。试探请求一直没有回音(调用方漏记),超过两倍期限就当作没赶上。
//!
//! 受保护的路(锚定后端,以及组合里仅剩的一路)永远发、永远不被淘汰:没有它们组合就没有结果。它们的耗时照样记。
//!
//! 日志和状态只含后端 id、次数和时长,不含拼音和候选文字。
//!
//! 状态:原型,还没有接进 `pinyin_multi.rs`(没有按段解析的路径可接)。见决策 0021 的"实现情况"。
#![allow(dead_code)] // 按段解析接入前,`max_letters`、`evictions` 还没有调用方

use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct HealthConfig {
    /// 连续这么多次没赶上就淘汰。
    pub evict_after_misses: u32,
    /// 第一次淘汰的冷却时间;每次试探失败翻倍。
    pub base_cooldown: Duration,
    pub max_cooldown: Duration,
    /// 每字母耗时的滑动平均系数(新样本的权重),0 到 1。
    pub ewma_alpha: f64,
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self {
            evict_after_misses: 3,
            base_cooldown: Duration::from_secs(5),
            max_cooldown: Duration::from_secs(60),
            ewma_alpha: 0.3,
        }
    }
}

/// 发请求之前的决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    /// 发。
    Send,
    /// 这是淘汰之后的试探请求:发,并且调用方必须记结果(`record_ok` 或 `record_miss`)。
    Probe,
    /// 预计赶不上这个期限:不发,不算失败。
    SkipTooSlow,
    /// 在淘汰的冷却期内,或试探请求还没有结果:不发。
    SkipBenched,
}

impl Admission {
    pub(crate) fn sends(self) -> bool {
        matches!(self, Self::Send | Self::Probe)
    }
}

/// 一路没赶上的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Miss {
    /// 等了 `waited` 还没回来:至少说明这么多时间不够,据此抬高耗时估计。
    Timeout { waited: Duration },
    /// 出错(断开、拒绝、不一致):算一次失败,但说明不了快慢,不动耗时估计。
    Error,
}

/// 给状态显示用的状态(托盘、候选卡片上的"谁在参与")。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaneStatus {
    Active,
    /// 被淘汰,冷却到 `until`。
    Benched {
        until: Instant,
    },
    /// 冷却到期,正在等一个试探请求的结果。
    Probing,
}

#[derive(Debug, Clone)]
enum State {
    Active,
    Benched {
        until: Instant,
    },
    /// `sent_at` 为空:还没发出试探请求。
    Probing {
        sent_at: Option<Instant>,
    },
}

#[derive(Debug, Clone)]
struct Lane {
    /// 每字母耗时(秒)的滑动平均。没有样本时为空。
    per_letter: Option<f64>,
    misses: u32,
    state: State,
    cooldown: Duration,
    evictions: u32,
    /// 最近一次有结果(赶上或没赶上)的时间。"预计赶不上"的路不会被发请求,没有新样本,估计就永远不更新;
    /// 所以隔一个基础冷却时间放一个请求出去重新取样。
    last_sample: Option<Instant>,
}

impl Lane {
    fn new(config: &HealthConfig) -> Self {
        Self {
            per_letter: None,
            misses: 0,
            state: State::Active,
            cooldown: config.base_cooldown,
            evictions: 0,
            last_sample: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LaneTracker {
    config: HealthConfig,
    lanes: HashMap<String, Lane>,
}

impl LaneTracker {
    pub(crate) fn new(config: HealthConfig) -> Self {
        Self {
            config,
            lanes: HashMap::new(),
        }
    }

    fn lane(&mut self, id: &str) -> &mut Lane {
        let config = self.config;
        self.lanes
            .entry(id.to_owned())
            .or_insert_with(|| Lane::new(&config))
    }

    /// 要不要向这一路发一个 `letters` 个字母的请求(单键是 1,整段重放是段长),期限 `deadline`。
    /// `protected`:锚定后端或组合里仅剩的一路,永远发。
    pub(crate) fn admit(
        &mut self,
        id: &str,
        now: Instant,
        letters: usize,
        deadline: Duration,
        protected: bool,
    ) -> Admission {
        let lane = self.lane(id);
        if protected {
            return Admission::Send;
        }
        // 试探请求发出后一直没有结果:当作没赶上。
        if let State::Probing { sent_at: Some(at) } = lane.state {
            if now.saturating_duration_since(at) > deadline * 2 {
                self.miss(id, now, false);
            }
        }
        let base_cooldown = self.config.base_cooldown;
        let lane = self.lane(id);
        match lane.state {
            State::Benched { until } if now < until => return Admission::SkipBenched,
            State::Benched { .. } => lane.state = State::Probing { sent_at: None },
            _ => {}
        }
        match lane.state {
            State::Probing { sent_at: Some(_) } => Admission::SkipBenched,
            State::Probing { sent_at: None } => {
                lane.state = State::Probing { sent_at: Some(now) };
                Admission::Probe
            }
            State::Active => match lane.per_letter {
                Some(per_letter) if per_letter * letters.max(1) as f64 > deadline.as_secs_f64() => {
                    // 预计赶不上。但太久没有新样本时放一个请求出去重新取样,否则估计永远不更新,这一路永远出不来。
                    let stale = lane
                        .last_sample
                        .is_none_or(|at| now.saturating_duration_since(at) >= base_cooldown);
                    if stale {
                        lane.last_sample = Some(now);
                        Admission::Send
                    } else {
                        Admission::SkipTooSlow
                    }
                }
                _ => Admission::Send,
            },
            State::Benched { .. } => Admission::SkipBenched,
        }
    }

    /// 这一路赶上了:`elapsed` 是 `letters` 个字母的请求从发出到回来的耗时。
    pub(crate) fn record_ok(&mut self, id: &str, now: Instant, letters: usize, elapsed: Duration) {
        let alpha = self.config.ewma_alpha;
        let base = self.config.base_cooldown;
        let lane = self.lane(id);
        let sample = elapsed.as_secs_f64() / letters.max(1) as f64;
        lane.per_letter = Some(match lane.per_letter {
            Some(old) => old + alpha * (sample - old),
            None => sample,
        });
        lane.misses = 0;
        lane.last_sample = Some(now);
        if matches!(lane.state, State::Probing { .. }) {
            lane.state = State::Active;
            lane.cooldown = base;
        }
    }

    /// 这一路没赶上。`protected` 的路只记数,不淘汰。
    pub(crate) fn record_miss(
        &mut self,
        id: &str,
        now: Instant,
        letters: usize,
        miss: Miss,
        protected: bool,
    ) {
        if let Miss::Timeout { waited } = miss {
            // 等了 waited 还没回来:每字母至少 waited / letters。只抬高,不降低。
            let lower = waited.as_secs_f64() / letters.max(1) as f64;
            let lane = self.lane(id);
            lane.per_letter = Some(lane.per_letter.map_or(lower, |old| old.max(lower)));
        }
        self.miss(id, now, protected);
    }

    fn miss(&mut self, id: &str, now: Instant, protected: bool) {
        let evict_after = self.config.evict_after_misses;
        let max_cooldown = self.config.max_cooldown;
        let lane = self.lane(id);
        lane.misses += 1;
        lane.last_sample = Some(now);
        if protected {
            return;
        }
        match lane.state {
            State::Probing { .. } => {
                // 试探没成功:冷却翻倍。
                lane.cooldown = (lane.cooldown * 2).min(max_cooldown);
                lane.state = State::Benched {
                    until: now + lane.cooldown,
                };
                lane.evictions += 1;
            }
            State::Active if lane.misses >= evict_after => {
                lane.state = State::Benched {
                    until: now + lane.cooldown,
                };
                lane.evictions += 1;
            }
            _ => {}
        }
    }

    pub(crate) fn status(&self, id: &str) -> LaneStatus {
        match self.lanes.get(id).map(|l| &l.state) {
            None | Some(State::Active) => LaneStatus::Active,
            Some(State::Benched { until }) => LaneStatus::Benched { until: *until },
            Some(State::Probing { .. }) => LaneStatus::Probing,
        }
    }

    /// 在 `deadline` 内预计最多能处理几个字母;还没有样本时为空(不限制)。
    pub(crate) fn max_letters(&self, id: &str, deadline: Duration) -> Option<usize> {
        let per_letter = self.lanes.get(id)?.per_letter?;
        if per_letter <= 0.0 {
            return None;
        }
        Some((deadline.as_secs_f64() / per_letter).floor() as usize)
    }

    /// 这一路每个字母的耗时估计(毫秒),日志用;还没有样本时为空。
    pub(crate) fn per_letter_ms(&self, id: &str) -> Option<u64> {
        let per_letter = self.lanes.get(id)?.per_letter?;
        Some((per_letter * 1000.0).round() as u64)
    }

    /// 被淘汰过的总次数(状态显示用)。
    pub(crate) fn evictions(&self, id: &str) -> u32 {
        self.lanes.get(id).map_or(0, |l| l.evictions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEG_DEADLINE: Duration = Duration::from_millis(600);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn tracker() -> LaneTracker {
        LaneTracker::new(HealthConfig::default())
    }

    #[test]
    fn a_lane_with_no_history_is_always_sent() {
        let mut t = tracker();
        let now = Instant::now();
        assert_eq!(
            t.admit("sogou", now, 20, SEG_DEADLINE, false),
            Admission::Send
        );
        assert_eq!(t.status("sogou"), LaneStatus::Active);
        assert_eq!(t.max_letters("sogou", SEG_DEADLINE), None);
    }

    #[test]
    fn a_slow_lane_skips_segments_it_cannot_finish_but_still_joins_short_ones() {
        let mut t = tracker();
        let now = Instant::now();
        // 搜狗:每个字母约 137 毫秒。
        t.record_ok("sogou", now, 5, ms(685));
        assert_eq!(
            t.admit("sogou", now, 4, SEG_DEADLINE, false),
            Admission::Send,
            "4 × 137 = 548 毫秒,赶得上"
        );
        assert_eq!(
            t.admit("sogou", now, 5, SEG_DEADLINE, false),
            Admission::SkipTooSlow,
            "685 毫秒,赶不上"
        );
        assert_eq!(t.max_letters("sogou", SEG_DEADLINE), Some(4));
        assert_eq!(
            t.status("sogou"),
            LaneStatus::Active,
            "跳过不算失败,更不是淘汰"
        );
        assert_eq!(t.evictions("sogou"), 0);
    }

    #[test]
    fn fast_lanes_are_never_skipped() {
        let mut t = tracker();
        let now = Instant::now();
        t.record_ok("wanxiang", now, 25, Duration::from_micros(850));
        assert_eq!(
            t.admit("wanxiang", now, 200, SEG_DEADLINE, false),
            Admission::Send
        );
    }

    #[test]
    fn estimates_follow_the_lane_when_it_gets_faster() {
        let mut t = tracker();
        let now = Instant::now();
        t.record_ok("sogou", now, 5, ms(685));
        assert_eq!(
            t.admit("sogou", now, 6, SEG_DEADLINE, false),
            Admission::SkipTooSlow
        );
        // 它变快了(例如后端空闲下来):几次短段的样本把估计拉下去。
        for _ in 0..8 {
            t.record_ok("sogou", now, 3, ms(75));
        }
        assert_eq!(
            t.admit("sogou", now, 6, SEG_DEADLINE, false),
            Admission::Send
        );
    }

    #[test]
    fn consecutive_misses_bench_the_lane_and_it_stops_receiving_requests() {
        let mut t = tracker();
        let now = Instant::now();
        t.record_miss("sogou", now, 1, Miss::Error, false);
        t.record_miss("sogou", now, 1, Miss::Error, false);
        assert_eq!(t.status("sogou"), LaneStatus::Active, "两次还不淘汰");
        t.record_miss("sogou", now, 1, Miss::Error, false);
        assert!(matches!(t.status("sogou"), LaneStatus::Benched { .. }));
        assert_eq!(t.evictions("sogou"), 1);
        assert_eq!(
            t.admit("sogou", now + ms(10), 1, SEG_DEADLINE, false),
            Admission::SkipBenched
        );
        assert_eq!(
            t.admit(
                "sogou",
                now + Duration::from_secs(4),
                1,
                SEG_DEADLINE,
                false
            ),
            Admission::SkipBenched
        );
    }

    #[test]
    fn a_success_resets_the_miss_count() {
        let mut t = tracker();
        let now = Instant::now();
        t.record_miss("sogou", now, 1, Miss::Error, false);
        t.record_miss("sogou", now, 1, Miss::Error, false);
        t.record_ok("sogou", now, 1, ms(50));
        t.record_miss("sogou", now, 1, Miss::Error, false);
        t.record_miss("sogou", now, 1, Miss::Error, false);
        assert_eq!(t.status("sogou"), LaneStatus::Active, "成功之后重新数");
    }

    #[test]
    fn after_the_cooldown_exactly_one_probe_goes_out_and_success_restores_the_lane() {
        let mut t = tracker();
        let start = Instant::now();
        for _ in 0..3 {
            t.record_miss("sogou", start, 1, Miss::Error, false);
        }
        let later = start + Duration::from_secs(6);
        assert_eq!(
            t.admit("sogou", later, 1, SEG_DEADLINE, false),
            Admission::Probe
        );
        assert_eq!(t.status("sogou"), LaneStatus::Probing);
        // 试探请求还没有结果:别的请求不放行,免得堆在慢路后面。
        assert_eq!(
            t.admit("sogou", later, 1, SEG_DEADLINE, false),
            Admission::SkipBenched
        );
        t.record_ok("sogou", later, 1, ms(60));
        assert_eq!(t.status("sogou"), LaneStatus::Active);
        assert_eq!(
            t.admit("sogou", later, 3, SEG_DEADLINE, false),
            Admission::Send
        );
    }

    #[test]
    fn a_failed_probe_doubles_the_cooldown_up_to_the_limit() {
        let mut t = tracker();
        let mut now = Instant::now();
        for _ in 0..3 {
            t.record_miss("sogou", now, 1, Miss::Error, false);
        }
        let mut cooldowns = Vec::new();
        for _ in 0..6 {
            let until = match t.status("sogou") {
                LaneStatus::Benched { until } => until,
                other => panic!("应在淘汰中:{other:?}"),
            };
            cooldowns.push(until.saturating_duration_since(now));
            now = until;
            assert_eq!(
                t.admit("sogou", now, 1, SEG_DEADLINE, false),
                Admission::Probe
            );
            t.record_miss(
                "sogou",
                now,
                1,
                Miss::Timeout {
                    waited: SEG_DEADLINE,
                },
                false,
            );
        }
        let secs: Vec<u64> = cooldowns.iter().map(|d| d.as_secs()).collect();
        assert_eq!(secs, vec![5, 10, 20, 40, 60, 60], "冷却翻倍,最多 60 秒");
    }

    #[test]
    fn a_probe_that_never_reports_is_treated_as_a_miss() {
        let mut t = tracker();
        let start = Instant::now();
        for _ in 0..3 {
            t.record_miss("sogou", start, 1, Miss::Error, false);
        }
        let probe_at = start + Duration::from_secs(6);
        assert_eq!(
            t.admit("sogou", probe_at, 1, SEG_DEADLINE, false),
            Admission::Probe
        );
        // 调用方漏记了结果。超过两倍期限之后再问,重新进入淘汰,而不是永远卡在"试探中"。
        let much_later = probe_at + SEG_DEADLINE * 3;
        assert_eq!(
            t.admit("sogou", much_later, 1, SEG_DEADLINE, false),
            Admission::SkipBenched
        );
        assert!(matches!(t.status("sogou"), LaneStatus::Benched { .. }));
    }

    #[test]
    fn a_timeout_raises_the_cost_estimate_so_long_segments_are_skipped_without_more_failures() {
        let mut t = tracker();
        let now = Instant::now();
        // 一个 8 个字母的段,等了 600 毫秒还没回来:每字母至少 75 毫秒。
        t.record_miss(
            "xunfei",
            now,
            8,
            Miss::Timeout {
                waited: SEG_DEADLINE,
            },
            false,
        );
        assert_eq!(t.max_letters("xunfei", SEG_DEADLINE), Some(8));
        assert_eq!(
            t.admit("xunfei", now, 12, SEG_DEADLINE, false),
            Admission::SkipTooSlow
        );
        assert_eq!(
            t.admit("xunfei", now, 6, SEG_DEADLINE, false),
            Admission::Send
        );
        assert_eq!(t.status("xunfei"), LaneStatus::Active);
    }

    #[test]
    fn errors_count_towards_eviction_but_do_not_change_the_cost_estimate() {
        let mut t = tracker();
        let now = Instant::now();
        t.record_ok("sogou", now, 4, ms(100));
        let before = t.max_letters("sogou", SEG_DEADLINE);
        t.record_miss("sogou", now, 4, Miss::Error, false);
        assert_eq!(t.max_letters("sogou", SEG_DEADLINE), before);
    }

    #[test]
    fn protected_lanes_are_always_sent_and_never_benched() {
        let mut t = tracker();
        let now = Instant::now();
        t.record_ok("doubao", now, 5, ms(5000));
        for _ in 0..10 {
            t.record_miss("doubao", now, 5, Miss::Timeout { waited: ms(5000) }, true);
        }
        assert_eq!(t.status("doubao"), LaneStatus::Active);
        assert_eq!(
            t.admit("doubao", now, 50, SEG_DEADLINE, true),
            Admission::Send,
            "锚定后端不因慢而被跳过"
        );
        assert_eq!(t.evictions("doubao"), 0);
        // 同一个后端不再受保护时(锚定换人了),按它自己的记录判断。
        assert_eq!(
            t.admit("doubao", now, 5, SEG_DEADLINE, false),
            Admission::SkipTooSlow
        );
    }

    #[test]
    fn a_lane_predicted_too_slow_is_resampled_after_the_base_cooldown() {
        let mut t = tracker();
        let start = Instant::now();
        t.record_ok("sogou", start, 5, ms(685));
        assert_eq!(
            t.admit("sogou", start + ms(100), 6, SEG_DEADLINE, false),
            Admission::SkipTooSlow
        );
        // 隔了基础冷却时间还没有新样本:放一个请求出去,估计才有机会更新。
        let later = start + Duration::from_secs(6);
        assert_eq!(
            t.admit("sogou", later, 6, SEG_DEADLINE, false),
            Admission::Send
        );
        assert_eq!(
            t.admit("sogou", later + ms(10), 6, SEG_DEADLINE, false),
            Admission::SkipTooSlow,
            "取样之后重新计时"
        );
        // 这次它快了:估计下来,恢复参与长段。
        for _ in 0..8 {
            t.record_ok("sogou", later, 6, ms(60));
        }
        assert_eq!(
            t.admit("sogou", later, 6, SEG_DEADLINE, false),
            Admission::Send
        );
    }

    #[test]
    fn lanes_are_tracked_independently() {
        let mut t = tracker();
        let now = Instant::now();
        for _ in 0..3 {
            t.record_miss("sogou", now, 1, Miss::Error, false);
        }
        assert!(matches!(t.status("sogou"), LaneStatus::Benched { .. }));
        assert_eq!(t.status("xunfei"), LaneStatus::Active);
        assert_eq!(
            t.admit("xunfei", now, 1, SEG_DEADLINE, false),
            Admission::Send
        );
    }

    #[test]
    fn sends_is_true_for_send_and_probe_only() {
        assert!(Admission::Send.sends() && Admission::Probe.sends());
        assert!(!Admission::SkipTooSlow.sends() && !Admission::SkipBenched.sends());
    }
}
