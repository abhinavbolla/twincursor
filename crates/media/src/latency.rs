//! Viewer-side latency bookkeeping: remembers when ticks were sent and turns marker
//! sightings into samples.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::audio::measure::{AudioLog, AudioReport};
use crate::clock::Offset;
use crate::ping::{self, PingLog, StreamReport};
use crate::quality::{summarize_low, LowSummary, Scores};
use crate::stats::{summarize, Recent, Summary};

/// The window the HUD's and the app's figures cover.
pub const RECENT: Duration = Duration::from_secs(5);

/// How long a sent tick is kept waiting for its marker before it counts as lost.
const TICK_TTL_SECS: f64 = 5.0;

#[derive(Debug, Default)]
pub struct Recorder {
    sent: HashMap<u32, Instant>,
    last_seen: Option<u32>,
    /// Tick sent → frame carrying its marker decoded, in ms.
    pub rtt_decoded: Vec<f64>,
    /// Tick sent → that frame presented in the window, in ms.
    pub rtt_presented: Vec<f64>,
    /// Sharer capture → presented on the viewer, in ms. Needs a shared wall clock.
    pub one_way_presented: Vec<f64>,
    /// `rtt_presented`, timed, for figures over a window.
    rtt_recent: Recent,
    /// Presented minus captured, straight from the two wall clocks (negative when the sharer's
    /// runs ahead), timed. Corrected by the clock offset when a figure is made.
    one_way_raw_recent: Recent,
    pub ticks_sent: u64,
    pub frames: u64,
    /// Frames whose picture carried a latency marker (only `share --markers` paints one).
    pub pixel_markers: u64,
    /// Decoded vs expected picture, for the synthetic pattern.
    pub quality: Vec<Scores>,
    /// The size of the frame behind each of `quality`, in the same order.
    pub quality_sizes: Vec<(u32, u32)>,
    /// The subset taken while the pattern was scrolling fast.
    pub quality_fast: Vec<Scores>,
    /// Input-path measurements, when `--measure-input` is on.
    pub input: PingLog,
    /// Audio markers, when the sharer sends synthetic audio.
    pub audio: AudioLog,
}

/// Summaries for one reporting window or a whole run.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub rtt_decoded: Option<Summary>,
    pub rtt_presented: Option<Summary>,
    pub one_way_presented: Option<Summary>,
    /// The sharer's clock against the viewer's at the end, from ping echoes
    /// (`crate::clock`). `one_way_presented` is not corrected by it: it is only meaningful
    /// with a shared clock.
    pub clock: Option<Offset>,
    pub ticks_sent: u64,
    pub ticks_seen: usize,
    pub frames: u64,
    pub pixel_markers: u64,
    pub ssim: Option<LowSummary>,
    pub psnr_db: Option<LowSummary>,
    pub ssim_fast_scroll: Option<LowSummary>,
    /// SSIM for each frame size scored, in the order sizes were first seen: shows which sizes
    /// the scores above came from.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ssim_by_size: Vec<SizeQuality>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<StreamReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioReport>,
}

/// What a viewer can say about delay right now, each over the same window. `None` means no
/// samples in that window, never an older figure.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Figures {
    /// Tick sent → the frame carrying it shown.
    pub screen_rtt: Option<Summary>,
    /// Ping on the input channel → its echo back.
    pub input_rtt: Option<Summary>,
    /// Sharer capture → shown here, corrected by the clock offset.
    pub one_way: Option<OneWay>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OneWay {
    pub summary: Summary,
    /// The correction applied; the figure is good to `± clock.bound_ms`.
    pub clock: Offset,
}

/// The quality scores of the frames of one size.
#[derive(Debug, Clone, Serialize)]
pub struct SizeQuality {
    pub size: (u32, u32),
    pub ssim: Option<LowSummary>,
}

impl Recorder {
    /// Records the scores of one frame of `size`.
    pub fn quality_scored(&mut self, size: (u32, u32), scores: Scores, fast: bool) {
        self.quality.push(scores);
        self.quality_sizes.push(size);
        if fast {
            self.quality_fast.push(scores);
        }
    }

    fn ssim_by_size(&self) -> Vec<SizeQuality> {
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        for size in &self.quality_sizes {
            if !sizes.contains(size) {
                sizes.push(*size);
            }
        }
        sizes
            .into_iter()
            .map(|size| {
                let ssim: Vec<f64> = self
                    .quality
                    .iter()
                    .zip(&self.quality_sizes)
                    .filter(|(_, s)| **s == size)
                    .map(|(q, _)| q.ssim)
                    .collect();
                SizeQuality {
                    size,
                    ssim: summarize_low(&ssim),
                }
            })
            .collect()
    }

    pub fn tick_sent(&mut self, id: u32, at: Instant) {
        self.sent
            .retain(|_, t| at.duration_since(*t).as_secs_f64() < TICK_TTL_SECS);
        self.sent.insert(id, at);
        self.ticks_sent += 1;
        self.audio.tick_sent(id, at);
    }

    /// Records a presented frame. `marker` is the id read from the frame, if any;
    /// `captured_at_us` / `presented_at_us` are wall-clock times for the one-way sample.
    pub fn frame_presented(
        &mut self,
        marker: Option<u32>,
        decoded_at: Instant,
        presented_at: Instant,
        captured_at_us: Option<u64>,
        presented_at_us: u64,
    ) {
        self.frames += 1;
        if let Some(captured) = captured_at_us.filter(|&c| c > 0) {
            let raw_ms = (presented_at_us as f64 - captured as f64) / 1000.0;
            self.one_way_raw_recent.push(presented_at, raw_ms);
            if captured <= presented_at_us {
                self.one_way_presented.push(raw_ms);
            }
        }
        let Some(id) = marker else { return };
        if self.last_seen == Some(id) {
            return;
        }
        self.last_seen = Some(id);
        self.audio.video_seen(id, presented_at);
        if let Some(sent) = self.sent.remove(&id) {
            let ms = |t: Instant| t.saturating_duration_since(sent).as_secs_f64() * 1000.0;
            self.rtt_decoded.push(ms(decoded_at));
            self.rtt_presented.push(ms(presented_at));
            self.rtt_recent.push(presented_at, ms(presented_at));
        }
    }

    /// The figures over the `window` before `now`.
    pub fn figures(&self, now: Instant, window: Duration) -> Figures {
        let one_way = self.input.clock.estimate(now).and_then(|clock| {
            let summary = self
                .one_way_raw_recent
                .summary(now, window, clock.offset_ms)?;
            Some(OneWay { summary, clock })
        });
        Figures {
            screen_rtt: self.rtt_recent.summary(now, window, 0.0),
            input_rtt: self.input.recent_rtt(ping::INPUT, now, window),
            one_way,
        }
    }

    pub fn report(&self) -> Report {
        Report {
            rtt_decoded: summarize(&self.rtt_decoded),
            rtt_presented: summarize(&self.rtt_presented),
            one_way_presented: summarize(&self.one_way_presented),
            clock: self.input.clock.estimate(Instant::now()),
            ticks_sent: self.ticks_sent,
            ticks_seen: self.rtt_presented.len(),
            frames: self.frames,
            pixel_markers: self.pixel_markers,
            ssim: summarize_low(&self.quality.iter().map(|q| q.ssim).collect::<Vec<_>>()),
            psnr_db: summarize_low(&self.quality.iter().map(|q| q.psnr_db).collect::<Vec<_>>()),
            ssim_fast_scroll: summarize_low(
                &self.quality_fast.iter().map(|q| q.ssim).collect::<Vec<_>>(),
            ),
            ssim_by_size: self.ssim_by_size(),
            input: self.input.report(),
            audio: self.audio.report(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn quality_is_also_reported_per_size() {
        let mut r = Recorder::default();
        let s = |ssim| Scores {
            ssim,
            psnr_db: 40.0,
        };
        r.quality_scored((3840, 2160), s(0.99), false);
        r.quality_scored((1920, 1080), s(0.98), true);
        r.quality_scored((1920, 1080), s(0.97), false);
        let report = r.report();
        assert_eq!(report.ssim.unwrap().count, 3);
        assert_eq!(report.ssim_fast_scroll.unwrap().count, 1);
        let by: Vec<_> = report
            .ssim_by_size
            .iter()
            .map(|q| (q.size, q.ssim.as_ref().unwrap().count))
            .collect();
        assert_eq!(by, [((3840, 2160), 1), ((1920, 1080), 2)]);
    }

    #[test]
    fn measures_first_sighting_only() {
        let t0 = Instant::now();
        let mut r = Recorder::default();
        r.tick_sent(7, t0);
        let decoded = t0 + Duration::from_millis(40);
        let presented = t0 + Duration::from_millis(45);
        r.frame_presented(Some(7), decoded, presented, None, 0);
        r.frame_presented(Some(7), decoded, t0 + Duration::from_millis(80), None, 0);
        assert_eq!(r.rtt_decoded, vec![40.0]);
        assert_eq!(r.rtt_presented, vec![45.0]);
        assert_eq!(r.frames, 2);
    }

    #[test]
    fn ignores_unknown_and_missing_markers() {
        let t0 = Instant::now();
        let mut r = Recorder::default();
        r.frame_presented(None, t0, t0, None, 0);
        r.frame_presented(Some(99), t0, t0, None, 0);
        assert!(r.rtt_presented.is_empty());
    }

    #[test]
    fn records_one_way_latency() {
        let t0 = Instant::now();
        let mut r = Recorder::default();
        r.frame_presented(None, t0, t0, Some(1_000_000), 1_030_500);
        r.frame_presented(None, t0, t0, Some(2_000_000), 1_000_000); // clock skew: dropped
        assert_eq!(r.one_way_presented, vec![30.5]);
    }

    #[test]
    fn figures_cover_their_window_only() {
        let t0 = Instant::now();
        let mut r = Recorder::default();
        r.tick_sent(1, t0);
        r.frame_presented(Some(1), t0, t0 + Duration::from_millis(30), None, 0);
        let s = r
            .figures(t0 + Duration::from_secs(1), RECENT)
            .screen_rtt
            .unwrap();
        assert_eq!((s.count, s.p50), (1, 30.0));
        // Ten seconds on with nothing new: no figure, rather than the old one.
        let later = r.figures(t0 + Duration::from_secs(10), RECENT);
        assert_eq!(later, Figures::default());
        // The run's figure still has it.
        assert_eq!(r.report().rtt_presented.unwrap().count, 1);
    }

    #[test]
    fn one_way_between_machines_is_corrected_or_absent() {
        use crate::ping::INPUT;
        use crate::wire::Ping;
        let t0 = Instant::now();
        let mut r = Recorder::default();
        // The sharer's clock is 1.1 s ahead of the viewer's: raw, its frames would arrive
        // 1.07 s before they were captured.
        let ahead = 1_100_000u64;
        let presented = t0 + Duration::from_millis(1);
        r.frame_presented(
            None,
            presented,
            presented,
            Some(5_000_000 + ahead),
            5_030_000,
        );
        assert_eq!(
            r.report().one_way_presented,
            None,
            "raw: dropped as impossible"
        );
        assert_eq!(r.figures(presented, RECENT).one_way, None, "no clock yet");
        // One echo: sent at 4.99 s, at the sharer 5 ms later, back after 10 ms.
        r.input.sent(INPUT, 1, t0);
        let ping = Ping {
            id: 1,
            stream: INPUT,
            echo_await_us: 0,
            sent_at_us: 4_990_000,
            arrived_at_us: 4_995_000 + ahead,
        };
        r.input
            .echoed(ping, t0 + Duration::from_millis(10), 5_000_000);
        let f = r.figures(t0 + Duration::from_millis(20), RECENT);
        let one_way = f.one_way.unwrap();
        assert_eq!(one_way.clock.offset_ms, 1100.0);
        assert_eq!(one_way.clock.bound_ms, 5.0);
        assert!((one_way.summary.p50 - 30.0).abs() < 1e-6);
        assert_eq!(f.input_rtt.unwrap().p50, 10.0);
    }

    #[test]
    fn expires_old_ticks() {
        let t0 = Instant::now();
        let mut r = Recorder::default();
        r.tick_sent(1, t0);
        r.tick_sent(2, t0 + Duration::from_secs(10));
        let late = t0 + Duration::from_secs(11);
        r.frame_presented(Some(1), late, late, None, 0);
        assert!(r.rtt_presented.is_empty());
    }
}
