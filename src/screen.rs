//! Screen share capture and publishing.
//!
//! Capture uses libwebrtc's desktop capturer on every platform:
//! - Windows: Windows Graphics Capture / DXGI, macOS: ScreenCaptureKit, Linux X11: XComposite/XDamage.
//!   There the app lists screens and windows itself (with thumbnails) and the user picks in the
//!   Go Live dialog.
//! - Linux Wayland: apps may not enumerate other windows, so the "generic" capturer goes through
//!   xdg-desktop-portal + PipeWire and the compositor's own dialog (KDE/GNOME) does the picking.
//!   The portal's D-Bus replies are delivered on a GLib main loop, which livekit's
//!   `glib-main-loop` feature runs for us (without it the dialog never appears).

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
    options::{DegradationPreference, TrackPublishOptions, VideoCodec, VideoEncoderBackend, VideoEncoding},
    prelude::*,
    webrtc::{
        desktop_capturer::{CaptureError, CaptureSource, DesktopCaptureSourceType, DesktopCapturer, DesktopCapturerOptions},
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
            Self::H264 => "GPU encoding on most systems; lowest CPU use",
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

/// Which encoder does the work. Only the ones this build and machine have are offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Encoder {
    #[default]
    Auto,
    Hardware,
    Software,
    Nvenc,
    Vaapi,
    VideoToolbox,
}

impl Encoder {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Hardware => "GPU",
            Self::Software => "CPU",
            Self::Nvenc => "NVENC",
            Self::Vaapi => "VA-API",
            Self::VideoToolbox => "VideoToolbox",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Self::Auto => "Uses the GPU when it supports the codec, otherwise the CPU.",
            Self::Hardware => "Any GPU encoder this machine has.",
            Self::Software => "CPU only. Works everywhere; heavy at high resolutions.",
            Self::Nvenc => "NVIDIA GPU (H.264, H.265, AV1).",
            Self::Vaapi => "AMD or Intel GPU on Linux (H.264).",
            Self::VideoToolbox => "Apple's hardware encoder (H.264, H.265).",
        }
    }
    fn lk(self) -> VideoEncoderBackend {
        match self {
            Self::Auto => VideoEncoderBackend::Auto,
            Self::Hardware => VideoEncoderBackend::Hardware,
            Self::Software => VideoEncoderBackend::Software,
            Self::Nvenc => VideoEncoderBackend::Nvenc,
            Self::Vaapi => VideoEncoderBackend::Vaapi,
            Self::VideoToolbox => VideoEncoderBackend::VideoToolbox,
        }
    }
    /// Encoders available here (asked once; it probes the GPU).
    pub fn available() -> &'static [Encoder] {
        static LIST: std::sync::OnceLock<Vec<Encoder>> = std::sync::OnceLock::new();
        LIST.get_or_init(|| {
            let have: Vec<VideoEncoderBackend> = VideoEncoderBackend::list_available().into_iter().collect();
            [Self::Auto, Self::Hardware, Self::Nvenc, Self::Vaapi, Self::VideoToolbox, Self::Software]
                .into_iter()
                .filter(|e| matches!(e, Self::Auto | Self::Software) || have.contains(&e.lk()))
                .collect()
        })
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
    pub encoder: Encoder,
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
            encoder: Encoder::Auto,
        }
    }
}

/// Whether a VA-API render node exists (the H.264 hardware encoder in libwebrtc needs one).
pub fn vaapi_likely() -> bool {
    cfg!(target_os = "linux") && std::path::Path::new("/dev/dri/renderD128").exists()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceKind {
    Screen,
    Window,
}

impl SourceKind {
    fn lk(self) -> DesktopCaptureSourceType {
        match self {
            Self::Screen => DesktopCaptureSourceType::Screen,
            Self::Window => DesktopCaptureSourceType::Window,
        }
    }
}

/// A screen or window chosen in the app's own picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceChoice {
    pub kind: SourceKind,
    pub id: u64,
    pub title: String,
}

/// One entry of the picker, with an RGBA thumbnail if one could be grabbed.
pub struct SourceEntry {
    pub choice: SourceChoice,
    pub thumb: Option<(u32, u32, Vec<u8>)>,
}

/// True when the OS dialog (xdg-desktop-portal) picks the source instead of the app.
pub fn uses_system_picker() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn capturer_options(kind: DesktopCaptureSourceType, cursor: bool) -> DesktopCapturerOptions {
    let mut opts = DesktopCapturerOptions::new(kind);
    opts.set_include_cursor(cursor);
    // We show our own picker on macOS; don't also pop up the ScreenCaptureKit one.
    #[cfg(target_os = "macos")]
    opts.set_sck_system_picker(false);
    opts
}

/// Lists screens, then windows, grabbing a small thumbnail of each. Blocking (a few hundred ms per
/// source at most): run it on a worker thread. Each entry is passed to `push` as soon as it's ready.
pub fn enumerate_sources(cancel: &AtomicBool, mut push: impl FnMut(SourceEntry)) {
    for kind in [SourceKind::Screen, SourceKind::Window] {
        let Some(lister) = DesktopCapturer::new(capturer_options(kind.lk(), false)) else { continue };
        let list = lister.get_source_list();
        drop(lister);
        let mut n = 0;
        for src in list {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let title = match kind {
                SourceKind::Screen => format!("Screen {}", n + 1),
                SourceKind::Window => src.title().trim().to_string(),
            };
            if kind == SourceKind::Window && title.is_empty() {
                continue;
            }
            n += 1;
            if n > 40 {
                break;
            }
            let thumb = grab_thumbnail(kind, &src, 320);
            push(SourceEntry { choice: SourceChoice { kind, id: src.id(), title }, thumb });
        }
    }
}

fn grab_thumbnail(kind: SourceKind, src: &CaptureSource, max_w: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut capturer = DesktopCapturer::new(capturer_options(kind.lk(), false))?;
    let slot: Arc<parking_lot::Mutex<Option<I420Buffer>>> = Default::default();
    let s2 = slot.clone();
    capturer.start_capture(Some(src.clone()), move |res| {
        if let Ok(frame) = res {
            let (w, h) = (frame.width() as u32, frame.height() as u32);
            if w < 2 || h < 2 {
                return;
            }
            let mut i420 = I420Buffer::new(w, h);
            let (sy, su, sv) = i420.strides();
            let (y, u, v) = i420.data_mut();
            yuv_helper::argb_to_i420(frame.data(), frame.stride(), y, sy, u, su, v, sv, w as i32, h as i32);
            *s2.lock() = Some(i420);
        }
    });
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(800) {
        capturer.capture_frame();
        if slot.lock().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let mut i420 = slot.lock().take()?;
    let (w, h) = (i420.width(), i420.height());
    let tw = (w.min(max_w)) & !1;
    let th = ((h as u64 * tw as u64 / w as u64) as u32 & !1).max(2);
    let small = i420.scale(tw as i32, th as i32);
    let mut rgba = vec![0u8; (tw * th * 4) as usize];
    let (sy, su, sv) = small.strides();
    let (y, u, v) = small.data();
    yuv_helper::i420_to_abgr(y, sy, u, su, v, sv, &mut rgba, tw * 4, tw as i32, th as i32);
    Some((tw, th, rgba))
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
pub async fn start(
    room: &Room,
    settings: ShareSettings,
    choice: Option<SourceChoice>,
    media: Arc<Media>,
    own_identity: String,
) -> Result<ScreenShare> {
    let stop = Arc::new(AtomicBool::new(false));
    let (dims_tx, dims_rx) = tokio::sync::oneshot::channel::<Result<(u32, u32)>>();
    let (src_tx, src_rx) = std::sync::mpsc::channel::<Option<NativeVideoSource>>();
    let st = stop.clone();
    let set = settings.clone();
    let thread = std::thread::Builder::new()
        .name("screen-capture".into())
        .spawn(move || capture_thread(set, choice, st, dims_tx, src_rx, media, own_identity))?;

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
        video_encoder: settings.encoder.lk(),
        // Text has to stay sharp: drop frames before resolution.
        degradation_preference: Some(DegradationPreference::MaintainResolution),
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
    choice: Option<SourceChoice>,
    stop: Arc<AtomicBool>,
    dims_tx: tokio::sync::oneshot::Sender<Result<(u32, u32)>>,
    src_rx: std::sync::mpsc::Receiver<Option<NativeVideoSource>>,
    media: Arc<Media>,
    own_identity: String,
) {
    // App picker: capture exactly the chosen screen/window. Wayland: the portal dialog picks.
    let kind = match &choice {
        Some(c) => c.kind.lk(),
        #[cfg(target_os = "linux")]
        None if uses_system_picker() => DesktopCaptureSourceType::Generic,
        None => DesktopCaptureSourceType::Screen,
    };
    let Some(mut capturer) = DesktopCapturer::new(capturer_options(kind, settings.cursor)) else {
        let why = if uses_system_picker() {
            "could not start screen capture (is xdg-desktop-portal running, with a KDE/GNOME backend?)"
        } else {
            "could not create a screen capturer on this system"
        };
        let _ = dims_tx.send(Err(anyhow!(why)));
        return;
    };
    let source = match &choice {
        Some(c) => match capturer.get_source_list().into_iter().find(|s| s.id() == c.id) {
            Some(s) => Some(s),
            None => {
                let _ = dims_tx.send(Err(anyhow!("\"{}\" is no longer available", c.title)));
                return;
            }
        },
        // Fallback with no picker and no portal: first screen.
        None if !uses_system_picker() => capturer.get_source_list().into_iter().next(),
        None => None,
    };

    // Latest frame from the callback, converted to I420.
    let latest: Arc<parking_lot::Mutex<Option<(u32, u32, Vec<u8>, u32)>>> = Default::default();
    let failed = Arc::new(AtomicBool::new(false));
    let (l2, f2) = (latest.clone(), failed.clone());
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
        let msg = if stop.load(Ordering::Relaxed) {
            "cancelled"
        } else if failed.load(Ordering::Relaxed) {
            "the capture was cancelled or refused"
        } else {
            "no picture arrived within 2 minutes"
        };
        let _ = dims_tx.send(Err(anyhow!(msg)));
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

#[cfg(test)]
mod loopback {
    //! Sends a moving 3440×1440 picture between two peer connections in this process with the
    //! same sender settings a screen share uses, and prints what the encoder actually produces.
    //! `cargo test --release encoder_keeps_resolution -- --ignored --nocapture`
    //! (CODEC=VP9|VP8|H264|AV1, FPS, KBPS env vars).
    use livekit::webrtc::{
        peer_connection::{AnswerOptions, OfferOptions},
        peer_connection_factory::{PeerConnectionFactory, RtcConfiguration, native::PeerConnectionFactoryExt},
        prelude::*,
        rtp_parameters::DegradationPreference,
        rtp_transceiver::{RtpTransceiverDirection, RtpTransceiverInit},
        stats::RtcStats,
        video_frame::{I420Buffer, VideoFrame, VideoRotation},
        video_source::{VideoResolution, native::NativeVideoSource},
    };
    use std::time::{Duration, Instant};

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn encoder_keeps_resolution() {
        let codec = std::env::var("CODEC").unwrap_or("VP9".into());
        let fps: f64 = std::env::var("FPS").ok().and_then(|s| s.parse().ok()).unwrap_or(60.0);
        let kbps: u64 = std::env::var("KBPS").ok().and_then(|s| s.parse().ok()).unwrap_or(20_000);
        let svc = std::env::var("SVC").ok();
        let w: u32 = std::env::var("W").ok().and_then(|s| s.parse().ok()).unwrap_or(3440);
        let h: u32 = std::env::var("H").ok().and_then(|s| s.parse().ok()).unwrap_or(1440);
        let f = PeerConnectionFactory::default();
        let a = f.create_peer_connection(RtcConfiguration::default()).unwrap();
        let b = f.create_peer_connection(RtcConfiguration::default()).unwrap();
        for (from, to) in [(&a, b.clone()), (&b, a.clone())] {
            let rt = tokio::runtime::Handle::current();
            from.on_ice_candidate(Some(Box::new(move |c: IceCandidate| {
                let to = to.clone();
                rt.spawn(async move {
                    let _ = to.add_ice_candidate(c).await;
                });
            })));
        }
        let source = NativeVideoSource::new(VideoResolution { width: w, height: h }, true);
        let track = f.create_video_track("screen", source.clone());
        let mut enc = RtpEncodingParameters::default();
        enc.active = true;
        enc.max_bitrate = Some(kbps * 1000);
        enc.max_framerate = Some(fps);
        enc.scale_resolution_down_by = Some(1.0);
        enc.scalability_mode = svc;
        let tr = a
            .add_transceiver(
                track.into(),
                RtpTransceiverInit { direction: RtpTransceiverDirection::SendOnly, stream_ids: vec!["s".into()], send_encodings: vec![enc] },
            )
            .unwrap();
        let caps = f.get_rtp_sender_capabilities(MediaType::Video);
        let mime = format!("video/{codec}");
        let prefs: Vec<_> = caps.codecs.into_iter().filter(|c| c.mime_type.eq_ignore_ascii_case(&mime))
            .filter(|c| {
                codec != "H264"
                    || c.sdp_fmtp_line.as_deref().is_some_and(|f| f.contains("42e01f") && f.contains("packetization-mode=1"))
            })
            .collect();
        assert!(!prefs.is_empty(), "{codec} not supported");
        tr.set_codec_preferences(prefs).unwrap();
        if std::env::var("HW").is_ok() {
            tr.sender().set_video_encoder_backend(livekit::webrtc::rtp_sender::VideoEncoderBackend::Vaapi);
        }
        let mut p = tr.sender().parameters();
        p.set_degradation_preference(DegradationPreference::MaintainResolution);
        tr.sender().set_parameters(p).unwrap();
        let offer = a.create_offer(OfferOptions::default()).await.unwrap();
        a.set_local_description(offer.clone()).await.unwrap();
        b.set_remote_description(offer).await.unwrap();
        let answer = b.create_answer(AnswerOptions::default()).await.unwrap();
        b.set_local_description(answer.clone()).await.unwrap();
        a.set_remote_description(answer).await.unwrap();

        // Screen-like content: mostly static text-ish noise with a moving block.
        let mut base = I420Buffer::new(w, h);
        {
            let (y, u, v) = base.data_mut();
            let mut s = 1u32;
            for px in y.iter_mut() {
                s = s.wrapping_mul(1103515245).wrapping_add(12345);
                *px = if (s >> 16) & 7 == 0 { 20 } else { 230 };
            }
            u.fill(128);
            v.fill(128);
        }
        let start = Instant::now();
        let mut next_stat = Duration::from_secs(1);
        let mut n = 0u64;
        let mut reported = false;
        while start.elapsed() < Duration::from_secs(13) {
            let mut buf = I420Buffer::new(w, h);
            {
                let (sy, _, _) = base.strides();
                let (by, bu, bv) = base.data();
                let (y, u, v) = buf.data_mut();
                y.copy_from_slice(by);
                u.copy_from_slice(bu);
                v.copy_from_slice(bv);
                let x0 = ((n * 23) % (w as u64 - 400)) as usize;
                for row in 200..600usize {
                    for x in x0..x0 + 400 {
                        y[row * sy as usize + x] = ((x + row + n as usize) & 255) as u8;
                    }
                }
            }
            source.capture_frame(&VideoFrame { rotation: VideoRotation::VideoRotation0, timestamp_us: start.elapsed().as_micros() as i64, buffer: buf, frame_metadata: Default::default() });
            n += 1;
            if start.elapsed() >= next_stat {
                next_stat += Duration::from_secs(1);
                for s in a.get_stats().await.unwrap() {
                    if let RtcStats::OutboundRtp(o) = s
                        && o.stream.kind == "video"
                    {
                        println!(
                            "{:>4.1}s {}x{} {:.0}fps target {:.0}kbps enc={} limit={:?} res_changes={}",
                            start.elapsed().as_secs_f32(),
                            o.outbound.frame_width,
                            o.outbound.frame_height,
                            o.outbound.frames_per_second,
                            o.outbound.target_bitrate / 1000.0,
                            o.outbound.encoder_implementation,
                            o.outbound.quality_limitation_reason,
                            o.outbound.quality_limitation_resolution_changes,
                        );
                    }
                }
            }
            if start.elapsed() >= Duration::from_secs(12) && !reported {
                reported = true;
                for s in b.get_stats().await.unwrap() {
                    if let RtcStats::InboundRtp(i) = s
                        && i.stream.kind == "video"
                    {
                        println!("received {}x{} decoded {} frames", i.inbound.frame_width, i.inbound.frame_height, i.inbound.frames_decoded);
                    }
                }
            }
            let due = Duration::from_secs_f64(n as f64 / fps);
            if let Some(d) = due.checked_sub(start.elapsed()) {
                tokio::time::sleep(d).await;
            }
        }
    }
}
