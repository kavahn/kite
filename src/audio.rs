//! Audio I/O for calls (and the mic test in Settings).
//!
//! We don't use WebRTC's built-in audio device module, because it mixes every remote track itself
//! and offers no per-track volume. Instead:
//!
//! - **Capture**: chosen input device (cpal) → mono 48 kHz → 10 ms frames → input gain → WebRTC
//!   APM (echo cancellation, noise suppression, auto gain, high-pass, each optional) → RNNoise
//!   (optional) → gate, EQ, compressor, limiter ([`crate::dsp`]) → mute / push-to-talk →
//!   `NativeAudioSource` (published as the mic track).
//! - **Playout**: each remote audio track is read with `NativeAudioStream` into its own buffer;
//!   the output callback mixes them with per-stream gains plus UI sounds, feeds the mix to the APM
//!   as the echo reference, adds the mic-test loopback, and plays it on the chosen output device.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use livekit::webrtc::native::apm::AudioProcessingModule;
use parking_lot::Mutex;
use tracing::{info, warn};

use crate::{
    dsp::{self, Chain, NoiseSuppression, VoiceSettings},
    media::{Media, MicMeter},
};

pub const RATE: u32 = 48_000;
const FRAME_10MS: usize = (RATE / 100) as usize; // 480
/// Max buffered remote audio per track (stereo samples): 120 ms. Past that (clock drift between
/// the call and your speakers), trim back to 40 ms instead of sitting at the maximum.
const MAX_BUFFER: usize = (RATE as usize * 12 / 100) * 2;
const TRIM_TO: usize = (RATE as usize * 4 / 100) * 2;
/// The mic-test loopback keeps at most 30 ms queued (stereo samples). Mic and speakers run on
/// separate clocks, so without a tight cap the echo slowly falls behind.
const MAX_LOOPBACK: usize = FRAME_10MS * 3 * 2;
/// Requested device buffer (frames at 48 kHz) on PulseAudio/PipeWire, whose defaults are huge:
/// mic delivered in 10 ms pieces, playback kept ~40 ms ahead (2 × 960 frames... see cpal).
const PULSE_IN_FRAMES: u32 = 480;
const PULSE_OUT_FRAMES: u32 = 960;
/// Samples kept for the spectrum display.
pub const SCOPE_LEN: usize = 4096;

struct Apm(AudioProcessingModule);
// The APM is only ever used behind a mutex.
unsafe impl Send for Apm {}

fn new_apm(v: &VoiceSettings) -> Apm {
    Apm(AudioProcessingModule::new(v.echo_cancel, v.auto_gain, v.high_pass, v.noise == NoiseSuppression::Standard))
}

/// One remote audio track being played.
pub struct PlaySource {
    pub gain_key: String,
    /// Interleaved stereo f32 at 48 kHz.
    buf: Mutex<VecDeque<f32>>,
}

impl PlaySource {
    fn new(gain_key: String) -> Self {
        Self { gain_key, buf: Mutex::new(VecDeque::new()) }
    }

    /// Push interleaved stereo i16 samples.
    pub fn push(&self, data: &[i16]) {
        let mut b = self.buf.lock();
        b.extend(data.iter().map(|s| *s as f32 / 32768.0));
        if b.len() > MAX_BUFFER {
            let extra = (b.len() - TRIM_TO) & !1;
            b.drain(..extra);
        }
    }

    /// Mic-test loopback: kept short so you hear yourself without delay.
    fn push_mono(&self, data: &[f32]) {
        let mut b = self.buf.lock();
        for s in data {
            b.push_back(*s);
            b.push_back(*s);
        }
        if b.len() > MAX_LOOPBACK {
            let extra = (b.len() - FRAME_10MS * 2) & !1;
            b.drain(..extra);
        }
    }
}

struct Shared {
    media: Arc<Media>,
    sources: Mutex<Vec<Arc<PlaySource>>>,
    /// Mic test: your own processed voice.
    loopback: PlaySource,
    apm: Mutex<Apm>,
    muted: AtomicBool,
    stop: AtomicBool,
}

pub struct AudioEngine {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

/// An audio device the user can pick.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

/// Input and output devices of the default host (PulseAudio/PipeWire on Linux, WASAPI on
/// Windows, CoreAudio on macOS).
pub fn list_devices() -> (Vec<DeviceInfo>, Vec<DeviceInfo>) {
    let host = cpal::default_host();
    let info = |d: &cpal::Device| -> Option<DeviceInfo> {
        let id = d.id().ok()?.to_string();
        let name = d.description().map(|x| x.name().to_owned()).unwrap_or_else(|_| id.clone());
        Some(DeviceInfo { id, name })
    };
    let mut inputs: Vec<DeviceInfo> = host.input_devices().map(|ds| ds.filter_map(|d| info(&d)).collect()).unwrap_or_default();
    // PulseAudio lists every output's "monitor" as an input; nobody wants to talk through those.
    inputs.retain(|d| !d.id.ends_with(".monitor") && !d.name.starts_with("Monitor of "));
    let outputs = host.output_devices().map(|ds| ds.filter_map(|d| info(&d)).collect()).unwrap_or_default();
    (inputs, outputs)
}

impl AudioEngine {
    /// Starts the audio devices. Processed 10 ms mono mic frames are sent on `mic_tx`.
    pub fn start(media: Arc<Media>, mic_tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>) -> Result<Self> {
        let v = media.voice.lock().clone();
        let shared = Arc::new(Shared {
            media,
            sources: Mutex::new(Vec::new()),
            loopback: PlaySource::new("loopback".into()),
            apm: Mutex::new(new_apm(&v)),
            muted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let sh = shared.clone();
        // cpal streams aren't Send: own them on a dedicated thread.
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let mut seen_gen = sh.media.device_gen.load(Ordering::Relaxed);
                let mut streams = match open_streams(&sh, mic_tx.clone()) {
                    Ok(s) => {
                        let _ = ready_tx.send(Ok(()));
                        Some(s)
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while !sh.stop.load(Ordering::Relaxed) {
                    std::thread::park_timeout(Duration::from_millis(200));
                    let now = sh.media.device_gen.load(Ordering::Relaxed);
                    if now != seen_gen {
                        // A different device was picked: reopen without leaving the call.
                        seen_gen = now;
                        drop(streams.take());
                        match open_streams(&sh, mic_tx.clone()) {
                            Ok(s) => {
                                *sh.media.audio_error.lock() = None;
                                streams = Some(s);
                            }
                            Err(e) => {
                                warn!("reopening audio devices: {e:#}");
                                *sh.media.audio_error.lock() = Some(format!("{e:#}"));
                            }
                        }
                        sh.media.repaint();
                    }
                }
                drop(streams);
            })?;
        ready_rx.recv().map_err(|_| anyhow!("audio thread died"))??;
        Ok(Self { shared, thread: Some(thread) })
    }

    pub fn set_muted(&self, m: bool) {
        self.shared.muted.store(m, Ordering::Relaxed);
    }

    pub fn add_source(&self, gain_key: String) -> Arc<PlaySource> {
        let s = Arc::new(PlaySource::new(gain_key));
        self.shared.sources.lock().push(s.clone());
        s
    }

    pub fn remove_source(&self, s: &Arc<PlaySource>) {
        self.shared.sources.lock().retain(|x| !Arc::ptr_eq(x, s));
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
        *self.shared.media.meter.lock() = MicMeter::default();
        *self.shared.media.mic_level.lock() = 0.0;
    }
}

/// Streaming linear resampler for interleaved audio.
struct Resampler {
    ch: usize,
    step: f64,
    pos: f64,
    prev: Vec<f32>,
}

impl Resampler {
    fn new(ch: usize, from: u32, to: u32) -> Self {
        Self { ch, step: from as f64 / to as f64, pos: 0.0, prev: vec![0.0; ch] }
    }
    fn passthrough(&self) -> bool {
        self.step == 1.0
    }
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.passthrough() {
            out.extend_from_slice(input);
            return;
        }
        let ch = self.ch;
        let frames = (input.len() / ch) as isize;
        if frames == 0 {
            return;
        }
        // Index -1 is the last frame of the previous call.
        let at = |i: isize, c: usize| if i < 0 { self.prev[c] } else { input[i as usize * ch + c] };
        while (self.pos.floor() as isize) < frames - 1 {
            let i = self.pos.floor() as isize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..ch {
                let a = at(i, c);
                let b = at(i + 1, c);
                out.push(a + (b - a) * t);
            }
            self.pos += self.step;
        }
        self.pos -= frames as f64;
        self.prev.copy_from_slice(&input[(frames as usize - 1) * ch..frames as usize * ch]);
    }
}

fn pick_config(dev: &cpal::Device, input: bool, host: cpal::HostId) -> Result<(cpal::StreamConfig, cpal::SampleFormat)> {
    let default = if input { dev.default_input_config()? } else { dev.default_output_config()? };
    let ch = default.channels();
    // Prefer 48 kHz f32 if the device offers it (PipeWire always does).
    let ranges: Vec<_> = if input {
        dev.supported_input_configs()?.collect()
    } else {
        dev.supported_output_configs()?.collect()
    };
    for fmt in [cpal::SampleFormat::F32, cpal::SampleFormat::I16] {
        if let Some(r) = ranges.iter().find(|r| {
            r.sample_format() == fmt && r.channels() == ch && r.min_sample_rate() <= RATE && r.max_sample_rate() >= RATE
        }) {
            return Ok((cpal::StreamConfig { channels: r.channels(), sample_rate: RATE, buffer_size: buffer_size(r.buffer_size(), input, host) }, fmt));
        }
    }
    Ok((default.config(), default.sample_format()))
}

/// Small fixed buffers on PulseAudio/PipeWire; the platform default everywhere else.
fn buffer_size(supported: &cpal::SupportedBufferSize, input: bool, host: cpal::HostId) -> cpal::BufferSize {
    #[cfg(target_os = "linux")]
    if host == cpal::HostId::PulseAudio {
        let want = if input { PULSE_IN_FRAMES } else { PULSE_OUT_FRAMES };
        return cpal::BufferSize::Fixed(match supported {
            cpal::SupportedBufferSize::Range { min, max } => want.clamp(*min, (*max).max(*min)),
            cpal::SupportedBufferSize::Unknown => want,
        });
    }
    let _ = (supported, input, host);
    cpal::BufferSize::Default
}

/// The chosen device, or the default one if it isn't there any more.
fn find_device(host: &cpal::Host, id: Option<&str>, input: bool) -> Option<cpal::Device> {
    if let Some(id) = id {
        let mut devs = if input { host.input_devices().ok() } else { host.output_devices().ok() }?;
        if let Some(d) = devs.find(|d| d.id().map(|x| x.to_string()).as_deref() == Ok(id)) {
            return Some(d);
        }
        warn!("audio device {id} not found; using the default");
    }
    if input { host.default_input_device() } else { host.default_output_device() }
}

fn dev_name(d: &cpal::Device) -> String {
    d.description().map(|x| x.name().to_owned()).unwrap_or_else(|_| "Default".into())
}

struct Streams {
    _input: Option<cpal::Stream>,
    _output: cpal::Stream,
}

fn open_streams(sh: &Arc<Shared>, mic_tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>) -> Result<Streams> {
    match open_streams_on(sh, cpal::default_host(), mic_tx.clone()) {
        Ok(s) => Ok(s),
        #[cfg(target_os = "linux")]
        Err(e) => {
            // The PulseAudio host failed (no pipewire-pulse?): fall back to plain ALSA.
            warn!("audio via {:?} failed ({e:#}); trying ALSA", cpal::default_host().id());
            let alsa = cpal::host_from_id(cpal::HostId::Alsa).context("ALSA host")?;
            open_streams_on(sh, alsa, mic_tx).map_err(|e2| anyhow!("{e:#}; ALSA: {e2:#}"))
        }
        #[cfg(not(target_os = "linux"))]
        Err(e) => Err(e),
    }
}

fn open_streams_on(sh: &Arc<Shared>, host: cpal::Host, mic_tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>) -> Result<Streams> {
    let (want_in, want_out) = {
        let v = sh.media.voice.lock();
        (v.input_device.clone(), v.output_device.clone())
    };

    // ---------- output ----------
    let out_dev = find_device(&host, want_out.as_deref(), false).context("no audio output device")?;
    let (out_cfg, out_fmt) = pick_config(&out_dev, false, host.id())?;
    let out_name = dev_name(&out_dev);
    info!("audio out ({:?}): {out_name} {:?} {:?}", host.id(), out_cfg, out_fmt);
    let out_ch = out_cfg.channels as usize;
    let mut mixer = Mixer::new(sh.clone(), out_cfg.sample_rate);
    let err_fn = |e| warn!("audio stream error: {e}");
    let output = match out_fmt {
        cpal::SampleFormat::F32 => {
            out_dev.build_output_stream::<f32, _, _>(out_cfg, move |data, _| mixer.fill(data, out_ch, |x| x), err_fn, None)?
        }
        cpal::SampleFormat::I16 => out_dev.build_output_stream::<i16, _, _>(
            out_cfg,
            move |data, _| mixer.fill(data, out_ch, |x| (x.clamp(-1.0, 1.0) * 32767.0) as i16),
            err_fn,
            None,
        )?,
        f => return Err(anyhow!("unsupported output sample format {f:?}")),
    };
    output.play()?;

    // ---------- input ----------
    let mut in_name = "No microphone".to_owned();
    let input = match find_device(&host, want_in.as_deref(), true) {
        None => {
            warn!("no microphone found; joining listen-only");
            None
        }
        Some(in_dev) => {
            let (in_cfg, in_fmt) = pick_config(&in_dev, true, host.id())?;
            in_name = dev_name(&in_dev);
            info!("audio in ({:?}): {in_name} {:?} {:?}", host.id(), in_cfg, in_fmt);
            let in_ch = in_cfg.channels as usize;
            let mut cap = Capture::new(sh.clone(), in_cfg.sample_rate, mic_tx);
            let stream = match in_fmt {
                cpal::SampleFormat::F32 => {
                    in_dev.build_input_stream::<f32, _, _>(in_cfg, move |data, _| cap.push(data, in_ch, |x| x), err_fn, None)?
                }
                cpal::SampleFormat::I16 => in_dev.build_input_stream::<i16, _, _>(
                    in_cfg,
                    move |data, _| cap.push(data, in_ch, |x| x as f32 / 32768.0),
                    err_fn,
                    None,
                )?,
                f => return Err(anyhow!("unsupported input sample format {f:?}")),
            };
            stream.play()?;
            Some(stream)
        }
    };
    *sh.media.devices_in_use.lock() = (in_name, out_name);
    Ok(Streams { _input: input, _output: output })
}

struct Mixer {
    sh: Arc<Shared>,
    rs: Resampler,
    /// Mixed audio at the device rate, interleaved stereo.
    ready: VecDeque<f32>,
    block: Vec<f32>,
    rev: Vec<i16>,
    tmp: Vec<f32>,
}

impl Mixer {
    fn new(sh: Arc<Shared>, device_rate: u32) -> Self {
        Self {
            sh,
            rs: Resampler::new(2, RATE, device_rate),
            ready: VecDeque::new(),
            block: vec![0.0; FRAME_10MS * 2],
            rev: vec![0; FRAME_10MS * 2],
            tmp: Vec::new(),
        }
    }

    /// Mix one 10 ms block at 48 kHz, feed the APM echo reference, resample to the device rate.
    fn mix_block(&mut self) {
        self.block.iter_mut().for_each(|s| *s = 0.0);
        let media = &self.sh.media;
        let deaf = media.deafened.load(Ordering::Relaxed);
        let master = *media.master.lock();
        for src in self.sh.sources.lock().iter() {
            let g = if deaf { 0.0 } else { media.gain(&src.gain_key) * master };
            let mut b = src.buf.lock();
            let n = self.block.len().min(b.len());
            for (o, s) in self.block.iter_mut().zip(b.drain(..n)) {
                *o += s * g;
            }
        }
        {
            let mut sfx = media.sfx.lock();
            for f in self.block.chunks_mut(2) {
                let Some(s) = sfx.pop_front() else { break };
                f[0] += s;
                f[1] += s;
            }
        }
        for (r, s) in self.rev.iter_mut().zip(&self.block) {
            *r = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        }
        let _ = self.sh.apm.lock().0.process_reverse_stream(&mut self.rev, RATE as i32, 2);
        // The mic test is added after the echo reference, so the canceller doesn't remove you.
        {
            let mut b = self.sh.loopback.buf.lock();
            if media.loopback.load(Ordering::Relaxed) {
                let n = self.block.len().min(b.len());
                for (o, s) in self.block.iter_mut().zip(b.drain(..n)) {
                    *o += s;
                }
            } else {
                b.clear();
            }
        }
        self.tmp.clear();
        self.rs.process(&self.block, &mut self.tmp);
        self.ready.extend(self.tmp.drain(..));
    }

    fn fill<T: Copy>(&mut self, data: &mut [T], ch: usize, conv: impl Fn(f32) -> T) {
        let frames = data.len() / ch;
        while self.ready.len() < frames * 2 {
            self.mix_block();
        }
        for f in 0..frames {
            let l = self.ready.pop_front().unwrap_or(0.0);
            let r = self.ready.pop_front().unwrap_or(0.0);
            let frame = &mut data[f * ch..(f + 1) * ch];
            match ch {
                1 => frame[0] = conv((l + r) * 0.5),
                _ => {
                    frame[0] = conv(l);
                    frame[1] = conv(r);
                    for x in &mut frame[2..] {
                        *x = conv(0.0);
                    }
                }
            }
        }
    }
}

struct Capture {
    sh: Arc<Shared>,
    rs: Resampler,
    mono: Vec<f32>,
    resampled: Vec<f32>,
    acc: Vec<f32>,
    tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>,
    seen_gen: u64,
    settings: VoiceSettings,
    chain: Chain,
    rnnoise: Option<Box<nnnoiseless::DenoiseState<'static>>>,
    rn_in: Vec<f32>,
    rn_out: Vec<f32>,
    ptt_last: Option<Instant>,
}

impl Capture {
    fn new(sh: Arc<Shared>, device_rate: u32, tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>) -> Self {
        let settings = sh.media.voice.lock().clone();
        let seen_gen = sh.media.voice_gen.load(Ordering::Relaxed);
        let chain = Chain::new(&settings);
        let rnnoise = (settings.noise == NoiseSuppression::Rnnoise).then(nnnoiseless::DenoiseState::new);
        Self {
            sh,
            rs: Resampler::new(1, device_rate, RATE),
            mono: Vec::new(),
            resampled: Vec::new(),
            acc: Vec::new(),
            tx,
            seen_gen,
            settings,
            chain,
            rnnoise,
            rn_in: vec![0.0; FRAME_10MS],
            rn_out: vec![0.0; FRAME_10MS],
            ptt_last: None,
        }
    }

    /// Pick up changed settings (cheap check per frame).
    fn refresh(&mut self) {
        let seen_gen = self.sh.media.voice_gen.load(Ordering::Relaxed);
        if seen_gen == self.seen_gen {
            return;
        }
        self.seen_gen = seen_gen;
        let new = self.sh.media.voice.lock().clone();
        let apm_changed = new.echo_cancel != self.settings.echo_cancel
            || new.auto_gain != self.settings.auto_gain
            || new.high_pass != self.settings.high_pass
            || (new.noise == NoiseSuppression::Standard) != (self.settings.noise == NoiseSuppression::Standard);
        if apm_changed {
            *self.sh.apm.lock() = new_apm(&new);
        }
        if new.noise == NoiseSuppression::Rnnoise && self.rnnoise.is_none() {
            self.rnnoise = Some(nnnoiseless::DenoiseState::new());
        } else if new.noise != NoiseSuppression::Rnnoise {
            self.rnnoise = None;
        }
        self.chain.update(&new);
        self.settings = new;
    }

    fn push<T: Copy>(&mut self, data: &[T], ch: usize, conv: impl Fn(T) -> f32) {
        self.mono.clear();
        self.mono.extend(data.chunks(ch).map(|f| f.iter().map(|s| conv(*s)).sum::<f32>() / ch as f32));
        self.resampled.clear();
        self.rs.process(&self.mono, &mut self.resampled);
        self.acc.extend_from_slice(&self.resampled);
        while self.acc.len() >= FRAME_10MS {
            let frame: Vec<f32> = self.acc.drain(..FRAME_10MS).collect();
            self.frame(frame);
        }
    }

    fn frame(&mut self, mut frame: Vec<f32>) {
        self.refresh();
        let media = self.sh.media.clone();

        // Input gain, then WebRTC's APM (works on i16).
        let g = self.chain.input_gain();
        let mut pcm: Vec<i16> = frame.iter().map(|s| ((s * g).clamp(-1.0, 1.0) * 32767.0) as i16).collect();
        let _ = self.sh.apm.lock().0.process_stream(&mut pcm, RATE as i32, 1);

        // RNNoise wants i16-range floats.
        let mut vad = None;
        if let Some(rn) = self.rnnoise.as_mut() {
            for (d, s) in self.rn_in.iter_mut().zip(&pcm) {
                *d = *s as f32;
            }
            vad = Some(rn.process_frame(&mut self.rn_out, &self.rn_in));
            for (d, s) in frame.iter_mut().zip(&self.rn_out) {
                *d = s / 32768.0;
            }
        } else {
            for (d, s) in frame.iter_mut().zip(&pcm) {
                *d = *s as f32 / 32768.0;
            }
        }

        let m = self.chain.process(&mut frame, vad);

        // Push to talk, with a short tail after release so word endings aren't cut.
        let ptt_mode = self.settings.mode == dsp::InputMode::PushToTalk;
        let now = Instant::now();
        if media.ptt_down.load(Ordering::Relaxed) || media.ptt_window.load(Ordering::Relaxed) {
            self.ptt_last = Some(now);
        }
        let ptt_open = !ptt_mode
            || self.ptt_last.is_some_and(|t| now.duration_since(t).as_secs_f32() * 1000.0 <= self.settings.ptt_release_ms);
        let muted = self.sh.muted.load(Ordering::Relaxed);
        let sending = !muted && ptt_open;
        let transmitting = sending && m.gate_open;

        {
            let mut lvl = media.mic_level.lock();
            let x = if transmitting { dsp::db_to_lin(m.output_db) * 4.0 } else { 0.0 };
            *lvl = (*lvl * 0.8).max(x).min(1.0);
        }
        *media.meter.lock() = MicMeter { frame: m, vad: vad.unwrap_or(0.0), transmitting, updated: Some(now) };
        {
            let mut sc = media.scope.lock();
            sc.extend(frame.iter().copied());
            while sc.len() > SCOPE_LEN {
                sc.pop_front();
            }
        }
        if media.loopback.load(Ordering::Relaxed) {
            // The test plays what others would hear, including push-to-talk.
            if ptt_open {
                self.sh.loopback.push_mono(&frame);
            } else {
                self.sh.loopback.push_mono(&[0.0; FRAME_10MS]);
            }
        }
        if !sending {
            frame.iter_mut().for_each(|s| *s = 0.0);
        }
        let out: Vec<i16> = frame.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16).collect();
        let _ = self.tx.send(out);
    }
}

#[cfg(test)]
mod tests {
    use super::Resampler;

    #[test]
    fn resampler_ratio() {
        let mut r = Resampler::new(1, 44_100, 48_000);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&vec![0.5; 441], &mut out);
        }
        // 1 s in → ~1 s out
        assert!((out.len() as i64 - 48_000).abs() < 4, "{}", out.len());
        assert!(out.iter().skip(10).all(|s| (*s - 0.5).abs() < 1e-6));
    }
}

#[cfg(test)]
mod device_list {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    /// `cargo test callback_sizes -- --ignored --nocapture`: opens the default mic and speakers for
    /// one second (silence out, nothing kept) and prints the callback sizes the server gives us.
    #[test]
    #[ignore]
    fn callback_sizes() {
        let host = cpal::default_host();
        let (o, i) = (host.default_output_device().unwrap(), host.default_input_device().unwrap());
        let (oc, of) = super::pick_config(&o, false, host.id()).unwrap();
        let (ic, ifm) = super::pick_config(&i, true, host.id()).unwrap();
        println!("host {:?} out {oc:?} {of:?} in {ic:?} {ifm:?}", host.id());
        let osz = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let isz = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
        let (a, b) = (osz.clone(), isz.clone());
        let och = oc.channels as usize;
        let ich = ic.channels as usize;
        let os = o.build_output_stream::<f32, _, _>(oc, move |d, _| { d.fill(0.0); a.lock().push(d.len() / och) }, |e| eprintln!("{e}"), None).unwrap();
        let is = i.build_input_stream::<f32, _, _>(ic, move |d: &[f32], _| b.lock().push(d.len() / ich), |e| eprintln!("{e}"), None).unwrap();
        os.play().unwrap();
        is.play().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
        drop((os, is));
        let (o, i) = (osz.lock(), isz.lock());
        println!("out callbacks/s {} max frames {:?}", o.len(), o.iter().max());
        println!("in  callbacks/s {} max frames {:?}", i.len(), i.iter().max());
    }

    /// `cargo test list_devices -- --ignored --nocapture`: prints devices without opening them.
    #[test]
    #[ignore]
    fn list_devices() {
        let (i, o) = super::list_devices();
        println!("host: {:?}", cpal::traits::HostTrait::default_input_device(&cpal::default_host()).is_some());
        for d in i {
            println!("IN  {} [{}]", d.name, d.id);
        }
        for d in o {
            println!("OUT {} [{}]", d.name, d.id);
        }
    }
}
