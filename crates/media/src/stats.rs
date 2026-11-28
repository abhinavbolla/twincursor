//! Latency sample collection and percentile summaries.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

/// Summary of a set of latency samples, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Summary {
    pub count: usize,
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
    pub mean: f64,
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "p50 {:.1} ms  p95 {:.1} ms  max {:.1} ms  (n={})",
            self.p50, self.p95, self.max, self.count
        )
    }
}

/// Samples of the last [`Recent::KEEP`], each with when it was taken, so a figure can cover
/// exactly the window it claims.
#[derive(Debug, Default, Clone)]
pub struct Recent {
    samples: VecDeque<(Instant, f64)>,
}

impl Recent {
    /// The longest window anyone asks for.
    pub const KEEP: Duration = Duration::from_secs(60);

    pub fn push(&mut self, at: Instant, value: f64) {
        while self
            .samples
            .front()
            .is_some_and(|&(t, _)| at.saturating_duration_since(t) > Self::KEEP)
        {
            self.samples.pop_front();
        }
        self.samples.push_back((at, value));
    }

    /// The samples taken in the `window` before `now`, plus `shift`, summarized: `None` when
    /// there are none, never an older figure.
    pub fn summary(&self, now: Instant, window: Duration, shift: f64) -> Option<Summary> {
        let values: Vec<f64> = self
            .samples
            .iter()
            .filter(|&&(t, _)| t <= now && now.duration_since(t) <= window)
            .map(|&(_, v)| v + shift)
            .collect();
        summarize(&values)
    }
}

/// Nearest-rank percentile of already sorted samples. `p` is in 0..=100.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    let rank = (p / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Summarizes samples, or returns `None` when there are none.
pub fn summarize(samples: &[f64]) -> Option<Summary> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(Summary {
        count: sorted.len(),
        p50: percentile(&sorted, 50.0),
        p95: percentile(&sorted, 95.0),
        max: sorted[sorted.len() - 1],
        mean: sorted.iter().sum::<f64>() / sorted.len() as f64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_has_no_summary() {
        assert_eq!(summarize(&[]), None);
    }

    #[test]
    fn single_sample() {
        let s = summarize(&[42.0]).unwrap();
        assert_eq!((s.p50, s.p95, s.max, s.mean), (42.0, 42.0, 42.0, 42.0));
    }

    #[test]
    fn nearest_rank_percentiles() {
        let samples: Vec<f64> = (1..=100).rev().map(f64::from).collect();
        let s = summarize(&samples).unwrap();
        assert_eq!(s.count, 100);
        assert_eq!(s.p50, 50.0);
        assert_eq!(s.p95, 95.0);
        assert_eq!(s.max, 100.0);
        assert_eq!(s.mean, 50.5);
    }

    #[test]
    fn recent_covers_only_its_window() {
        let t0 = Instant::now();
        let mut r = Recent::default();
        r.push(t0, 10.0);
        r.push(t0 + Duration::from_secs(4), 20.0);
        let now = t0 + Duration::from_secs(6);
        let s = r.summary(now, Duration::from_secs(5), 0.0).unwrap();
        assert_eq!((s.count, s.p50), (1, 20.0));
        assert_eq!(
            r.summary(now, Duration::from_secs(10), 1.0).unwrap().max,
            21.0
        );
        // Nothing in the window: no figure, not the last one.
        assert_eq!(
            r.summary(now + Duration::from_secs(10), Duration::from_secs(5), 0.0),
            None
        );
        // Old samples are dropped as new ones come.
        r.push(t0 + Recent::KEEP * 2, 1.0);
        assert_eq!(r.samples.len(), 1);
    }

    #[test]
    fn small_sets_round_up() {
        let s = summarize(&[10.0, 20.0, 30.0]).unwrap();
        assert_eq!(s.p50, 20.0);
        assert_eq!(s.p95, 30.0);
    }
}
