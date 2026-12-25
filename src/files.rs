//! Attachments: streaming uploads and downloads, images for the chat, link previews.
//!
//! Uploads go to the homeserver's media repository (on the user's own server). Cloudflare, in
//! front of the server, refuses any request over 100 MB, and Synapse has its own `max_upload_size`,
//! so a file bigger than one upload may carry is encrypted as one AES-CTR stream and sent in
//! several uploads. The event points at the first part (so the format stays valid Matrix) and
//! lists every part under `com.kavahn.parts`. Other apps can't put the parts back together: they
//! fetch the first part and fail its hash check, rather than silently saving a truncated file.
//! Single-part files are ordinary Matrix attachments that every client opens.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use aes::{
    Aes256,
    cipher::{KeyIvInit, StreamCipher},
};
use anyhow::{Context, Result, anyhow, bail};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use eframe::egui::ColorImage;
use futures_util::StreamExt;
use matrix_sdk::{
    Client, Room,
    config::RequestConfig,
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{
        OwnedMxcUri, UInt,
        events::room::{EncryptedFileHash, EncryptedFileHashAlgorithm, EncryptedFileInfo, MediaSource},
    },
};
use rand::RngCore;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Semaphore,
};
use tracing::{info, warn};

use crate::{
    shared::{ImageState, Preview, PreviewState, Shared, TransferState},
    timeline::PARTS_FIELD,
    types::Attachment,
};

type Aes256Ctr = ctr::Ctr128BE<Aes256>;

/// Cloudflare (free and pro plans) rejects request bodies over 100 MB; stay well under.
const MAX_PART: u64 = 90 * 1024 * 1024;
/// Images bigger than this aren't decoded for a thumbnail or preview.
const MAX_DECODE: u64 = 40 * 1024 * 1024;

static IMAGE_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));
static PREVIEW_SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(3));

// ───────────────────────────── names and paths ─────────────────────────────

/// A file name from someone else, made safe to create on any OS.
pub fn sanitize_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut s: String = base
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    s = s.trim().trim_end_matches(['.', ' ']).trim_start_matches('.').to_owned();
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1",
        "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if s.is_empty() || RESERVED.contains(&stem.as_str()) {
        s = format!("file_{s}");
    }
    if s.chars().count() > 180 {
        let ext = Path::new(&s).extension().map(|e| e.to_string_lossy().into_owned());
        let mut short: String = s.chars().take(160).collect();
        if let Some(e) = ext {
            short = format!("{short}.{e}");
        }
        s = short;
    }
    s
}

/// File types that are safe to hand to the system's default app (no programs or scripts).
pub fn safe_to_open(name: &str, mime: Option<&str>) -> bool {
    let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    const OK_EXT: [&str; 34] = [
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "avif", "heic", "mp4", "mkv", "webm", "mov", "avi", "m4v", "mp3",
        "ogg", "opus", "flac", "wav", "m4a", "aac", "pdf", "txt", "md", "csv", "log", "json", "odt", "ods", "odp",
        "docx", "xlsx", "pptx", "zip",
    ];
    let mime_ok = mime.is_some_and(|m| m.starts_with("image/") || m.starts_with("video/") || m.starts_with("audio/"));
    OK_EXT.contains(&ext.as_str()) || (ext.is_empty() && mime_ok)
}

fn downloads_dir() -> PathBuf {
    dirs::download_dir().or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from("."))
}

fn open_cache_dir() -> PathBuf {
    let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join(crate::theme::APP_ID).join("files");
    let _ = crate::session::private_dir(&dir);
    dir
}

/// Files decrypted for "Open" and pasted images are only needed briefly; remove any older than a
/// day at startup so decrypted copies don't pile up.
pub fn clean_open_cache() {
    let Ok(entries) = std::fs::read_dir(open_cache_dir()) else { return };
    let day = std::time::Duration::from_secs(24 * 3600);
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > day);
        if old && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Pick `dir/name`, or `dir/name (1)` etc., without ever replacing an existing file.
fn reserve(dir: &Path, name: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let p = Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name.to_owned());
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for i in 0..1000 {
        let candidate = if i == 0 { dir.join(name) } else { dir.join(format!("{stem} ({i}){ext}")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    bail!("could not find a free file name in {}", dir.display())
}

pub fn human_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else if (v - v.round()).abs() < 0.05 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// The largest body one upload may carry: the server's limit, and Cloudflare's.
pub async fn part_size(client: &Client, shared: &Shared) -> u64 {
    let cached = *shared.server_max_upload.lock();
    let server = match cached {
        Some(v) => v,
        None => match client.load_or_fetch_max_upload_size().await {
            Ok(v) => {
                let v = u64::from(v);
                *shared.server_max_upload.lock() = Some(v);
                v
            }
            Err(e) => {
                warn!("max upload size: {e}");
                50 * 1024 * 1024
            }
        },
    };
    server.saturating_sub(64 * 1024).clamp(1024 * 1024, MAX_PART)
}

// ───────────────────────────── upload ─────────────────────────────

struct Enc {
    cipher: Aes256Ctr,
    key: [u8; 32],
    iv: [u8; 16],
    sha: Sha256,
}

impl Enc {
    fn new() -> Self {
        let mut key = [0u8; 32];
        let mut iv = [0u8; 16];
        let mut rng = rand::rng();
        rng.fill_bytes(&mut key);
        // Spec: only the first 8 bytes are random; the rest is the block counter.
        rng.fill_bytes(&mut iv[..8]);
        Self { cipher: Aes256Ctr::new(&key.into(), &iv.into()), key, iv, sha: Sha256::new() }
    }
    fn apply(&mut self, buf: &mut [u8]) {
        self.cipher.apply_keystream(buf);
        self.sha.update(&*buf);
    }
    fn file_json(self, url: &str) -> Value {
        json!({
            "url": url,
            "key": { "kty": "oct", "key_ops": ["encrypt", "decrypt"], "alg": "A256CTR",
                     "k": URL_SAFE_NO_PAD.encode(self.key), "ext": true },
            "iv": STANDARD_NO_PAD.encode(self.iv),
            "hashes": { "sha256": STANDARD_NO_PAD.encode(self.sha.finalize()) },
            "v": "v2",
        })
    }
}

/// Upload one buffer, reporting progress as `base + sent`; cancellable.
async fn upload_part(
    client: &Client,
    mime: &mime::Mime,
    data: Vec<u8>,
    shared: &Arc<Shared>,
    id: u64,
    base: u64,
    cancel: &Arc<AtomicBool>,
) -> Result<OwnedMxcUri> {
    let len = data.len() as u64;
    // Generous timeout: at 1 MB/s a 90 MB part takes 90 s.
    let timeout = Duration::from_secs(120 + len / (256 * 1024));
    let mut req = client.media().upload(mime, data, Some(RequestConfig::new().timeout(timeout).retry_limit(2)));
    let mut progress = req.subscribe_to_send_progress();
    let watcher = {
        let shared = shared.clone();
        tokio::spawn(async move {
            while let Some(p) = progress.next().await {
                shared.update_transfer(id, |t| t.done = base + p.current as u64);
            }
        })
    };
    let cancelled = {
        let cancel = cancel.clone();
        async move {
            while !cancel.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    let res = tokio::select! {
        r = req.into_future() => r.map(|r| r.content_uri).map_err(|e| anyhow!("{e}")),
        _ = cancelled => Err(anyhow!("cancelled")),
    };
    watcher.abort();
    res
}

fn thumbnail_jpeg(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>, u32, u32)> {
    let img = decode_limited(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    let t = img.thumbnail(800, 600).to_rgb8();
    let (tw, th) = (t.width(), t.height());
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80).encode_image(&t).ok()?;
    Some((w, h, out.into_inner(), tw, th))
}

pub async fn upload(client: Client, room: Room, path: PathBuf, reply_to: Option<String>, compress: bool, shared: Arc<Shared>) {
    if compress {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "video".into());
        let (id, cancel) = shared.add_transfer(true, Some(room.room_id().to_owned()), name.clone(), 0);
        shared.update_transfer(id, |t| t.note = Some("Compressing so it fits in one upload…".into()));
        let target = part_size(&client, &shared).await;
        let (src, sh, c) = (path.clone(), shared.clone(), cancel.clone());
        let res = tokio::task::spawn_blocking(move || {
            let probe = crate::video::probe(&src).context("couldn't read the video")?;
            crate::video::compress(&src, &probe, target, &open_cache_dir(), &c, |p| {
                sh.update_transfer(id, |t| t.note = Some(format!("Compressing so it fits in one upload… {:.0}%", p * 100.0)));
            })
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        shared.remove_transfer(id);
        match res {
            Ok(small) => {
                Box::pin(upload(client, room, small, reply_to, false, shared)).await;
            }
            Err(e) => {
                let (id, _) = shared.add_transfer(true, Some(room.room_id().to_owned()), name, 0);
                let state = if cancel.load(Ordering::Relaxed) { TransferState::Cancelled } else { TransferState::Failed(format!("{e:#}")) };
                shared.update_transfer(id, |t| t.state = state);
            }
        }
        return;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let size = match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_file() => m.len(),
        Ok(_) => {
            let (id, _) = shared.add_transfer(true, Some(room.room_id().to_owned()), name, 0);
            shared.update_transfer(id, |t| t.state = TransferState::Failed("not a file".into()));
            return;
        }
        Err(e) => {
            let (id, _) = shared.add_transfer(true, Some(room.room_id().to_owned()), name, 0);
            shared.update_transfer(id, |t| t.state = TransferState::Failed(e.to_string()));
            return;
        }
    };
    let (id, cancel) = shared.add_transfer(true, Some(room.room_id().to_owned()), name.clone(), size);
    match upload_inner(&client, &room, &path, &name, size, reply_to, &shared, id, &cancel).await {
        Ok(()) => shared.update_transfer(id, |t| {
            t.done = t.total;
            t.state = TransferState::Done;
        }),
        Err(e) => {
            let msg = format!("{e:#}");
            warn!("upload of {name} failed: {msg}");
            shared.update_transfer(id, |t| {
                t.state = if cancel.load(Ordering::Relaxed) { TransferState::Cancelled } else { TransferState::Failed(msg) }
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn upload_inner(
    client: &Client,
    room: &Room,
    path: &Path,
    name: &str,
    size: u64,
    reply_to: Option<String>,
    shared: &Arc<Shared>,
    id: u64,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let part = part_size(client, shared).await;
    let n_parts = size.div_ceil(part).max(1);
    let multi = n_parts > 1;
    // Split files are always encrypted, even in unencrypted rooms: the hash check is what makes
    // other apps fail loudly instead of saving only the first part.
    // Ask the server if the state isn't known yet; if even that fails, encrypt anyway.
    let room_encrypted = room.latest_encryption_state().await.map(|s| s.is_encrypted()).unwrap_or(true);
    let encrypted = room_encrypted || multi;
    if multi {
        let note = format!("Sent in {n_parts} parts (each upload is limited to {}). Only Kite can download it; Element can't.", human_size(part));
        shared.update_transfer(id, |t| t.note = Some(note));
    }
    let octet: mime::Mime = mime::APPLICATION_OCTET_STREAM;
    let part_mime = if encrypted { &octet } else { &mime };

    // Image thumbnail + dimensions (also makes Element show a preview).
    let mut info = json!({ "mimetype": mime.essence_str(), "size": size });
    let is_image = mime.type_() == mime::IMAGE && !multi;
    if is_image && size <= MAX_DECODE {
        let bytes = tokio::fs::read(path).await?;
        if let Some((w, h, thumb, tw, th)) = tokio::task::spawn_blocking(move || thumbnail_jpeg(&bytes)).await? {
            info["w"] = json!(w);
            info["h"] = json!(h);
            if w > 800 || h > 600 {
                let tlen = thumb.len();
                let mut thumb = thumb;
                let tinfo = json!({ "mimetype": "image/jpeg", "size": tlen, "w": tw, "h": th });
                if encrypted {
                    let mut enc = Enc::new();
                    enc.apply(&mut thumb);
                    let uri = upload_part(client, &octet, thumb, shared, id, 0, cancel).await?;
                    info["thumbnail_file"] = enc.file_json(uri.as_str());
                } else {
                    let uri = upload_part(client, &mime::IMAGE_JPEG, thumb, shared, id, 0, cancel).await?;
                    info["thumbnail_url"] = json!(uri.as_str());
                }
                info["thumbnail_info"] = tinfo;
            }
        }
    }

    // Video: size, length and a poster frame, so Kite and Element show a player, not a file.
    let is_video = mime.type_() == mime::VIDEO;
    if is_video && crate::video::ffmpeg().is_some() {
        let src = path.to_owned();
        let meta = tokio::task::spawn_blocking(move || {
            let p = crate::video::probe(&src)?;
            Some((p, crate::video::poster(&src, p.duration_ms, 800)))
        })
        .await
        .ok()
        .flatten();
        if let Some((p, poster)) = meta {
            info["w"] = json!(p.width);
            info["h"] = json!(p.height);
            info["duration"] = json!(p.duration_ms);
            if let Some((mut jpg, tw, th)) = poster {
                let tinfo = json!({ "mimetype": "image/jpeg", "size": jpg.len(), "w": tw, "h": th });
                if encrypted {
                    let mut enc = Enc::new();
                    enc.apply(&mut jpg);
                    let uri = upload_part(client, &octet, jpg, shared, id, 0, cancel).await?;
                    info["thumbnail_file"] = enc.file_json(uri.as_str());
                } else {
                    let uri = upload_part(client, &mime::IMAGE_JPEG, jpg, shared, id, 0, cancel).await?;
                    info["thumbnail_url"] = json!(uri.as_str());
                }
                info["thumbnail_info"] = tinfo;
            }
        }
    }

    // Stream the file part by part; at most one part is in memory.
    let mut file = tokio::fs::File::open(path).await.with_context(|| format!("opening {}", path.display()))?;
    let mut enc = encrypted.then(Enc::new);
    let mut uris = Vec::new();
    let mut sent = 0u64;
    for _ in 0..n_parts {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let want = part.min(size - sent) as usize;
        let mut buf = vec![0u8; want];
        file.read_exact(&mut buf).await.context("reading the file")?;
        if let Some(e) = enc.as_mut() {
            e.apply(&mut buf);
        }
        let uri = upload_part(client, part_mime, buf, shared, id, sent, cancel).await?;
        uris.push(uri.to_string());
        sent += want as u64;
        info!("uploaded part {}/{} of {name}", uris.len(), n_parts);
    }

    // Split videos stay m.video (with their parts) so Kite plays them; other apps see the
    // body text explaining they need Kite.
    let msgtype = if multi && !is_video {
        "m.file"
    } else {
        match mime.type_() {
            mime::IMAGE => "m.image",
            mime::VIDEO => "m.video",
            mime::AUDIO => "m.audio",
            _ => "m.file",
        }
    };
    let mut content = json!({ "msgtype": msgtype, "body": name, "filename": name, "info": info });
    if multi {
        content["body"] = json!(format!(
            "{name} ({}, split into {n_parts} parts: download it with Kite)",
            human_size(size)
        ));
        content[PARTS_FIELD] = json!(uris);
    }
    match enc {
        Some(e) => content["file"] = e.file_json(&uris[0]),
        None => content["url"] = json!(uris[0]),
    }
    if let Some(r) = reply_to {
        content["m.relates_to"] = json!({ "m.in_reply_to": { "event_id": r } });
    }
    room.send_raw("m.room.message", content).await.context("posting the message")?;
    Ok(())
}

// ───────────────────────────── download ─────────────────────────────

fn mxc_download_url(client: &Client, mxc: &str) -> Result<reqwest::Url> {
    let rest = mxc.strip_prefix("mxc://").context("not an mxc:// URI")?;
    let (server, media) = rest.split_once('/').context("bad mxc URI")?;
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.:[]".contains(c));
    if !ok(server) || !ok(media) {
        bail!("bad mxc URI");
    }
    let mut url = client.homeserver();
    url.set_path(&format!("/_matrix/client/v1/media/download/{server}/{media}"));
    Ok(url)
}

pub async fn download(client: Client, file: Attachment, open_after: bool, shared: Arc<Shared>) {
    let name = sanitize_name(&file.name);
    let (id, cancel) = shared.add_transfer(false, None, name.clone(), file.size.unwrap_or(0));
    shared.update_transfer(id, |t| t.auto_dismiss = open_after);
    let dir = if open_after { open_cache_dir() } else { downloads_dir() };
    let res = async {
        let dest = reserve(&dir, &name)?;
        let r = download_to(&client, &file, &dest, &shared, id, &cancel).await;
        if r.is_err() {
            let _ = tokio::fs::remove_file(&dest).await;
        }
        r.map(|_| dest)
    }
    .await;
    match res {
        Ok(dest) => {
            if open_after && safe_to_open(&name, file.mime.as_deref()) {
                if let Err(e) = open::that_detached(&dest) {
                    warn!("open: {e}");
                }
            }
            shared.update_transfer(id, |t| {
                t.done = t.total;
                t.state = TransferState::Done;
                t.path = Some(dest);
            });
        }
        Err(e) => shared.update_transfer(id, |t| {
            t.state =
                if cancel.load(Ordering::Relaxed) { TransferState::Cancelled } else { TransferState::Failed(format!("{e:#}")) }
        }),
    }
}

/// Downloads (and decrypts) a video into the private cache for the in-chat player, reusing an
/// earlier copy of the same file.
pub async fn fetch_for_playback(client: &Client, file: &Attachment, shared: &Arc<Shared>) -> Result<PathBuf> {
    let first = match &file.source {
        MediaSource::Plain(u) => u.to_string(),
        MediaSource::Encrypted(f) => f.url.to_string(),
    };
    let tag: String = Sha256::digest(first.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
    let ext = Path::new(&sanitize_name(&file.name)).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "mp4".into());
    let dest = open_cache_dir().join(format!("play-{tag}.{ext}"));
    if let (Ok(m), Some(size)) = (tokio::fs::metadata(&dest).await, file.size) {
        if m.len() == size {
            return Ok(dest);
        }
    }
    let (id, cancel) = shared.add_transfer(false, None, sanitize_name(&file.name), file.size.unwrap_or(0));
    shared.update_transfer(id, |t| t.auto_dismiss = true);
    let tmp = dest.with_extension("part");
    let r = download_to(client, file, &tmp, shared, id, &cancel).await;
    match r {
        Ok(()) => {
            tokio::fs::rename(&tmp, &dest).await?;
            shared.update_transfer(id, |t| {
                t.done = t.total;
                t.state = TransferState::Done;
            });
            Ok(dest)
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            shared.remove_transfer(id);
            Err(e)
        }
    }
}

async fn download_to(
    client: &Client,
    file: &Attachment,
    dest: &Path,
    shared: &Arc<Shared>,
    id: u64,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    let token = client.access_token().context("not signed in")?;
    let (first, mut dec, expected) = decryptor(&file.source)?;
    // Multi-part files are always encrypted (see the module docs); refuse otherwise.
    let parts = if file.parts.is_empty() { vec![first] } else { file.parts.clone() };
    if parts.len() > 1 && dec.is_none() {
        bail!("split file without encryption info");
    }
    // The bearer token goes only to our homeserver: reqwest drops it on cross-host redirects,
    // and plain http is refused when the homeserver uses https.
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .https_only(client.homeserver().scheme() == "https")
        .redirect(reqwest::redirect::Policy::limited(3))
        .build()?;
    let mut out = tokio::fs::File::create(dest).await?;
    let mut done = 0u64;
    for mxc in &parts {
        let url = mxc_download_url(client, mxc)?;
        let resp = http.get(url).bearer_auth(&token).send().await?.error_for_status()?;
        if file.size.is_none() {
            if let Some(len) = resp.content_length() {
                shared.update_transfer(id, |t| t.total += len);
            }
        }
        let mut body = resp.bytes_stream();
        while let Some(chunk) = body.next().await {
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let mut chunk = chunk?.to_vec();
            if let Some((cipher, sha)) = dec.as_mut() {
                sha.update(&chunk);
                cipher.apply_keystream(&mut chunk);
            }
            out.write_all(&chunk).await?;
            done += chunk.len() as u64;
            shared.update_transfer(id, |t| t.done = done);
        }
    }
    out.flush().await?;
    if let (Some((_, sha)), Some(expected)) = (dec, expected) {
        if sha.finalize().as_slice() != expected.as_slice() {
            bail!("the file failed its integrity check (corrupted, incomplete or tampered with); it was deleted");
        }
    }
    Ok(())
}

type Decryptor = (Aes256Ctr, Sha256);

/// First URL, decryptor and expected ciphertext hash for an attachment.
fn decryptor(source: &MediaSource) -> Result<(String, Option<Decryptor>, Option<Vec<u8>>)> {
    Ok(match source {
        MediaSource::Plain(u) => (u.to_string(), None, None),
        MediaSource::Encrypted(f) => {
            let EncryptedFileInfo::V2(v2) = &f.info else { bail!("unsupported attachment encryption version") };
            let key: [u8; 32] = *v2.k.as_inner();
            let iv: [u8; 16] = *v2.iv.as_inner();
            let hash = match f.hashes.get(&EncryptedFileHashAlgorithm::Sha256) {
                Some(EncryptedFileHash::Sha256(h)) => h.as_inner().to_vec(),
                _ => bail!("missing sha256 hash"),
            };
            (f.url.to_string(), Some((Aes256Ctr::new(&key.into(), &iv.into()), Sha256::new())), Some(hash))
        }
    })
}

// ───────────────────────────── images ─────────────────────────────

fn decode_limited(bytes: &[u8]) -> Result<image::DynamicImage> {
    let mut r = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    r.limits(limits);
    Ok(r.decode()?)
}

fn to_color_image(bytes: &[u8], max_side: u32) -> Result<ColorImage> {
    let img = decode_limited(bytes)?;
    let img = if img.width() > max_side || img.height() > max_side { img.thumbnail(max_side, max_side) } else { img };
    let rgba = img.to_rgba8();
    Ok(ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
}

/// Fetch and decode an image into the shared cache under `key`.
pub async fn fetch_image(
    client: Client,
    shared: Arc<Shared>,
    key: String,
    source: MediaSource,
    thumb: Option<MediaSource>,
    size: Option<u64>,
    max_side: u32,
) {
    let _slot = IMAGE_SLOTS.acquire().await;
    let media = client.media();
    let big = max_side > 1000;
    let attempt = async {
        let req = match (&thumb, &source) {
            (Some(t), _) if !big => MediaRequestParameters { source: t.clone(), format: MediaFormat::File },
            (_, MediaSource::Plain(_)) if !big => MediaRequestParameters {
                source: source.clone(),
                format: MediaFormat::Thumbnail(MediaThumbnailSettings::new(UInt::from(800u32), UInt::from(600u32))),
            },
            _ => {
                if size.unwrap_or(0) > MAX_DECODE {
                    bail!("too large to preview ({})", human_size(size.unwrap_or(0)));
                }
                MediaRequestParameters { source: source.clone(), format: MediaFormat::File }
            }
        };
        let bytes = match media.get_media_content(&req, true).await {
            Ok(b) => b,
            // Server-side thumbnailing can fail (e.g. odd formats): fall back to the file.
            Err(_) if matches!(req.format, MediaFormat::Thumbnail(_)) && size.unwrap_or(0) <= MAX_DECODE => media
                .get_media_content(&MediaRequestParameters { source: source.clone(), format: MediaFormat::File }, true)
                .await
                .map_err(|e| anyhow!("{e}"))?,
            Err(e) => return Err(anyhow!("{e}")),
        };
        tokio::task::spawn_blocking(move || to_color_image(&bytes, max_side)).await?
    };
    let state = match attempt.await {
        Ok(img) => ImageState::Ready(Some(img)),
        Err(e) => ImageState::Failed(format!("{e:#}")),
    };
    shared.images.lock().insert(key, state);
    shared.repaint();
}

/// Encode a pasted image as PNG in the cache folder, ready to upload.
pub fn save_pasted_image(img: &ColorImage) -> Result<PathBuf> {
    let [w, h] = img.resolution();
    let mut rgba = Vec::with_capacity(w * h * 4);
    for p in img.pixels() {
        rgba.extend_from_slice(&p.to_srgba_unmultiplied());
    }
    let buf = image::RgbaImage::from_raw(w as u32, h as u32, rgba).context("bad image")?;
    let dir = open_cache_dir();
    std::fs::create_dir_all(&dir)?;
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
    let path = reserve(&dir, &format!("pasted_{stamp}.png"))?;
    buf.save_with_format(&path, image::ImageFormat::Png)?;
    Ok(path)
}

// ───────────────────────────── link previews ─────────────────────────────

/// Ask the homeserver for an OpenGraph preview. The server fetches the page, so the linked site
/// never sees the user's IP.
pub async fn fetch_preview(client: Client, shared: Arc<Shared>, url: String) {
    let _slot = PREVIEW_SLOTS.acquire().await;
    use matrix_sdk::ruma::api::client::authenticated_media::get_media_preview;
    let req = get_media_preview::v1::Request::new(url.clone());
    let state = match client.send(req).await {
        Ok(resp) => {
            let v: Value = resp.data.and_then(|d| serde_json::from_str(d.get()).ok()).unwrap_or(Value::Null);
            let s = |k: &str| v[k].as_str().map(|x| x.trim().to_owned()).filter(|x| !x.is_empty());
            let n = |k: &str| v[k].as_u64().map(|x| x as u32);
            let p = Preview {
                site: s("og:site_name"),
                title: s("og:title"),
                description: s("og:description").map(|d| d.chars().take(300).collect()),
                image: s("og:image").filter(|i| i.starts_with("mxc://")),
                image_w: n("og:image:width"),
                image_h: n("og:image:height"),
            };
            if p.title.is_none() && p.description.is_none() && p.image.is_none() {
                PreviewState::None
            } else {
                PreviewState::Ready(p)
            }
        }
        Err(e) => {
            let s = e.to_string();
            if s.contains("M_UNRECOGNIZED") || s.contains("404") || s.contains("M_FORBIDDEN") {
                shared.previews_off.store(true, Ordering::Relaxed);
            }
            tracing::debug!("preview {url}: {s}");
            PreviewState::None
        }
    };
    shared.previews.lock().insert(url, state);
    shared.repaint();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sanitized() {
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("..\\..\\boot.ini"), "boot.ini");
        assert_eq!(sanitize_name("CON.txt"), "file_CON.txt");
        assert_eq!(sanitize_name("a<b>:c?.png"), "a_b__c_.png");
        assert_eq!(sanitize_name(".hidden"), "hidden");
        assert_eq!(sanitize_name(""), "file_");
    }

    #[test]
    fn risky_files_are_not_opened() {
        assert!(safe_to_open("clip.mp4", None));
        assert!(safe_to_open("photo.JPG", None));
        assert!(!safe_to_open("setup.exe", Some("image/png")));
        assert!(!safe_to_open("run.sh", None));
        assert!(!safe_to_open("x.desktop", None));
    }

    #[test]
    fn encrypted_file_round_trips_through_ruma() {
        // What we upload must parse as a standard Matrix EncryptedFile and decrypt back.
        let data: Vec<u8> = (0..250_000u32).map(|i| (i % 251) as u8).collect();
        let mut enc = Enc::new();
        let mut ct = data.clone();
        let (a, b) = ct.split_at_mut(100_000);
        enc.apply(a);
        enc.apply(b);
        let json = enc.file_json("mxc://example.org/abc");
        let file: matrix_sdk::ruma::events::room::EncryptedFile = serde_json::from_value(json).unwrap();
        let (url, dec, expected) = decryptor(&MediaSource::Encrypted(Box::new(file))).unwrap();
        assert_eq!(url, "mxc://example.org/abc");
        let (mut cipher, mut sha) = dec.unwrap();
        for chunk in ct.chunks_mut(65_536) {
            sha.update(&*chunk);
            cipher.apply_keystream(chunk);
        }
        assert_eq!(sha.finalize().as_slice(), expected.unwrap().as_slice());
        assert_eq!(ct, data);
    }

    #[test]
    fn upload_content_parses_as_file_message() {
        let mut enc = Enc::new();
        let mut buf = vec![1u8; 10];
        enc.apply(&mut buf);
        let content = json!({
            "msgtype": "m.file", "body": "a.bin", "filename": "a.bin",
            "info": { "mimetype": "application/octet-stream", "size": 10 },
            "file": enc.file_json("mxc://example.org/abc"),
        });
        let parsed: matrix_sdk::ruma::events::room::message::RoomMessageEventContent = serde_json::from_value(content).unwrap();
        assert!(matches!(parsed.msgtype, matrix_sdk::ruma::events::room::message::MessageType::File(_)));
        assert_eq!(human_size(1_000_000_000), "1 GB");
        assert_eq!(human_size(3_400_000_000), "3.4 GB");
    }

    #[test]
    fn ctr_stream_matches_one_shot() {
        // Encrypting in parts must equal encrypting in one go (parts share one CTR stream).
        let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7) as u8).collect();
        let mut a = Enc::new();
        let (key, iv) = (a.key, a.iv);
        let mut whole = data.clone();
        let mut b = Aes256Ctr::new(&key.into(), &iv.into());
        b.apply_keystream(&mut whole);
        let mut parts = data.clone();
        let (p1, p2) = parts.split_at_mut(33_333);
        a.apply(p1);
        a.apply(p2);
        assert_eq!(parts, whole);
        // And decrypting restores the plaintext.
        let mut c = Aes256Ctr::new(&key.into(), &iv.into());
        c.apply_keystream(&mut parts);
        assert_eq!(parts, data);
    }
}
