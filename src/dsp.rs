//! Voice processing that runs after WebRTC's echo cancellation and noise suppression:
//! noise gate, parametric EQ, compressor and limiter, plus the settings that drive them.
//!
//! Everything works on 10 ms mono frames at 48 kHz, samples in -1..1.

use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

pub const RATE: f64 = 48_000.0;

pub fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn lin_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

// ───────────────────────────── settings ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum NoiseSuppression {
    Off,
    /// WebRTC's noise suppressor.
    #[default]
    Standard,
    /// RNNoise (a small neural network): removes keyboards, fans and background voices better.
    Rnnoise,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum InputMode {
    #[default]
    VoiceActivity,
    PushToTalk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BandKind {
    LowShelf,
    Peak,
    HighShelf,
    HighPass,
    LowPass,
    Notch,
}

impl BandKind {
    pub const ALL: [BandKind; 6] =
        [BandKind::LowShelf, BandKind::Peak, BandKind::HighShelf, BandKind::HighPass, BandKind::LowPass, BandKind::Notch];

    pub fn label(self) -> &'static str {
        match self {
            BandKind::LowShelf => "Low shelf",
            BandKind::Peak => "Band",
            BandKind::HighShelf => "High shelf",
            BandKind::HighPass => "High pass",
            BandKind::LowPass => "Low pass",
            BandKind::Notch => "Notch",
        }
    }

    /// Whether the band's gain does anything.
    pub fn has_gain(self) -> bool {
        matches!(self, BandKind::LowShelf | BandKind::Peak | BandKind::HighShelf)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Band {
    pub kind: BandKind,
    pub freq: f32,
    pub gain_db: f32,
    pub q: f32,
    pub enabled: bool,
}

impl Band {
    pub const fn new(kind: BandKind, freq: f32, gain_db: f32, q: f32) -> Self {
        Self { kind, freq, gain_db, q, enabled: true }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Eq {
    pub enabled: bool,
    pub bands: Vec<Band>,
}

impl Default for Eq {
    fn default() -> Self {
        Self {
            enabled: false,
            bands: vec![
                Band { enabled: false, ..Band::new(BandKind::HighPass, 70.0, 0.0, 0.71) },
                Band::new(BandKind::LowShelf, 120.0, 0.0, 0.71),
                Band::new(BandKind::Peak, 500.0, 0.0, 1.0),
                Band::new(BandKind::Peak, 2500.0, 0.0, 1.0),
                Band::new(BandKind::HighShelf, 8000.0, 0.0, 0.71),
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gate {
    pub enabled: bool,
    /// Decide by itself when you're talking (RNNoise's voice detector, or the noise floor).
    pub auto: bool,
    pub threshold_db: f32,
    pub attack_ms: f32,
    pub hold_ms: f32,
    pub release_ms: f32,
    /// How far the gate turns you down when closed.
    pub range_db: f32,
}

impl Default for Gate {
    fn default() -> Self {
        Self { enabled: true, auto: true, threshold_db: -50.0, attack_ms: 2.0, hold_ms: 250.0, release_ms: 120.0, range_db: -80.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Compressor {
    pub enabled: bool,
    pub threshold_db: f32,
    pub ratio: f32,
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

impl Default for Compressor {
    fn default() -> Self {
        Self { enabled: false, threshold_db: -24.0, ratio: 3.0, knee_db: 6.0, attack_ms: 5.0, release_ms: 120.0, makeup_db: 6.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limiter {
    pub enabled: bool,
    pub ceiling_db: f32,
    pub release_ms: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Self { enabled: true, ceiling_db: -1.0, release_ms: 60.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSettings {
    /// Device ids (cpal); `None` follows the system default.
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub input_gain_db: f32,
    pub echo_cancel: bool,
    pub noise: NoiseSuppression,
    pub auto_gain: bool,
    pub high_pass: bool,
    pub mode: InputMode,
    /// Keep sending this long after the push-to-talk key is released.
    pub ptt_release_ms: f32,
    pub gate: Gate,
    pub eq: Eq,
    pub comp: Compressor,
    pub limiter: Limiter,
    /// Join, leave and mute sounds.
    pub sounds: bool,
    pub sounds_volume: f32,
    pub preset: String,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        let mut s = Self {
            input_device: None,
            output_device: None,
            input_gain_db: 0.0,
            echo_cancel: true,
            noise: NoiseSuppression::Standard,
            auto_gain: true,
            high_pass: true,
            mode: InputMode::VoiceActivity,
            ptt_release_ms: 200.0,
            gate: Gate::default(),
            eq: Eq::default(),
            comp: Compressor::default(),
            limiter: Limiter::default(),
            sounds: true,
            sounds_volume: 0.5,
            preset: String::new(),
        };
        apply_preset(&mut s, PRESETS[0]);
        s
    }
}

pub const PRESETS: [&str; 5] = ["Standard", "Clear voice", "Broadcast", "Noisy room", "Studio mic"];

pub fn preset_hint(name: &str) -> &'static str {
    match name {
        "Standard" => "Echo cancellation, noise suppression and auto gain. Works with any mic.",
        "Clear voice" => "RNNoise, a gentle EQ lift for speech, light compression.",
        "Broadcast" => "Radio voice: fuller lows, presence, heavier compression.",
        "Noisy room" => "RNNoise and a firm gate for keyboards, fans and people nearby.",
        "Studio mic" => "Almost no processing, for a good mic and headphones.",
        _ => "",
    }
}

/// Set the processing to a preset (devices, input mode and sounds are kept).
pub fn apply_preset(s: &mut VoiceSettings, name: &str) {
    let eq_off = Eq::default();
    s.preset = name.to_owned();
    s.input_gain_db = 0.0;
    s.gate = Gate::default();
    s.limiter = Limiter::default();
    match name {
        "Clear voice" => {
            s.echo_cancel = true;
            s.noise = NoiseSuppression::Rnnoise;
            s.auto_gain = false;
            s.high_pass = true;
            s.eq = Eq {
                enabled: true,
                bands: vec![
                    Band::new(BandKind::HighPass, 80.0, 0.0, 0.71),
                    Band::new(BandKind::LowShelf, 200.0, -2.0, 0.71),
                    Band::new(BandKind::Peak, 3000.0, 3.0, 1.0),
                    Band::new(BandKind::HighShelf, 10000.0, 2.0, 0.71),
                ],
            };
            s.comp = Compressor { enabled: true, threshold_db: -24.0, ratio: 3.0, knee_db: 6.0, attack_ms: 5.0, release_ms: 120.0, makeup_db: 6.0 };
        }
        "Broadcast" => {
            s.echo_cancel = true;
            s.noise = NoiseSuppression::Rnnoise;
            s.auto_gain = false;
            s.high_pass = true;
            s.eq = Eq {
                enabled: true,
                bands: vec![
                    Band::new(BandKind::HighPass, 70.0, 0.0, 0.71),
                    Band::new(BandKind::LowShelf, 120.0, 3.0, 0.71),
                    Band::new(BandKind::Peak, 350.0, -3.0, 1.2),
                    Band::new(BandKind::Peak, 4000.0, 3.0, 0.9),
                    Band::new(BandKind::HighShelf, 12000.0, 3.0, 0.71),
                ],
            };
            s.comp = Compressor { enabled: true, threshold_db: -28.0, ratio: 4.0, knee_db: 8.0, attack_ms: 3.0, release_ms: 150.0, makeup_db: 9.0 };
        }
        "Noisy room" => {
            s.echo_cancel = true;
            s.noise = NoiseSuppression::Rnnoise;
            s.auto_gain = true;
            s.high_pass = true;
            s.gate = Gate { auto: false, threshold_db: -40.0, hold_ms: 200.0, ..Gate::default() };
            s.eq = Eq {
                enabled: true,
                bands: vec![
                    Band::new(BandKind::HighPass, 120.0, 0.0, 0.71),
                    Band::new(BandKind::Peak, 3000.0, 2.0, 1.0),
                    Band { enabled: false, ..Band::new(BandKind::HighShelf, 8000.0, 0.0, 0.71) },
                ],
            };
            s.comp = Compressor { enabled: true, threshold_db: -22.0, ratio: 2.5, knee_db: 6.0, attack_ms: 5.0, release_ms: 120.0, makeup_db: 4.0 };
        }
        "Studio mic" => {
            s.echo_cancel = false;
            s.noise = NoiseSuppression::Off;
            s.auto_gain = false;
            s.high_pass = true;
            s.gate = Gate { auto: false, threshold_db: -55.0, ..Gate::default() };
            s.eq = Eq { enabled: false, ..eq_off };
            s.comp = Compressor::default();
            s.limiter = Limiter { ceiling_db: -0.5, ..Limiter::default() };
        }
        _ => {
            s.preset = "Standard".to_owned();
            s.echo_cancel = true;
            s.noise = NoiseSuppression::Standard;
            s.auto_gain = true;
            s.high_pass = true;
            s.eq = eq_off;
            s.comp = Compressor::default();
        }
    }
}

// ───────────────────────────── biquads ─────────────────────────────

/// Normalised biquad coefficients (a0 = 1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Coefs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coefs {
    /// RBJ audio EQ cookbook.
    pub fn new(b: &Band, rate: f64) -> Self {
        let f = (b.freq as f64).clamp(10.0, rate * 0.49);
        let w0 = 2.0 * PI * f / rate;
        let (sn, cs) = w0.sin_cos();
        let q = (b.q as f64).clamp(0.05, 40.0);
        let alpha = sn / (2.0 * q);
        let a = 10f64.powf(b.gain_db as f64 / 40.0);
        let sa = 2.0 * a.sqrt() * alpha;
        let (b0, b1, b2, a0, a1, a2) = match b.kind {
            BandKind::Peak => (1.0 + alpha * a, -2.0 * cs, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cs, 1.0 - alpha / a),
            BandKind::LowShelf => (
                a * ((a + 1.0) - (a - 1.0) * cs + sa),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cs),
                a * ((a + 1.0) - (a - 1.0) * cs - sa),
                (a + 1.0) + (a - 1.0) * cs + sa,
                -2.0 * ((a - 1.0) + (a + 1.0) * cs),
                (a + 1.0) + (a - 1.0) * cs - sa,
            ),
            BandKind::HighShelf => (
                a * ((a + 1.0) + (a - 1.0) * cs + sa),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cs),
                a * ((a + 1.0) + (a - 1.0) * cs - sa),
                (a + 1.0) - (a - 1.0) * cs + sa,
                2.0 * ((a - 1.0) - (a + 1.0) * cs),
                (a + 1.0) - (a - 1.0) * cs - sa,
            ),
            BandKind::HighPass => ((1.0 + cs) / 2.0, -(1.0 + cs), (1.0 + cs) / 2.0, 1.0 + alpha, -2.0 * cs, 1.0 - alpha),
            BandKind::LowPass => ((1.0 - cs) / 2.0, 1.0 - cs, (1.0 - cs) / 2.0, 1.0 + alpha, -2.0 * cs, 1.0 - alpha),
            BandKind::Notch => (1.0, -2.0 * cs, 1.0, 1.0 + alpha, -2.0 * cs, 1.0 - alpha),
        };
        Coefs { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 }
    }

    /// Gain of this filter at `freq`, in dB.
    pub fn magnitude_db(&self, freq: f64, rate: f64) -> f64 {
        let w = 2.0 * PI * freq / rate;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let nr = self.b0 + self.b1 * c1 + self.b2 * c2;
        let ni = -(self.b1 * s1 + self.b2 * s2);
        let dr = 1.0 + self.a1 * c1 + self.a2 * c2;
        let di = -(self.a1 * s1 + self.a2 * s2);
        let num = nr * nr + ni * ni;
        let den = (dr * dr + di * di).max(1e-30);
        10.0 * (num / den).max(1e-30).log10()
    }
}

/// Transposed direct form II, f64 state (stable for low cutoffs).
#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    c: Coefs,
    z1: f64,
    z2: f64,
}

impl Biquad {
    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let c = &self.c;
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y as f32
    }
}

/// Combined response of all enabled bands at `freq`, in dB (for the EQ graph).
pub fn eq_response_db(eq: &Eq, freq: f64) -> f64 {
    eq.bands.iter().filter(|b| b.enabled).map(|b| Coefs::new(b, RATE).magnitude_db(freq, RATE)).sum()
}

// ───────────────────────────── dynamics ─────────────────────────────

fn coef(ms: f32) -> f32 {
    let n = (ms.max(0.01) / 1000.0) * RATE as f32;
    (-1.0 / n).exp()
}

/// Static gain computer of the compressor: gain change in dB (≤ 0) for an input level.
pub fn comp_curve(c: &Compressor, x_db: f32) -> f32 {
    let over = x_db - c.threshold_db;
    let slope = 1.0 / c.ratio.max(1.0) - 1.0;
    let knee = c.knee_db.max(0.0);
    if 2.0 * over < -knee {
        0.0
    } else if knee > 0.0 && 2.0 * over.abs() <= knee {
        slope * (over + knee / 2.0).powi(2) / (2.0 * knee)
    } else {
        slope * over
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FrameMeter {
    /// RMS level going into the gate (after noise suppression), dBFS.
    pub input_db: f32,
    /// RMS level that is sent, dBFS.
    pub output_db: f32,
    pub output_peak_db: f32,
    pub gate_open: bool,
    /// Most gain reduction by the compressor in this frame (≤ 0 dB).
    pub comp_db: f32,
    /// Most gain reduction by the limiter in this frame (≤ 0 dB).
    pub limit_db: f32,
    pub noise_floor_db: f32,
}

pub struct Chain {
    s: VoiceSettings,
    eq: Vec<Biquad>,
    gate_gain: f32,
    gate_open: bool,
    hold_left: f32,
    noise_floor_db: f32,
    comp_env_db: f32,
    lim_gain: f32,
}

impl Chain {
    pub fn new(s: &VoiceSettings) -> Self {
        let mut c = Self {
            s: s.clone(),
            eq: Vec::new(),
            gate_gain: 1.0,
            gate_open: true,
            hold_left: 0.0,
            noise_floor_db: -60.0,
            comp_env_db: 0.0,
            lim_gain: 1.0,
        };
        c.update(s);
        c
    }

    /// New settings; filter state is kept when the bands are just retuned.
    pub fn update(&mut self, s: &VoiceSettings) {
        let bands: Vec<&Band> = s.eq.bands.iter().filter(|b| b.enabled).collect();
        if bands.len() != self.eq.len() {
            self.eq = vec![Biquad::default(); bands.len()];
        }
        for (bq, b) in self.eq.iter_mut().zip(bands) {
            bq.c = Coefs::new(b, RATE);
        }
        self.s = s.clone();
    }

    pub fn input_gain(&self) -> f32 {
        db_to_lin(self.s.input_gain_db)
    }

    /// Gate, EQ, compressor and limiter, in place. `vad` is RNNoise's voice probability if it ran.
    pub fn process(&mut self, frame: &mut [f32], vad: Option<f32>) -> FrameMeter {
        let n = frame.len().max(1) as f32;
        let rms = (frame.iter().map(|x| x * x).sum::<f32>() / n).sqrt();
        let input_db = lin_to_db(rms);

        // Noise floor: falls quickly, rises ~2 dB/s.
        if input_db < self.noise_floor_db {
            self.noise_floor_db += (input_db - self.noise_floor_db) * 0.2;
        } else {
            self.noise_floor_db += 0.02;
        }
        self.noise_floor_db = self.noise_floor_db.clamp(-90.0, -25.0);

        // ---- gate ----
        let g = &self.s.gate;
        let open = if !g.enabled {
            true
        } else {
            let talking = if g.auto {
                match vad {
                    Some(p) => p > 0.6 || (self.gate_open && p > 0.25),
                    None => input_db > (self.noise_floor_db + 12.0).max(-62.0),
                }
            } else {
                // 3 dB hysteresis so it doesn't chatter at the threshold.
                input_db > g.threshold_db || (self.gate_open && input_db > g.threshold_db - 3.0)
            };
            if talking {
                self.hold_left = g.hold_ms / 1000.0 * RATE as f32;
                true
            } else {
                self.hold_left -= n;
                self.hold_left > 0.0
            }
        };
        self.gate_open = open;
        let target = if open { 1.0 } else { db_to_lin(g.range_db) };
        let gc = if target > self.gate_gain { coef(g.attack_ms) } else { coef(g.release_ms) };

        // ---- per sample ----
        let c = self.s.comp.clone();
        let (att, rel) = (coef(c.attack_ms), coef(c.release_ms));
        let makeup = db_to_lin(c.makeup_db);
        let ceil = db_to_lin(self.s.limiter.ceiling_db);
        let lrel = coef(self.s.limiter.release_ms);
        let (eq_on, comp_on, lim_on) = (self.s.eq.enabled, c.enabled, self.s.limiter.enabled);
        let (mut comp_min, mut lim_min, mut peak, mut sq) = (0f32, 1f32, 0f32, 0f32);
        for x in frame.iter_mut() {
            self.gate_gain = target + (self.gate_gain - target) * gc;
            let mut y = *x * self.gate_gain;
            if eq_on {
                for bq in &mut self.eq {
                    y = bq.run(y);
                }
            }
            if comp_on {
                let gr = comp_curve(&c, lin_to_db(y.abs()));
                let k = if gr < self.comp_env_db { att } else { rel };
                self.comp_env_db = gr + (self.comp_env_db - gr) * k;
                comp_min = comp_min.min(self.comp_env_db);
                y *= db_to_lin(self.comp_env_db) * makeup;
            }
            if lim_on {
                let p = y.abs();
                let want = if p * self.lim_gain > ceil { ceil / p } else { 1.0 };
                self.lim_gain = if want < self.lim_gain { want } else { want + (self.lim_gain - want) * lrel };
                lim_min = lim_min.min(self.lim_gain);
                y = (y * self.lim_gain).clamp(-ceil, ceil);
            }
            let y = if y.is_finite() { y.clamp(-1.0, 1.0) } else { 0.0 };
            peak = peak.max(y.abs());
            sq += y * y;
            *x = y;
        }
        FrameMeter {
            input_db,
            output_db: lin_to_db((sq / n).sqrt()),
            output_peak_db: lin_to_db(peak),
            gate_open: open,
            comp_db: comp_min,
            limit_db: lin_to_db(lim_min),
            noise_floor_db: self.noise_floor_db,
        }
    }
}

// ───────────────────────────── spectrum ─────────────────────────────

/// Magnitude spectrum (dBFS per bin, `n/2` bins) of the last `n` samples, Hann windowed.
/// `n` must be a power of two.
pub fn spectrum(samples: &[f32]) -> Vec<f32> {
    let n = samples.len();
    debug_assert!(n.is_power_of_two());
    let mut re: Vec<f32> = samples
        .iter()
        .enumerate()
        .map(|(i, s)| s * (0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos()))
        .collect();
    let mut im = vec![0f32; n];
    // Bit reversal.
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if j > i {
            re.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (ws, wc) = ang.sin_cos();
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1f32, 0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * cr - im[b] * ci;
                let ti = re[b] * ci + im[b] * cr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let ncr = cr * wc - ci * ws;
                ci = cr * ws + ci * wc;
                cr = ncr;
            }
        }
        len <<= 1;
    }
    // Hann window has a coherent gain of 0.5: a full-scale sine reads ~0 dBFS.
    let scale = 4.0 / n as f32;
    (0..n / 2).map(|k| lin_to_db((re[k] * re[k] + im[k] * im[k]).sqrt() * scale)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amp: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / RATE as f32).sin()).collect()
    }

    #[test]
    fn peak_band_boosts_its_frequency_only() {
        let b = Band::new(BandKind::Peak, 1000.0, 6.0, 1.0);
        let c = Coefs::new(&b, RATE);
        assert!((c.magnitude_db(1000.0, RATE) - 6.0).abs() < 0.01);
        assert!(c.magnitude_db(50.0, RATE).abs() < 0.2);
        assert!(c.magnitude_db(15000.0, RATE).abs() < 0.3);
        let hp = Coefs::new(&Band::new(BandKind::HighPass, 100.0, 0.0, 0.707), RATE);
        assert!((hp.magnitude_db(100.0, RATE) + 3.0).abs() < 0.1);
        assert!(hp.magnitude_db(25.0, RATE) < -20.0);
        let ls = Coefs::new(&Band::new(BandKind::LowShelf, 200.0, -4.0, 0.707), RATE);
        assert!((ls.magnitude_db(20.0, RATE) + 4.0).abs() < 0.2);
    }

    #[test]
    fn filter_matches_its_response() {
        let mut s = VoiceSettings::default();
        s.gate.enabled = false;
        s.limiter.enabled = false;
        s.eq = Eq { enabled: true, bands: vec![Band::new(BandKind::Peak, 1000.0, 6.0, 1.0)] };
        let mut ch = Chain::new(&s);
        let mut buf = sine(1000.0, 0.1, 48_000);
        for f in buf.chunks_mut(480) {
            ch.process(f, None);
        }
        let tail = &buf[24_000..];
        let peak = tail.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!((lin_to_db(peak / 0.1) - 6.0).abs() < 0.2, "{}", lin_to_db(peak / 0.1));
    }

    #[test]
    fn compressor_and_limiter_hold_levels() {
        let c = Compressor { threshold_db: -20.0, ratio: 4.0, knee_db: 0.0, ..Compressor::default() };
        assert_eq!(comp_curve(&c, -30.0), 0.0);
        assert!((comp_curve(&c, -8.0) + 9.0).abs() < 1e-4); // 12 dB over → 3 dB over
        let mut s = VoiceSettings::default();
        s.gate.enabled = false;
        s.eq.enabled = false;
        s.comp = Compressor::default();
        s.limiter = Limiter { enabled: true, ceiling_db: -6.0, release_ms: 50.0 };
        let mut ch = Chain::new(&s);
        let mut buf = sine(440.0, 0.99, 9600);
        for f in buf.chunks_mut(480) {
            ch.process(f, None);
        }
        let ceil = db_to_lin(-6.0);
        assert!(buf.iter().all(|x| x.abs() <= ceil + 1e-6));
    }

    #[test]
    fn gate_closes_on_silence_and_opens_on_speech() {
        let mut s = VoiceSettings::default();
        s.gate = Gate { enabled: true, auto: false, threshold_db: -40.0, hold_ms: 0.0, ..Gate::default() };
        s.limiter.enabled = false;
        let mut ch = Chain::new(&s);
        let mut quiet = sine(300.0, 0.001, 48_000);
        let mut m = FrameMeter::default();
        for f in quiet.chunks_mut(480) {
            m = ch.process(f, None);
        }
        assert!(!m.gate_open);
        assert!(quiet[40_000..].iter().all(|x| x.abs() < 1e-5)); // below -100 dBFS
        let mut loud = sine(300.0, 0.3, 960);
        for f in loud.chunks_mut(480) {
            m = ch.process(f, None);
        }
        assert!(m.gate_open);
    }

    #[test]
    fn spectrum_finds_a_sine() {
        let n = 2048;
        let bin = 100;
        let f = bin as f32 * RATE as f32 / n as f32;
        let s = spectrum(&sine(f, 0.5, n));
        let (k, v) = s.iter().enumerate().fold((0, f32::MIN), |(bk, bv), (k, v)| if *v > bv { (k, *v) } else { (bk, bv) });
        assert_eq!(k, bin);
        assert!((v - lin_to_db(0.5)).abs() < 0.5, "{v}");
    }

    #[test]
    fn presets_round_trip_through_json() {
        for p in PRESETS {
            let mut s = VoiceSettings::default();
            apply_preset(&mut s, p);
            let back: VoiceSettings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(back, s);
        }
        // Missing fields fall back to defaults (old prefs files).
        let s: VoiceSettings = serde_json::from_str("{\"input_gain_db\": 3.0}").unwrap();
        assert_eq!(s.input_gain_db, 3.0);
        assert!(s.limiter.enabled);
    }
}
