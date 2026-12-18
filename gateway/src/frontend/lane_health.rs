//! Health records and eviction policy for each pinyin backend lane (decision 0021, item 10). Pure logic: no I/O and no clock (time is passed in by the caller).
//!
//! Why it is needed: the rules in 0009 only cover "this one segment". A secondary lane that exceeds `pinyin_lane_wait_ms` exits this segment; the next segment calls it back,
//! it is reset and times out again. There is no memory across compositions. Most backends are single-instance serial engines, so an abandoned slow request still occupies them and the requests queued behind it wait,
//! and that lane stays slow. In streaming input (keystrokes do not wait for replies) the cost is bigger: every letter adds one request that is bound to time out.
//!
//! Approach (three layers, light to heavy):
//!
//! 1. **Decide before sending whether it can keep up.** Record each lane's time per letter (exponential moving average). A request that replays `n` letters (whole-buffer replay)
//!    with deadline `deadline`: if the predicted time `n × time per letter` exceeds the deadline, it is not sent (`SkipTooSlow`); it occupies no backend and is not counted as a failure.
//!    So a slow lane is not dropped entirely; it only skips the long segments it cannot keep up with. Sogou (about 137 ms per letter) still takes part in segments of up to 4 letters under a 600 ms deadline.
//! 2. **Evict from the queue after consecutive misses.** After `evict_after_misses` consecutive timeouts or errors, the lane enters "eviction" (`Benched`):
//!    during the cooldown no requests are sent.
//! 3. **After cooldown, probe; if the probe fails, lengthen the cooldown.** When the cooldown expires, only one probe request (`Probe`) is sent. If it keeps up, the lane resumes participating; if not,
//!    the cooldown doubles (up to a cap). If the probe request never gets a reply (the caller forgot to record it), it counts as not keeping up after twice the deadline.
//!
//! Protected lanes (the anchor backend, and the last remaining lane in the composition) are always sent and never evicted: without them the composition has no result. Their times are still recorded.
//!
//! Logs and status contain only backend ids, counts and durations, never pinyin or candidate text.
//!
//! Status: a prototype, not yet wired into `pinyin_multi.rs` (there is no per-segment resolve path to connect to). See the "implementation status" of decision 0021.
#![allow(dead_code)] // until per-segment resolution is wired in, `max_letters` and `evictions` have no callers

use std::collections::HashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct HealthConfig {
    /// Evict after this many consecutive misses.
    pub evict_after_misses: u32,
    /// Cooldown at the first eviction; doubles after each failed probe.
    pub base_cooldown: Duration,
    pub max_cooldown: Duration,
    /// Smoothing coefficient of the per-letter time moving average (weight of a new sample), 0 to 1.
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

/// Decision made before sending a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    /// Send.
    Send,
    /// This is a probe request after eviction: send it, and the caller must record the result (`record_ok` or `record_miss`).
    Probe,
    /// Predicted not to keep up with this deadline: not sent, not counted as a failure.
    SkipTooSlow,
    /// During the eviction cooldown, or while the probe request has no result yet: not sent.
    SkipBenched,
}

impl Admission {
    pub(crate) fn sends(self) -> bool {
        matches!(self, Self::Send | Self::Probe)
    }
}

/// Reason a lane did not keep up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Miss {
    /// Still not back after `waited`: at least this much time was not enough; use it to raise the time estimate.
    Timeout { waited: Duration },
    /// Error (disconnect, refusal, inconsistency): counted as one failure, but says nothing about speed, so the time estimate is not changed.
    Error,
}

/// Status for display (tray, and "who is taking part" on the candidate card).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaneStatus {
    Active,
    /// Evicted; cooling down until `until`.
    Benched {
        until: Instant,
    },
    /// Cooldown expired; waiting for the result of one probe request.
    Probing,
}

#[derive(Debug, Clone)]
enum State {
    Active,
    Benched {
        until: Instant,
    },
    /// `sent_at` is empty: the probe request has not been sent yet.
    Probing {
        sent_at: Option<Instant>,
    },
}

#[derive(Debug, Clone)]
struct Lane {
    /// Moving average of time per letter (seconds). Empty when there are no samples.
    per_letter: Option<f64>,
    misses: u32,
    state: State,
    cooldown: Duration,
    evictions: u32,
    /// Time of the most recent result (kept up or not). A lane predicted not to keep up gets no requests, so no new samples arrive and the estimate would never update;
    /// so one request is sent after each base cooldown period to re-sample.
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

    /// Whether to send a request of `letters` letters to this lane (a single key is 1, a whole-buffer replay is the segment length), with deadline `deadline`.
    /// `protected`: the anchor backend or the last remaining lane in the composition; always sent.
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
        // Probe sent but no result for a long time: count it as not keeping up.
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
                    // Predicted not to keep up. But if there has been no new sample for too long, send one request to re-sample; otherwise the estimate never updates and this lane never recovers.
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

    /// This lane kept up: `elapsed` is the time from sending a request of `letters` letters to its return.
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

    /// This lane did not keep up. A `protected` lane only counts the miss and is not evicted.
    pub(crate) fn record_miss(
        &mut self,
        id: &str,
        now: Instant,
        letters: usize,
        miss: Miss,
        protected: bool,
    ) {
        if let Miss::Timeout { waited } = miss {
            // Still not back after waited: at least waited / letters per letter. Only raises the estimate, never lowers it.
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
                // Probe failed: cooldown doubles.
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

    /// Estimated maximum number of letters that can be handled within `deadline`; empty when there are no samples yet (no limit).
    pub(crate) fn max_letters(&self, id: &str, deadline: Duration) -> Option<usize> {
        let per_letter = self.lanes.get(id)?.per_letter?;
        if per_letter <= 0.0 {
            return None;
        }
        Some((deadline.as_secs_f64() / per_letter).floor() as usize)
    }

    /// Time estimate per letter for this lane (milliseconds), for logs; empty when there are no samples yet.
    pub(crate) fn per_letter_ms(&self, id: &str) -> Option<u64> {
        let per_letter = self.lanes.get(id)?.per_letter?;
        Some((per_letter * 1000.0).round() as u64)
    }

    /// Total number of evictions so far (for status display).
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
        // Sogou: about 137 ms per letter.
        t.record_ok("sogou", now, 5, ms(685));
        assert_eq!(
            t.admit("sogou", now, 4, SEG_DEADLINE, false),
            Admission::Send,
            "4 × 137 = 548 ms, keeps up"
        );
        assert_eq!(
            t.admit("sogou", now, 5, SEG_DEADLINE, false),
            Admission::SkipTooSlow,
            "685 ms, does not keep up"
        );
        assert_eq!(t.max_letters("sogou", SEG_DEADLINE), Some(4));
        assert_eq!(
            t.status("sogou"),
            LaneStatus::Active,
            "skipping is not a failure, and certainly not an eviction"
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
        // It got faster (e.g. the backend became idle): a few short-segment samples pull the estimate down.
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
        assert_eq!(t.status("sogou"), LaneStatus::Active, "two misses are not yet an eviction");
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
        assert_eq!(t.status("sogou"), LaneStatus::Active, "counting starts over after a success");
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
        // The probe request has no result yet: other requests are not let through, so they do not pile up behind the slow lane.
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
                other => panic!("should be in eviction: {other:?}"),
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
        assert_eq!(secs, vec![5, 10, 20, 40, 60, 60], "cooldown doubles, at most 60 seconds");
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
        // The caller forgot to record the result. After more than twice the deadline, asking again re-enters eviction, rather than staying stuck in "probing" forever.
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
        // An 8-letter segment, not back after 600 ms: at least 75 ms per letter.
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
            "anchor backend is not skipped for being slow"
        );
        assert_eq!(t.evictions("doubao"), 0);
        // When the same backend is no longer protected (the anchor changed hands), judge it by its own record.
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
        // No new sample after one base cooldown period: send one request so the estimate has a chance to update.
        let later = start + Duration::from_secs(6);
        assert_eq!(
            t.admit("sogou", later, 6, SEG_DEADLINE, false),
            Admission::Send
        );
        assert_eq!(
            t.admit("sogou", later + ms(10), 6, SEG_DEADLINE, false),
            Admission::SkipTooSlow,
            "re-timed after sampling"
        );
        // This time it was fast: the estimate comes down, and it resumes taking part in long segments.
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
