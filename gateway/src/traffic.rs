//! Gateway 对每个后端的调用统计(决策 0034):吞吐、延迟、出错、超时、放弃和在途数。
//!
//! 为什么在 Gateway 量,不让后端自报:吞吐和延迟是请求层面的量。后端看不到排队时间,也看不到 Gateway 放弃的
//! 请求;Gateway 在 [`crate::gateway::BackendHandle::call`] 这一个出口就能量到每次调用,商业后端不用改。
//!
//! - 每个后端一个 [`TrafficMeter`],连接重建不清零(统计的是 Gateway 与这个后端之间的往来,不是某条连接)。
//! - 只保留最近 [`WINDOW`] 内结束的调用(最多 [`MAX_EVENTS`] 条),窗口外的丢掉;累计数另记。
//! - [`TrafficSampler`] 控制发布频率:每 [`PUBLISH_EVERY`] 才算一次,免得状态每秒变化一次。
//! - 每键耗时:拼音按键(一次调用一个键)单独算 [`Call`] 的单位数,耗时总和 ÷ 单位数,不被选词、重置、读候选这些调用的耗时混在一起。
//! - 语音实时率:每一段语音记"按下到松开"(近似音频时长,音频不经过 Gateway)和"松开到拿到最终文字"(用户感到的等待),
//!   实时率 = 等待总和 ÷ 音频总和。语音段稀疏,用比调用窗口长得多的 [`SEGMENT_WINDOW`]。
//! - 只记次数和时长,不记拼音、识别文字和音频。健康检查和词表下发不算调用。
//!
//! 时间由调用方传入,统计是纯逻辑,可以不等时钟直接测。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::status::Traffic;

/// 统计窗口:只看最近这么久结束的调用。
pub(crate) const WINDOW: Duration = Duration::from_secs(30);
/// 两次发布之间的最短间隔。
pub(crate) const PUBLISH_EVERY: Duration = Duration::from_secs(5);
/// 窗口内最多保留的调用条数。超过时丢最老的:极端高频下窗口会比 [`WINDOW`] 短,速率按实际跨度折算。
const MAX_EVENTS: usize = 4096;
/// 语音段的统计窗口:一分钟说不了几段,窗口比调用窗口长得多。
pub(crate) const SEGMENT_WINDOW: Duration = Duration::from_secs(600);
const MAX_SEGMENTS: usize = 256;

/// 一次调用的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ok,
    /// gRPC 状态错误(含传输层失败),不含超时。
    Error,
    Timeout,
    /// 调用方没等到结果就丢掉了这次调用(例如多路里超过等待时间的那一路)。
    Abandoned,
}

#[derive(Debug, Clone, Copy)]
struct Event {
    at: Instant,
    outcome: Outcome,
    elapsed: Duration,
    /// 这次调用承载的单位数(拼音按键是 1);0 表示不按单位算。
    units: u32,
}

/// 一段语音:近似的音频时长(按下到松开)和松开之后等到最终文字的时间。
#[derive(Debug, Clone, Copy)]
struct Segment {
    at: Instant,
    audio: Duration,
    wait: Duration,
}

#[derive(Debug, Default)]
struct State {
    events: VecDeque<Event>,
    segments: VecDeque<Segment>,
    /// 自启动累计,不含放弃的。
    total: u64,
}

/// 一个后端的调用记录。
#[derive(Debug)]
pub(crate) struct TrafficMeter {
    created: Instant,
    state: Mutex<State>,
    in_flight: AtomicU32,
}

impl TrafficMeter {
    pub(crate) fn new(now: Instant) -> Arc<Self> {
        Arc::new(Self {
            created: now,
            state: Mutex::new(State::default()),
            in_flight: AtomicU32::new(0),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // 持锁的代码不会 panic;即使中毒,记录仍然有效。
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 开始一次调用。返回的 [`Call`] 要用 [`Call::finish`] 结束;没结束就被丢掉,记为放弃。
    pub(crate) fn begin(self: &Arc<Self>, units: u32) -> Call {
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        Call {
            units,
            meter: self.clone(),
            started: Instant::now(),
            finished: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn record(&self, at: Instant, outcome: Outcome, elapsed: Duration) {
        self.record_units(at, outcome, elapsed, 0);
    }

    pub(crate) fn record_units(&self, at: Instant, outcome: Outcome, elapsed: Duration, units: u32) {
        let mut state = self.lock();
        if outcome != Outcome::Abandoned {
            state.total += 1;
        }
        state.events.push_back(Event { at, outcome, elapsed, units });
        if state.events.len() > MAX_EVENTS {
            state.events.pop_front();
        }
        prune(&mut state, at);
    }

    /// 记一段语音:`audio` 是按下到松开的时长,`wait` 是松开到拿到最终文字的时长。
    pub(crate) fn record_segment(&self, at: Instant, audio: Duration, wait: Duration) {
        let mut state = self.lock();
        state.segments.push_back(Segment { at, audio, wait });
        if state.segments.len() > MAX_SEGMENTS {
            state.segments.pop_front();
        }
        prune(&mut state, at);
    }

    /// 此刻的统计。从没有过调用(累计为 0,也没有放弃)时是 `None`:没有东西可展示。
    pub(crate) fn summary(&self, now: Instant) -> Option<Traffic> {
        let mut state = self.lock();
        prune(&mut state, now);
        let in_flight = self.in_flight.load(Ordering::Relaxed);
        if state.total == 0 && state.events.is_empty() && state.segments.is_empty() && in_flight == 0 {
            return None;
        }
        let mut requests = 0u32;
        let (mut errors, mut timeouts, mut abandoned) = (0u32, 0u32, 0u32);
        let mut latencies: Vec<u64> = Vec::new();
        let (mut unit_total, mut unit_elapsed) = (0u64, Duration::ZERO);
        for event in &state.events {
            match event.outcome {
                Outcome::Ok => {
                    requests += 1;
                    latencies.push(event.elapsed.as_millis().min(u64::MAX as u128) as u64);
                    if event.units > 0 {
                        unit_total += u64::from(event.units);
                        unit_elapsed += event.elapsed;
                    }
                }
                Outcome::Error => {
                    requests += 1;
                    errors += 1;
                }
                Outcome::Timeout => {
                    requests += 1;
                    timeouts += 1;
                }
                Outcome::Abandoned => abandoned += 1,
            }
        }
        // 速率按实际有数据的跨度折算:刚启动不满一个窗口时不被低估;最短按 1 秒,免得刚有第一次调用就虚高。
        let span = WINDOW.min(now.saturating_duration_since(self.created)).max(Duration::from_secs(1));
        let rate_tenths = ((requests as f64) * 10.0 / span.as_secs_f64()).round() as u32;
        latencies.sort_unstable();
        let latency = (!latencies.is_empty()).then(|| {
            (
                percentile(&latencies, 50).min(u32::MAX as u64) as u32,
                percentile(&latencies, 95).min(u32::MAX as u64) as u32,
            )
        });
        let per_unit_micros = (unit_total > 0)
            .then(|| (unit_elapsed.as_micros() / u128::from(unit_total)).min(u128::from(u32::MAX)) as u32);
        let speech = speech_stats(&state.segments);
        Some(Traffic {
            window_secs: WINDOW.as_secs() as u32,
            requests,
            rate_tenths,
            errors,
            timeouts,
            abandoned,
            latency_ms: latency,
            in_flight,
            total: state.total,
            per_key_micros: per_unit_micros,
            speech_segments: state.segments.len() as u32,
            realtime_factor_milli: speech.0,
            final_wait_p50_ms: speech.1,
        })
    }
}

/// 语音段的实时率(等待总和 ÷ 音频总和,千分数)和等待的中位数(毫秒)。音频总和为 0 时没有实时率。
fn speech_stats(segments: &VecDeque<Segment>) -> (Option<u32>, Option<u32>) {
    if segments.is_empty() {
        return (None, None);
    }
    let audio: Duration = segments.iter().map(|s| s.audio).sum();
    let wait: Duration = segments.iter().map(|s| s.wait).sum();
    let factor = (!audio.is_zero())
        .then(|| (wait.as_micros() * 1000 / audio.as_micros()).min(u128::from(u32::MAX)) as u32);
    let mut waits: Vec<u64> = segments.iter().map(|s| s.wait.as_millis().min(u128::from(u64::MAX)) as u64).collect();
    waits.sort_unstable();
    (factor, Some(percentile(&waits, 50).min(u64::from(u32::MAX)) as u32))
}

fn prune(state: &mut State, now: Instant) {
    while let Some(first) = state.segments.front() {
        if now.saturating_duration_since(first.at) > SEGMENT_WINDOW {
            state.segments.pop_front();
        } else {
            break;
        }
    }
    while let Some(first) = state.events.front() {
        if now.saturating_duration_since(first.at) > WINDOW {
            state.events.pop_front();
        } else {
            break;
        }
    }
}

/// 最近邻法的百分位。`sorted` 不能为空。
fn percentile(sorted: &[u64], pct: usize) -> u64 {
    let rank = (pct * sorted.len()).div_ceil(100).max(1);
    sorted[rank - 1]
}

/// 一次进行中的调用。丢掉而没结束就记为放弃,所以调用方的 Future 被取消时在途数也会减回去。
pub(crate) struct Call {
    units: u32,
    meter: Arc<TrafficMeter>,
    started: Instant,
    finished: bool,
}

impl Call {
    pub(crate) fn finish(mut self, outcome: Outcome) {
        self.finished = true;
        self.meter.in_flight.fetch_sub(1, Ordering::Relaxed);
        let now = Instant::now();
        self.meter.record_units(now, outcome, now.saturating_duration_since(self.started), self.units);
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if !self.finished {
            self.meter.in_flight.fetch_sub(1, Ordering::Relaxed);
            let now = Instant::now();
            self.meter
                .record_units(now, Outcome::Abandoned, now.saturating_duration_since(self.started), self.units);
        }
    }
}

/// 一条连接上的统计发布:每 [`PUBLISH_EVERY`] 才重算一次,其余时候沿用上一次发布的值。
#[derive(Debug)]
pub(crate) struct TrafficSampler {
    meter: Arc<TrafficMeter>,
    last: Option<Instant>,
    published: Option<Traffic>,
}

impl TrafficSampler {
    pub(crate) fn new(meter: Arc<TrafficMeter>) -> Self {
        Self {
            meter,
            last: None,
            published: None,
        }
    }

    pub(crate) fn observe(&mut self, now: Instant) -> Option<Traffic> {
        let due = self
            .last
            .is_none_or(|at| now.saturating_duration_since(at) >= PUBLISH_EVERY);
        if due {
            self.last = Some(now);
            self.published = self.meter.summary(now);
        }
        self.published.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    fn meter() -> (Arc<TrafficMeter>, Instant) {
        let start = Instant::now();
        (TrafficMeter::new(start), start)
    }

    #[test]
    fn nothing_to_report_before_the_first_call() {
        let (meter, start) = meter();
        assert_eq!(meter.summary(start + Duration::from_secs(3)), None);
    }

    #[test]
    fn throughput_counts_every_finished_call_over_the_elapsed_span() {
        let (meter, start) = meter();
        for i in 0..20 {
            meter.record(start + Duration::from_millis(i * 100), Outcome::Ok, MS(10));
        }
        // 刚启动 10 秒,20 次调用:2.0 次/秒(不是除以 30 秒的 0.7)。
        let traffic = meter.summary(start + Duration::from_secs(10)).unwrap();
        assert_eq!((traffic.requests, traffic.rate_tenths, traffic.total), (20, 20, 20));
    }

    #[test]
    fn rate_is_not_inflated_right_after_the_first_call() {
        let (meter, start) = meter();
        meter.record(start + MS(100), Outcome::Ok, MS(5));
        let traffic = meter.summary(start + MS(200)).unwrap();
        // 跨度最短按 1 秒:1 次调用是 1.0 次/秒,不是 5.0。
        assert_eq!(traffic.rate_tenths, 10);
    }

    #[test]
    fn latency_uses_successful_calls_only() {
        let (meter, start) = meter();
        for ms in [10, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
            meter.record(start + Duration::from_secs(1), Outcome::Ok, MS(ms));
        }
        meter.record(start + Duration::from_secs(1), Outcome::Timeout, MS(2000));
        meter.record(start + Duration::from_secs(1), Outcome::Error, MS(1));
        let traffic = meter.summary(start + Duration::from_secs(2)).unwrap();
        assert_eq!(traffic.latency_ms, Some((50, 100)));
        assert_eq!((traffic.requests, traffic.errors, traffic.timeouts), (12, 1, 1));
    }

    #[test]
    fn no_latency_when_nothing_succeeded() {
        let (meter, start) = meter();
        meter.record(start, Outcome::Timeout, MS(600));
        let traffic = meter.summary(start + Duration::from_secs(1)).unwrap();
        assert_eq!(traffic.latency_ms, None);
        assert_eq!(traffic.timeouts, 1);
    }

    #[test]
    fn old_calls_leave_the_window_but_the_total_stays() {
        let (meter, start) = meter();
        meter.record(start, Outcome::Ok, MS(10));
        let later = start + WINDOW + Duration::from_secs(1);
        meter.record(later, Outcome::Ok, MS(10));
        let traffic = meter.summary(later).unwrap();
        assert_eq!((traffic.requests, traffic.total), (1, 2));
    }

    #[test]
    fn idle_after_the_window_still_reports_zero_rate_with_total() {
        let (meter, start) = meter();
        meter.record(start, Outcome::Ok, MS(10));
        let traffic = meter.summary(start + WINDOW * 3).unwrap();
        assert_eq!((traffic.requests, traffic.rate_tenths, traffic.total), (0, 0, 1));
        assert_eq!(traffic.latency_ms, None);
    }

    #[test]
    fn abandoned_calls_are_counted_apart() {
        let (meter, start) = meter();
        meter.record(start, Outcome::Ok, MS(10));
        meter.record(start, Outcome::Abandoned, MS(700));
        let traffic = meter.summary(start + Duration::from_secs(1)).unwrap();
        assert_eq!((traffic.requests, traffic.abandoned, traffic.total), (1, 1, 1));
    }

    #[test]
    fn dropping_a_call_records_it_as_abandoned_and_clears_in_flight() {
        let meter = TrafficMeter::new(Instant::now());
        let call = meter.begin(0);
        assert_eq!(meter.summary(Instant::now()).unwrap().in_flight, 1);
        drop(call);
        let traffic = meter.summary(Instant::now()).unwrap();
        assert_eq!((traffic.in_flight, traffic.abandoned, traffic.requests), (0, 1, 0));
    }

    #[test]
    fn finishing_a_call_records_the_outcome() {
        let meter = TrafficMeter::new(Instant::now());
        meter.begin(0).finish(Outcome::Ok);
        let traffic = meter.summary(Instant::now()).unwrap();
        assert_eq!((traffic.requests, traffic.abandoned, traffic.in_flight), (1, 0, 0));
        assert!(traffic.latency_ms.is_some());
    }

    #[test]
    fn the_sampler_publishes_once_per_interval() {
        let (meter, start) = meter();
        let mut sampler = TrafficSampler::new(meter.clone());
        assert_eq!(sampler.observe(start), None);
        meter.record(start + MS(100), Outcome::Ok, MS(10));
        // 间隔没到,沿用上一次发布的值(还是没有)。
        assert_eq!(sampler.observe(start + Duration::from_secs(2)), None);
        let published = sampler.observe(start + PUBLISH_EVERY).unwrap();
        assert_eq!(published.requests, 1);
        meter.record(start + PUBLISH_EVERY + MS(100), Outcome::Ok, MS(10));
        assert_eq!(sampler.observe(start + PUBLISH_EVERY + Duration::from_secs(1)), Some(published));
    }

    #[test]
    fn per_key_time_ignores_calls_without_units_and_failed_ones() {
        let (meter, start) = meter();
        let at = start + Duration::from_secs(1);
        // 三个按键 10、20、30 毫秒;一次读候选 500 毫秒(没有单位,不混进来);一次按键超时(不算)。
        for ms in [10, 20, 30] {
            meter.record_units(at, Outcome::Ok, MS(ms), 1);
        }
        meter.record(at, Outcome::Ok, MS(500));
        meter.record_units(at, Outcome::Timeout, MS(600), 1);
        let traffic = meter.summary(start + Duration::from_secs(2)).unwrap();
        assert_eq!(traffic.per_key_micros, Some(20_000));
        // 整体延迟仍然包含所有成功的调用。
        assert_eq!(traffic.latency_ms.map(|(p50, _)| p50), Some(20));
    }

    #[test]
    fn per_key_time_averages_over_the_units_not_the_calls() {
        let (meter, start) = meter();
        // 一次批量按键:4 个键共 40 毫秒,每键 10 毫秒。
        meter.record_units(start, Outcome::Ok, MS(40), 4);
        meter.record_units(start, Outcome::Ok, MS(20), 1);
        let traffic = meter.summary(start + Duration::from_secs(1)).unwrap();
        assert_eq!(traffic.per_key_micros, Some(12_000));
    }

    #[test]
    fn no_per_key_time_without_key_calls() {
        let (meter, start) = meter();
        meter.record(start, Outcome::Ok, MS(10));
        assert_eq!(meter.summary(start + Duration::from_secs(1)).unwrap().per_key_micros, None);
    }

    #[test]
    fn realtime_factor_is_total_wait_over_total_audio() {
        let (meter, start) = meter();
        // 说 4 秒等 1 秒,说 6 秒等 2 秒:3 秒 / 10 秒 = 0.3 倍。
        meter.record_segment(start, Duration::from_secs(4), Duration::from_secs(1));
        meter.record_segment(start, Duration::from_secs(6), Duration::from_secs(2));
        let traffic = meter.summary(start + Duration::from_secs(1)).unwrap();
        assert_eq!(traffic.speech_segments, 2);
        assert_eq!(traffic.realtime_factor_milli, Some(300));
        assert_eq!(traffic.final_wait_p50_ms, Some(1000));
    }

    #[test]
    fn speech_alone_is_reported_and_zero_audio_has_no_factor() {
        let (meter, start) = meter();
        meter.record_segment(start, Duration::ZERO, Duration::from_millis(400));
        let traffic = meter.summary(start + Duration::from_secs(1)).unwrap();
        assert_eq!((traffic.speech_segments, traffic.realtime_factor_milli), (1, None));
        assert_eq!(traffic.final_wait_p50_ms, Some(400));
    }

    #[test]
    fn speech_segments_outlive_the_call_window_but_not_their_own() {
        let (meter, start) = meter();
        meter.record_segment(start, Duration::from_secs(2), Duration::from_secs(1));
        let later = start + WINDOW * 3;
        meter.record(later, Outcome::Ok, MS(5));
        assert_eq!(meter.summary(later).unwrap().speech_segments, 1, "三个调用窗口之后语音段还在");
        let much_later = start + SEGMENT_WINDOW + Duration::from_secs(1);
        meter.record(much_later, Outcome::Ok, MS(5));
        let traffic = meter.summary(much_later).unwrap();
        assert_eq!((traffic.speech_segments, traffic.realtime_factor_milli, traffic.final_wait_p50_ms), (0, None, None));
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        assert_eq!(percentile(&[7], 95), 7);
        assert_eq!(percentile(&[1, 2, 3, 4], 50), 2);
        assert_eq!(percentile(&[1, 2, 3, 4], 95), 4);
    }
}
