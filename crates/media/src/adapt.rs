//! Auto-throttle: picks the resolution and frame rate the call can sustain, text first.
//!
//! libwebrtc already adapts the bitrate to the bandwidth estimate, and for screen share it
//! keeps resolution and drops frame rate when squeezed. That isn't enough on its own:
//! - When the budget is too small for the resolution, every frame is blurry.
//! - When the *viewer's* downlink is the bottleneck, the sharer's bandwidth estimate doesn't
//!   see it. Without simulcast the SFU can only drop packets.
//!
//! This controller walks a ladder that halves the frame rate before giving up resolution,
//! because text needs pixels more than it needs 60 fps:
//! 1440p 60 → 1440p 30 → 1080p 30 → 720p 30 → 720p 15.
//! 2160p and native start higher and step down through 1440p (native through 2160p first, when
//! the display is taller than 2160 lines).
//! It steps down after 3 s of trouble and back up after a stretch of calm with headroom. It's a
//! pure state machine fed once a second, so it's tested on traces.
//!
//! It judges the network by the bandwidth estimate, capped by the encoder's max bitrate, and by
//! the encoder's target only while the encoder fills it: a target well under what the encoder
//! could spend means little to send (a static screen), not little bandwidth. Bandwidth signals
//! also wait for someone to watch and for the estimate to ramp up after publishing.

use crate::capture::{capped, Tier};
use crate::netstats::{Limit, NetSnapshot};

/// A budget just under a level's floor (e.g. a cap set exactly at it) isn't trouble.
const FLOOR_TOLERANCE: f64 = 0.9;
/// Trouble has to last this long before stepping down.
const DOWN_AFTER_S: f64 = 3.0;
/// A budget under this share of the floor is a severe drop: act after `SEVERE_AFTER_S`.
const SEVERE_SHARE: f64 = 0.5;
const SEVERE_AFTER_S: f64 = 1.0;
/// Calm with headroom has to last this long before stepping up (doubles after a flap).
const UP_AFTER_S: f64 = 10.0;
const UP_AFTER_MAX_S: f64 = 80.0;
/// Stepping down again within this long of stepping up counts as a flap.
const FLAP_WINDOW_S: f64 = 30.0;
/// Headroom needed to step up: the next level's floor times this.
const UP_HEADROOM: f64 = 1.5;
/// Bandwidth-limited and sending under this share of the level's frame rate means motion is
/// already suffering.
const MIN_FPS_SHARE: f64 = 0.5;
/// Frame rate of the reduced levels.
const REDUCED_FPS: u32 = 30;
const LOWEST_FPS: u32 = 15;
/// Viewer-side distress: loss or frozen time within one second.
const VIEWER_LOSS_PCT: f64 = 5.0;
const VIEWER_FREEZE_MS: f64 = 300.0;
/// Freezes per second that count as distress. libwebrtc's `totalFreezesDuration` stays 0 on
/// the builds we use (seen on Windows), so the count is the signal we can rely on.
const VIEWER_FREEZES: u32 = 2;
/// The bandwidth estimate starts low and ramps up over the first seconds after publishing (to
/// 2.2 Mbps 8 s in, 5.6 Mbps by 18 s, on LiveKit Cloud): a low budget then is no trouble yet.
const RAMP_S: f64 = 10.0;
/// During the ramp, an estimate under this share of its peak so far has really dropped.
const RAMP_DROP_SHARE: f64 = 0.7;
/// Sending at least this share of the encoder's target means the target is what limits it.
const TARGET_FILLED: f64 = 0.85;

/// A resolution tier and frame-rate cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub tier: Tier,
    pub fps: u32,
}

impl Level {
    /// Smallest bitrate (kbit/s) at which this level still shows sharp text while scrolling.
    /// The tier bases are from the synthetic pattern with H.264 (`docs/performance.md`);
    /// VP8 needs about twice. Bitrate grows less than linearly with frame rate.
    fn floor_kbps(self, codec_factor: f64, display: (u32, u32)) -> f64 {
        let base = match self.tier {
            Tier::P720 => 500.0,
            Tier::P1080 => 1000.0,
            Tier::P1440 => 1600.0,
            // On a display shorter than 2160 lines, 2160p is the display's own size.
            Tier::P2160 if display.1 >= 2160 => P2160_FLOOR_KBPS,
            Tier::P2160 | Tier::Native => native_floor_kbps(display),
        };
        base * codec_factor * (f64::from(self.fps) / 60.0).powf(0.75)
    }
}

/// 2160p's floor: 1080p's scaled by pixel count to the power 0.8, the curve 720p, 1080p and
/// 1440p's floors follow (4^0.8 ≈ 3).
const P2160_FLOOR_KBPS: f64 = 3000.0;

/// Native on a display shorter than 2160 lines is 2.5 Mbps. From 2160 lines up it grows from
/// 2160p's floor with the pixel count, so the floors never rise on the way down the ladder.
fn native_floor_kbps(display: (u32, u32)) -> f64 {
    if display.1 < 2160 {
        return 2500.0;
    }
    let pixels = f64::from(display.0) * f64::from(display.1);
    P2160_FLOOR_KBPS * (pixels / (3840.0 * 2160.0)).powf(0.8).max(1.0)
}

impl std::fmt::Display for Level {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lines = match self.tier {
            Tier::P720 => "720p",
            Tier::P1080 => "1080p",
            Tier::P1440 => "1440p",
            Tier::P2160 => "2160p",
            Tier::Native => "native",
        };
        write!(f, "{lines} {} fps", self.fps)
    }
}

/// The levels from best to worst, starting at what the user asked for, on a display of
/// `display` pixels.
pub fn ladder(max: Tier, max_fps: u32, display: (u32, u32)) -> Vec<Level> {
    let mut levels = vec![Level {
        tier: max,
        fps: max_fps,
    }];
    let reduced = max_fps.min(REDUCED_FPS);
    if reduced < max_fps {
        levels.push(Level {
            tier: max,
            fps: reduced,
        });
    }
    let mut tier = max;
    while let Some(lower) = lower(tier, display) {
        tier = lower;
        levels.push(Level { tier, fps: reduced });
    }
    if LOWEST_FPS < reduced {
        levels.push(Level {
            tier,
            fps: LOWEST_FPS,
        });
    }
    levels
}

fn lower(tier: Tier, display: (u32, u32)) -> Option<Tier> {
    match tier {
        Tier::P720 => None,
        Tier::P1080 => Some(Tier::P720),
        Tier::P1440 => Some(Tier::P1080),
        Tier::P2160 => Some(Tier::P1440),
        // On a display up to 2160 lines, 2160p is the display's own size: nothing gained.
        Tier::Native if display.1 > 2160 => Some(Tier::P2160),
        Tier::Native => Some(Tier::P1440),
    }
}

/// A level change and why, for logs and the HUD.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub from: Level,
    pub to: Level,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct Adapter {
    ladder: Vec<Level>,
    /// Index into `ladder`; 0 is the best.
    at: usize,
    codec_factor: f64,
    display: (u32, u32),
    /// The picture size viewers allow (`crate::viewport`): levels larger than this send this.
    limit: Option<(u32, u32)>,
    /// The encoder's max bitrate (kbit/s): the setting's, or the viewer-downlink cap.
    max_kbps: f64,
    /// Whether anyone is in the room to watch. Until told otherwise, someone is.
    watched: bool,
    /// When the first stats came, and the highest estimate since: the start-up ramp.
    started: Option<f64>,
    peak_kbps: f64,
    trouble_since: Option<f64>,
    calm_since: Option<f64>,
    last_up: Option<f64>,
    up_after: f64,
}

impl Adapter {
    /// Starts at `max` tier and `max_fps`, what the user asked for, and never goes above them.
    /// `display` is the captured display's pixel size, which the tiers are computed from.
    /// `codec_factor` scales the bitrate floors (1.0 for H.264 and HEVC, about 2.0 for VP8).
    pub fn new(max: Tier, max_fps: u32, display: (u32, u32), codec_factor: f64) -> Self {
        Self {
            ladder: ladder(max, max_fps, display),
            at: 0,
            codec_factor,
            display,
            limit: None,
            max_kbps: f64::INFINITY,
            watched: true,
            started: None,
            peak_kbps: 0.0,
            trouble_since: None,
            calm_since: None,
            last_up: None,
            up_after: UP_AFTER_S,
        }
    }

    pub fn level(&self) -> Level {
        self.ladder[self.at]
    }

    /// The best level: what the user asked for.
    pub fn top(&self) -> Level {
        self.ladder[0]
    }

    /// The captured size changed (a shared window was resized): recompute the ladder for it,
    /// staying at the current level, or the nearest one below if it no longer exists.
    pub fn set_display(&mut self, display: (u32, u32)) {
        let (top, level) = (self.ladder[0], self.level());
        self.ladder = ladder(top.tier, top.fps, display);
        self.at = self
            .ladder
            .iter()
            .position(|l| *l == level)
            .unwrap_or(self.at.min(self.ladder.len() - 1));
        self.display = display;
    }

    /// Viewers allow at most `limit` pixels (`None`: no limit). Levels larger than that send
    /// that size, so they need only the bitrate of that size, and stepping between two levels
    /// that send the same picture would gain nothing: those steps are skipped.
    pub fn set_limit(&mut self, limit: Option<(u32, u32)>) {
        self.limit = limit;
    }

    /// The encoder may spend at most `kbps`: the budget never counts more than that.
    pub fn set_max_kbps(&mut self, kbps: f64) {
        self.max_kbps = kbps;
    }

    /// Whether anyone is in the room. With nobody watching, bandwidth isn't trouble: stepping
    /// down would only leave the first viewer a worse picture for the first 10 s.
    pub fn set_watched(&mut self, watched: bool) {
        self.watched = watched;
    }

    /// The picture level `i` sends, and its frame rate.
    fn sent(&self, i: usize) -> ((u32, u32), u32) {
        let level = self.ladder[i];
        (capped(level.tier.size(self.display), self.limit), level.fps)
    }

    /// Level `i`'s bitrate floor for the picture it actually sends. Floors grow with the pixel
    /// count to the power 0.8 (the curve the tier floors follow), so a level sent smaller needs
    /// that much less.
    fn floor(&self, i: usize) -> f64 {
        let level = self.ladder[i];
        let full = level.tier.size(self.display);
        let (sent, _) = self.sent(i);
        let pixels = |(w, h): (u32, u32)| f64::from(w) * f64::from(h);
        let share = (pixels(sent) / pixels(full).max(1.0)).min(1.0);
        level.floor_kbps(self.codec_factor, self.display) * share.powf(0.8)
    }

    /// The best level above `self.at` that sends a different picture from it, or `None`.
    fn better(&self) -> Option<usize> {
        let now = self.sent(self.at);
        let mut i = (0..self.at).rev().find(|&i| self.sent(i) != now)?;
        // Of the levels sending that picture, the best.
        while i > 0 && self.sent(i - 1) == self.sent(i) {
            i -= 1;
        }
        Some(i)
    }

    /// Feeds one second of stats: ours (`own`, the publishing connection) and the viewer's,
    /// if it sent any. Returns a change when the level should move.
    pub fn update(
        &mut self,
        t_s: f64,
        own: &NetSnapshot,
        viewer: Option<&NetSnapshot>,
    ) -> Option<Change> {
        let send = own.send.as_ref()?;
        // What the network allows: the bandwidth estimate, within the encoder's max bitrate.
        // The encoder's target alone isn't: min(target, estimate) once read 0.6 Mbps in a real
        // call while the guest saw a 5.3–5.9 Mbps estimate, no limit and no loss, and halved
        // the frame rate for 32 s. Without an estimate, the target is all there is.
        let estimate = match own.bwe_kbps {
            Some(bwe) => bwe,
            None if send.target_kbps > 0.0 => send.target_kbps,
            None => return None,
        };
        let available = estimate.min(self.max_kbps);
        // What the encoder may spend: its target, within that.
        let budget = match send.target_kbps {
            target if target > 0.0 => target.min(available),
            _ => available,
        };
        // A target the encoder fills is a real limit on the picture (in the lab's congested
        // profiles it falls to half the estimate, and the estimate lags). One it doesn't fill
        // says only that there is little to send.
        let filled = send.target_kbps > 0.0 && send.kbps >= send.target_kbps * TARGET_FILLED;
        // Bandwidth signals count once someone watches and the estimate has had time to ramp
        // up after publishing, unless it already fell well below where it got to, or the max
        // bitrate is what limits the budget (a ramp can't lift that).
        let started = *self.started.get_or_insert(t_s);
        let ramping = t_s - started < RAMP_S;
        if ramping {
            self.peak_kbps = self.peak_kbps.max(estimate);
        }
        let dropped = estimate < self.peak_kbps * RAMP_DROP_SHARE;
        let capped = self.max_kbps < estimate;
        let network = self.watched && (!ramping || dropped || capped);
        let level = self.level();
        let floor = self.floor(self.at);
        let recv = viewer.and_then(|v| v.recv.as_ref());

        // On a big drop, go straight to the first level the budget can carry rather than
        // walking down one level every few seconds while the picture stalls.
        let fits = |i: usize| self.floor(i) * FLOOR_TOLERANCE <= budget;
        // One step down is to the next level that sends a different picture.
        let now = self.sent(self.at);
        let mut step_to = (self.at + 1..self.ladder.len())
            .find(|&i| self.sent(i) != now)
            .unwrap_or(self.ladder.len() - 1);
        let short = if filled { budget } else { available } < floor * FLOOR_TOLERANCE;
        let severe = network && short && budget < floor * SEVERE_SHARE;
        let trouble = if send.limit == Limit::Cpu {
            Some("encoder is CPU-limited".to_owned())
        } else if network && short {
            step_to = (self.at + 1..self.ladder.len())
                .find(|&i| fits(i))
                .unwrap_or(self.ladder.len() - 1);
            Some(format!(
                "budget {:.1} Mbps < {:.1} Mbps needed",
                budget / 1000.0,
                floor / 1000.0
            ))
        } else if network
            && send.limit == Limit::Bandwidth
            && send.fps < f64::from(level.fps) * MIN_FPS_SHARE
        {
            Some(format!("bandwidth-limited at {:.0} fps", send.fps))
        } else if let Some(r) = recv.filter(|r| r.loss_pct >= VIEWER_LOSS_PCT) {
            Some(format!("viewer loss {:.1}%", r.loss_pct))
        } else {
            recv.filter(|r| r.freeze_ms >= VIEWER_FREEZE_MS || r.freezes >= VIEWER_FREEZES)
                .map(|r| format!("viewer froze {}x ({:.0} ms)", r.freezes, r.freeze_ms))
        };

        if let Some(reason) = trouble {
            self.calm_since = None;
            let since = *self.trouble_since.get_or_insert(t_s);
            let wait = if severe { SEVERE_AFTER_S } else { DOWN_AFTER_S };
            if t_s - since >= wait && self.at + 1 < self.ladder.len() {
                if self.last_up.is_some_and(|up| t_s - up < FLAP_WINDOW_S) {
                    self.up_after = (self.up_after * 2.0).min(UP_AFTER_MAX_S);
                }
                self.trouble_since = None;
                return Some(self.move_to(step_to.min(self.ladder.len() - 1), reason));
            }
            return None;
        }

        self.trouble_since = None;
        let Some(up) = self.better() else {
            self.calm_since = None;
            return None;
        };
        let viewer_clean = recv.is_none_or(|r| r.loss_pct < 1.0 && r.freezes == 0);
        let needed = self.floor(up) * UP_HEADROOM;
        // The estimate within the max bitrate, so a cap below the estimate (the viewer-downlink
        // cap, or a low setting) doesn't step up into a level it can't carry.
        if !(available >= needed && viewer_clean && send.limit == Limit::None) {
            self.calm_since = None;
            return None;
        }
        let since = *self.calm_since.get_or_insert(t_s);
        if t_s - since >= self.up_after {
            self.calm_since = None;
            self.last_up = Some(t_s);
            return Some(self.move_to(up, format!("{:.1} Mbps available", available / 1000.0)));
        }
        None
    }

    fn move_to(&mut self, at: usize, reason: String) -> Change {
        let from = self.level();
        self.at = at;
        Change {
            from,
            to: self.level(),
            reason,
        }
    }
}

/// Caps the sender's bitrate to what actually reaches the viewer.
///
/// The ladder alone can't help when the viewer's downlink is the bottleneck: the encoder spends
/// whatever target the sharer's own uplink estimate allows, at any frame rate. In the lab, VP8
/// kept sending 4–5 Mbps into a 3 Mbit downlink at 720p 15 fps, and the viewer decoded nothing.
/// A cap at 1.5 Mbps fixed it (`docs/performance.md`). This controller sets the cap from
/// the viewer's goodput when it's losing packets, and lifts it slowly when things are calm.
#[derive(Debug, Clone)]
pub struct BitrateCap {
    max_kbps: f64,
    cap_kbps: Option<f64>,
    trouble_since: Option<f64>,
    calm_since: Option<f64>,
    /// No decisions until this time: a change republishes the track, which takes a moment.
    settle_until: f64,
}

/// Viewer loss that means its downlink is overflowing.
const CAP_LOSS_PCT: f64 = 5.0;
/// Overflowing has to last this long before capping.
const CAP_AFTER_S: f64 = 4.0;
/// The new cap, as a share of what the viewer receives. Halving, like TCP's multiplicative
/// decrease: while the link overflows, goodput includes bursts draining from queues, so a gentle
/// cut leaves keyframes still overflowing (in the lab 2.1 Mbps into 3 Mbit kept losing 20%).
const CAP_SHARE: f64 = 0.5;
const CAP_MIN_KBPS: f64 = 300.0;
/// Calm this long before raising the cap by `CAP_RAISE`.
const CAP_RAISE_AFTER_S: f64 = 30.0;
const CAP_RAISE: f64 = 1.25;
const CAP_SETTLE_S: f64 = 8.0;

impl BitrateCap {
    pub fn new(max_kbps: f64) -> Self {
        Self {
            max_kbps,
            cap_kbps: None,
            trouble_since: None,
            calm_since: None,
            settle_until: 0.0,
        }
    }

    pub fn cap_kbps(&self) -> Option<f64> {
        self.cap_kbps
    }

    /// Returns the new max bitrate (kbit/s) when it should change: a cap, or `max_kbps` when
    /// the cap is lifted.
    pub fn update(
        &mut self,
        t_s: f64,
        own: &NetSnapshot,
        viewer: Option<&NetSnapshot>,
    ) -> Option<f64> {
        let (send, recv) = (own.send.as_ref()?, viewer?.recv.as_ref()?);
        if t_s < self.settle_until {
            return None;
        }
        // We send more than arrives, and the rest is lost: the viewer's downlink overflows.
        let overflowing = recv.loss_pct >= CAP_LOSS_PCT && send.kbps > recv.kbps * 1.1;
        if overflowing {
            self.calm_since = None;
            let since = *self.trouble_since.get_or_insert(t_s);
            let current = self.cap_kbps.unwrap_or(self.max_kbps);
            let new = (recv.kbps * CAP_SHARE).max(CAP_MIN_KBPS);
            if t_s - since >= CAP_AFTER_S && new < current * 0.95 {
                return Some(self.set(t_s, Some(new)));
            }
            return None;
        }
        self.trouble_since = None;
        let cap = self.cap_kbps?;
        if recv.loss_pct >= 1.0 {
            self.calm_since = None;
            return None;
        }
        let since = *self.calm_since.get_or_insert(t_s);
        if t_s - since < CAP_RAISE_AFTER_S {
            return None;
        }
        let raised = cap * CAP_RAISE;
        Some(self.set(t_s, (raised < self.max_kbps).then_some(raised)))
    }

    fn set(&mut self, t_s: f64, cap: Option<f64>) -> f64 {
        self.cap_kbps = cap;
        self.trouble_since = None;
        self.calm_since = None;
        self.settle_until = t_s + CAP_SETTLE_S;
        cap.unwrap_or(self.max_kbps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::netstats::{RecvStats, SendStats};

    fn own(target_kbps: f64, bwe_kbps: f64, fps: f64, limit: Limit) -> NetSnapshot {
        NetSnapshot {
            bwe_kbps: Some(bwe_kbps),
            send: Some(SendStats {
                target_kbps,
                fps,
                limit,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// The same, with the encoder sending `kbps`.
    fn sending(mut snap: NetSnapshot, kbps: f64) -> NetSnapshot {
        snap.send.as_mut().unwrap().kbps = kbps;
        snap
    }

    fn good() -> NetSnapshot {
        own(8000.0, 9000.0, 60.0, Limit::None)
    }

    fn viewer(loss_pct: f64, freezes: u32) -> NetSnapshot {
        NetSnapshot {
            recv: Some(RecvStats {
                loss_pct,
                freezes,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn l(tier: Tier, fps: u32) -> Level {
        Level { tier, fps }
    }

    const RETINA_14: (u32, u32) = (3024, 1964);
    const UHD: (u32, u32) = (3840, 2160);
    const FIVE_K: (u32, u32) = (5120, 2880);

    /// An adapter on this Mac's display, past the start-up ramp.
    fn adapter(max: Tier, max_fps: u32, codec_factor: f64) -> Adapter {
        warm(Adapter::new(max, max_fps, RETINA_14, codec_factor))
    }

    /// Past the first seconds after publishing, so traces from t = 0 judge the network as
    /// they would in the middle of a call. The start-up tests use a fresh adapter instead.
    fn warm(mut a: Adapter) -> Adapter {
        a.started = Some(-RAMP_S);
        a
    }

    #[test]
    fn ladder_from_2160_steps_through_1440() {
        let below_1440 = [l(Tier::P1080, 30), l(Tier::P720, 30), l(Tier::P720, 15)];
        let from_2160 = [l(Tier::P2160, 60), l(Tier::P2160, 30), l(Tier::P1440, 30)];
        for display in [RETINA_14, UHD, FIVE_K] {
            assert_eq!(
                ladder(Tier::P2160, 60, display),
                [&from_2160[..], &below_1440[..]].concat(),
                "{display:?}"
            );
        }
    }

    #[test]
    fn a_new_display_size_keeps_the_level() {
        let mut a = Adapter::new(Tier::Native, 60, (1508, 1046), 1.0);
        a.at = 1;
        let level = a.level();
        a.set_display((1800, 1264));
        assert_eq!(a.level(), level);
        assert_eq!(a.display, (1800, 1264));
    }

    #[test]
    fn native_steps_to_2160_only_on_taller_displays() {
        let tail = [
            l(Tier::P1440, 30),
            l(Tier::P1080, 30),
            l(Tier::P720, 30),
            l(Tier::P720, 15),
        ];
        let native = [l(Tier::Native, 60), l(Tier::Native, 30)];
        // Up to 2160 lines, 2160p would be the same size as native.
        for display in [RETINA_14, UHD] {
            assert_eq!(
                ladder(Tier::Native, 60, display),
                [&native[..], &tail[..]].concat(),
                "{display:?}"
            );
        }
        assert_eq!(
            ladder(Tier::Native, 60, FIVE_K),
            [&native[..], &[l(Tier::P2160, 30)], &tail[..]].concat()
        );
    }

    #[test]
    fn floors_never_rise_down_the_ladder() {
        for display in [RETINA_14, UHD, FIVE_K, (6016, 3384), (1920, 1080)] {
            for max in [Tier::P1440, Tier::P2160, Tier::Native] {
                let floors: Vec<f64> = ladder(max, 60, display)
                    .iter()
                    .map(|level| level.floor_kbps(1.0, display))
                    .collect();
                assert!(
                    floors.windows(2).all(|w| w[0] >= w[1]),
                    "{max:?} on {display:?}: {floors:?}"
                );
            }
        }
    }

    #[test]
    fn floors_for_4k_and_taller() {
        assert_eq!(l(Tier::P2160, 60).floor_kbps(1.0, UHD), 3000.0);
        assert_eq!(l(Tier::Native, 60).floor_kbps(1.0, RETINA_14), 2500.0);
        assert_eq!(l(Tier::Native, 60).floor_kbps(1.0, UHD), 3000.0);
        // 2160p on this Mac is the display's own size, and costs the same.
        assert_eq!(l(Tier::P2160, 60).floor_kbps(1.0, RETINA_14), 2500.0);
        let five_k = l(Tier::Native, 60).floor_kbps(1.0, FIVE_K);
        assert!((4700.0..4800.0).contains(&five_k), "{five_k}");
        assert_eq!(l(Tier::P2160, 30).to_string(), "2160p 30 fps");
    }

    #[test]
    fn squeezed_4k_drops_frame_rate_then_to_1440() {
        let mut a = warm(Adapter::new(Tier::P2160, 60, UHD, 1.0));
        // 2.2 Mbps: under 2160p 60's floor (3.0), enough for 2160p 30 (~1.8).
        let squeezed = own(2200.0, 2300.0, 40.0, Limit::Bandwidth);
        assert_eq!(
            run(&mut a, 0, 4, &squeezed, None),
            vec![(3, l(Tier::P2160, 30))]
        );
        // 1.2 Mbps: under 2160p 30's floor, enough for 1440p 30 (~0.95).
        let less = own(1200.0, 1300.0, 25.0, Limit::Bandwidth);
        assert_eq!(
            run(&mut a, 4, 4, &less, None),
            vec![(7, l(Tier::P1440, 30))]
        );
    }

    /// Runs one snapshot per second from `t0`, returning the changes with their times.
    fn run(
        a: &mut Adapter,
        t0: u32,
        secs: u32,
        own: &NetSnapshot,
        v: Option<&NetSnapshot>,
    ) -> Vec<(u32, Level)> {
        (t0..t0 + secs)
            .filter_map(|t| a.update(f64::from(t), own, v).map(|c| (t, c.to)))
            .collect()
    }

    #[test]
    fn ladder_drops_frame_rate_before_resolution() {
        assert_eq!(
            ladder(Tier::P1440, 60, RETINA_14),
            vec![
                l(Tier::P1440, 60),
                l(Tier::P1440, 30),
                l(Tier::P1080, 30),
                l(Tier::P720, 30),
                l(Tier::P720, 15),
            ]
        );
        assert_eq!(
            ladder(Tier::P720, 30, RETINA_14),
            vec![l(Tier::P720, 30), l(Tier::P720, 15)]
        );
        assert_eq!(ladder(Tier::P720, 15, RETINA_14), vec![l(Tier::P720, 15)]);
    }

    #[test]
    fn steady_good_network_stays_put() {
        let mut a = adapter(Tier::P1440, 60, 1.0);
        assert!(run(&mut a, 0, 120, &good(), None).is_empty());
        assert_eq!(a.level(), l(Tier::P1440, 60));
    }

    #[test]
    fn bandwidth_drop_halves_frame_rate_first_and_recovers() {
        let mut a = adapter(Tier::P1440, 60, 1.0);
        // 1.2 Mbps is below 1440p 60's floor but enough for 1440p 30: text stays sharp.
        let squeezed = own(1200.0, 1300.0, 40.0, Limit::Bandwidth);
        assert_eq!(
            run(&mut a, 0, 10, &squeezed, None),
            vec![(3, l(Tier::P1440, 30))]
        );
        let ups = run(&mut a, 10, 15, &good(), None);
        assert_eq!(ups, vec![(20, l(Tier::P1440, 60))]);
    }

    #[test]
    fn severe_drop_jumps_to_a_level_that_fits() {
        let mut a = adapter(Tier::P1440, 60, 1.0);
        // 0.35 Mbps: only 720p fits, at 30 fps (floor ~0.3).
        let starved = own(350.0, 400.0, 10.0, Limit::Bandwidth);
        let downs = run(&mut a, 0, 12, &starved, None);
        assert_eq!(
            downs[0],
            (1, l(Tier::P720, 30)),
            "severe: one jump after 1 s, not three steps"
        );
        // Still bandwidth-limited at a third of the frame rate: one more step.
        assert_eq!(downs[1..], [(5, l(Tier::P720, 15))]);
    }

    #[test]
    fn nothing_fits_goes_to_the_bottom_fast() {
        let mut a = adapter(Tier::P1440, 60, 1.0);
        let starved = own(50.0, 60.0, 5.0, Limit::Bandwidth);
        // Under half the floor is severe: one second, not three.
        assert_eq!(
            run(&mut a, 0, 5, &starved, None),
            vec![(1, l(Tier::P720, 15))]
        );
    }

    #[test]
    fn other_trouble_steps_one_level() {
        // Viewer loss says nothing about how far to go: one level at a time.
        let mut a = adapter(Tier::P1440, 60, 1.0);
        let changes = run(&mut a, 0, 4, &good(), Some(&viewer(9.0, 0)));
        assert_eq!(changes, vec![(3, l(Tier::P1440, 30))]);
    }

    #[test]
    fn short_blips_are_ignored() {
        let mut a = adapter(Tier::P1080, 60, 1.0);
        let squeezed = own(500.0, 600.0, 20.0, Limit::Bandwidth);
        for t in 0..60 {
            let s = if t % 4 == 0 { &squeezed } else { &good() };
            assert_eq!(a.update(f64::from(t), s, None), None, "t={t}");
        }
    }

    #[test]
    fn cpu_limit_steps_down() {
        let mut a = adapter(Tier::Native, 60, 1.0);
        let cpu = own(9000.0, 9000.0, 25.0, Limit::Cpu);
        assert_eq!(
            run(&mut a, 0, 5, &cpu, None),
            vec![(3, l(Tier::Native, 30))]
        );
    }

    #[test]
    fn viewer_distress_steps_down_even_with_good_uplink() {
        // The viewer's downlink is the bottleneck: our own estimate looks fine.
        let mut a = adapter(Tier::P1440, 60, 1.0);
        let lossy = viewer(8.0, 0);
        assert_eq!(
            run(&mut a, 0, 8, &good(), Some(&lossy)),
            vec![(3, l(Tier::P1440, 30)), (7, l(Tier::P1080, 30))]
        );
    }

    #[test]
    fn repeated_freezes_count_even_without_duration() {
        let mut a = adapter(Tier::P1080, 60, 1.0);
        let freezing = viewer(0.0, 2);
        assert_eq!(
            run(&mut a, 0, 5, &good(), Some(&freezing)),
            vec![(3, l(Tier::P1080, 30))]
        );
        // One freeze now and then (scrolling after a pause) is not distress.
        let mut a = adapter(Tier::P1080, 60, 1.0);
        assert!(run(&mut a, 0, 30, &good(), Some(&viewer(0.0, 1))).is_empty());
    }

    #[test]
    fn does_not_step_up_while_viewer_struggles() {
        let mut a = adapter(Tier::P1440, 60, 1.0);
        run(
            &mut a,
            0,
            4,
            &own(1200.0, 1300.0, 30.0, Limit::Bandwidth),
            None,
        );
        assert_eq!(a.level(), l(Tier::P1440, 30));
        assert!(run(&mut a, 4, 60, &good(), Some(&viewer(2.0, 0))).is_empty());
    }

    #[test]
    fn never_exceeds_requested_level() {
        let mut a = adapter(Tier::P1080, 30, 1.0);
        assert!(run(&mut a, 0, 120, &good(), None).is_empty());
        assert_eq!(a.level(), l(Tier::P1080, 30));
    }

    #[test]
    fn flapping_backs_off() {
        let mut a = adapter(Tier::P1440, 60, 1.0);
        let squeezed = own(1200.0, 1300.0, 30.0, Limit::Bandwidth);
        let (down, up) = (l(Tier::P1440, 30), l(Tier::P1440, 60));
        assert_eq!(run(&mut a, 0, 4, &squeezed, None), vec![(3, down)]);
        assert_eq!(run(&mut a, 4, 11, &good(), None), vec![(14, up)]);
        // Squeezed again soon after: down, and the next step up waits twice as long.
        assert_eq!(run(&mut a, 15, 4, &squeezed, None), vec![(18, down)]);
        assert_eq!(
            run(&mut a, 19, 30, &good(), None),
            vec![(39, up)],
            "20 s, not 10"
        );
    }

    #[test]
    fn a_smaller_picture_needs_less_bitrate() {
        // 4K setting, 1.2 Mbps: not enough for 2160p, plenty for the 1080p picture a viewer
        // with a 1080p viewport takes.
        let squeezed = own(1200.0, 1300.0, 40.0, Limit::Bandwidth);
        let mut full = warm(Adapter::new(Tier::P2160, 60, UHD, 1.0));
        assert!(!run(&mut full, 0, 10, &squeezed, None).is_empty());
        let mut fitted = warm(Adapter::new(Tier::P2160, 60, UHD, 1.0));
        fitted.set_limit(Some((1920, 1080)));
        assert!(run(&mut fitted, 0, 10, &squeezed, None).is_empty());
        // The floor is 1080p's, give or take the curve.
        let floor = fitted.floor(0);
        assert!((950.0..1050.0).contains(&floor), "{floor}");
    }

    #[test]
    fn steps_that_send_the_same_picture_are_skipped() {
        // 4K setting, 720p viewport: 2160p 30, 1440p 30, 1080p 30 and 720p 30 all send
        // 1280x720 at 30 fps. CPU trouble goes from 60 fps straight to 15, not through three
        // steps that change nothing.
        let mut a = warm(Adapter::new(Tier::P2160, 60, UHD, 1.0));
        a.set_limit(Some((1280, 720)));
        let cpu = own(9000.0, 9000.0, 25.0, Limit::Cpu);
        assert_eq!(
            run(&mut a, 0, 8, &cpu, None),
            vec![(3, l(Tier::P2160, 30)), (7, l(Tier::P720, 15))]
        );
        // And back up: to the best level sending 1280x720 at 30 fps, then to 60 fps.
        assert_eq!(
            run(&mut a, 8, 30, &good(), None),
            vec![(18, l(Tier::P2160, 30)), (29, l(Tier::P2160, 60))]
        );
    }

    #[test]
    fn no_limit_changes_nothing() {
        let mut with = adapter(Tier::P1440, 60, 1.0);
        with.set_limit(None);
        let mut without = adapter(Tier::P1440, 60, 1.0);
        let squeezed = own(1200.0, 1300.0, 40.0, Limit::Bandwidth);
        assert_eq!(
            run(&mut with, 0, 30, &squeezed, None),
            run(&mut without, 0, 30, &squeezed, None)
        );
        // A limit at or above the setting's size changes nothing either.
        let mut above = adapter(Tier::P1440, 60, 1.0);
        above.set_limit(Some(RETINA_14));
        let mut plain = adapter(Tier::P1440, 60, 1.0);
        assert_eq!(
            run(&mut above, 0, 30, &squeezed, None),
            run(&mut plain, 0, 30, &squeezed, None)
        );
    }

    #[test]
    fn vp8_needs_more_bitrate() {
        let mut h264 = adapter(Tier::P1080, 60, 1.0);
        let mut vp8 = adapter(Tier::P1080, 60, 2.0);
        let budget = own(1500.0, 1600.0, 50.0, Limit::None);
        assert!(run(&mut h264, 0, 10, &budget, None).is_empty());
        assert_eq!(
            run(&mut vp8, 0, 10, &budget, None),
            vec![(3, l(Tier::P1080, 30))]
        );
    }

    #[test]
    fn static_screen_low_fps_is_not_trouble() {
        // SCK sends few frames on a static screen; with no limit reported that's fine.
        let mut a = adapter(Tier::P1440, 60, 1.0);
        let idle = own(8000.0, 9000.0, 4.0, Limit::None);
        assert!(run(&mut a, 0, 60, &idle, None).is_empty());
    }

    /// The call of 27 November, 15:23:20Z: 2160p 60 on a 3024x1964 Mac, sending 1456x948 to
    /// a guest's 1824x950 viewport, a mostly static screen. The budget, min(target, estimate),
    /// read 0.6 Mbps while the guest saw a 5.3–5.9 Mbps estimate, no limit, no loss and no
    /// freezes; here the target is the low one. It went to 30 fps for 32 s.
    fn low_target_call() -> Adapter {
        let mut a = warm(Adapter::new(Tier::P2160, 60, RETINA_14, 1.0));
        a.set_limit(Some((1456, 948)));
        let floor = a.floor(0);
        assert!(
            (750.0..850.0).contains(&floor),
            "logged as 0.8 Mbps: {floor}"
        );
        a
    }

    #[test]
    fn a_low_target_with_estimate_headroom_is_not_trouble() {
        let mut a = low_target_call();
        let idle = sending(own(600.0, 5600.0, 24.0, Limit::None), 350.0);
        assert!(run(&mut a, 0, 120, &idle, Some(&viewer(0.0, 0))).is_empty());
        assert_eq!(a.level(), l(Tier::P2160, 60));
    }

    #[test]
    fn a_real_drop_in_the_estimate_still_steps_down_as_fast() {
        // The estimate itself falls to 0.6 Mbps: 3 s, as before.
        let mut a = low_target_call();
        let dropped = own(600.0, 650.0, 40.0, Limit::Bandwidth);
        assert_eq!(
            run(&mut a, 0, 5, &dropped, Some(&viewer(0.0, 0))),
            vec![(3, l(Tier::P2160, 30))]
        );
    }

    #[test]
    fn viewer_distress_still_counts_with_a_low_target() {
        let idle = own(600.0, 5600.0, 24.0, Limit::None);
        for distress in [viewer(8.0, 0), viewer(0.0, 3)] {
            let mut a = low_target_call();
            assert_eq!(
                run(&mut a, 0, 4, &idle, Some(&distress)),
                vec![(3, l(Tier::P2160, 30))]
            );
        }
        let mut a = low_target_call();
        let cpu = own(600.0, 5600.0, 24.0, Limit::Cpu);
        assert_eq!(run(&mut a, 0, 4, &cpu, None), vec![(3, l(Tier::P2160, 30))]);
    }

    #[test]
    fn a_filled_target_under_the_floor_still_counts() {
        // The lab's 3 Mbit sharer uplink (VP8): the estimate says 2.5 Mbps, but the encoder's
        // target has fallen to 1.6 and it sends all of that. Stepping down, as before.
        let mut a = adapter(Tier::P1080, 60, 2.0);
        let squeezed = sending(own(1600.0, 2500.0, 8.0, Limit::None), 1550.0);
        assert_eq!(
            run(&mut a, 0, 4, &squeezed, Some(&viewer(0.0, 1))),
            vec![(3, l(Tier::P1080, 30))]
        );
    }

    #[test]
    fn a_drop_jumps_as_far_as_the_target_says() {
        // The lab's drop to 1.5 Mbit (VP8): one second later the estimate reads 1.2 Mbps and
        // lags; the target, 0.4, is what the encoder gets. Severe, so 1 s, to what 0.4 carries.
        let mut a = adapter(Tier::P1080, 60, 2.0);
        let dropped = sending(own(396.0, 1205.0, 4.0, Limit::None), 400.0);
        assert_eq!(
            run(&mut a, 0, 3, &dropped, Some(&viewer(0.0, 0))),
            vec![(1, l(Tier::P720, 15))]
        );
    }

    /// The first seconds after publishing, as on 27 November at 15:21:00Z: the estimate ramps
    /// up from 0.3 Mbps, the encoder's target behind it, and libwebrtc drops frames until it
    /// passes 2160p's floor.
    fn ramp(t: u32) -> NetSnapshot {
        const RAMP: [f64; 12] = [
            300.0, 600.0, 1000.0, 1000.0, 1500.0, 1800.0, 2200.0, 2600.0, 3000.0, 4000.0, 5000.0,
            5600.0,
        ];
        let bwe = RAMP[(t as usize).min(RAMP.len() - 1)];
        if bwe < 2500.0 {
            own(bwe * 0.9, bwe, 20.0, Limit::Bandwidth)
        } else {
            own(bwe * 0.9, bwe, 60.0, Limit::None)
        }
    }

    fn run_trace(
        a: &mut Adapter,
        secs: u32,
        own: impl Fn(u32) -> NetSnapshot,
        v: Option<&NetSnapshot>,
    ) -> Vec<(u32, Level)> {
        (0..secs)
            .filter_map(|t| a.update(f64::from(t), &own(t), v).map(|c| (t, c.to)))
            .collect()
    }

    #[test]
    fn nobody_watching_is_no_bandwidth_trouble() {
        // Logged then: "2160p 60 fps → 1440p 30 fps: budget 1.0 Mbps < 2.5 Mbps needed", 5 s
        // after publishing, with nobody else in the room, and back up 13 s later.
        let mut a = Adapter::new(Tier::P2160, 60, RETINA_14, 1.0);
        a.set_watched(false);
        assert!(run_trace(&mut a, 40, ramp, None).is_empty());
        // Squeezed for real, still nobody there: nothing.
        let squeezed = own(900.0, 1000.0, 20.0, Limit::Bandwidth);
        assert!(run(&mut a, 40, 30, &squeezed, None).is_empty());
        // Someone joins: now it counts, 1 s for a severe squeeze as always.
        a.set_watched(true);
        assert_eq!(
            run(&mut a, 70, 3, &squeezed, Some(&viewer(0.0, 0))),
            vec![(71, l(Tier::P1440, 30))]
        );
    }

    #[test]
    fn nobody_watching_still_steps_down_for_cpu() {
        let mut a = adapter(Tier::Native, 60, 1.0);
        a.set_watched(false);
        let cpu = own(9000.0, 9000.0, 25.0, Limit::Cpu);
        assert_eq!(
            run(&mut a, 0, 5, &cpu, None),
            vec![(3, l(Tier::Native, 30))]
        );
    }

    #[test]
    fn the_ramp_after_publishing_is_not_trouble() {
        // The same ramp with a viewer already waiting.
        let mut a = Adapter::new(Tier::P2160, 60, RETINA_14, 1.0);
        assert!(run_trace(&mut a, 40, ramp, Some(&viewer(0.0, 0))).is_empty());
        assert_eq!(a.level(), l(Tier::P2160, 60));
    }

    #[test]
    fn a_ramp_that_stays_low_counts_once_it_had_time() {
        // A 1 Mbps uplink from the start: the estimate gets to 1.0 and stays there. Severe
        // (under half of 2.5), so 1 s once the 10 s ramp is over.
        let mut a = Adapter::new(Tier::P2160, 60, RETINA_14, 1.0);
        let low = |t: u32| ramp(t.min(3));
        assert_eq!(
            run_trace(&mut a, 13, low, Some(&viewer(0.0, 0))),
            vec![(11, l(Tier::P1440, 30))]
        );
    }

    #[test]
    fn a_drop_during_the_ramp_counts_at_once() {
        // Up to 5 Mbps, then down to 0.6: that's a drop, not a ramp.
        let mut a = Adapter::new(Tier::P2160, 60, RETINA_14, 1.0);
        let trace = |t: u32| {
            if t < 4 {
                own(4500.0, 5000.0, 60.0, Limit::None)
            } else {
                own(550.0, 600.0, 20.0, Limit::Bandwidth)
            }
        };
        let changes = run_trace(&mut a, 8, trace, Some(&viewer(0.0, 0)));
        assert_eq!(changes[0], (5, l(Tier::P1080, 30)), "{changes:?}");
    }

    #[test]
    fn a_low_max_bitrate_counts_during_the_ramp() {
        // `--bitrate-kbps 800` at 1080p 60 (floor 1.0): the ramp can't lift that, so 3 s.
        let mut a = Adapter::new(Tier::P1080, 60, RETINA_14, 1.0);
        a.set_max_kbps(800.0);
        let capped = own(800.0, 1700.0, 60.0, Limit::None);
        assert_eq!(
            run(&mut a, 0, 60, &capped, Some(&viewer(0.0, 0))),
            vec![(3, l(Tier::P1080, 30))]
        );
    }

    #[test]
    fn the_max_bitrate_caps_the_budget_both_ways() {
        // Capped at 1.3 Mbps (the viewer's downlink, or a low setting) under a 9 Mbps estimate:
        // down to a level the cap carries, and no step back up into one it doesn't.
        let mut a = adapter(Tier::P1440, 60, 1.0);
        a.set_max_kbps(1300.0);
        let capped = own(1300.0, 9000.0, 40.0, Limit::None);
        assert_eq!(
            run(&mut a, 0, 120, &capped, None),
            vec![(3, l(Tier::P1440, 30))]
        );
        // The cap lifted: back up after the usual calm.
        a.set_max_kbps(8000.0);
        assert_eq!(
            run(&mut a, 120, 12, &good(), None),
            vec![(130, l(Tier::P1440, 60))]
        );
    }

    #[test]
    fn no_send_stats_no_decision() {
        let mut a = adapter(Tier::P1440, 60, 1.0);
        assert_eq!(a.update(0.0, &NetSnapshot::default(), None), None);
    }

    #[test]
    fn level_floors_follow_tier_and_frame_rate() {
        let f = |t, fps| l(t, fps).floor_kbps(1.0, RETINA_14);
        assert!(f(Tier::P1440, 30) < f(Tier::P1440, 60));
        assert!(f(Tier::P1080, 30) < f(Tier::P1440, 30));
        assert!(f(Tier::P720, 15) < f(Tier::P720, 30));
        assert_eq!(l(Tier::P1080, 30).to_string(), "1080p 30 fps");
    }

    fn flows(send_kbps: f64, recv_kbps: f64, loss_pct: f64) -> (NetSnapshot, NetSnapshot) {
        let own = NetSnapshot {
            send: Some(SendStats {
                kbps: send_kbps,
                ..Default::default()
            }),
            ..Default::default()
        };
        let viewer = NetSnapshot {
            recv: Some(RecvStats {
                kbps: recv_kbps,
                loss_pct,
                ..Default::default()
            }),
            ..Default::default()
        };
        (own, viewer)
    }

    fn cap_run(
        c: &mut BitrateCap,
        t0: u32,
        secs: u32,
        f: &(NetSnapshot, NetSnapshot),
    ) -> Vec<(u32, f64)> {
        (t0..t0 + secs)
            .filter_map(|t| c.update(f64::from(t), &f.0, Some(&f.1)).map(|k| (t, k)))
            .collect()
    }

    #[test]
    fn caps_to_viewer_goodput_when_its_downlink_overflows() {
        let mut c = BitrateCap::new(5000.0);
        // Sending 4.5 Mbps, 2.8 Mbps arrives, 40% lost: like the lab's hotel profile.
        let changes = cap_run(&mut c, 0, 6, &flows(4500.0, 2800.0, 40.0));
        assert_eq!(changes, vec![(4, 1400.0)]);
        assert_eq!(c.cap_kbps(), Some(1400.0));
    }

    #[test]
    fn loss_without_overflow_is_not_a_bandwidth_problem() {
        // Random loss on a link with room: everything we send arrives (minus the loss).
        let mut c = BitrateCap::new(5000.0);
        assert!(cap_run(&mut c, 0, 60, &flows(1000.0, 980.0, 6.0)).is_empty());
    }

    #[test]
    fn waits_for_the_republish_to_settle_then_caps_further() {
        let mut c = BitrateCap::new(5000.0);
        let bad = flows(4500.0, 2800.0, 40.0);
        assert_eq!(cap_run(&mut c, 0, 6, &bad), vec![(4, 1400.0)]);
        // Still overflowing at the new cap: nothing until settled (t=12), then 4 s more.
        let still = flows(1400.0, 1000.0, 30.0);
        assert_eq!(cap_run(&mut c, 6, 12, &still), vec![(16, 500.0)]);
    }

    #[test]
    fn lifts_the_cap_slowly_when_calm() {
        let mut c = BitrateCap::new(5000.0);
        cap_run(&mut c, 0, 6, &flows(4500.0, 2800.0, 40.0));
        let calm = flows(2000.0, 2000.0, 0.0);
        let ups: Vec<f64> = cap_run(&mut c, 6, 400, &calm)
            .into_iter()
            .map(|u| u.1)
            .collect();
        // ×1.25 per 30 calm seconds until a raise passes the max, which lifts the cap.
        assert_eq!(
            ups,
            vec![1750.0, 2187.5, 2734.375, 3417.96875, 4272.4609375, 5000.0]
        );
        assert_eq!(c.cap_kbps(), None);
    }

    #[test]
    fn never_caps_below_the_minimum() {
        let mut c = BitrateCap::new(5000.0);
        let changes = cap_run(&mut c, 0, 6, &flows(1000.0, 100.0, 80.0));
        assert_eq!(changes, vec![(4, CAP_MIN_KBPS)]);
    }

    #[test]
    fn no_viewer_stats_no_cap() {
        let mut c = BitrateCap::new(5000.0);
        let own = flows(4500.0, 0.0, 0.0).0;
        assert_eq!(c.update(10.0, &own, None), None);
    }
}
