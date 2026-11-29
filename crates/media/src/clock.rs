//! How far the sharer's wall clock is from the viewer's, worked out from ping echoes.
//!
//! Two machines' clocks can differ by a second or more, so a one-way delay taken straight from
//! two wall clocks means nothing between machines. This is NTP's method: the viewer stamps a ping
//! with its clock (`t0`), the sharer stamps it with its own clock when it arrives (`t1`), and the
//! viewer notes its clock when the echo is back (`t3`). Then
//!
//! ```text
//! offset = t1 - (t0 + t3) / 2        (sharer minus viewer)
//! ```
//!
//! is off by at most half the round trip, `(t3 - t0) / 2`, whatever the split between the two
//! legs: that's the bound reported with it. The ping with the shortest round trip in the last
//! [`KEEP`] gives the tightest bound, so that's the one used. A clock stepped by NTP shows up
//! within [`KEEP`].

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;

/// How long an echo stays a candidate for the estimate.
pub const KEEP: Duration = Duration::from_secs(30);

/// The sharer's clock minus the viewer's, and how far off that can be.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Offset {
    /// Sharer's wall clock minus the viewer's, in ms.
    pub offset_ms: f64,
    /// The true offset is within `offset_ms ± bound_ms`: half the round trip of the ping it
    /// came from.
    pub bound_ms: f64,
}

#[derive(Debug, Default)]
pub struct ClockOffset {
    /// When the echo arrived, the offset it gives, in µs, and its round trip, in µs.
    samples: VecDeque<(Instant, i64, u64)>,
}

impl ClockOffset {
    /// Records one echo: `sent_us` and `back_us` on the viewer's wall clock, `arrived_us` the
    /// sharer's wall clock when the ping reached it. `at` is when the echo arrived.
    pub fn echo(&mut self, sent_us: u64, arrived_us: u64, back_us: u64, at: Instant) {
        // A clock stepped backwards in between, or a ping that never reached the sharer's clock.
        if back_us < sent_us || arrived_us == 0 {
            return;
        }
        let mid = (i128::from(sent_us) + i128::from(back_us)) / 2;
        let offset = (i128::from(arrived_us) - mid).clamp(i64::MIN.into(), i64::MAX.into());
        while self
            .samples
            .front()
            .is_some_and(|&(t, _, _)| at.saturating_duration_since(t) > KEEP)
        {
            self.samples.pop_front();
        }
        self.samples
            .push_back((at, offset as i64, back_us - sent_us));
    }

    /// The estimate from the echoes of the last [`KEEP`] before `now`, or `None` without any.
    pub fn estimate(&self, now: Instant) -> Option<Offset> {
        self.samples
            .iter()
            .filter(|&&(t, _, _)| now.saturating_duration_since(t) <= KEEP)
            .min_by_key(|&&(_, _, rtt)| rtt)
            .map(|&(_, offset, rtt)| Offset {
                offset_ms: offset as f64 / 1000.0,
                bound_ms: rtt as f64 / 2000.0,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_sharer_clock_a_second_ahead() {
        let t = Instant::now();
        let mut c = ClockOffset::default();
        // Viewer sends at 10 s, the ping takes 12 ms there and 8 ms back; the sharer's clock
        // reads 1.1 s more than the viewer's.
        c.echo(10_000_000, 10_012_000 + 1_100_000, 10_020_000, t);
        let o = c.estimate(t).unwrap();
        assert_eq!(o.bound_ms, 10.0);
        // Half the asymmetry (2 ms) is the error, inside the bound.
        assert_eq!(o.offset_ms, 1102.0);
        assert!((o.offset_ms - 1100.0).abs() <= o.bound_ms);
    }

    #[test]
    fn a_sharer_clock_behind_gives_a_negative_offset() {
        let t = Instant::now();
        let mut c = ClockOffset::default();
        c.echo(10_000_000, 10_005_000 - 2_000_000, 10_010_000, t);
        assert_eq!(c.estimate(t).unwrap().offset_ms, -2000.0);
    }

    #[test]
    fn uses_the_shortest_round_trip() {
        let t = Instant::now();
        let mut c = ClockOffset::default();
        // A ping held up 200 ms on the way back skews the midpoint by 100 ms.
        c.echo(0, 5_000, 210_000, t);
        c.echo(1_000_000, 1_005_000, 1_010_000, t);
        let o = c.estimate(t).unwrap();
        assert_eq!((o.offset_ms, o.bound_ms), (0.0, 5.0));
    }

    #[test]
    fn forgets_old_echoes_and_ignores_impossible_ones() {
        let t = Instant::now();
        let mut c = ClockOffset::default();
        c.echo(0, 5_000, 10_000, t);
        assert!(c.estimate(t + KEEP + Duration::from_secs(1)).is_none());
        c.echo(20_000, 5_000, 10_000, t);
        c.echo(0, 0, 10_000, t);
        assert_eq!(c.samples.len(), 1);
    }
}
