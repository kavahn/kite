# matrix-client

A small native Matrix desktop client in Rust, built for one homeserver (`talk.kavahn.com`) and for
calls with people using Element Call in a browser. It's aimed at high-quality screen sharing from a
Linux desktop.

- **GUI:** [egui](https://github.com/emilk/egui) via eframe. I picked egui over iced because an
  immediate-mode UI keeps a small app small: there's no message/state plumbing for every widget, video
  frames go straight into GPU textures, and the async Matrix and LiveKit work runs in a tokio
  backend that talks to the UI over channels.
- **Matrix:** `matrix-sdk` 0.21 with its encrypted SQLite store (E2EE, cross-signing, key backup).
- **Calls:** `livekit` 0.15 (the Rust SDK on libwebrtc), speaking Element Call's MatrixRTC protocol.

Look: minimal black and grey. Colour only marks signals: green means speaking, red means live or
disconnect, amber means a warning.

## Build & run

```bash
cargo run --release
```

Use `--release`. Debug builds of the crypto and video code are slow.

Linux build needs: Rust ≥ 1.88, `pkg-config`, GLib/GIO headers, libva (for the H.264 GPU
encoder), ALSA (PipeWire's ALSA plugin is fine), and xdg-desktop-portal with PipeWire for
screen capture. The first build downloads LiveKit's prebuilt libwebrtc (~150 MB).

Data lives in `~/.local/share/matrix-client/`:
- `session.json` (mode 0600): access token, plus the random passphrase for the store.
- `store/`: the encrypted SQLite state and crypto store.
- `prefs.json`: stream settings, per-person volumes, notification toggle.

Log out from Settings to delete the session.

### Windows

`.github/workflows/build.yml` builds `matrix-client.exe` on GitHub's Windows runner (libwebrtc
needs MSVC, so it doesn't cross-compile cleanly from Linux). Push the repo to GitHub, then open
Actions and download the **matrix-client-windows-x64** artifact. On Windows, screen share captures
the primary screen (no picker yet), and H.264 uses software encoding unless libwebrtc finds a hardware
encoder. **Not tested on Windows yet.**

## What works

| Stage | Feature | Status |
|---|---|---|
| 1 | Password login, persisted session, sync | ✅ builds and runs; needs your login to verify end-to-end |
| 1 | Room and space list (space rail, rooms per space), history, sending | ✅ |
| 5 | Voice settings: device picker, mic test with loopback, level meter, presets | ⚠️ builds, renders offscreen; **not yet tested in a call** |
| 5 | Mic chain: input gain → echo cancel / noise suppression (WebRTC or RNNoise) / auto gain / low cut → noise gate → parametric EQ → compressor → limiter | ⚠️ DSP unit-tested; not yet heard in a call |
| 5 | Push to talk, toggle mute/deafen keybinds, system-wide (portal on Linux, global hotkeys on Windows/macOS) | ⚠️ same |
| 5 | Join/leave/mute/stream sounds | ⚠️ same |
| 5 | Your camera (V4L2 / Media Foundation / AVFoundation), simulcast, mirrored preview, device/resolution/fps choice | ⚠️ builds; **no webcam on the dev machine, not tested** |
| 5 | Ping and connection bars, per-stream stats (resolution, fps, codec, bitrate, loss), camera quality, pop-out windows | ⚠️ same |
| 4 | Rich timeline: markdown, replies, edits (↑ edits your last message), deletes, reactions with colour emoji, typing indicators, read receipts, day dividers | ⚠️ builds, renders in an offscreen test; **not yet tested on a live server** |
| 4 | Inline images (click for full size), video/audio/file cards with Save and Open, stickers | ⚠️ same |
| 4 | Link embeds (title, description, image), fetched by your homeserver | ⚠️ needs `url_preview_enabled` on the server |
| 4 | Uploads: attach button, drag and drop, paste an image; progress and cancel; encrypted in encrypted rooms | ⚠️ same |
| 4 | Upload size check: asks before files over 1 GB (changeable in Settings), "Upload anyway" to bypass | ✅ |
| 4 | Files bigger than one upload allows are split into parts (see below) | ⚠️ same |
| 1 | E2EE send/receive; verify this session with your recovery key (Settings) | ✅ |
| 1 | Desktop notifications for new messages (when unfocused or in another room) | ✅ |
| 1 | Bridged rooms are labelled with their network (`m.bridge` state) | ✅ |
| 2 | Call presence: who's in each room's call, shown under voice/video rooms | ✅ |
| 3 | Join, leave, mute and deafen in Element Call–compatible calls | ⚠️ implemented, **not yet tested against Element Call** |
| 3 | Per-participant E2EE key exchange with Element Call | ⚠️ implemented from the spec and source, **not yet tested** |
| 3 | Screen share (portal picker, native res, 60 fps, H.264/VP9/AV1/VP8, 1–50 Mbps, single layer) | ⚠️ **not yet tested** |
| 3 | Viewing remote screens and cameras, focus view with zoom (wheel, pinch, double-click) and pan (drag), fullscreen | ⚠️ **not yet tested** |
| 3 | Per-user volume and per-stream volume (right-click a tile, or the slider in the focused view), 0–200 % | ⚠️ **not yet tested** |

### Using calls
- Click a video room to join its call, or use **Start call / Join call** in any room's header.
- While connected, the panel at the bottom left has **Share screen**, **Chat** and **Disconnect**.
- **Share screen** opens a settings dialog (resolution, fps, codec, bitrate, cursor, preview). Then
  KDE's own picker asks which screen or window to share.
- Click a stream to focus it. Scroll or pinch to zoom around the cursor, drag to pan, double-click
  to toggle 200 %, and press Esc to go back.
- Right-click any person or stream tile to change their volume.

## Protocol notes (how it talks to Element Call)

Everything here comes from reading Element Call v0.30.2 (`sdk/`), matrix-js-sdk 45.4
(`src/matrixrtc`) and lk-jwt-service v0.11. None of it is guessed.

1. `GET /_matrix/client/v1/rtc/transports` returns the LiveKit URL.
2. `POST /_matrix/client/v1/rtc/livekit/get_token` (MSC4195) with
   `{url, server_name, room_id, slot_id: "m.call#ROOM", member_id: "@me:hs:DEVICE"}` returns the JWT.
   lk-jwt-service names us `b64(sha256(["@me:hs", member_id]))` on the SFU.
3. LiveKit is joined with media frame encryption: AES-GCM, **HKDF**, salt `LKFrameEncryptionKey`,
   ratchet window 10, key ring 256. That matches Element Call's `MatrixKeyProvider`.
4. Membership uses Element Call's default **Compatibility mode**: an `org.matrix.msc3401.call.member`
   state event keyed `_@me:hs_DEVICE_m.call`. Before sending it, the client schedules an MSC4140
   delayed leave (18 s) and restarts it every 4 s, so the server ends our membership if the app dies.
5. Media keys: 32 random bytes, sent to each member's device as an **Olm-encrypted** to-device
   `io.element.call.encryption_keys` message. Keys rotate when someone leaves; joiners within 10 s
   get the current key. Keys from others go into the LiveKit key provider under their SFU identity.

### Experimental or not interoperable yet
- **Untested end-to-end.** I couldn't log in or join a call myself, because that needs your
  password. The first real test is a call with someone on Element Call in a browser. Run with
  `RUST_LOG=matrix_client=debug,livekit=info` to see key exchange and membership logs.
- **Matrix 2.0 mode is not supported.** That's sticky `m.rtc.member` events and the stable
  `m.rtc.encryption_key` (MSC4354). Your server advertises `org.matrix.msc4354: false`, so Element
  Call can't use that mode on it either.
- Delayed-leave **delegation** (`/rtc/livekit/delegate_delayed_leave`) isn't used. The client
  restarts the delayed event itself.
- **Screen share audio isn't sent.** The Linux portal doesn't provide it. Screen share audio *from*
  browser users plays, with its own volume slider.
- **Single-layer screen share:** viewers on slow links get no lower-quality fallback. That's
  intentional.
- **H.264 GPU encode** uses libwebrtc's VA-API encoder. It's picked automatically when
  `/dev/dri/renderD128` exists. Set `LIVEKIT_PREFERRED_HW_ENCODER=vaapi` to force it. VP9 and AV1
  are software-encoded (heavy at 3440×1440@60).
- Remote video is converted to RGBA on the CPU and uploaded to the GPU each frame. That's fine for
  one or two streams, but a YUV shader would be cheaper.
- Libwebrtc's PipeWire capturer decides the capture frame rate. The client asks for frames at the
  rate you choose.

### Voice and video settings
Settings → **Voice & audio**:
- **Devices**: microphone and speakers by name (PulseAudio/PipeWire on Linux, WASAPI on Windows,
  CoreAudio on macOS). Switching devices during a call doesn't drop you.
- **Mic test**: "Let's check" plays your processed voice back, with a live meter. Outside a call it
  opens the mic only while the test runs.
- **Input mode**: voice activity (automatic, or drag the threshold on the meter) or push to talk
  with a release delay.
- **Presets**: Standard, Clear voice, Broadcast, Noisy room, Studio mic. Changing anything after a
  preset shows "Custom".
- **Processing**: echo cancellation, noise suppression (WebRTC "Standard" or RNNoise, a small
  neural net that also removes keyboards and chatter), automatic gain, low-cut filter.
- **Equalizer**: a ReaEQ-style graph with up to 8 bands (low/high shelf, band, high/low pass, notch)
  over a live spectrum of what you send. Drag a point for frequency and gain, scroll for width (Q),
  double-click to add a band or switch one off, right-click to change its type.
- **Compressor** with transfer curve and gain-reduction meter, **noise gate** timing, **limiter**.
- **Sounds** for join, leave, mute and streams.

Settings → **Keybinds**: push to talk, toggle mute, toggle deafen. They work in the window, and with
"Work in other apps" system-wide: on Linux through the desktop's GlobalShortcuts portal (KDE asks
once, the first time you join a call), on Windows and macOS through global hotkeys.

Turn your **camera** on with the camera button in the voice panel or the call controls. It's sent
in three layers so people on slow connections get a smaller one. Settings → **Video** picks the
camera, resolution (480p/720p/1080p), frame rate and whether your own preview is mirrored.

Settings → **Video** also has: stream stats on each tile, ping in the voice panel, default camera quality.
Right-click a stream for its quality (cameras sent in several layers) or **Pop out** into its own
window (double-click it for fullscreen).

### Files, images and embeds
- **Attach** with the ⊕ button, drag files onto the window, or paste an image (Ctrl+V).
- Files over the limit in Settings (1 GB by default) ask first; **Upload anyway** sends them.
- Everything is stored in your homeserver's media repository on your own server. In encrypted rooms
  files are encrypted before they leave this computer (AES-256-CTR, the Matrix attachment format).
- **Big files:** Cloudflare refuses any single request over 100 MB, and Synapse has its own
  `max_upload_size`. Files bigger than one upload may be are encrypted as one stream and sent in
  parts (at most 90 MiB each). The message points at the first part and lists all of them under
  `com.kavahn.parts`. Only this app can put them back together; Element fetches the first part,
  fails the hash check and says so, rather than saving a broken file. Files that fit in one upload
  are ordinary Matrix attachments every client opens.
- **Downloads** go to your Downloads folder and never replace an existing file. Names from other
  people are cleaned (no paths, no reserved Windows names). **Open** is only offered for media,
  documents and archives, never for programs or scripts. Encrypted downloads are checked against
  their hash, and a file that fails is deleted.
- **Link embeds** come from the server (`/_matrix/client/v1/media/preview_url`), so the linked site
  never sees your IP. Synapse has them off by default (see the server settings below).
- Messages are rendered from their plain-text markdown, never from HTML, and only `http(s)` and
  `mailto` links open.

#### Server settings that help (Synapse `homeserver.yaml`)
```yaml
# Link embeds. Synapse refuses to start without the blacklist when previews are on.
url_preview_enabled: true
url_preview_ip_range_blacklist:
  - '127.0.0.0/8'
  - '10.0.0.0/8'
  - '172.16.0.0/12'
  - '192.168.0.0/16'
  - '100.64.0.0/10'
  - '169.254.0.0/16'
  - '::1/128'
  - 'fe80::/10'
  - 'fc00::/7'
# Largest single upload. Cloudflare caps requests at 100 MB, so ~95M is the useful maximum;
# files up to this size open in every client, bigger ones are split.
max_upload_size: 95M
```

Noise suppression option uses [nnnoiseless](https://github.com/jneem/nnnoiseless) (RNNoise, BSD-3-Clause).

Emoji images are [Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0), via `twemoji-assets`.

### Bridges (Discord, Telegram, WhatsApp…)
Other networks reach Matrix through bridges that run on the homeserver (for example
mautrix-discord). This client doesn't change the server. Once a bridge is set up, its rooms appear
here like any other room, labelled with the network name.

## Layout of the code

| File | What |
|---|---|
| `src/main.rs` | tokio runtime, eframe window |
| `src/backend.rs` | Matrix client, sync, commands, room list |
| `src/timeline.rs` | room timelines (matrix-sdk-ui): replies, edits, reactions, media → UI items |
| `src/files.rs` | uploads (streamed, encrypted, split into parts), downloads, images, link previews |
| `src/shared.rs` | images, previews, transfers and typing shared between backend and UI |
| `src/markdown.rs` | message markdown rendering |
| `src/chat.rs` | chat view: messages, composer, upload check, lightbox, reaction picker |
| `src/session.rs` | session persistence |
| `src/rtc.rs` | MatrixRTC membership parsing (presence) and SFU identity hashing |
| `src/call.rs` | joining calls: transports, token, LiveKit, membership, delayed leave, E2EE keys |
| `src/audio.rs` | cpal mic and speakers, device choice, WebRTC APM, RNNoise, per-stream mixer, mic test |
| `src/dsp.rs` | voice settings and presets, gate, biquad EQ, compressor, limiter, spectrum |
| `src/hotkeys.rs` | keybinds; system-wide via the portal (Linux) or global-hotkey (Windows/macOS) |
| `src/camera.rs` | webcam capture (nokhwa), I420 conversion, publishing with simulcast |
| `src/settings.rs` | settings window, EQ and compressor graphs, call stats overlays, pop-out windows |
| `src/screen.rs` | screen capture (portal/PipeWire), stream settings, publishing |
| `src/media.rs` | video frames and volumes shared between the call and the UI |
| `src/ui.rs`, `src/theme.rs` | the interface |
