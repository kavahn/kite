//! Audio I/O for calls.
//!
//! We don't use WebRTC's built-in audio device module, because it mixes every remote track itself
//! and offers no per-track volume. Instead:
//!
//! - **Capture**: default input device (cpal) → mono 48 kHz → 10 ms frames → WebRTC APM (echo
//!   cancellation, noise suppression, AGC) → `NativeAudioSource` (published as the mic track).
//! - **Playout**: each remote audio track is read with `NativeAudioStream` into its own buffer;
//!   the output callback mixes them with per-stream gains, feeds the mix to the APM as the echo
//!   reference, and plays it on the default output device.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
};

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use livekit::webrtc::native::apm::AudioProcessingModule;
use parking_lot::Mutex;
use tracing::{info, warn};

use crate::media::Media;

pub const RATE: u32 = 48_000;
const FRAME_10MS: usize = (RATE / 100) as usize; // 480
/// Max buffered remote audio per track (stereo samples) before we drop the oldest: 200 ms.
const MAX_BUFFER: usize = (RATE as usize / 5) * 2;

struct Apm(AudioProcessingModule);
// The APM is only ever used behind a mutex.
unsafe impl Send for Apm {}

/// One remote audio track being played.
pub struct PlaySource {
    pub gain_key: String,
    /// Interleaved stereo f32 at 48 kHz.
    buf: Mutex<VecDeque<f32>>,
}

impl PlaySource {
    /// Push interleaved stereo i16 samples.
    pub fn push(&self, data: &[i16]) {
        let mut b = self.buf.lock();
        b.extend(data.iter().map(|s| *s as f32 / 32768.0));
        while b.len() > MAX_BUFFER {
            b.pop_front();
        }
    }
}

struct Shared {
    media: Arc<Media>,
    sources: Mutex<Vec<Arc<PlaySource>>>,
    apm: Mutex<Apm>,
    muted: AtomicBool,
    stop: AtomicBool,
}

pub struct AudioEngine {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl AudioEngine {
    /// Starts the audio devices. Processed 10 ms mono mic frames are sent on `mic_tx`.
    pub fn start(media: Arc<Media>, mic_tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>) -> Result<Self> {
        let shared = Arc::new(Shared {
            media,
            sources: Mutex::new(Vec::new()),
            apm: Mutex::new(Apm(AudioProcessingModule::new(true, true, true, true))),
            muted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let sh = shared.clone();
        // cpal streams aren't Send: own them on a dedicated thread.
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || {
                let streams = match open_streams(&sh, mic_tx) {
                    Ok(s) => {
                        let _ = ready_tx.send(Ok(()));
                        s
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while !sh.stop.load(Ordering::Relaxed) {
                    std::thread::park_timeout(std::time::Duration::from_millis(200));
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
        let s = Arc::new(PlaySource { gain_key, buf: Mutex::new(VecDeque::new()) });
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

fn pick_config(dev: &cpal::Device, input: bool) -> Result<(cpal::StreamConfig, cpal::SampleFormat)> {
    let default = if input { dev.default_input_config()? } else { dev.default_output_config()? };
    let ch = default.channels();
    // Prefer 48 kHz f32 if the device offers it (PipeWire's ALSA plugin always does).
    let ranges: Vec<_> = if input {
        dev.supported_input_configs()?.collect()
    } else {
        dev.supported_output_configs()?.collect()
    };
    for fmt in [cpal::SampleFormat::F32, cpal::SampleFormat::I16] {
        if let Some(r) = ranges.iter().find(|r| {
            r.sample_format() == fmt && r.channels() == ch && r.min_sample_rate() <= RATE && r.max_sample_rate() >= RATE
        }) {
            return Ok((cpal::StreamConfig { channels: r.channels(), sample_rate: RATE, buffer_size: cpal::BufferSize::Default }, fmt));
        }
    }
    Ok((default.config(), default.sample_format()))
}

struct Streams {
    _input: Option<cpal::Stream>,
    _output: cpal::Stream,
}

fn open_streams(sh: &Arc<Shared>, mic_tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>) -> Result<Streams> {
    let host = cpal::default_host();

    // ---------- output ----------
    let out_dev = host.default_output_device().context("no audio output device")?;
    let (out_cfg, out_fmt) = pick_config(&out_dev, false)?;
    info!("audio out: {:?} {:?} {:?}", out_dev.description().map(|d| d.name().to_owned()).ok(), out_cfg, out_fmt);
    let out_ch = out_cfg.channels as usize;
    let mut mixer = Mixer::new(sh.clone(), out_cfg.sample_rate);
    let err_fn = |e| warn!("audio stream error: {e}");
    let output = match out_fmt {
        cpal::SampleFormat::F32 => out_dev.build_output_stream::<f32, _, _>(
            out_cfg.clone(),
            move |data, _| mixer.fill(data, out_ch, |x| x),
            err_fn,
            None,
        )?,
        cpal::SampleFormat::I16 => out_dev.build_output_stream::<i16, _, _>(
            out_cfg.clone(),
            move |data, _| mixer.fill(data, out_ch, |x| (x.clamp(-1.0, 1.0) * 32767.0) as i16),
            err_fn,
            None,
        )?,
        f => return Err(anyhow!("unsupported output sample format {f:?}")),
    };
    output.play()?;

    // ---------- input ----------
    let input = match host.default_input_device() {
        None => {
            warn!("no microphone found; joining listen-only");
            None
        }
        Some(in_dev) => {
            let (in_cfg, in_fmt) = pick_config(&in_dev, true)?;
            info!("audio in: {:?} {:?} {:?}", in_dev.description().map(|d| d.name().to_owned()).ok(), in_cfg, in_fmt);
            let in_ch = in_cfg.channels as usize;
            let mut cap = Capture::new(sh.clone(), in_cfg.sample_rate, mic_tx);
            let stream = match in_fmt {
                cpal::SampleFormat::F32 => in_dev.build_input_stream::<f32, _, _>(
                    in_cfg,
                    move |data, _| cap.push(data, in_ch, |x| x),
                    err_fn,
                    None,
                )?,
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
        for (r, s) in self.rev.iter_mut().zip(&self.block) {
            *r = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        }
        let _ = self.sh.apm.lock().0.process_reverse_stream(&mut self.rev, RATE as i32, 2);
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
    acc: Vec<i16>,
    tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>,
}

impl Capture {
    fn new(sh: Arc<Shared>, device_rate: u32, tx: tokio::sync::mpsc::UnboundedSender<Vec<i16>>) -> Self {
        Self { sh, rs: Resampler::new(1, device_rate, RATE), mono: Vec::new(), resampled: Vec::new(), acc: Vec::new(), tx }
    }

    fn push<T: Copy>(&mut self, data: &[T], ch: usize, conv: impl Fn(T) -> f32) {
        self.mono.clear();
        self.mono.extend(data.chunks(ch).map(|f| f.iter().map(|s| conv(*s)).sum::<f32>() / ch as f32));
        self.resampled.clear();
        self.rs.process(&self.mono, &mut self.resampled);
        self.acc.extend(self.resampled.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16));
        while self.acc.len() >= FRAME_10MS {
            let mut frame: Vec<i16> = self.acc.drain(..FRAME_10MS).collect();
            let _ = self.sh.apm.lock().0.process_stream(&mut frame, RATE as i32, 1);
            let muted = self.sh.muted.load(Ordering::Relaxed);
            let rms = (frame.iter().map(|s| (*s as f32 / 32768.0).powi(2)).sum::<f32>() / FRAME_10MS as f32).sqrt();
            {
                let mut lvl = self.sh.media.mic_level.lock();
                *lvl = if muted { 0.0 } else { (*lvl * 0.8).max(rms * 4.0).min(1.0) };
            }
            if muted {
                frame.iter_mut().for_each(|s| *s = 0);
            }
            let _ = self.tx.send(frame);
        }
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
