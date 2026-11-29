//! Viewer: subscribes to the screen track, decodes frames, and sends latency ticks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use livekit::prelude::*;
use livekit::webrtc::video_frame::{I420Buffer, VideoBuffer};
use livekit::webrtc::video_stream::native::NativeVideoStream;

use crate::audio;
use crate::latency::{Recorder, RECENT};
use crate::link::{self, ControlLink};
use crate::netstats::{Board, Poller, Side};
use crate::pattern::{self, fast_scrolling};
use crate::ping;
use crate::quality::{self, Plane, Snapshots};
use crate::{marker, wire};

const STATS_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct ViewConfig {
    pub url: String,
    pub token: String,
    pub tick_interval: Duration,
    /// Poll WebRTC stats for the HUD.
    pub net_stats: bool,
    /// Score decoded frames against the synthetic pattern (`share --capture pattern`).
    pub measure_quality: bool,
    /// Measure the data-packet path input takes (the sharer echoes pings).
    pub measure_input: bool,
    /// Listen for the markers in the sharer's synthetic voice (`share --audio pattern`).
    pub measure_audio: bool,
    pub snapshots: Option<Snapshots>,
    /// What to send as the viewer's voice: nothing, or the mic (which also plays the sharer's
    /// voice on the speakers).
    pub audio: audio::AudioMode,
    pub voice: audio::VoiceOptions,
}

/// A decoded frame ready to render.
pub struct DecodedFrame {
    pub i420: I420Buffer,
    /// The latest tick the sharer had when it sent this frame: from the frame's metadata, or
    /// from a marker painted into the picture (`share --markers`).
    pub marker: Option<u32>,
    /// The picture itself carried a latency marker.
    pub marker_in_picture: bool,
    pub decoded_at: Instant,
    /// Sharer's wall-clock capture time, carried in the RTP packet trailer.
    pub captured_at_us: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum ViewError {
    #[error(transparent)]
    Room(#[from] RoomError),
    #[error("voice: {0}")]
    Voice(audio::VoiceError),
}

/// Connects and delivers decoded frames to `on_frame` until `shutdown` resolves. With a
/// `control` link, remote-control messages go to and from the sharer through it.
pub async fn run(
    config: ViewConfig,
    recorder: Arc<Mutex<Recorder>>,
    board: Arc<Mutex<Board>>,
    voice_state: Arc<audio::VoiceState>,
    control: Option<ControlLink>,
    on_frame: impl Fn(DecodedFrame) + Send + Sync + 'static,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<(), ViewError> {
    if let Err(e) = livekit::webrtc::enable_zero_playout_delay() {
        tracing::warn!("zero playout delay not enabled: {e}");
    }
    let (room, mut events) =
        Room::connect(&config.url, &config.token, RoomOptions::default()).await?;
    tracing::info!(room = %room.name(), "connected as viewer");
    // Only the sharer's voice carries markers, so the viewer's has no ticks to follow.
    let voice = audio::start(
        &room,
        &config.audio,
        config.voice,
        Arc::new(audio::TickSlot::default()),
    )
    .await
    .map_err(ViewError::Voice)?;
    let mut voice = audio::Session::new(voice, voice_state.clone());

    let link_tasks = control.map(|c| link::start(&room, c));
    let on_frame = Arc::new(on_frame);
    let ticker = tokio::spawn(send_ticks(
        room.local_participant(),
        recorder.clone(),
        config.tick_interval,
    ));
    // Without --measure-input, a ping twice a second still gives the input figure and the
    // clock offset that corrects the one-way figure.
    let pingers = if config.measure_input {
        ping::start_probe(room.local_participant(), room.subscribe(), recorder.clone())
    } else {
        ping::start_light(room.local_participant(), room.subscribe(), recorder.clone())
    };

    let started = Instant::now();
    let mut poller = Poller::new(Side::Subscriber);
    let mut stats_timer = tokio::time::interval(STATS_EVERY);
    let mut device_timer = tokio::time::interval(audio::DEVICE_CHECK_EVERY);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => break,
            _ = voice_state.changed() => {
                voice.apply_mute();
                voice.apply_devices();
            }
            _ = device_timer.tick() => voice.check_devices(),
            _ = stats_timer.tick(), if config.net_stats => {
                if let Some(mut snap) = poller.poll(&room).await {
                    let figures = recorder.lock().unwrap().figures(Instant::now(), RECENT);
                    snap.screen_rtt_ms = figures.screen_rtt.map(|s| s.p50);
                    snap.input_rtt_ms = figures.input_rtt.map(|s| s.p50);
                    // The sharer's auto-throttle needs to know how the video arrives here.
                    let packet = DataPacket {
                        payload: wire::encode_stats(&snap),
                        topic: Some(wire::STATS_TOPIC.into()),
                        reliable: true,
                        ..Default::default()
                    };
                    let _ = room.local_participant().publish_data(packet).await;
                    board.lock().unwrap().local_update(started.elapsed().as_secs_f64(), snap);
                }
            }
            event = events.recv() => {
                if let Some(muted) = event.as_ref().and_then(|e| voice.on_event(e)) {
                    tracing::info!(muted, "the sharer's voice");
                    recorder.lock().unwrap().audio.remote_muted(muted, Instant::now());
                    poller.remote_muted(muted);
                }
                match event {
                    Some(RoomEvent::TrackSubscribed { track: RemoteTrack::Video(track), participant, .. }) => {
                        tracing::info!(from = %participant.identity(), "video track subscribed");
                        // Creating the timing stream installs the packet-trailer handler, which
                        // is what delivers the sharer's capture timestamp with each frame.
                        let _timing = track.subscribe_timing_events();
                        let stream = NativeVideoStream::new(track.rtc_track());
                        let probe = config
                            .measure_quality
                            .then(|| QualityProbe::start(recorder.clone()));
                        tokio::spawn(receive_frames(
                            stream,
                            on_frame.clone(),
                            probe,
                            config.snapshots.clone(),
                        ));
                    }
                    Some(RoomEvent::TrackSubscribed { track: RemoteTrack::Audio(track), participant, .. }) => {
                        tracing::info!(from = %participant.identity(), "audio track subscribed");
                        if config.measure_audio {
                            tokio::spawn(audio::measure(track, recorder.clone()));
                        }
                    }
                    Some(RoomEvent::DataReceived { payload, topic, .. })
                        if topic.as_deref() == Some(wire::STATS_TOPIC) =>
                    {
                        if let Some(snap) = wire::decode_stats(&payload) {
                            board.lock().unwrap().remote = Some(snap);
                        }
                    }
                    Some(RoomEvent::DataReceived { payload, topic, .. })
                        if topic.as_deref() == Some(wire::AUDIO_TOPIC) =>
                    {
                        if let Some((id, at_us)) = wire::decode_audio_mark(&payload) {
                            recorder.lock().unwrap().audio.emitted(id, at_us);
                        }
                    }
                    Some(RoomEvent::Disconnected { reason }) => {
                        tracing::warn!(?reason, "disconnected");
                        break;
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        }
    }

    ticker.abort();
    pingers.iter().for_each(|task| task.abort());
    link_tasks.iter().flatten().for_each(|t| t.abort());
    room.close().await?;
    Ok(())
}

async fn send_ticks(
    participant: LocalParticipant,
    recorder: Arc<Mutex<Recorder>>,
    every: Duration,
) {
    let mut interval = tokio::time::interval(every);
    // Ids run 1..=MAX_ID (0 means "no id" in frame metadata), from a different start for each
    // viewer: the sharer answers whichever tick came last, and two viewers counting from 1 at
    // once would read each other's.
    let mut id = first_tick_id(crate::capture::wall_clock_us() ^ u64::from(std::process::id()));
    loop {
        interval.tick().await;
        id = next_tick_id(id);
        let packet = DataPacket {
            payload: wire::encode_tick(id),
            topic: Some(wire::TICK_TOPIC.into()),
            reliable: false,
            ..Default::default()
        };
        let sent_at = Instant::now();
        if participant.publish_data(packet).await.is_ok() {
            recorder.lock().unwrap().tick_sent(id, sent_at);
        }
    }
}

/// Somewhere in 1..=MAX_ID, picked from `seed`.
fn first_tick_id(seed: u64) -> u32 {
    // splitmix64's finalizer, so nearby seeds land far apart.
    let mut z = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    (z % u64::from(marker::MAX_ID)) as u32 + 1
}

/// The tick id after `id`, never 0.
fn next_tick_id(id: u32) -> u32 {
    id % marker::MAX_ID + 1
}

async fn receive_frames(
    mut stream: NativeVideoStream,
    on_frame: Arc<impl Fn(DecodedFrame)>,
    probe: Option<QualityProbe>,
    snapshots: Option<Snapshots>,
) {
    let mut last_marker = None;
    while let Some(frame) = stream.next().await {
        let i420 = frame.buffer.to_i420();
        let (w, h) = (i420.width() as usize, i420.height() as usize);
        let (stride_y, _, _) = i420.strides();
        let (y, stride) = (i420.data().0, stride_y as usize);
        let painted = marker::read_luma(y, stride, w, h);
        let meta_id = frame.frame_metadata.as_ref().and_then(|m| m.frame_id);
        let marker = meta_id.or(painted);
        if let Some(probe) = &probe {
            if let Some(n) = marker::read_luma_at(y, stride, w, h, marker::FRAME_SLOT_X) {
                probe.offer(n, y, stride, w, h);
            }
        }
        // Snapshots pair the sharer's and viewer's picture by the painted id.
        if let (Some(snaps), Some(id)) = (&snapshots, painted) {
            if last_marker != Some(id) && snaps.wants(id) {
                snaps.save("viewer", id, y, stride, w, h);
            }
        }
        last_marker = painted;
        on_frame(DecodedFrame {
            i420,
            marker,
            marker_in_picture: painted.is_some(),
            decoded_at: Instant::now(),
            captured_at_us: frame.frame_metadata.and_then(|m| m.user_timestamp),
        });
    }
}

/// Scores decoded pattern frames against what the sharer rendered, on its own thread. Frames
/// that arrive while it's busy are skipped, so it never holds up the frame path.
struct QualityProbe {
    tx: SyncSender<(u32, usize, usize, Vec<u8>)>,
    busy: Arc<AtomicBool>,
}

impl QualityProbe {
    fn start(recorder: Arc<Mutex<Recorder>>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<(u32, usize, usize, Vec<u8>)>(1);
        let busy = Arc::new(AtomicBool::new(false));
        let done = busy.clone();
        std::thread::spawn(move || {
            for (id, w, h, luma) in rx {
                let Some(expected) = pattern::expected(id, (w as u32, h as u32)) else {
                    done.store(false, Ordering::Release);
                    continue;
                };
                let n = pattern::decode_frame_id(id).0;
                let (sy, _, _) = expected.strides();
                let scores = quality::compare(
                    Plane {
                        data: expected.data().0,
                        stride: sy as usize,
                    },
                    Plane {
                        data: &luma,
                        stride: w,
                    },
                    w,
                    h,
                    marker::MARKED_AREA,
                );
                if let Some(scores) = scores {
                    let size = (w as u32, h as u32);
                    recorder
                        .lock()
                        .unwrap()
                        .quality_scored(size, scores, fast_scrolling(n));
                }
                done.store(false, Ordering::Release);
            }
        });
        Self { tx, busy }
    }

    fn offer(&self, n: u32, y: &[u8], stride: usize, w: usize, h: usize) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut luma = Vec::with_capacity(w * h);
        for row in 0..h {
            luma.extend_from_slice(&y[row * stride..row * stride + w]);
        }
        if self.tx.try_send((n, w, h, luma)).is_err() {
            self.busy.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_ids_are_never_zero_and_wrap() {
        assert_eq!(next_tick_id(marker::MAX_ID), 1);
        assert_eq!(next_tick_id(1), 2);
        for seed in [0, 1, 2, u64::MAX, 1_764_000_000_000_000] {
            let id = first_tick_id(seed);
            assert!((1..=marker::MAX_ID).contains(&id), "{id}");
        }
        assert_ne!(first_tick_id(1), first_tick_id(2));
    }
}
