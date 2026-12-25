//! Webcam: capture with nokhwa (V4L2 / Media Foundation / AVFoundation), convert to I420 and
//! publish as a LiveKit camera track with simulcast, so others can pick a lower layer.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use livekit::{
    options::{TrackPublishOptions, VideoEncoding},
    prelude::*,
    webrtc::{
        native::yuv_helper,
        video_frame::{I420Buffer, VideoFrame, VideoRotation},
        video_source::{RtcVideoSource, VideoResolution, native::NativeVideoSource},
    },
};
use nokhwa::{
    Camera,
    pixel_format::RgbAFormat,
    utils::{ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution},
};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::media::{Media, VideoTile};

pub const TILE_KEY: &str = "local-camera";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CamResolution {
    P480,
    #[default]
    P720,
    P1080,
}

impl CamResolution {
    pub const ALL: [CamResolution; 3] = [CamResolution::P480, CamResolution::P720, CamResolution::P1080];
    pub fn label(self) -> &'static str {
        match self {
            CamResolution::P480 => "480p",
            CamResolution::P720 => "720p",
            CamResolution::P1080 => "1080p",
        }
    }
    fn size(self) -> (u32, u32) {
        match self {
            CamResolution::P480 => (640, 480),
            CamResolution::P720 => (1280, 720),
            CamResolution::P1080 => (1920, 1080),
        }
    }
    fn bitrate(self) -> u64 {
        match self {
            CamResolution::P480 => 900_000,
            CamResolution::P720 => 2_000_000,
            CamResolution::P1080 => 3_500_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraSettings {
    /// nokhwa camera index as a string; `None` is the first camera.
    pub device: Option<String>,
    pub resolution: CamResolution,
    pub fps: u32,
    /// Show your own preview mirrored, like a mirror (others always see it the right way round).
    pub mirror: bool,
}

impl Default for CameraSettings {
    fn default() -> Self {
        Self { device: None, resolution: CamResolution::P720, fps: 30, mirror: true }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
}

/// Cameras on this machine (empty if none or no permission).
pub fn list() -> Vec<CameraInfo> {
    match nokhwa::query(ApiBackend::Auto) {
        Ok(cams) => cams.into_iter().map(|c| CameraInfo { id: c.index().as_string(), name: c.human_name() }).collect(),
        Err(e) => {
            warn!("listing cameras: {e}");
            Vec::new()
        }
    }
}

fn index_of(id: Option<&str>) -> CameraIndex {
    match id {
        None => CameraIndex::Index(0),
        Some(s) => s.parse::<u32>().map(CameraIndex::Index).unwrap_or_else(|_| CameraIndex::String(s.to_owned())),
    }
}

/// macOS asks for camera permission once; other platforms grant it through the device itself.
pub fn request_permission() {
    #[cfg(target_os = "macos")]
    nokhwa::nokhwa_initialize(|granted| info!("camera permission granted: {granted}"));
}

pub struct CameraShare {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub track_sid: TrackSid,
}

impl CameraShare {
    pub async fn stop(mut self, room: &Room, media: &Media) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = tokio::task::spawn_blocking(move || t.join()).await;
        }
        if let Err(e) = room.local_participant().unpublish_track(&self.track_sid).await {
            warn!("unpublish camera: {e}");
        }
        media.tiles.lock().remove(TILE_KEY);
        media.repaint();
    }
}

/// Opens the camera, publishes the track and starts the capture thread.
pub async fn start(room: &Room, settings: CameraSettings, media: Arc<Media>, own_identity: String) -> Result<CameraShare> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(u32, u32)>>();
    let (src_tx, src_rx) = std::sync::mpsc::channel::<Option<NativeVideoSource>>();
    let st = stop.clone();
    let s = settings.clone();
    let thread = std::thread::Builder::new()
        .name("camera".into())
        .spawn(move || capture_thread(s, st, ready_tx, src_rx, media, own_identity))?;
    let (w, h) = match tokio::task::spawn_blocking(move || ready_rx.recv_timeout(Duration::from_secs(15))).await? {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => {
            let _ = thread.join();
            return Err(e);
        }
        Err(_) => {
            stop.store(true, Ordering::Relaxed);
            return Err(anyhow!("the camera didn't start within 15 s"));
        }
    };
    let source = NativeVideoSource::new(VideoResolution { width: w, height: h }, false);
    let track = LocalVideoTrack::create_video_track("camera", RtcVideoSource::Native(source.clone()));
    let opts = TrackPublishOptions {
        source: TrackSource::Camera,
        video_encoding: Some(VideoEncoding { max_bitrate: settings.resolution.bitrate(), max_framerate: settings.fps as f64 }),
        simulcast: true,
        ..Default::default()
    };
    let publication = match room.local_participant().publish_track(LocalTrack::Video(track), opts).await {
        Ok(p) => p,
        Err(e) => {
            stop.store(true, Ordering::Relaxed);
            let _ = src_tx.send(None);
            let _ = thread.join();
            return Err(e).context("publishing camera");
        }
    };
    let _ = src_tx.send(Some(source));
    info!("camera started: {w}×{h} @ {} fps", settings.fps);
    Ok(CameraShare { stop, thread: Some(thread), track_sid: publication.sid() })
}

fn capture_thread(
    settings: CameraSettings,
    stop: Arc<AtomicBool>,
    ready: std::sync::mpsc::Sender<Result<(u32, u32)>>,
    src_rx: std::sync::mpsc::Receiver<Option<NativeVideoSource>>,
    media: Arc<Media>,
    own_identity: String,
) {
    let (w, h) = settings.resolution.size();
    let req = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(CameraFormat::new(
        Resolution::new(w, h),
        FrameFormat::MJPEG,
        settings.fps,
    )));
    let mut cam = match Camera::new(index_of(settings.device.as_deref()), req) {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(anyhow!("couldn't open the camera: {e}")));
            return;
        }
    };
    if let Err(e) = cam.open_stream() {
        let _ = ready.send(Err(anyhow!("couldn't start the camera: {e}")));
        return;
    }
    let fmt = cam.camera_format();
    let (cw, ch) = (fmt.width() & !1, fmt.height() & !1);
    info!("camera format: {fmt}");
    let _ = ready.send(Ok((cw, ch)));
    let source = match src_rx.recv() {
        Ok(Some(s)) => s,
        _ => {
            let _ = cam.stop_stream();
            return;
        }
    };
    let start = Instant::now();
    let mut generation = 0u64;
    let mut frames = 0u32;
    let mut fps_at = Instant::now();
    let mut fps = settings.fps as f32;
    while !stop.load(Ordering::Relaxed) {
        let buf = match cam.frame() {
            Ok(b) => b,
            Err(e) => {
                warn!("camera frame: {e}");
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        let img = match buf.decode_image::<RgbAFormat>() {
            Ok(i) => i,
            Err(e) => {
                warn!("camera decode: {e}");
                continue;
            }
        };
        let (iw, ih) = img.dimensions();
        let (fw, fh) = (iw & !1, ih & !1);
        if fw < 2 || fh < 2 {
            continue;
        }
        let mut i420 = I420Buffer::new(fw, fh);
        {
            let (sy, su, sv) = i420.strides();
            let (y, u, v) = i420.data_mut();
            // RGBA in memory == libyuv "ABGR".
            yuv_helper::abgr_to_i420(img.as_raw(), iw * 4, y, sy, u, su, v, sv, fw as i32, fh as i32);
        }
        source.capture_frame(&VideoFrame {
            rotation: VideoRotation::VideoRotation0,
            timestamp_us: start.elapsed().as_micros() as i64,
            frame_metadata: None,
            buffer: i420,
        });

        frames += 1;
        if fps_at.elapsed() >= Duration::from_secs(1) {
            fps = frames as f32 / fps_at.elapsed().as_secs_f32();
            frames = 0;
            fps_at = Instant::now();
        }
        // Preview: the frame itself (it's already RGBA), mirrored if asked.
        let mut rgba = img.into_raw();
        if settings.mirror {
            for row in rgba.chunks_exact_mut(iw as usize * 4) {
                let px: &mut [[u8; 4]] = bytemuck_rows(row);
                px.reverse();
            }
        }
        generation += 1;
        media.tiles.lock().insert(
            TILE_KEY.into(),
            VideoTile {
                participant: own_identity.clone(),
                label: "You".into(),
                is_screen: false,
                is_local: true,
                width: iw,
                height: ih,
                rgba,
                generation,
                fps,
            },
        );
        media.repaint();
    }
    let _ = cam.stop_stream();
    info!("camera loop ended");
}

/// View a row of RGBA bytes as pixels.
fn bytemuck_rows(row: &mut [u8]) -> &mut [[u8; 4]] {
    let (px, rest) = row.as_chunks_mut::<4>();
    debug_assert!(rest.is_empty());
    px
}

#[cfg(test)]
mod tests {
    /// `cargo test list_cameras -- --ignored --nocapture`: lists cameras without opening them.
    #[test]
    #[ignore]
    fn list_cameras() {
        for c in super::list() {
            println!("CAM {} [{}]", c.name, c.id);
        }
    }

    #[test]
    fn index_parsing() {
        assert_eq!(super::index_of(None), nokhwa::utils::CameraIndex::Index(0));
        assert_eq!(super::index_of(Some("2")), nokhwa::utils::CameraIndex::Index(2));
        assert_eq!(super::index_of(Some("/dev/video4")), nokhwa::utils::CameraIndex::String("/dev/video4".into()));
    }
}
