<p align="center"><img src="assets/icons/app-256.png" width="96" alt=""></p>

<h1 align="center">Kite</h1>

<p align="center">A fast native Matrix client for chatting, voice calls and screen sharing.<br>
Calls work with Element Call, so friends on the web can join too.</p>

<p align="center"><img src="docs/screenshots/main.png" width="860" alt="Kite"></p>

## Download

Grab the latest build from [Releases](https://github.com/kavahn/kite/releases):

- **Windows:** `…-setup.exe` installs for your user (no admin needed); the portable zip runs anywhere.
  The app isn't code-signed yet, so SmartScreen may warn the first time: **More info → Run anyway**.
- **Linux:** unpack the `.tar.gz` and run `./install.sh`, which puts it in `~/.local/bin` and your
  app launcher. Install `ffmpeg` from your distro for video thumbnails, compression and playback.
- **macOS (Apple Silicon):** experimental. Unsigned, so allow it under System Settings → Privacy & Security.

Every release lists SHA-256 checksums and carries a signed build attestation, so you can check a
download came from this repository's CI:

```bash
gh attestation verify Kite-*-setup.exe --repo kavahn/kite
```

## Features

**Chat**
- Spaces and rooms, direct messages, invites; create, join and leave rooms from the sidebar
- Invite links for a room or a whole space (right-click it → Share invite link); links in chat
  show an invite card with a Join button, and joining a space joins its rooms too
- 3D models (STL, OBJ, PLY, glTF/GLB, 3MF) preview in the chat: drag to turn, open a big viewer
  to zoom, with the model's dimensions and triangle count
- Unread counts, typing indicators, read receipts
- Markdown, replies, edits (↑ edits your last message), deletes, reactions with colour emoji
- Images inline, videos play in the chat (with seeking and volume), link previews fetched by your server
- Videos upload with a thumbnail, size and length; clips too big for one upload can be
  compressed to fit so they play in every app (uses ffmpeg, bundled on Windows)
- Drag and drop, paste images, uploads with progress; asks before anything over 1 GB
- End-to-end encryption, verification with your recovery key

**Calls**
- Voice, camera and screen share, compatible with Element Call
- Screen share at native resolution up to 60 fps, H.264/VP9/AV1/VP8, 1–50 Mbps
- Zoom and pan any stream, pop it out into its own window, stop watching to save bandwidth
- Per-person and per-stream volume (0–200 %), connection quality and stream stats

**Voice processing**
- Echo cancellation, noise suppression (WebRTC or RNNoise), auto gain
- Noise gate, an 8-band parametric EQ over a live spectrum, compressor, limiter
- Presets, mic test with playback, push to talk, system-wide keybinds

**Other networks**
- Discord, WhatsApp, Signal, Telegram, Slack, Instagram/Messenger, Google Messages and Bluesky
  through [bridges](docs/bridges.md) on your server; connect them from Settings → Connections

**Looks**
- 26 themes, including Catppuccin, Tokyo Night, Dracula, Nord, Gruvbox, Rosé Pine, Everforest,
  Kanagawa, GitHub, Solarized and One Dark, plus your own colours (shareable as text)
- Adjustable interface size

<p align="center"><img src="docs/screenshots/themes.png" width="860" alt="Theme picker"></p>

## Privacy and security

- Messages, files and calls in encrypted rooms are end-to-end encrypted. Call media uses
  per-participant keys exchanged over Olm, as Element Call does.
- Your login token and the key for the local encrypted database are kept in the system keychain
  (Windows Credential Manager, macOS Keychain, Secret Service/KWallet on Linux). Only if there's
  no keychain at all does it fall back to a file only your user can read.
- Passwords are never sent over plain HTTP, and calls only connect over TLS.
- Link previews are fetched by your homeserver, so sites you link never see your IP.
- Messages are rendered from plain text, never HTML. Only web and email links open.
- Downloads never overwrite files, names from other people are sanitised, programs and scripts
  are never opened directly, and encrypted downloads are hash-checked.
- Images are decoded with size and memory limits.
- Typing indicators, read receipts and notification previews can each be turned off.
- On Windows, DLLs only load from System32 and the app folder.
- Every build runs a RustSec vulnerability scan of all dependencies.

Found a security problem? See [SECURITY.md](SECURITY.md).

## Building from source

```bash
cargo build --release
```

Use release builds: the crypto and video code is slow in debug.

- **Linux:** Rust 1.88+, clang 21+, `pkg-config`, GLib/GIO, libva, ALSA or PipeWire,
  xdg-desktop-portal with PipeWire (screen capture), libv4l (camera). The first build downloads
  LiveKit's prebuilt libwebrtc (about 150 MB).
- **Windows:** MSVC toolchain. Builds with the static CRT, so the `.exe` needs no redistributable.
- **macOS:** Xcode command line tools.

`cargo test` runs the unit tests. `cargo test chat_screenshot -- --ignored` renders the UI
offscreen to `chat.png`, handy for checking layout without a display (`THEME=Nord`,
`SETTINGS=voice|video|appearance|connections`, `LOGIN=1`).

## Server tips (Synapse)

Link previews are off in Synapse by default. To turn them on:

```yaml
url_preview_enabled: true
url_preview_ip_range_blacklist:   # required; stops previews reaching your private network
  - '127.0.0.0/8'
  - '10.0.0.0/8'
  - '172.16.0.0/12'
  - '192.168.0.0/16'
  - '100.64.0.0/10'
  - '169.254.0.0/16'
  - '::1/128'
  - 'fe80::/10'
  - 'fc00::/7'
```

Files larger than `max_upload_size` (or 100 MB behind Cloudflare) are encrypted as one stream and
sent in parts of up to 90 MiB. Only Kite can join them back together; other clients see
the first part and report a failed hash check instead of saving a broken file.

## How calls work

Kite speaks the same MatrixRTC protocol as Element Call:

1. `GET /_matrix/client/v1/rtc/transports` finds the LiveKit server.
2. `POST /_matrix/client/v1/rtc/livekit/get_token` (MSC4195) gets a token from lk-jwt-service.
3. Membership is an `org.matrix.msc3401.call.member` state event, backed by an MSC4140 delayed
   leave that's refreshed every few seconds, so a crash doesn't leave you "in" the call.
4. Each participant's media key is sent to every device in the call as an Olm-encrypted
   `io.element.call.encryption_keys` to-device message, and rotated when someone leaves.
5. Media is encrypted with LiveKit's frame encryption (AES-GCM, HKDF salt `LKFrameEncryptionKey`).

Known limitations:
- The newer MatrixRTC mode (sticky `m.rtc.member` events, MSC4354) isn't supported yet.
- Your own screen-share audio isn't sent on Linux (the portal doesn't offer it). Audio from people
  sharing in a browser plays fine.
- Screen share is single-layer on purpose: viewers get exactly the quality you pick.
- Remote video is converted on the CPU, which is fine for a handful of streams.
- Threads show a reply count but don't open yet; video and audio files play in your system player.

## Code layout

| File | What |
|---|---|
| `main.rs` | startup, tokio runtime, window |
| `backend.rs` | Matrix client, sync, commands, room list, bridge bots |
| `timeline.rs` | room timelines: replies, edits, reactions, media |
| `files.rs` | uploads (streamed, encrypted, split), downloads, images, link previews |
| `chat.rs` | the chat view, composer, lightbox, reaction picker |
| `markdown.rs` | message rendering |
| `session.rs` | login persistence (keychain), private data folders |
| `rtc.rs`, `call.rs` | MatrixRTC membership, joining calls, E2EE keys, stats |
| `audio.rs`, `dsp.rs` | audio devices, mixing, voice processing chain |
| `screen.rs`, `camera.rs` | screen capture and webcam publishing |
| `hotkeys.rs` | keybinds, system-wide via the desktop portal or global hotkeys |
| `ui.rs`, `settings.rs` | the interface and the settings window |
| `theme.rs`, `themes.rs`, `icons.rs` | styling, themes and icons |
| `bridges.rs` | known bridges and their bots |

## Credits

Built on [matrix-rust-sdk](https://github.com/matrix-org/matrix-rust-sdk),
[LiveKit](https://github.com/livekit/rust-sdks) and [egui](https://github.com/emilk/egui).
Icons by [Phosphor](https://phosphoricons.com) (MIT), emoji by
[Twemoji](https://github.com/jdecked/twemoji) (CC-BY 4.0), noise suppression by
[nnnoiseless](https://github.com/jneem/nnnoiseless) (RNNoise, BSD-3-Clause).

Licensed under the [MIT License](LICENSE).
