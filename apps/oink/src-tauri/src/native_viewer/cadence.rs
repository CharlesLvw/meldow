//! Time between successive pictures handed to a visible renderer. A gap
//! includes intentional idle time. Compare it only during a moving workload,
//! and separately from network and decode times.
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Cadence {
    pub(super) last: Option<Instant>,
    intervals: Vec<Duration>,
}

impl Cadence {
    pub(super) fn presented(&mut self, now: Instant) {
        // A two-second report normally contains at most 480 intervals. Bound
        // storage even if the runtime scheduling the report is suspended.
        if let Some(previous) = self.last.replace(now)
            && self.intervals.len() < 1024
        {
            self.intervals.push(now.saturating_duration_since(previous));
        }
    }

    pub(super) fn hidden(&mut self) {
        self.last = None;
    }

    pub(super) fn take(&mut self) -> Vec<Duration> {
        std::mem::take(&mut self.intervals)
    }
}

/// Compute the nearest-rank percentile outside the presentation lock.
pub(super) fn summarize(mut intervals: Vec<Duration>) -> (usize, f64, usize) {
    if intervals.is_empty() {
        return (0, 0., 0);
    }
    let n = intervals.len();
    let late = intervals.iter().filter(|t| t.as_secs_f64() > 1. / 30.).count();
    let (_, p95, _) = intervals.select_nth_unstable((n * 95).div_ceil(100) - 1);
    (n, p95.as_secs_f64() * 1000., late)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals_span_reports_but_not_minimization() {
        let mut c = Cadence::default();
        let mut time = Instant::now();
        c.presented(time);
        for i in 0..20 {
            time += Duration::from_millis(if i == 0 { 40 } else { 16 });
            c.presented(time);
        }
        assert_eq!(summarize(c.take()), (20, 16., 1));
        time += Duration::from_millis(36);
        c.presented(time);
        c.hidden();
        c.presented(time + Duration::from_secs(5));
        assert_eq!(summarize(c.take()), (1, 36., 1));
        assert_eq!(summarize(c.take()), (0, 0., 0));
    }
}
