//! Screen share capture and publishing.
//!
//! Capture uses libwebrtc's desktop capturer. On Linux/Wayland the "generic" capturer goes
//! through xdg-desktop-portal + PipeWire, so the compositor's own picker (KDE's dialog) chooses
//! the screen or window. On Windows/X11 we capture the primary screen directly.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use livekit::webrtc::prelude::VideoBuffer;
use anyhow::{Context, Result, anyhow};
use livekit::{
    options::{TrackPublishOptions, VideoCodec, VideoEncoding},
    prelude::*,
    webrtc::{
        desktop_capturer::{CaptureError, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions},
        native::yuv_helper,
        video_frame::{I420Buffer, VideoFrame, VideoRotation},
        video_source::{RtcVideoSource, VideoResolution, native::NativeVideoSource},
    },
};
use tracing::{info, warn};

use crate::media::{Media, VideoTile};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Resolution {
    Native,
    P1440,
    P1080,
    P720,
}

impl Resolution {
    pub const ALL: [Resolution; 4] = [Self::Native, Self::P1440, Self::P1080, Self::P720];
    pub fn label(self) -> &'static str {
        match self {
            Self::Native => "Source",
            Self::P1440 => "1440p",
            Self::P1080 => "1080p",
            Self::P720 => "720p",
        }
    }
    fn max_height(self) -> Option<u32> {
        match self {
            Self::Native => None,
            Self::P1440 => Some(1440),
            Self::P1080 => Some(1080),
            Self::P720 => Some(720),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Codec {
    H264,
    Vp9,
    Vp8,
    Av1,
}

impl Codec {
    pub const ALL: [Codec; 4] = [Self::H264, Self::Vp9, Self::Av1, Self::Vp8];
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Vp9 => "VP9",
            Self::Vp8 => "VP8",
            Self::Av1 => "AV1",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Self::H264 => "GPU encode via VA-API if available; lowest CPU use",
            Self::Vp9 => "Software encode; sharpest text per bit, heavy at 60 fps",
            Self::Av1 => "Software encode; very heavy, browsers decode fine",
            Self::Vp8 => "Most compatible, least efficient",
        }
    }
    fn lk(self) -> VideoCodec {
        match self {
            Self::H264 => VideoCodec::H264,
            Self::Vp9 => VideoCodec::VP9,
            Self::Vp8 => VideoCodec::VP8,
            Self::Av1 => VideoCodec::AV1,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ShareSettings {
    pub resolution: Resolution,
    pub fps: u32,
    pub codec: Codec,
    pub bitrate_kbps: u32,
    pub cursor: bool,
    /// Show a local preview tile (costs some CPU for the RGBA conversion).
    pub preview: bool,
}

impl Default for ShareSettings {
    fn default() -> Self {
        Self {
            resolution: Resolution::Native,
            fps: 60,
            codec: if vaapi_likely() { Codec::H264 } else { Codec::Vp9 },
            bitrate_kbps: 20_000,
            cursor: true,
            preview: true,
        }
    }
}

/// Whether a VA-API render node exists (the H.264 hardware encoder in libwebrtc needs one).
pub fn vaapi_likely() -> bool {
    cfg!(target_os = "linux") && std::path::Path::new("/dev/dri/renderD128").exists()
}

pub struct ScreenShare {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub track_sid: TrackSid,
    pub description: String,
}

impl ScreenShare {
    pub async fn stop(mut self, room: &Room, media: &Media) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = tokio::task::spawn_blocking(move || t.join()).await;
        }
        if let Err(e) = room.local_participant().unpublish_track(&self.track_sid).await {
            warn!("unpublish screen: {e}");
        }
        media.tiles.lock().remove("local-screen");
        media.repaint();
    }
}

fn scaled_size(w: u32, h: u32, res: Resolution) -> (u32, u32) {
    let (mut tw, mut th) = match res.max_height() {
        Some(mh) if h > mh => ((w as u64 * mh as u64 / h as u64) as u32, mh),
        _ => (w, h),
    };
    tw &= !1;
    th &= !1;
    (tw.max(2), th.max(2))
}

/// Opens the capturer (shows the portal picker on Wayland), publishes the track and starts the
/// capture loop.
pub async fn start(room: &Room, settings: ShareSettings, media: Arc<Media>, own_identity: String) -> Result<ScreenShare> {
    let stop = Arc::new(AtomicBool::new(false));
    let (dims_tx, dims_rx) = tokio::sync::oneshot::channel::<Result<(u32, u32)>>();
    let (src_tx, src_rx) = std::sync::mpsc::channel::<Option<NativeVideoSource>>();
    let st = stop.clone();
    let set = settings.clone();
    let thread = std::thread::Builder::new()
        .name("screen-capture".into())
        .spawn(move || capture_thread(set, st, dims_tx, src_rx, media, own_identity))?;

    // Wait for the user to pick a source and for the first frame.
    let (w, h) = match dims_rx.await {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => {
            let _ = thread.join();
            return Err(e);
        }
        Err(_) => return Err(anyhow!("capture thread ended")),
    };
    let (tw, th) = scaled_size(w, h, settings.resolution);
    let source = NativeVideoSource::new(VideoResolution { width: tw, height: th }, true);
    let track = LocalVideoTrack::create_video_track("screen", RtcVideoSource::Native(source.clone()));
    let opts = TrackPublishOptions {
        source: TrackSource::Screenshare,
        video_codec: settings.codec.lk(),
        video_encoding: Some(VideoEncoding {
            max_bitrate: settings.bitrate_kbps as u64 * 1000,
            max_framerate: settings.fps as f64,
        }),
        simulcast: false,
        ..Default::default()
    };
    let publication = match room.local_participant().publish_track(LocalTrack::Video(track), opts).await {
        Ok(p) => p,
        Err(e) => {
            stop.store(true, Ordering::Relaxed);
            let _ = src_tx.send(None);
            let _ = thread.join();
            return Err(e).context("publishing screen share");
        }
    };
    let _ = src_tx.send(Some(source));
    let description = format!(
        "{}×{} → {}×{} @ {} fps, {} {} Mbps",
        w,
        h,
        tw,
        th,
        settings.fps,
        settings.codec.label(),
        settings.bitrate_kbps as f32 / 1000.0
    );
    info!("screen share started: {description}");
    Ok(ScreenShare { stop, thread: Some(thread), track_sid: publication.sid(), description })
}

fn capture_thread(
    settings: ShareSettings,
    stop: Arc<AtomicBool>,
    dims_tx: tokio::sync::oneshot::Sender<Result<(u32, u32)>>,
    src_rx: std::sync::mpsc::Receiver<Option<NativeVideoSource>>,
    media: Arc<Media>,
    own_identity: String,
) {
    // Wayland: the portal picker chooses screen/window. Elsewhere: capture the first screen.
    #[cfg(target_os = "linux")]
    let kind = DesktopCaptureSourceType::Generic;
    #[cfg(not(target_os = "linux"))]
    let kind = DesktopCaptureSourceType::Screen;
    let mut opts = DesktopCapturerOptions::new(kind);
    opts.set_include_cursor(settings.cursor);
    let Some(mut capturer) = DesktopCapturer::new(opts) else {
        let _ = dims_tx.send(Err(anyhow!("could not create a screen capturer (is xdg-desktop-portal running?)")));
        return;
    };

    // Latest frame from the callback, converted to I420.
    let latest: Arc<parking_lot::Mutex<Option<(u32, u32, Vec<u8>, u32)>>> = Default::default();
    let failed = Arc::new(AtomicBool::new(false));
    let (l2, f2) = (latest.clone(), failed.clone());
    let source = if cfg!(target_os = "linux") { None } else { capturer.get_source_list().into_iter().next() };
    capturer.start_capture(source, move |res| match res {
        Ok(frame) => {
            let (w, h, stride) = (frame.width() as u32, frame.height() as u32, frame.stride());
            let data = frame.data();
            let mut slot = l2.lock();
            match slot.as_mut() {
                Some((sw, sh, buf, ss)) if *sw == w && *sh == h && buf.len() == data.len() => {
                    buf.copy_from_slice(data);
                    *ss = stride;
                }
                _ => *slot = Some((w, h, data.to_vec(), stride)),
            }
        }
        Err(CaptureError::Permanent) => f2.store(true, Ordering::Relaxed),
        Err(CaptureError::Temporary) => {}
    });

    // Wait for the first frame (the portal dialog may be open for a while).
    let t0 = Instant::now();
    let dims = loop {
        capturer.capture_frame();
        if let Some((w, h, _, _)) = latest.lock().as_ref() {
            break Some((*w, *h));
        }
        if failed.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) || t0.elapsed() > Duration::from_secs(120) {
            break None;
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let Some((w, h)) = dims else {
        let _ = dims_tx.send(Err(anyhow!("screen capture was cancelled or failed")));
        return;
    };
    let _ = dims_tx.send(Ok((w, h)));
    let Ok(Some(source)) = src_rx.recv() else { return };

    let interval = Duration::from_secs_f64(1.0 / settings.fps.max(1) as f64);
    let mut next = Instant::now();
    let mut preview_at = Instant::now();
    let mut generation = 0u64;
    let start = Instant::now();
    while !stop.load(Ordering::Relaxed) && !failed.load(Ordering::Relaxed) {
        capturer.capture_frame();
        let frame = {
            let slot = latest.lock();
            slot.as_ref().map(|(fw, fh, data, stride)| {
                let mut i420 = I420Buffer::new(*fw, *fh);
                let (sy, su, sv) = i420.strides();
                let (y, u, v) = i420.data_mut();
                // BGRA in memory == libyuv "ARGB".
                yuv_helper::argb_to_i420(data, *stride, y, sy, u, su, v, sv, *fw as i32, *fh as i32);
                i420
            })
        };
        if let Some(mut i420) = frame {
            let (fw, fh) = (i420.width(), i420.height());
            let (tw, th) = scaled_size(fw, fh, settings.resolution);
            if (tw, th) != (fw, fh) {
                i420 = i420.scale(tw as i32, th as i32);
            }
            // Local preview at ≤10 fps, half size.
            if settings.preview && preview_at.elapsed() >= Duration::from_millis(100) {
                preview_at = Instant::now();
                let (pw, ph) = ((tw / 2) & !1, (th / 2) & !1);
                let small = i420.scale(pw as i32, ph as i32);
                let mut rgba = vec![0u8; (pw * ph * 4) as usize];
                let (sy, su, sv) = small.strides();
                let (y, u, v) = small.data();
                yuv_helper::i420_to_abgr(y, sy, u, su, v, sv, &mut rgba, pw * 4, pw as i32, ph as i32);
                generation += 1;
                media.tiles.lock().insert(
                    "local-screen".into(),
                    VideoTile {
                        participant: own_identity.clone(),
                        label: "Your stream".into(),
                        is_screen: true,
                        is_local: true,
                        width: pw,
                        height: ph,
                        rgba,
                        generation,
                        fps: settings.fps as f32,
                    },
                );
                media.repaint();
            }
            let vf = VideoFrame {
                rotation: VideoRotation::VideoRotation0,
                timestamp_us: start.elapsed().as_micros() as i64,
                frame_metadata: None,
                buffer: i420,
            };
            source.capture_frame(&vf);
        }
        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now; // fell behind; don't try to catch up
        }
    }
    info!("screen capture loop ended");
}
