//! State shared directly between the media pipeline and the UI (too high-rate for the event
//! channel): decoded video frames and per-stream volume.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

use parking_lot::Mutex;

use crate::dsp::{FrameMeter, VoiceSettings};

/// Live readings from the mic chain, for the meters in Settings.
#[derive(Default, Clone, Copy)]
pub struct MicMeter {
    pub frame: FrameMeter,
    /// RNNoise's voice probability (0 when RNNoise is off).
    pub vad: f32,
    /// Audio is going out (not muted, push-to-talk held, gate open).
    pub transmitting: bool,
    pub updated: Option<Instant>,
}

/// Connection numbers for the call, refreshed every second.
#[derive(Default, Clone)]
pub struct CallStats {
    pub ping_ms: Option<f64>,
    pub out_kbps: f64,
    pub in_kbps: f64,
    /// By track SID.
    pub tracks: HashMap<String, TrackStats>,
    /// LiveKit's own rating per participant identity: 0 lost … 3 excellent.
    pub quality: HashMap<String, u8>,
}

#[derive(Default, Clone, Debug)]
pub struct TrackStats {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub kbps: f64,
    pub packets_lost: i64,
    pub jitter_ms: f64,
    pub frames_dropped: u32,
    /// Our own streams: encoder in use, whether it's hardware, and what limits quality.
    pub encoder: String,
    pub hardware: bool,
    pub limited_by: String,
}

/// Which simulcast layer to receive for a camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
pub enum ReceiveQuality {
    #[default]
    Auto,
    High,
    Medium,
    Low,
}

impl ReceiveQuality {
    pub const ALL: [ReceiveQuality; 4] = [ReceiveQuality::Auto, ReceiveQuality::High, ReceiveQuality::Medium, ReceiveQuality::Low];
    pub fn label(self) -> &'static str {
        match self {
            ReceiveQuality::Auto => "Auto",
            ReceiveQuality::High => "High",
            ReceiveQuality::Medium => "Medium",
            ReceiveQuality::Low => "Low",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    Join,
    Leave,
    Mute,
    Unmute,
    StreamStart,
}

/// One video stream (remote screen share or camera, or the local screen share preview).
pub struct VideoTile {
    /// LiveKit participant identity.
    pub participant: String,
    pub label: String,
    pub is_screen: bool,
    pub is_local: bool,
    pub width: u32,
    pub height: u32,
    /// RGBA8, `width * height * 4`.
    pub rgba: Vec<u8>,
    /// Bumped on every new frame so the UI only re-uploads textures when needed.
    pub generation: u64,
    /// Measured receive frame rate.
    pub fps: f32,
}

#[derive(Default)]
pub struct Media {
    /// Key: track SID (or "local-screen").
    pub tiles: Mutex<BTreeMap<String, VideoTile>>,
    /// Volume per stream, 0.0–2.0. Key: [`gain_key`].
    pub gains: Mutex<HashMap<String, f32>>,
    /// Output volume for everything.
    pub master: Mutex<f32>,
    pub deafened: std::sync::atomic::AtomicBool,
    /// Mic level 0..1 (for the "speaking" ring on yourself).
    pub mic_level: Mutex<f32>,
    pub ctx: OnceLock<eframe::egui::Context>,
    /// Mic processing and device settings; bump `voice_gen` after changing them.
    pub voice: Mutex<VoiceSettings>,
    pub voice_gen: AtomicU64,
    /// Bumped when the chosen input or output device changes (the engine reopens them).
    pub device_gen: AtomicU64,
    pub meter: Mutex<MicMeter>,
    /// Last few thousand processed mic samples, for the spectrum behind the EQ.
    pub scope: Mutex<VecDeque<f32>>,
    /// Push-to-talk key is held: system-wide shortcut / in this window.
    pub ptt_down: AtomicBool,
    pub ptt_window: AtomicBool,
    /// Mic test: play your processed mic back to you.
    pub loopback: AtomicBool,
    /// Short UI sounds waiting to be played (mono, 48 kHz).
    pub sfx: Mutex<VecDeque<f32>>,
    /// Names of the devices actually opened, and the last audio error.
    pub devices_in_use: Mutex<(String, String)>,
    pub audio_error: Mutex<Option<String>>,
    pub stats: Mutex<CallStats>,
    /// Default layer for newly subscribed cameras.
    pub camera_quality: Mutex<ReceiveQuality>,
}

/// Volume controls: one per user (their mic) and one per screen share audio.
pub fn gain_key(identity: &str, screen: bool) -> String {
    format!("{identity}|{}", if screen { "screen" } else { "mic" })
}

impl Media {
    pub fn new() -> Arc<Self> {
        let m = Self::default();
        *m.master.lock() = 1.0;
        Arc::new(m)
    }

    pub fn gain(&self, key: &str) -> f32 {
        self.gains.lock().get(key).copied().unwrap_or(1.0)
    }

    pub fn set_voice(&self, v: &VoiceSettings) {
        let mut cur = self.voice.lock();
        let devices_changed = cur.input_device != v.input_device || cur.output_device != v.output_device;
        *cur = v.clone();
        drop(cur);
        self.voice_gen.fetch_add(1, Ordering::Relaxed);
        if devices_changed {
            self.device_gen.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Queue a short synthesized sound (if sounds are on).
    pub fn play_sound(&self, s: Sound) {
        let (on, vol) = {
            let v = self.voice.lock();
            (v.sounds, v.sounds_volume)
        };
        if !on || vol <= 0.0 {
            return;
        }
        let samples = synth(s, vol * 0.35);
        let mut q = self.sfx.lock();
        if q.len() < 48_000 {
            q.extend(samples);
        }
    }

    pub fn repaint(&self) {
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
    }
}

/// Soft sine notes with a quick attack and exponential decay.
fn synth(s: Sound, vol: f32) -> Vec<f32> {
    let notes: &[(f32, f32)] = match s {
        Sound::Join => &[(659.25, 0.09), (987.77, 0.16)],
        Sound::Leave => &[(987.77, 0.09), (587.33, 0.16)],
        Sound::Mute => &[(440.0, 0.07)],
        Sound::Unmute => &[(880.0, 0.07)],
        Sound::StreamStart => &[(523.25, 0.07), (659.25, 0.07), (783.99, 0.14)],
    };
    let rate = crate::dsp::RATE as f32;
    let mut out = Vec::new();
    for &(f, dur) in notes {
        let n = (dur * rate) as usize;
        for i in 0..n {
            let t = i as f32 / rate;
            let env = (t / 0.004).min(1.0) * (-t / (dur * 0.35)).exp();
            let x = (2.0 * std::f32::consts::PI * f * t).sin() + 0.2 * (4.0 * std::f32::consts::PI * f * t).sin();
            out.push(x * env * vol);
        }
    }
    out
}
