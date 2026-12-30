//! Per-backend call statistics for the Gateway (decision 0034): throughput, latency, errors, timeouts, abandonments and in-flight counts.
//!
//! Why the Gateway measures this rather than letting backends self-report: throughput and latency are request-level quantities. Backends cannot see queueing time, nor requests the Gateway abandoned;
//! the Gateway can measure every call at the single exit [`crate::gateway::BackendHandle::call`], so commercial backends need no change.
//!
//! - One [`TrafficMeter`] per backend; reconnection does not reset it (it measures traffic between the Gateway and this backend, not one connection).
//! - Only calls that finished within the last [`WINDOW`] are kept (at most [`MAX_EVENTS`] entries); those outside the window are dropped; cumulative counts are recorded separately.
//! - [`TrafficSampler`] controls the publishing rate: it recomputes only every [`PUBLISH_EVERY`], so the status does not change every second.
//! - Per-key latency: pinyin keystrokes (one key per call) count [`Call`] units separately; total latency divided by units is not mixed with the latency of selection, reset or candidate-read calls.
//! - Speech real-time factor: each speech segment records "press to release" (approximate audio duration; audio does not pass through the Gateway) and "release to final text received" (the wait the user feels);
//!   real-time factor = total wait / total audio. Speech segments are sparse, so they use [`SEGMENT_WINDOW`], much longer than the call window.
//! - Only counts and durations are recorded; no pinyin, recognized text or audio. Health checks and vocabulary pushes do not count as calls.
//!
//! Time is passed in by the caller, and the statistics are pure logic that can be tested without a clock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::status::Traffic;
use crate::telemetry;

/// Statistics window: only calls that finished within this long ago are considered.
pub(crate) const WINDOW: Duration = Duration::from_secs(30);
/// Minimum interval between two publishes.
pub(crate) const PUBLISH_EVERY: Duration = Duration::from_secs(5);
/// Maximum number of call entries kept in the window. When exceeded, the oldest is dropped; under extreme frequency the window becomes shorter than [`WINDOW`], and rates are computed over the actual span.
const MAX_EVENTS: usize = 4096;
/// Statistics window for speech segments: few segments are spoken in a minute, so this window is much longer than the call window.
pub(crate) const SEGMENT_WINDOW: Duration = Duration::from_secs(600);
const MAX_SEGMENTS: usize = 256;

/// Outcome of one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ok,
    /// gRPC status error (including transport-layer failure), not including timeouts.
    Error,
    Timeout,
    /// The caller dropped this call without waiting for its result (for example, a lane in a multi-lane call that exceeded its wait time).
    Abandoned,
}

#[derive(Debug, Clone, Copy)]
struct Event {
    at: Instant,
    outcome: Outcome,
    elapsed: Duration,
    /// Number of units this call carries (a pinyin keystroke is 1); 0 means not counted by unit.
    units: u32,
}

/// One speech segment: approximate audio duration (press to release) and the time from release until the final text arrives.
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
    /// Cumulative since startup, not including abandoned calls.
    total: u64,
}

/// One backend's call record.
#[derive(Debug)]
pub(crate) struct TrafficMeter {
    /// Backend id, the `backend` attribute of the exported metrics.
    backend: String,
    created: Instant,
    state: Mutex<State>,
    in_flight: AtomicU32,
}

impl TrafficMeter {
    pub(crate) fn new(backend: &str, now: Instant) -> Arc<Self> {
        Arc::new(Self {
            backend: backend.to_owned(),
            created: now,
            state: Mutex::new(State::default()),
            in_flight: AtomicU32::new(0),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Code holding the lock does not panic; even if it were poisoned, the records remain valid.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Starts a call. The returned [`Call`] must be finished with [`Call::finish`]; if it is dropped unfinished, it is recorded as abandoned.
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
        let name = match outcome {
            Outcome::Ok => "ok",
            Outcome::Error => "error",
            Outcome::Timeout => "timeout",
            Outcome::Abandoned => "abandoned",
        };
        telemetry::call(&self.backend, name, units > 0, elapsed);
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

    /// Records one speech segment: `audio` is the press-to-release duration, `wait` is the time from release until the final text is received.
    pub(crate) fn record_segment(&self, at: Instant, audio: Duration, wait: Duration) {
        telemetry::speech_segment(&self.backend, audio, wait);
        let mut state = self.lock();
        state.segments.push_back(Segment { at, audio, wait });
        if state.segments.len() > MAX_SEGMENTS {
            state.segments.pop_front();
        }
        prune(&mut state, at);
    }

    /// The statistics at this moment. None when there has never been a call (cumulative 0, and no abandonments): there is nothing to show.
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
        // Rates are computed over the actual span of data: right after startup, before a full window has passed, they are not underestimated; the minimum span is 1 second, so the first call does not make them spike.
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

/// Real-time factor of speech segments (total wait / total audio, per mille) and the median wait (milliseconds). No real-time factor when total audio is 0.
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

/// Nearest-neighbour percentile. `sorted` must not be empty.
fn percentile(sorted: &[u64], pct: usize) -> u64 {
    let rank = (pct * sorted.len()).div_ceil(100).max(1);
    sorted[rank - 1]
}

/// One call in progress. If dropped without finishing, it is recorded as abandoned, so the in-flight count decreases even when the caller's Future is cancelled.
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

/// Statistics publishing for one connection: recomputed only every [`PUBLISH_EVERY`]; at other times the previously published value is reused.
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
        (TrafficMeter::new("test", start), start)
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
        // Just started 10 seconds ago, 20 calls: 2.0 calls/s (not 0.7 from dividing by 30 seconds).
        let traffic = meter.summary(start + Duration::from_secs(10)).unwrap();
        assert_eq!((traffic.requests, traffic.rate_tenths, traffic.total), (20, 20, 20));
    }

    #[test]
    fn rate_is_not_inflated_right_after_the_first_call() {
        let (meter, start) = meter();
        meter.record(start + MS(100), Outcome::Ok, MS(5));
        let traffic = meter.summary(start + MS(200)).unwrap();
        // Span is at least 1 second: 1 call is 1.0 calls/s, not 5.0.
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
        let meter = TrafficMeter::new("test", Instant::now());
        let call = meter.begin(0);
        assert_eq!(meter.summary(Instant::now()).unwrap().in_flight, 1);
        drop(call);
        let traffic = meter.summary(Instant::now()).unwrap();
        assert_eq!((traffic.in_flight, traffic.abandoned, traffic.requests), (0, 1, 0));
    }

    #[test]
    fn finishing_a_call_records_the_outcome() {
        let meter = TrafficMeter::new("test", Instant::now());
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
        // Interval not reached: reuse the previous published value (still none).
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
        // Three keystrokes 10, 20, 30 ms; one candidate read 500 ms (no units, not mixed in); one keystroke timed out (not counted).
        for ms in [10, 20, 30] {
            meter.record_units(at, Outcome::Ok, MS(ms), 1);
        }
        meter.record(at, Outcome::Ok, MS(500));
        meter.record_units(at, Outcome::Timeout, MS(600), 1);
        let traffic = meter.summary(start + Duration::from_secs(2)).unwrap();
        assert_eq!(traffic.per_key_micros, Some(20_000));
        // Overall latency still includes all successful calls.
        assert_eq!(traffic.latency_ms.map(|(p50, _)| p50), Some(20));
    }

    #[test]
    fn per_key_time_averages_over_the_units_not_the_calls() {
        let (meter, start) = meter();
        // A batch of keystrokes: 4 keys total 40 ms, 10 ms per key.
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
        // Speech 4 s, wait 1 s; speech 6 s, wait 2 s: 3 s / 10 s = 0.3x.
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
        assert_eq!(meter.summary(later).unwrap().speech_segments, 1, "speech segment still there after three call windows");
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
