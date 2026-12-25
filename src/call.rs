//! Joining Element Call–compatible MatrixRTC calls (LiveKit SFU, per-participant E2EE).
//!
//! Protocol, as implemented by Element Call 0.30 / matrix-js-sdk 45 in "Compatibility" mode:
//! 1. `GET /_matrix/client/v1/rtc/transports` → LiveKit SFU URL.
//! 2. `POST /_matrix/client/v1/rtc/livekit/get_token` (MSC4195) with
//!    `{url, server_name, room_id, slot_id: "m.call#ROOM", member_id: "{user}:{device}"}` → JWT.
//! 3. Connect to LiveKit with frame encryption: AES-GCM, HKDF key derivation, salt
//!    "LKFrameEncryptionKey", ratchet window 10, key ring 256 (Element Call's `MatrixKeyProvider`).
//! 4. Schedule a delayed leave (MSC4140), then send our `org.matrix.msc3401.call.member` state
//!    event; keep restarting the delayed leave every 4 s so the server sends it if we vanish.
//! 5. Send our random 32-byte media key to every other member's device as an Olm-encrypted
//!    `io.element.call.encryption_keys` to-device message; rotate when someone leaves.
//!    Install keys received the same way for the members' LiveKit identities.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use matrix_sdk_base::crypto::CollectStrategy;
use livekit::webrtc::prelude::VideoBuffer;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use futures_util::StreamExt;
use livekit::{
    e2ee::{
        E2eeOptions, EncryptionType,
        key_provider::{KeyDerivationAlgorithm, KeyProvider, KeyProviderOptions},
    },
    options::TrackPublishOptions,
    prelude::*,
    webrtc::{
        audio_frame::AudioFrame,
        audio_source::{AudioSourceOptions, RtcAudioSource, native::NativeAudioSource},
        audio_stream::native::NativeAudioStream,
        native::yuv_helper,
        video_stream::native::NativeVideoStream,
    },
};
use matrix_sdk::{
    Client,
    deserialized_responses::ProcessedToDeviceEvent,
    ruma::{OwnedRoomId, UserId, serde::Raw},
};
use serde_json::{Value, json};
use tokio::{sync::Mutex, task::JoinHandle};
use tracing::{debug, info, warn};

use crate::{
    audio::{AudioEngine, PlaySource, RATE},
    backend::EvSender,
    media::{Media, VideoTile, gain_key},
    rtc::{self, CALL_MEMBER_TYPE, Membership},
    screen::{self, ScreenShare, ShareSettings},
    types::{CallParticipant, CallPhase, CallUi, Ev},
};

const SLOT_ID: &str = "m.call#ROOM";
const KEY_EVENT_LEGACY: &str = "io.element.call.encryption_keys";
const KEY_EVENT_STABLE: &str = "m.rtc.encryption_key";
const DELAYED_LEAVE_MS: u64 = 18_000;
const DELAYED_RESTART: Duration = Duration::from_secs(4);
const MEMBERSHIP_EXPIRES_MS: u64 = rtc::DEFAULT_EXPIRES_MS;
/// js-sdk `keyRotationGracePeriodMs`: joiners within this window get the current key.
const KEY_ROTATION_GRACE: Duration = Duration::from_secs(10);
/// js-sdk `useKeyDelay` (Element Call uses 1 s): wait before encrypting with a new key.
const USE_KEY_DELAY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
struct ReceivedKey {
    room_id: String,
    sender: String,
    device_id: String,
    member_id: String,
    index: i32,
    key: Vec<u8>,
    at: Instant,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct Target {
    user: String,
    device: String,
    created_ts: u64,
}

struct OwnKey {
    key: Vec<u8>,
    index: i32,
    created: Instant,
    shared_with: Vec<Target>,
}

struct Active {
    client: Client,
    room_id: OwnedRoomId,
    lk: Arc<Room>,
    key_provider: KeyProvider,
    own_identity: String,
    member_id: String,
    state_key: String,
    joined_ts: u64,
    delay_id: Arc<Mutex<Option<String>>>,
    http: Http,
    audio: AudioEngine,
    mic_publication: Option<TrackSid>,
    muted: bool,
    screen: Option<ScreenShare>,
    camera: Option<crate::camera::CameraShare>,
    own_key: OwnKey,
    memberships: Vec<Membership>,
    /// LiveKit identity → display name.
    names: HashMap<String, String>,
    tasks: Vec<JoinHandle<()>>,
    sources: HashMap<TrackSid, Arc<PlaySource>>,
    /// Per-track receive tasks, aborted when the track is unsubscribed.
    track_tasks: HashMap<TrackSid, JoinHandle<()>>,
    /// (identity, screen?) the user chose to stop watching.
    stopped: HashSet<(String, bool)>,
}

#[derive(Clone)]
pub struct CallManager {
    ev: EvSender,
    media: Arc<Media>,
    active: Arc<Mutex<Option<Active>>>,
    /// Keys received recently, kept so keys that race our own join aren't lost.
    keys: Arc<parking_lot::Mutex<Vec<ReceivedKey>>>,
    ui: Arc<parking_lot::Mutex<CallUi>>,
    /// A screen share is being set up (picker open / waiting for the first frame).
    share_starting: Arc<std::sync::atomic::AtomicBool>,
    camera_starting: Arc<std::sync::atomic::AtomicBool>,
}

/// Minimal client for the endpoints matrix-sdk doesn't wrap.
#[derive(Clone)]
struct Http {
    http: reqwest::Client,
    hs: reqwest::Url,
    token: String,
}

impl Http {
    fn new(client: &Client) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder().timeout(Duration::from_secs(15)).build()?,
            hs: client.homeserver(),
            token: client.access_token().context("not logged in")?,
        })
    }

    fn url(&self, segments: &[&str]) -> reqwest::Url {
        let mut u = self.hs.clone();
        {
            let mut p = u.path_segments_mut().expect("http url");
            p.pop_if_empty();
            for s in segments {
                p.push(s);
            }
        }
        u
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value> {
        let resp = req.bearer_auth(&self.token).send().await?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            bail!("HTTP {status}: {}", body);
        }
        Ok(body)
    }

    async fn transports(&self) -> Result<Value> {
        let v1 = self.url(&["_matrix", "client", "v1", "rtc", "transports"]);
        match self.send(self.http.get(v1)).await {
            Ok(v) => Ok(v),
            Err(_) => {
                let u = self.url(&["_matrix", "client", "unstable", "org.matrix.msc4143", "rtc", "transports"]);
                self.send(self.http.get(u)).await
            }
        }
    }

    async fn get_token(&self, body: Value) -> Result<String> {
        let v1 = self.url(&["_matrix", "client", "v1", "rtc", "livekit", "get_token"]);
        let r = match self.send(self.http.post(v1).json(&body)).await {
            Ok(v) => v,
            Err(e) => {
                warn!("v1 get_token failed ({e}), trying unstable endpoint");
                let u = self.url(&["_matrix", "client", "unstable", "io.element.msc4195", "rtc", "livekit", "get_token"]);
                self.send(self.http.post(u).json(&body)).await?
            }
        };
        r["jwt"].as_str().map(String::from).context("no jwt in get_token response")
    }

    /// PUT a state event with an MSC4140 delay; returns the delay id.
    async fn delayed_state(&self, room: &str, ty: &str, key: &str, delay_ms: u64, content: &Value) -> Result<String> {
        let mut u = self.url(&["_matrix", "client", "v3", "rooms", room, "state", ty, key]);
        u.query_pairs_mut().append_pair("org.matrix.msc4140.delay", &delay_ms.to_string());
        let r = self.send(self.http.put(u).json(content)).await?;
        r["delay_id"].as_str().map(String::from).context("no delay_id")
    }

    async fn delayed_action(&self, delay_id: &str, action: &str) -> Result<()> {
        let u = self.url(&["_matrix", "client", "unstable", "org.matrix.msc4140", "delayed_events", delay_id, action]);
        match self.send(self.http.post(u).json(&json!({}))).await {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("M_UNRECOGNIZED") => {
                let u = self.url(&["_matrix", "client", "unstable", "org.matrix.msc4140", "delayed_events", delay_id]);
                self.send(self.http.post(u).json(&json!({ "action": action }))).await.map(|_| ())
            }
            Err(e) => Err(e),
        }
    }
}

fn random_key() -> Vec<u8> {
    let k: [u8; 32] = rand::random();
    k.to_vec()
}

fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD_NO_PAD.encode(data)
}

fn unb64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    base64::engine::general_purpose::STANDARD_NO_PAD.decode(s).ok()
}

impl CallManager {
    pub fn new(ev: EvSender, media: Arc<Media>) -> Self {
        Self {
            ev,
            media,
            active: Arc::new(Mutex::new(None)),
            keys: Default::default(),
            ui: Default::default(),
            share_starting: Default::default(),
            camera_starting: Default::default(),
        }
    }

    fn push_ui(&self, f: impl FnOnce(&mut CallUi)) {
        let snapshot = {
            let mut ui = self.ui.lock();
            f(&mut ui);
            ui.clone()
        };
        self.ev.send(Ev::Call(snapshot));
    }

    pub fn install_handlers(&self, _client: &Client) {}

    /// Called after every sync: picks up encryption keys from to-device events and reacts to
    /// membership changes in the room we're in.
    pub async fn on_sync(&self, client: &Client, to_device: &[ProcessedToDeviceEvent]) {
        for ev in to_device {
            // Element Call only accepts keys that arrived Olm-encrypted; so do we.
            let ProcessedToDeviceEvent::Decrypted { raw, encryption_info } = ev else { continue };
            let Ok(v) = raw.deserialize_as::<Value>() else { continue };
            let ty = v["type"].as_str().unwrap_or_default();
            if ty != KEY_EVENT_LEGACY && ty != KEY_EVENT_STABLE {
                continue;
            }
            // Trust only the sender identity that Olm authenticated, not what the content claims.
            let Some(sender_device) = encryption_info.sender_device.as_ref() else { continue };
            if let Some(k) = parse_key_event(&v, encryption_info.sender.as_str(), sender_device.as_str()) {
                debug!("received call key from {}:{} index {}", k.sender, k.device_id, k.index);
                let mut keys = self.keys.lock();
                keys.retain(|x| x.at.elapsed() < Duration::from_secs(300));
                keys.push(k);
            }
        }
        let mut guard = self.active.lock().await;
        if let Some(a) = guard.as_mut() {
            if let Some(room) = client.get_room(&a.room_id) {
                a.memberships = rtc::memberships(&room).await;
                refresh_names(a, &room).await;
            }
            self.apply_keys(a);
            self.distribute_key(a).await;
            self.publish_participants(a);
        }
    }

    fn apply_keys(&self, a: &mut Active) {
        let room = a.room_id.as_str();
        let mut keys = self.keys.lock();
        keys.retain(|k| {
            if k.room_id != room {
                return k.at.elapsed() < Duration::from_secs(300);
            }
            let Some(m) = a.memberships.iter().find(|m| {
                m.user_id == k.sender && m.device_id == k.device_id && m.member_id == k.member_id
            }) else {
                return true; // membership not seen yet; retry next sync
            };
            for id in m.backend_identities() {
                info!("installing media key index {} for {} ({})", k.index, m.user_id, id);
                a.key_provider.set_key(&ParticipantIdentity(id), k.index, k.key.clone());
            }
            false
        });
    }

    /// js-sdk `RTCEncryptionManager.rolloutOutboundKey`.
    async fn distribute_key(&self, a: &mut Active) {
        let me_user = a.client.user_id().map(|u| u.to_string()).unwrap_or_default();
        let me_dev = a.client.device_id().map(|d| d.to_string()).unwrap_or_default();
        let targets: Vec<Target> = a
            .memberships
            .iter()
            .filter(|m| !(m.user_id == me_user && m.device_id == me_dev))
            .map(|m| Target { user: m.user_id.clone(), device: m.device_id.clone(), created_ts: m.created_ts })
            .collect();
        let shared = &a.own_key.shared_with;
        let any_left = shared.iter().any(|s| !targets.contains(s));
        let joined: Vec<Target> = targets.iter().filter(|t| !shared.contains(t)).cloned().collect();

        let (send_to, rotated) = if any_left {
            (targets.clone(), true)
        } else if !joined.is_empty() {
            if a.own_key.created.elapsed() < KEY_ROTATION_GRACE {
                (joined, false)
            } else {
                (targets.clone(), true)
            }
        } else {
            return;
        };
        if rotated {
            a.own_key = OwnKey {
                key: random_key(),
                index: (a.own_key.index + 1) % 256,
                created: Instant::now(),
                shared_with: Vec::new(),
            };
            info!("rotated own media key to index {}", a.own_key.index);
        }
        if !send_to.is_empty() {
            if let Err(e) = send_key(&a.client, &a.room_id, &a.member_id, &a.own_key, &send_to).await {
                warn!("sending media key failed: {e:#}");
                self.ev.error(format!("Could not send call encryption key: {e:#}"));
                return;
            }
            a.own_key.shared_with.extend(send_to);
        }
        if rotated {
            let kp = a.key_provider.clone();
            let id = ParticipantIdentity(a.own_identity.clone());
            let (idx, key) = (a.own_key.index, a.own_key.key.clone());
            tokio::spawn(async move {
                tokio::time::sleep(USE_KEY_DELAY).await;
                kp.set_key(&id, idx, key);
            });
        }
    }

    fn publish_participants(&self, a: &Active) {
        let mut list = Vec::new();
        let local = a.lk.local_participant();
        list.push(CallParticipant {
            identity: local.identity().to_string(),
            name: "You".into(),
            speaking: *self.media.mic_level.lock() > 0.08,
            muted: a.muted,
            sharing: a.screen.is_some(),
            has_screen_audio: false,
            has_camera: a.camera.is_some(),
            screen_stopped: false,
            camera_stopped: false,
            is_local: true,
        });
        for (id, p) in a.lk.remote_participants() {
            let pubs = p.track_publications();
            let sharing = pubs.values().any(|t| t.source() == TrackSource::Screenshare);
            let has_screen_audio = pubs.values().any(|t| t.source() == TrackSource::ScreenshareAudio);
            let has_camera = pubs.values().any(|t| t.source() == TrackSource::Camera);
            let screen_stopped = a.stopped.contains(&(id.to_string(), true));
            let camera_stopped = a.stopped.contains(&(id.to_string(), false));
            let muted = pubs.values().find(|t| t.source() == TrackSource::Microphone).is_none_or(|t| t.is_muted());
            let name = a.names.get(id.as_str()).cloned().unwrap_or_else(|| {
                if p.name().is_empty() { id.to_string() } else { p.name().to_string() }
            });
            list.push(CallParticipant {
                identity: id.to_string(),
                name,
                speaking: p.is_speaking(),
                muted,
                sharing,
                has_screen_audio,
                has_camera,
                screen_stopped,
                camera_stopped,
                is_local: false,
            });
        }
        let detail = a.screen.as_ref().map(|s| format!("Streaming {}", s.description)).unwrap_or_default();
        let (muted, sharing, camera) = (a.muted, a.screen.is_some(), a.camera.is_some());
        self.push_ui(|ui| {
            ui.participants = list;
            ui.muted = muted;
            ui.sharing = sharing;
            ui.camera = camera;
            ui.detail = detail;
        });
    }

    pub async fn join(&self, client: Client, room_id: OwnedRoomId) {
        if self.active.lock().await.is_some() {
            self.ev.error("Already in a call");
            return;
        }
        self.push_ui(|ui| {
            *ui = CallUi { room: Some(room_id.clone()), phase: CallPhase::Joining, ..Default::default() };
        });
        match self.do_join(client, room_id).await {
            Ok(()) => {}
            Err(e) => {
                warn!("join failed: {e:#}");
                self.ev.error(format!("Joining the call failed: {e:#}"));
                self.leave().await;
            }
        }
    }

    async fn do_join(&self, client: Client, room_id: OwnedRoomId) -> Result<()> {
        let user_id = client.user_id().context("no user")?.to_owned();
        let device_id = client.device_id().context("no device")?.to_owned();
        let member_id = format!("{user_id}:{device_id}");
        let mroom = client.get_room(&room_id).context("unknown room")?;
        let http = Http::new(&client)?;

        // 1. transport
        let transports = http.transports().await.context("fetching RTC transports")?;
        let lk_url = transports["transports"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|t| matches!(t["type"].as_str(), Some("m.livekit" | "livekit")) && t["url"].is_string())
            .and_then(|t| t["url"].as_str())
            .map(String::from)
            .context("homeserver offers no LiveKit transport")?;
        // The LiveKit token is a bearer credential: only ever send it over TLS.
        let lower = lk_url.to_ascii_lowercase();
        let local = ["ws://localhost", "ws://127.0.0.1", "ws://[::1]"].iter().any(|p| lower.starts_with(p));
        if !(lower.starts_with("wss://") || local) {
            anyhow::bail!("call server {lk_url} is not using TLS (wss://); refusing to connect");
        }

        // 2. token
        let jwt = http
            .get_token(json!({
                "url": lk_url,
                "server_name": user_id.server_name().as_str(),
                "room_id": room_id.as_str(),
                "slot_id": SLOT_ID,
                "member_id": member_id,
            }))
            .await
            .context("getting LiveKit token")?;

        // 3. LiveKit with Element Call–compatible E2EE
        let key_provider = KeyProvider::new(KeyProviderOptions {
            ratchet_window_size: 10,
            ratchet_salt: b"LKFrameEncryptionKey".to_vec(),
            failure_tolerance: -1,
            key_ring_size: 256,
            key_derivation_algorithm: KeyDerivationAlgorithm::HKDF,
        });
        let mut opts = RoomOptions::default();
        opts.auto_subscribe = true;
        opts.adaptive_stream = false;
        opts.dynacast = false;
        // Media-only frame encryption, like Element Call. (`opts.encryption` would additionally
        // encrypt data-channel packets, which Element Call's web client doesn't expect.)
        #[allow(deprecated)]
        {
            opts.e2ee = Some(E2eeOptions { encryption_type: EncryptionType::Gcm, key_provider: key_provider.clone() });
        }
        let (lk, mut lk_events) = Room::connect(&lk_url, &jwt, opts).await.context("connecting to LiveKit")?;
        let lk = Arc::new(lk);
        let own_identity = lk.local_participant().identity().to_string();
        info!("connected to LiveKit {lk_url} as {own_identity}");

        let own_key = OwnKey { key: random_key(), index: 0, created: Instant::now(), shared_with: Vec::new() };
        key_provider.set_key(&ParticipantIdentity(own_identity.clone()), 0, own_key.key.clone());

        // Audio
        let (mic_tx, mut mic_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<i16>>();
        let audio = AudioEngine::start(self.media.clone(), mic_tx).context("opening audio devices")?;
        let mic_source = NativeAudioSource::new(AudioSourceOptions::default(), RATE, 1, 100);
        let mic_track = LocalAudioTrack::create_audio_track("microphone", RtcAudioSource::Native(mic_source.clone()));
        let mic_pub = lk
            .local_participant()
            .publish_track(
                LocalTrack::Audio(mic_track),
                TrackPublishOptions { source: TrackSource::Microphone, dtx: true, red: true, ..Default::default() },
            )
            .await
            .context("publishing microphone")?;
        let mut tasks = Vec::new();
        tasks.push(tokio::spawn(async move {
            while let Some(frame) = mic_rx.recv().await {
                let n = frame.len() as u32;
                let f = AudioFrame { data: frame.into(), sample_rate: RATE, num_channels: 1, samples_per_channel: n };
                let _ = mic_source.capture_frame(&f).await;
            }
        }));

        // 4. MatrixRTC membership with delayed leave
        let state_key = format!("_{user_id}_{device_id}_m.call");
        let delay_id = Arc::new(Mutex::new(None::<String>));
        match http.delayed_state(room_id.as_str(), CALL_MEMBER_TYPE, &state_key, DELAYED_LEAVE_MS, &json!({})).await {
            Ok(id) => *delay_id.lock().await = Some(id),
            Err(e) => warn!("delayed leave not available ({e}); a crash would leave a stale membership for up to 4h"),
        }
        let joined_ts = rtc::now_ms();
        let content = membership_content(&device_id.to_string(), &member_id, &lk_url, MEMBERSHIP_EXPIRES_MS, None);
        mroom
            .send_state_event_raw(CALL_MEMBER_TYPE, &state_key, Raw::new(&content)?.cast_unchecked())
            .await
            .context("sending call membership (do you have permission to call in this room?)")?;

        // Keep the delayed leave alive; refresh the membership before it expires.
        {
            let http = http.clone();
            let did = delay_id.clone();
            let room_s = room_id.to_string();
            let sk = state_key.clone();
            let mroom = mroom.clone();
            let dev = device_id.to_string();
            let mid = member_id.clone();
            let url = lk_url.clone();
            tasks.push(tokio::spawn(async move {
                let mut iterations = 1u64;
                loop {
                    tokio::time::sleep(DELAYED_RESTART).await;
                    let current = did.lock().await.clone();
                    match current {
                        Some(id) => {
                            if let Err(e) = http.delayed_action(&id, "restart").await {
                                warn!("restarting delayed leave failed: {e}");
                                if e.to_string().contains("404") || e.to_string().contains("M_NOT_FOUND") {
                                    // The server dropped it (e.g. our own state update cancelled it): schedule anew.
                                    if let Ok(new) = http.delayed_state(&room_s, CALL_MEMBER_TYPE, &sk, DELAYED_LEAVE_MS, &json!({})).await {
                                        *did.lock().await = Some(new);
                                    }
                                }
                            }
                        }
                        None => {}
                    }
                    // Extend `expires` 5 min before it runs out (js-sdk does the same).
                    let age = rtc::now_ms() - joined_ts;
                    if age + 5 * 60_000 > iterations * MEMBERSHIP_EXPIRES_MS {
                        iterations += 1;
                        let c = membership_content(&dev, &mid, &url, iterations * MEMBERSHIP_EXPIRES_MS, Some(joined_ts));
                        if let Ok(raw) = Raw::new(&c) {
                            let _ = mroom.send_state_event_raw(CALL_MEMBER_TYPE, &sk, raw.cast_unchecked()).await;
                        }
                    }
                }
            }));
        }

        let active = Active {
            client: client.clone(),
            room_id: room_id.clone(),
            lk: lk.clone(),
            key_provider,
            own_identity: own_identity.clone(),
            member_id,
            state_key,
            joined_ts,
            delay_id,
            http,
            audio,
            mic_publication: Some(mic_pub.sid()),
            muted: false,
            screen: None,
            camera: None,
            own_key,
            memberships: rtc::memberships(&mroom).await,
            names: HashMap::new(),
            tasks,
            sources: HashMap::new(),
            track_tasks: HashMap::new(),
            stopped: HashSet::new(),
        };
        {
            let mut g = self.active.lock().await;
            *g = Some(active);
            let a = g.as_mut().unwrap();
            refresh_names(a, &mroom).await;
            self.apply_keys(a);
            self.distribute_key(a).await;
            self.publish_participants(a);
        }
        self.push_ui(|ui| ui.phase = CallPhase::Connected);

        // LiveKit room events.
        let me = self.clone();
        let handle = tokio::spawn(async move {
            while let Some(ev) = lk_events.recv().await {
                if me.on_lk_event(ev).await {
                    break;
                }
            }
        });
        // UI refresh for speaking indicators.
        let me = self.clone();
        let ticker = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let g = me.active.lock().await;
                let Some(a) = g.as_ref() else { break };
                me.publish_participants(a);
            }
        });
        // Connection numbers for the stats overlay and the ping display.
        let me = self.clone();
        let stats = tokio::spawn(async move { me.stats_loop().await });
        if let Some(a) = self.active.lock().await.as_mut() {
            a.tasks.push(handle);
            a.tasks.push(ticker);
            a.tasks.push(stats);
        }
        Ok(())
    }

    async fn stats_loop(&self) {
        use livekit::webrtc::stats::RtcStats as S;
        let mut prev: HashMap<String, (u64, Instant)> = HashMap::new();
        let kbps = |prev: &mut HashMap<String, (u64, Instant)>, key: &str, bytes: u64| -> f64 {
            let now = Instant::now();
            let r = match prev.get(key) {
                Some((b, t)) if bytes >= *b => (bytes - b) as f64 * 8.0 / 1000.0 / now.duration_since(*t).as_secs_f64().max(0.1),
                _ => 0.0,
            };
            prev.insert(key.to_owned(), (bytes, now));
            r
        };
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (lk, tracks) = {
                let g = self.active.lock().await;
                let Some(a) = g.as_ref() else { break };
                let mut tracks = Vec::new();
                for p in a.lk.remote_participants().values() {
                    for (sid, publication) in p.track_publications() {
                        if let Some(t @ RemoteTrack::Video(_)) = publication.track() {
                            tracks.push((sid.to_string(), t));
                        }
                    }
                }
                (a.lk.clone(), tracks)
            };
            let mut out = crate::media::CallStats { quality: self.media.stats.lock().quality.clone(), ..Default::default() };
            if let Ok(s) = lk.get_stats().await {
                let rtt = s
                    .publisher_stats
                    .iter()
                    .chain(&s.subscriber_stats)
                    .filter_map(|x| match x {
                        S::CandidatePair(c) if c.candidate_pair.nominated && c.candidate_pair.current_round_trip_time > 0.0 => {
                            Some(c.candidate_pair.current_round_trip_time)
                        }
                        _ => None,
                    })
                    .fold(f64::MAX, f64::min);
                out.ping_ms = (rtt < f64::MAX).then_some(rtt * 1000.0);
                let sent: u64 = s.publisher_stats.iter().filter_map(|x| if let S::OutboundRtp(o) = x { Some(o.sent.bytes_sent) } else { None }).sum();
                let recv: u64 = s.subscriber_stats.iter().filter_map(|x| if let S::InboundRtp(i) = x { Some(i.inbound.bytes_received) } else { None }).sum();
                out.out_kbps = kbps(&mut prev, "_out", sent);
                out.in_kbps = kbps(&mut prev, "_in", recv);
                // Our own screen share, as sent.
                let codec_of = |list: &[S], id: &str| {
                    list.iter()
                        .find_map(|x| match x {
                            S::Codec(c) if c.rtc.id == id => Some(c.codec.mime_type.trim_start_matches("video/").to_owned()),
                            _ => None,
                        })
                        .unwrap_or_default()
                };
                let mut best: Option<(u64, crate::media::TrackStats)> = None;
                for x in &s.publisher_stats {
                    if let S::OutboundRtp(o) = x
                        && o.stream.kind == "video"
                        && o.outbound.frame_width > 0
                    {
                        let px = o.outbound.frame_width as u64 * o.outbound.frame_height as u64;
                        if best.as_ref().is_none_or(|(b, _)| px > *b) {
                            best = Some((
                                px,
                                crate::media::TrackStats {
                                    codec: codec_of(&s.publisher_stats, &o.stream.codec_id),
                                    width: o.outbound.frame_width,
                                    height: o.outbound.frame_height,
                                    fps: o.outbound.frames_per_second,
                                    kbps: 0.0,
                                    encoder: o.outbound.encoder_implementation.clone(),
                                    hardware: o.outbound.power_efficient_encoder,
                                    limited_by: match o.outbound.quality_limitation_reason {
                                        livekit::webrtc::stats::QualityLimitationReason::Cpu => "CPU".into(),
                                        livekit::webrtc::stats::QualityLimitationReason::Bandwidth => "bandwidth".into(),
                                        _ => String::new(),
                                    },
                                    ..Default::default()
                                },
                            ));
                        }
                    }
                }
                let video_sent: u64 = s
                    .publisher_stats
                    .iter()
                    .filter_map(|x| if let S::OutboundRtp(o) = x && o.stream.kind == "video" { Some(o.sent.bytes_sent) } else { None })
                    .sum();
                if let Some((_, mut t)) = best {
                    t.kbps = kbps(&mut prev, "_local_video", video_sent);
                    if log_due("out") {
                        let bwe = s
                            .publisher_stats
                            .iter()
                            .filter_map(|x| match x {
                                S::CandidatePair(c) if c.candidate_pair.nominated => Some(c.candidate_pair.available_outgoing_bitrate),
                                _ => None,
                            })
                            .fold(0.0f64, f64::max);
                        info!(
                            "sending video: {}x{} {:.0} fps {:.0} kbps (link estimate {:.0} kbps) {} {} limited by {}",
                            t.width,
                            t.height,
                            t.fps,
                            t.kbps,
                            bwe / 1000.0,
                            t.codec,
                            t.encoder,
                            if t.limited_by.is_empty() { "nothing" } else { &t.limited_by },
                        );
                    }
                    out.tracks.insert("local-screen".into(), t);
                }
            }
            for (sid, track) in tracks {
                let Ok(list) = track.get_stats().await else { continue };
                let Some(i) = list.iter().find_map(|x| match x {
                    S::InboundRtp(i) if i.stream.kind == "video" => Some(i.clone()),
                    _ => None,
                }) else {
                    continue;
                };
                let codec = list
                    .iter()
                    .find_map(|x| match x {
                        S::Codec(c) if c.rtc.id == i.stream.codec_id => Some(c.codec.mime_type.trim_start_matches("video/").to_owned()),
                        _ => None,
                    })
                    .unwrap_or_default();
                let k = kbps(&mut prev, &sid, i.inbound.bytes_received);
                if log_due(&sid) {
                    info!(
                        "receiving video {sid}: {}x{} {:.0} fps {:.0} kbps {codec} dropped {}",
                        i.inbound.frame_width, i.inbound.frame_height, i.inbound.frames_per_second, k, i.inbound.frames_dropped
                    );
                }
                out.tracks.insert(
                    sid,
                    crate::media::TrackStats {
                        codec,
                        width: i.inbound.frame_width,
                        height: i.inbound.frame_height,
                        fps: i.inbound.frames_per_second,
                        kbps: k,
                        packets_lost: i.received.packets_lost,
                        jitter_ms: i.received.jitter * 1000.0,
                        frames_dropped: i.inbound.frames_dropped,
                        ..Default::default()
                    },
                );
            }
            *self.media.stats.lock() = out;
            self.media.repaint();
        }
        *self.media.stats.lock() = Default::default();
    }

    pub async fn set_video_quality(&self, sid: String, q: crate::media::ReceiveQuality) {
        let g = self.active.lock().await;
        let Some(a) = g.as_ref() else { return };
        for p in a.lk.remote_participants().values() {
            for (s, publication) in p.track_publications() {
                if s.to_string() == sid && publication.simulcasted() {
                    publication.set_video_quality(video_quality(q));
                }
            }
        }
    }

    /// Returns true when the room is gone.
    async fn on_lk_event(&self, ev: RoomEvent) -> bool {
        match ev {
            RoomEvent::TrackSubscribed { track, publication, participant } => {
                let identity = participant.identity().to_string();
                let sid = publication.sid();
                let source = publication.source();
                let mut g = self.active.lock().await;
                let Some(a) = g.as_mut() else { return true };
                // auto_subscribe re-subscribes new publications; honour "stop watching".
                let is_screen_src = matches!(source, TrackSource::Screenshare | TrackSource::ScreenshareAudio);
                let watchable = is_screen_src || source == TrackSource::Camera;
                if source == TrackSource::Camera && publication.simulcasted() {
                    let q = *self.media.camera_quality.lock();
                    publication.set_video_quality(video_quality(q));
                }
                if watchable && a.stopped.contains(&(identity.clone(), is_screen_src)) {
                    publication.set_subscribed(false);
                    return false;
                }
                let name = a.names.get(&identity).cloned().unwrap_or_else(|| participant.name().to_string());
                match track {
                    RemoteTrack::Audio(t) => {
                        let screen = source == TrackSource::ScreenshareAudio;
                        let ps = a.audio.add_source(gain_key(&identity, screen));
                        a.sources.insert(sid.clone(), ps.clone());
                        let mut stream = NativeAudioStream::new(t.rtc_track(), RATE as i32, 2);
                        a.track_tasks.insert(sid.clone(), tokio::spawn(async move {
                            while let Some(frame) = stream.next().await {
                                ps.push(&frame.data);
                            }
                        }));
                    }
                    RemoteTrack::Video(t) => {
                        let is_screen = source == TrackSource::Screenshare;
                        let label = if is_screen { format!("{name}'s screen") } else { name.clone() };
                        let media = self.media.clone();
                        let key = sid.to_string();
                        let mut stream = NativeVideoStream::new(t.rtc_track());
                        a.track_tasks.insert(sid.clone(), tokio::spawn(async move {
                            let mut generation = 0u64;
                            let mut last = Instant::now();
                            let mut fps = 0.0f32;
                            while let Some(frame) = stream.next().await {
                                let i420 = frame.buffer.to_i420();
                                let (w, h) = (i420.width(), i420.height());
                                let mut rgba = vec![0u8; (w * h * 4) as usize];
                                let (sy, su, sv) = i420.strides();
                                let (y, u, v) = i420.data();
                                yuv_helper::i420_to_abgr(y, sy, u, su, v, sv, &mut rgba, w * 4, w as i32, h as i32);
                                let dt = last.elapsed().as_secs_f32();
                                last = Instant::now();
                                if dt > 0.0 {
                                    fps = fps * 0.9 + (1.0 / dt) * 0.1;
                                }
                                generation += 1;
                                media.tiles.lock().insert(
                                    key.clone(),
                                    VideoTile {
                                        participant: identity.clone(),
                                        label: label.clone(),
                                        is_screen,
                                        is_local: false,
                                        width: w,
                                        height: h,
                                        rgba,
                                        generation,
                                        fps,
                                    },
                                );
                                media.repaint();
                            }
                        }));
                    }
                }
                self.publish_participants(a);
            }
            RoomEvent::TrackUnsubscribed { publication, .. } => {
                let sid = publication.sid();
                let mut g = self.active.lock().await;
                if let Some(a) = g.as_mut() {
                    if let Some(ps) = a.sources.remove(&sid) {
                        a.audio.remove_source(&ps);
                    }
                    if let Some(t) = a.track_tasks.remove(&sid) {
                        t.abort();
                    }
                    self.publish_participants(a);
                }
                self.media.tiles.lock().remove(&sid.to_string());
                self.media.repaint();
            }
            RoomEvent::ParticipantConnected(_)
            | RoomEvent::ParticipantDisconnected(_)
            | RoomEvent::TrackMuted { .. }
            | RoomEvent::TrackUnmuted { .. }
            | RoomEvent::TrackPublished { .. }
            | RoomEvent::TrackUnpublished { .. } => {
                if let Some(a) = self.active.lock().await.as_ref() {
                    self.publish_participants(a);
                }
            }
            RoomEvent::ConnectionQualityChanged { participant, quality } => {
                let q = match quality {
                    ConnectionQuality::Excellent => 3,
                    ConnectionQuality::Good => 2,
                    ConnectionQuality::Poor => 1,
                    ConnectionQuality::Lost => 0,
                };
                self.media.stats.lock().quality.insert(participant.identity().to_string(), q);
                self.media.repaint();
            }
            RoomEvent::Disconnected { reason } => {
                warn!("LiveKit disconnected: {reason:?}");
                self.ev.error(format!("Call disconnected ({reason:?})"));
                let me = self.clone();
                tokio::spawn(async move { me.leave().await });
                return true;
            }
            _ => {}
        }
        false
    }

    pub async fn leave(&self) {
        let Some(a) = self.active.lock().await.take() else {
            self.push_ui(|ui| *ui = CallUi::default());
            return;
        };
        self.push_ui(|ui| ui.phase = CallPhase::Leaving);
        for t in a.track_tasks.values() {
            t.abort();
        }
        for t in &a.tasks {
            t.abort();
        }
        if let Some(s) = a.screen {
            s.stop(&a.lk, &self.media).await;
        }
        if let Some(c) = a.camera {
            c.stop(&a.lk, &self.media).await;
        }
        let _ = a.lk.close().await;
        drop(a.audio);

        // Leave the MatrixRTC session: fire the delayed leave now, or send it ourselves.
        let delay = a.delay_id.lock().await.clone();
        let mut left = false;
        if let Some(id) = delay {
            left = a.http.delayed_action(&id, "send").await.is_ok();
        }
        if !left {
            if let Some(room) = a.client.get_room(&a.room_id) {
                if let Ok(raw) = Raw::new(&json!({})) {
                    if let Err(e) = room.send_state_event_raw(CALL_MEMBER_TYPE, &a.state_key, raw.cast_unchecked()).await {
                        warn!("sending leave failed: {e}");
                    }
                }
            }
        }
        self.media.tiles.lock().clear();
        self.media.repaint();
        info!("left call in {} (joined {} ms ago)", a.room_id, rtc::now_ms() - a.joined_ts);
        self.push_ui(|ui| *ui = CallUi::default());
    }

    pub async fn set_muted(&self, muted: bool) {
        let mut g = self.active.lock().await;
        let Some(a) = g.as_mut() else { return };
        a.muted = muted;
        a.audio.set_muted(muted);
        if let Some(sid) = &a.mic_publication {
            if let Some(p) = a.lk.local_participant().track_publications().get(sid) {
                if let Some(t) = p.track() {
                    if muted { t.mute() } else { t.unmute() }
                }
            }
        }
        self.publish_participants(a);
    }

    pub async fn set_watching(&self, identity: String, screen: bool, watching: bool) {
        let mut g = self.active.lock().await;
        let Some(a) = g.as_mut() else { return };
        if watching {
            a.stopped.remove(&(identity.clone(), screen));
        } else {
            a.stopped.insert((identity.clone(), screen));
        }
        let sources: &[TrackSource] =
            if screen { &[TrackSource::Screenshare, TrackSource::ScreenshareAudio] } else { &[TrackSource::Camera] };
        if let Some(p) = a.lk.remote_participants().get(&ParticipantIdentity(identity.clone())) {
            for publication in p.track_publications().values() {
                if sources.contains(&publication.source()) {
                    publication.set_subscribed(watching);
                }
            }
        }
        if !watching {
            // Drop the last frame right away instead of waiting for the unsubscribe round trip.
            self.media.tiles.lock().retain(|_, t| !(t.participant == identity && t.is_screen == screen && !t.is_local));
            self.media.repaint();
        }
        self.publish_participants(a);
    }

    pub async fn start_screen_share(&self, settings: ShareSettings, choice: Option<screen::SourceChoice>) {
        let (lk, identity) = {
            let g = self.active.lock().await;
            let Some(a) = g.as_ref() else { return };
            if a.screen.is_some() {
                return;
            }
            (a.lk.clone(), a.own_identity.clone())
        };
        let detail = match &choice {
            Some(c) => format!("Starting stream of {}…", c.title),
            None => "Pick a screen or window in the system dialog…".to_string(),
        };
        use std::sync::atomic::Ordering;
        if self.share_starting.swap(true, Ordering::SeqCst) {
            return; // already opening one
        }
        self.push_ui(|ui| ui.detail = detail);
        let result = screen::start(&lk, settings, choice, self.media.clone(), identity).await;
        self.share_starting.store(false, Ordering::SeqCst);
        match result {
            Ok(share) => {
                let mut g = self.active.lock().await;
                match g.as_mut() {
                    Some(a) => {
                        a.screen = Some(share);
                        self.publish_participants(a);
                    }
                    None => share.stop(&lk, &self.media).await,
                }
            }
            Err(e) => {
                self.push_ui(|ui| ui.detail.clear());
                self.ev.error(format!("Screen share failed: {e:#}"));
            }
        }
    }

    /// Turn the camera on (restarting it with new settings if it's already on) or off.
    pub async fn set_camera(&self, on: bool, settings: crate::camera::CameraSettings) {
        if on && self.camera_starting.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let (lk, identity) = {
            let mut g = self.active.lock().await;
            let Some(a) = g.as_mut() else {
                self.camera_starting.store(false, std::sync::atomic::Ordering::SeqCst);
                return;
            };
            if let Some(c) = a.camera.take() {
                c.stop(&a.lk, &self.media).await;
            }
            if !on {
                self.publish_participants(a);
                return;
            }
            (a.lk.clone(), a.own_identity.clone())
        };
        let result = crate::camera::start(&lk, settings, self.media.clone(), identity).await;
        self.camera_starting.store(false, std::sync::atomic::Ordering::SeqCst);
        match result {
            Ok(cam) => {
                let mut g = self.active.lock().await;
                match g.as_mut() {
                    Some(a) => {
                        a.camera = Some(cam);
                        self.publish_participants(a);
                    }
                    None => cam.stop(&lk, &self.media).await,
                }
            }
            Err(e) => {
                warn!("camera: {e:#}");
                self.push_ui(|ui| ui.detail.clear());
                self.ev.error(format!("Camera failed: {e:#}"));
            }
        }
    }

    pub async fn stop_screen_share(&self) {
        let mut g = self.active.lock().await;
        let Some(a) = g.as_mut() else { return };
        if let Some(s) = a.screen.take() {
            s.stop(&a.lk, &self.media).await;
        }
        self.publish_participants(a);
    }
}

async fn refresh_names(a: &mut Active, room: &matrix_sdk::Room) {
    let mut names = HashMap::new();
    for m in &a.memberships {
        let name = match UserId::parse(&m.user_id) {
            Ok(uid) => match room.get_member_no_sync(&uid).await {
                Ok(Some(mem)) => mem.name().to_owned(),
                _ => m.user_id.clone(),
            },
            Err(_) => m.user_id.clone(),
        };
        for id in m.backend_identities() {
            names.insert(id, name.clone());
        }
    }
    a.names = names;
}

/// js-sdk `MembershipManager.makeMyMembership` (legacy session format).
fn membership_content(device_id: &str, member_id: &str, lk_url: &str, expires: u64, created_ts: Option<u64>) -> Value {
    let mut c = json!({
        "application": "m.call",
        "call_id": "",
        "scope": "m.room",
        "device_id": device_id,
        "membershipID": member_id,
        "expires": expires,
        "m.call.intent": "video",
        "focus_active": { "type": "livekit", "focus_selection": "multi_sfu" },
        "foci_preferred": [ { "type": "livekit", "url": lk_url } ],
    });
    if let Some(ts) = created_ts {
        c["created_ts"] = json!(ts);
    }
    c
}

fn parse_key_event(v: &Value, olm_sender: &str, olm_device: &str) -> Option<ReceivedKey> {
    let sender = olm_sender.to_owned();
    let c = &v["content"];
    let room_id = c["room_id"].as_str()?.to_owned();
    let mk = if c["media_key"].is_object() { &c["media_key"] } else { &c["keys"] };
    let key = unb64(mk["key"].as_str()?)?;
    let index = mk["index"].as_i64()? as i32;
    let device_id = olm_device.to_owned();
    // A claim that disagrees with the authenticated device is a spoofing attempt (or a bug): drop it.
    if c["member"]["claimed_device_id"].as_str().is_some_and(|d| d != device_id) {
        warn!("dropping call key from {sender}: claimed device doesn't match sending device {device_id}");
        return None;
    }
    if key.len() != 32 && key.len() != 16 {
        return None;
    }
    let member_id = c["member_id"]
        .as_str()
        .or(c["member"]["id"].as_str())
        .map(String::from)
        .unwrap_or_else(|| format!("{sender}:{device_id}"));
    Some(ReceivedKey { room_id, sender, device_id, member_id, index, key, at: Instant::now() })
}

/// js-sdk `ToDeviceKeyTransport.sendKey` (legacy targets: everyone using state-event memberships).
async fn send_key(client: &Client, room_id: &OwnedRoomId, member_id: &str, key: &OwnKey, targets: &[Target]) -> Result<()> {
    let device_id = client.device_id().context("no device")?.to_string();
    let media_key = json!({ "index": key.index, "key": b64(&key.key) });
    let content = json!({
        "room_id": room_id.as_str(),
        "member_id": member_id,
        "media_key": media_key,
        "keys": media_key,
        "member": { "claimed_device_id": device_id, "id": member_id },
    });
    let enc = client.encryption();
    let mut devices = Vec::new();
    for t in targets {
        let uid = UserId::parse(&t.user)?;
        let mut dev = enc.get_device(&uid, t.device.as_str().into()).await?;
        if dev.is_none() {
            // Not tracked yet (e.g. we share no encrypted room): query their keys.
            let _ = enc.request_user_identity(&uid).await;
            dev = enc.get_device(&uid, t.device.as_str().into()).await?;
        }
        match dev {
            Some(d) => devices.push(d),
            None => warn!("no device keys for {}:{}, they won't be able to decrypt us", t.user, t.device),
        }
    }
    if devices.is_empty() {
        return Err(anyhow!("none of the call members' devices are known"));
    }
    let raw = Raw::new(&content)?.cast_unchecked();
    let failed = enc
        .encrypt_and_send_raw_to_device(devices.iter().collect(), KEY_EVENT_LEGACY, raw, CollectStrategy::AllDevices)
        .await?;
    if !failed.is_empty() {
        warn!("key not delivered to: {failed:?}");
    }
    info!("sent media key index {} to {} device(s)", key.index, devices.len());
    Ok(())
}

fn video_quality(q: crate::media::ReceiveQuality) -> livekit::track::VideoQuality {
    use crate::media::ReceiveQuality as R;
    use livekit::track::VideoQuality as V;
    match q {
        R::Auto | R::High => V::High,
        R::Medium => V::Medium,
        R::Low => V::Low,
    }
}

/// True at most every 10 s per key, so call quality lands in the log without flooding it.
fn log_due(key: &str) -> bool {
    static LAST: std::sync::Mutex<Option<HashMap<String, Instant>>> = std::sync::Mutex::new(None);
    let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    match map.get(key) {
        Some(t) if t.elapsed() < Duration::from_secs(10) => false,
        _ => {
            map.insert(key.to_owned(), Instant::now());
            true
        }
    }
}
