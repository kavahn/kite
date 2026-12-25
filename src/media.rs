//! State shared directly between the media pipeline and the UI (too high-rate for the event
//! channel): decoded video frames and per-stream volume.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, OnceLock},
};

use parking_lot::Mutex;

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
}

/// Discord-style volume controls: one per user (their mic) and one per screen share audio.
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

    pub fn repaint(&self) {
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
    }
}
