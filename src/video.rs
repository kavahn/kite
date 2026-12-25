//! Video helpers built on the `ffmpeg` command-line tool: reading a clip's size and length,
//! grabbing a poster frame for the thumbnail, compressing a clip to fit one upload, and
//! playing a clip inside the chat.
//!
//! ffmpeg is found next to Kite's own executable (the Windows installer bundles it) or on the
//! PATH. Without it, videos still send and open in the system player; they just have no
//! thumbnail and no inline playback.

use std::{
    collections::VecDeque,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use tracing::warn;

fn command(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    c.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// The ffmpeg executable, if there is one.
pub fn ffmpeg() -> Option<&'static Path> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
            let bundled = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(name)));
            let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(name)).find(|f| f.is_file()));
            let found = bundled.filter(|f| f.is_file()).or(on_path)?;
            // Make sure it runs.
            let ok = command(&found).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
            ok.then_some(found)
        })
        .as_deref()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Probe {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    pub has_audio: bool,
}

/// Reads size, length and whether there's sound, from `ffmpeg -i`'s description of the file.
pub fn probe(path: &Path) -> Option<Probe> {
    let out = command(ffmpeg()?).args(["-hide_banner", "-nostdin", "-i"]).arg(path).output().ok()?;
    parse_probe(&String::from_utf8_lossy(&out.stderr))
}

fn parse_probe(text: &str) -> Option<Probe> {
    let mut p = Probe { width: 0, height: 0, duration_ms: 0, has_audio: false };
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Duration: ") {
            let t = rest.split(',').next()?.trim();
            let mut parts = t.split(':');
            if let (Some(h), Some(m), Some(s)) = (parts.next(), parts.next(), parts.next()) {
                if let (Ok(h), Ok(m), Ok(s)) = (h.parse::<f64>(), m.parse::<f64>(), s.parse::<f64>()) {
                    p.duration_ms = ((h * 3600.0 + m * 60.0 + s) * 1000.0) as u64;
                }
            }
        } else if line.starts_with("Stream #") && line.contains(": Video: ") && p.width == 0 {
            // "... Video: h264 (High), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 ...], ..."
            for tok in line.split(|c: char| c == ',' || c == ' ') {
                if let Some((w, h)) = tok.split_once('x') {
                    if let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) {
                        if w > 0 && h > 0 {
                            p.width = w;
                            p.height = h;
                            break;
                        }
                    }
                }
            }
            // Phone clips: "rotate: 90" / "displaymatrix: rotation of -90.00 degrees" swap sides.
        } else if line.starts_with("Stream #") && line.contains(": Audio: ") {
            p.has_audio = true;
        } else if (line.contains("rotation of -90") || line.contains("rotation of 90") || line == "rotate          : 90" || line == "rotate          : 270")
            && p.width > 0
        {
            std::mem::swap(&mut p.width, &mut p.height);
        }
    }
    (p.width > 0).then_some(p)
}

/// A JPEG poster frame, at most `max_w` wide: (jpeg, width, height).
pub fn poster(path: &Path, duration_ms: u64, max_w: u32) -> Option<(Vec<u8>, u32, u32)> {
    let at = (duration_ms as f64 / 1000.0 / 3.0).min(1.0);
    let out = command(ffmpeg()?)
        .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-ss"])
        .arg(format!("{at:.2}"))
        .arg("-i")
        .arg(path)
        .args(["-frames:v", "1", "-vf"])
        .arg(format!("scale='min({max_w},iw)':-2"))
        .args(["-f", "image2pipe", "-c:v", "mjpeg", "-q:v", "4", "pipe:1"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if out.stdout.is_empty() {
        return None;
    }
    let img = image::load_from_memory_with_format(&out.stdout, image::ImageFormat::Jpeg).ok()?;
    Some((out.stdout, img.width(), img.height()))
}

/// Re-encodes a clip (H.264 + AAC MP4, at most 1080p) so it fits in `target_bytes`.
/// `progress` gets 0..1. Returns the new file, in the same cache folder as decrypted files.
pub fn compress(
    path: &Path,
    probe: &Probe,
    target_bytes: u64,
    out_dir: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f32),
) -> Result<PathBuf> {
    let exe = ffmpeg().context("ffmpeg isn't installed")?;
    let secs = (probe.duration_ms as f64 / 1000.0).max(1.0);
    let audio_bps = if probe.has_audio { 128_000.0 } else { 0.0 };
    // 6% for container overhead and rate-control overshoot.
    let video_bps = (target_bytes as f64 * 8.0 * 0.94 / secs - audio_bps).floor();
    if video_bps < 150_000.0 {
        bail!("the video is too long to fit at a watchable quality ({:.0} min)", secs / 60.0);
    }
    // Lower bitrates look better at lower resolutions.
    let max_h = match video_bps as u64 {
        b if b >= 4_000_000 => 1080,
        b if b >= 1_800_000 => 720,
        b if b >= 800_000 => 540,
        _ => 360,
    };
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
    let out = out_dir.join(format!("{}-compressed.mp4", crate::files::sanitize_name(&stem)));
    let _ = std::fs::remove_file(&out);
    let vb = format!("{}", video_bps as u64);
    let mut cmd = command(exe);
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-map", "0:a:0?", "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p"])
        .args(["-b:v", &vb, "-maxrate", &vb, "-bufsize"])
        .arg(format!("{}", video_bps as u64 * 2))
        .arg("-vf")
        .arg(format!("scale=-2:'min({max_h},ih)'"))
        .args(["-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart", "-progress", "pipe:1", "-nostats"])
        .arg(&out)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("starting ffmpeg")?;
    let mut stdout = child.stdout.take().context("ffmpeg output")?;
    let mut buf = [0u8; 4096];
    let mut line = String::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&out);
            bail!("cancelled");
        }
        let n = stdout.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        line.push_str(&String::from_utf8_lossy(&buf[..n]));
        while let Some(i) = line.find('\n') {
            let l: String = line.drain(..=i).collect();
            if let Some(us) = l.trim().strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()) {
                progress((us / 1e6 / secs).clamp(0.0, 1.0) as f32);
            }
        }
    }
    let status = child.wait()?;
    if !status.success() {
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut err);
        }
        let _ = std::fs::remove_file(&out);
        bail!("ffmpeg failed: {}", err.lines().last().unwrap_or("unknown error"));
    }
    let size = std::fs::metadata(&out)?.len();
    if size > target_bytes {
        let _ = std::fs::remove_file(&out);
        bail!("the compressed video still came out too big");
    }
    Ok(out)
}

// ───────────────────────────── playback ─────────────────────────────

/// One decoded frame, RGBA.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub generation: u64,
}

/// Plays a local file: one ffmpeg process paces and decodes video to raw RGBA, another decodes
/// the sound for the default output device. Pause and seek restart both at the new position.
pub struct Player {
    pub path: PathBuf,
    pub probe: Probe,
    pub frame: Arc<Mutex<Option<Frame>>>,
    /// Display size of decoded frames.
    pub size: (u32, u32),
    volume: Arc<AtomicU64>,
    run: Option<Run>,
    /// Position when paused, or where the current run started.
    base_ms: u64,
    started: Option<Instant>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

struct Run {
    stop: Arc<AtomicBool>,
    children: Vec<Child>,
    _stream: Option<cpal::Stream>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Player {
    pub fn new(path: PathBuf, probe: Probe, max_w: u32, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        let w = probe.width.min(max_w).max(2) & !1;
        let h = ((probe.height as u64 * w as u64 / probe.width.max(1) as u64) as u32).max(2) & !1;
        Player {
            path,
            probe,
            frame: Arc::new(Mutex::new(None)),
            size: (w, h),
            volume: Arc::new(AtomicU64::new(1.0f64.to_bits())),
            run: None,
            base_ms: 0,
            started: None,
            repaint,
        }
    }

    pub fn playing(&self) -> bool {
        self.run.is_some()
    }

    pub fn position_ms(&self) -> u64 {
        let p = self.base_ms + self.started.map(|t| t.elapsed().as_millis() as u64).unwrap_or(0);
        p.min(self.probe.duration_ms.max(1))
    }

    pub fn finished(&self) -> bool {
        self.playing() && self.probe.duration_ms > 0 && self.position_ms() >= self.probe.duration_ms
    }

    pub fn volume(&self) -> f32 {
        f64::from_bits(self.volume.load(Ordering::Relaxed)) as f32
    }

    pub fn set_volume(&self, v: f32) {
        self.volume.store((v.clamp(0.0, 1.0) as f64).to_bits(), Ordering::Relaxed);
    }

    pub fn pause(&mut self) {
        if self.run.is_some() {
            self.base_ms = self.position_ms();
            self.started = None;
            self.run = None;
        }
    }

    pub fn play(&mut self) {
        if self.finished() || self.base_ms >= self.probe.duration_ms.saturating_sub(100) {
            self.base_ms = 0;
        }
        self.run = None;
        match self.start(self.base_ms) {
            Ok(run) => {
                self.run = Some(run);
                self.started = Some(Instant::now());
            }
            Err(e) => warn!("video playback: {e:#}"),
        }
    }

    pub fn seek(&mut self, ms: u64) {
        let was = self.playing();
        self.run = None;
        self.started = None;
        self.base_ms = ms.min(self.probe.duration_ms);
        if was {
            self.play();
        } else {
            // Show the frame at the new position.
            self.preview_frame();
        }
    }

    /// Decodes a single frame at the current position (for the paused picture).
    pub fn preview_frame(&mut self) {
        let Some(exe) = ffmpeg() else { return };
        let (w, h) = self.size;
        let out = command(exe)
            .args(["-hide_banner", "-loglevel", "error", "-ss"])
            .arg(format!("{:.3}", self.base_ms as f64 / 1000.0))
            .arg("-i")
            .arg(&self.path)
            .args(["-frames:v", "1", "-vf"])
            .arg(format!("scale={w}:{h}"))
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"])
            .stderr(Stdio::null())
            .output();
        if let Ok(o) = out {
            if o.stdout.len() == (w * h * 4) as usize {
                let mut f = self.frame.lock();
                let generation = f.as_ref().map(|f| f.generation + 1).unwrap_or(1);
                *f = Some(Frame { width: w, height: h, rgba: o.stdout, generation });
                (self.repaint)();
            }
        }
    }

    fn start(&self, from_ms: u64) -> Result<Run> {
        let exe = ffmpeg().context("ffmpeg isn't installed")?;
        let stop = Arc::new(AtomicBool::new(false));
        let ss = format!("{:.3}", from_ms as f64 / 1000.0);
        let (w, h) = self.size;
        let mut video = command(exe)
            .args(["-hide_banner", "-loglevel", "error", "-re", "-ss", &ss, "-i"])
            .arg(&self.path)
            .args(["-an", "-vf"])
            .arg(format!("scale={w}:{h}"))
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("starting ffmpeg")?;
        let mut out = video.stdout.take().context("ffmpeg output")?;
        let frame = self.frame.clone();
        let repaint = self.repaint.clone();
        let st = stop.clone();
        std::thread::Builder::new().name("video-decode".into()).spawn(move || {
            let len = (w * h * 4) as usize;
            let mut generation = frame.lock().as_ref().map(|f| f.generation).unwrap_or(0);
            loop {
                let mut buf = vec![0u8; len];
                if st.load(Ordering::Relaxed) || out.read_exact(&mut buf).is_err() {
                    break;
                }
                generation += 1;
                *frame.lock() = Some(Frame { width: w, height: h, rgba: buf, generation });
                repaint();
            }
        })?;
        let mut children = vec![video];
        let mut stream = None;
        if self.probe.has_audio {
            match self.start_audio(exe, &ss, &stop) {
                Ok((child, s)) => {
                    children.push(child);
                    stream = Some(s);
                }
                Err(e) => warn!("video sound: {e:#}"),
            }
        }
        Ok(Run { stop, children, _stream: stream })
    }

    fn start_audio(&self, exe: &Path, ss: &str, stop: &Arc<AtomicBool>) -> Result<(Child, cpal::Stream)> {
        let device = cpal::default_host().default_output_device().context("no sound output")?;
        let config = device.default_output_config()?;
        let rate = config.sample_rate();
        let channels = config.channels() as usize;
        let mut child = command(exe)
            .args(["-hide_banner", "-loglevel", "error", "-re", "-ss", ss, "-i"])
            .arg(&self.path)
            .args(["-vn", "-f", "f32le", "-ac"])
            .arg(channels.to_string())
            .arg("-ar")
            .arg(rate.to_string())
            .arg("pipe:1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("starting ffmpeg")?;
        let mut out = child.stdout.take().context("ffmpeg output")?;
        let queue: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
        let q = queue.clone();
        let st = stop.clone();
        let cap = rate as usize * channels; // one second
        std::thread::Builder::new().name("video-sound".into()).spawn(move || {
            let mut buf = [0u8; 4096];
            while !st.load(Ordering::Relaxed) {
                let Ok(n) = out.read(&mut buf) else { break };
                if n == 0 {
                    break;
                }
                let mut q = q.lock();
                for c in buf[..n].chunks_exact(4) {
                    q.push_back(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
                }
                while q.len() > cap {
                    q.pop_front();
                }
            }
        })?;
        let vol = self.volume.clone();
        let err = |e| warn!("video sound output: {e}");
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device.build_output_stream(
                config.config(),
                move |data: &mut [f32], _| {
                    let v = f64::from_bits(vol.load(Ordering::Relaxed)) as f32;
                    let mut q = queue.lock();
                    for s in data.iter_mut() {
                        *s = q.pop_front().unwrap_or(0.0) * v;
                    }
                },
                err,
                None,
            )?,
            cpal::SampleFormat::I16 => device.build_output_stream(
                config.config(),
                move |data: &mut [i16], _| {
                    let v = f64::from_bits(vol.load(Ordering::Relaxed)) as f32;
                    let mut q = queue.lock();
                    for s in data.iter_mut() {
                        *s = (q.pop_front().unwrap_or(0.0) * v * 32767.0).clamp(-32768.0, 32767.0) as i16;
                    }
                },
                err,
                None,
            )?,
            other => bail!("unsupported output format {other:?}"),
        };
        stream.play()?;
        Ok((child, stream))
    }
}

pub fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ffmpeg_description() {
        let text = "Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'clip.mp4':\n  Duration: 00:01:02.50, start: 0.000000, bitrate: 8000 kb/s\n  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(tv, bt709, progressive), 2560x1440 [SAR 1:1 DAR 16:9], 7800 kb/s, 60 fps\n  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 192 kb/s\n";
        assert_eq!(parse_probe(text), Some(Probe { width: 2560, height: 1440, duration_ms: 62_500, has_audio: true }));
        assert_eq!(parse_probe("garbage"), None);
    }

    #[test]
    #[ignore]
    fn real_clip_round_trip() {
        // FFMPEG test clip: `ffmpeg -f lavfi -i testsrc=size=1280x720:rate=30 -f lavfi -i sine -t 5 /tmp/t.mp4`
        let dir = std::env::temp_dir().join("kite-video-test");
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("t.mp4");
        let ok = Command::new(ffmpeg().expect("ffmpeg"))
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "testsrc=size=1280x720:rate=30", "-f", "lavfi", "-i", "sine", "-t", "5"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(ok.success());
        let p = probe(&src).unwrap();
        assert_eq!((p.width, p.height, p.has_audio), (1280, 720, true));
        assert!((4900..5200).contains(&p.duration_ms), "{p:?}");
        let (jpg, w, _) = poster(&src, p.duration_ms, 800).unwrap();
        assert!(!jpg.is_empty() && w == 800);
        let out = compress(&src, &p, 400_000, &dir, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() <= 400_000);
    }
}
