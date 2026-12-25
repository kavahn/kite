//! Async Matrix backend: owns the `matrix_sdk::Client`, runs sync and executes UI commands.

use std::{collections::HashMap, sync::Arc};

use anyhow::{Context, Result};
use matrix_sdk::{
    Client, LoopCtrl, Room, RoomState,
    authentication::matrix::MatrixSession,
    config::SyncSettings,
    room::MessagesOptions,
    ruma::{
        OwnedRoomId, UInt,
        events::{
            AnySyncMessageLikeEvent, AnySyncTimelineEvent, StateEventType, SyncMessageLikeEvent,
            room::{
                encrypted::OriginalSyncRoomEncryptedEvent,
                message::{MessageType, OriginalSyncRoomMessageEvent, Relation, RoomMessageEventContent},
            },
        },
    },
    store::RoomLoadSettings,
};
use tokio::sync::{Mutex, mpsc};
use tracing::{error, info, warn};

use crate::{
    call::CallManager,
    rtc, session,
    types::{Cmd, Ev, Msg, MsgKind, RoomEntry, RoomKind},
};

/// Sends events to the UI and wakes it up.
#[derive(Clone)]
pub struct EvSender {
    tx: std::sync::mpsc::Sender<Ev>,
    ctx: eframe::egui::Context,
}

impl EvSender {
    pub fn new(tx: std::sync::mpsc::Sender<Ev>, ctx: eframe::egui::Context) -> Self {
        Self { tx, ctx }
    }
    pub fn send(&self, ev: Ev) {
        let _ = self.tx.send(ev);
        self.ctx.request_repaint();
    }
    pub fn status(&self, s: impl Into<String>) {
        self.send(Ev::Status(s.into()));
    }
    pub fn error(&self, s: impl Into<String>) {
        self.send(Ev::Error(s.into()));
    }
}

struct State {
    client: Option<Client>,
    /// Backwards pagination token per room; `None` inside = reached the start.
    back_tokens: HashMap<OwnedRoomId, Option<String>>,
    sync_task: Option<tokio::task::JoinHandle<()>>,
}

pub async fn run(mut rx: mpsc::UnboundedReceiver<Cmd>, ev: EvSender, media: Arc<crate::media::Media>) {
    let state = Arc::new(Mutex::new(State { client: None, back_tokens: HashMap::new(), sync_task: None }));
    let calls = CallManager::new(ev.clone(), media);

    // Try to restore a previous session.
    match session::load() {
        Some(saved) => {
            ev.status("Restoring session…");
            match restore(&saved).await {
                Ok(client) => start(&state, client, &ev, &calls).await,
                Err(e) => {
                    error!("restore failed: {e:#}");
                    ev.send(Ev::NeedLogin { error: Some(format!("Could not restore session: {e:#}")) });
                }
            }
        }
        None => ev.send(Ev::NeedLogin { error: None }),
    }

    while let Some(cmd) = rx.recv().await {
        let st = state.clone();
        let ev = ev.clone();
        let calls = calls.clone();
        match cmd {
            Cmd::Login { homeserver, user, password } => {
                ev.status("Logging in…");
                match login(&homeserver, &user, &password).await {
                    Ok(client) => start(&st, client, &ev, &calls).await,
                    Err(e) => ev.send(Ev::NeedLogin { error: Some(format!("{e:#}")) }),
                }
            }
            Cmd::Logout => {
                calls.leave().await;
                let mut s = st.lock().await;
                if let Some(t) = s.sync_task.take() {
                    t.abort();
                }
                if let Some(c) = s.client.take() {
                    if let Err(e) = c.logout().await {
                        warn!("logout: {e}");
                    }
                }
                s.back_tokens.clear();
                session::clear();
                ev.send(Ev::NeedLogin { error: None });
            }
            Cmd::OpenRoom(room_id) => {
                tokio::spawn(async move {
                    if st.lock().await.back_tokens.contains_key(&room_id) {
                        return;
                    }
                    if let Err(e) = paginate(&st, &room_id, &ev, false).await {
                        ev.error(format!("Loading history failed: {e:#}"));
                    }
                });
            }
            Cmd::LoadOlder(room_id) => {
                tokio::spawn(async move {
                    if let Err(e) = paginate(&st, &room_id, &ev, true).await {
                        ev.error(format!("Loading history failed: {e:#}"));
                    }
                });
            }
            Cmd::Send { room, body } => {
                tokio::spawn(async move {
                    let Some(client) = st.lock().await.client.clone() else { return };
                    let Some(r) = client.get_room(&room) else { return };
                    if let Err(e) = r.send(RoomMessageEventContent::text_plain(body)).await {
                        ev.error(format!("Send failed: {e}"));
                    }
                });
            }
            Cmd::Recover { key } => {
                tokio::spawn(async move {
                    let Some(client) = st.lock().await.client.clone() else { return };
                    ev.status("Recovering secrets from key backup…");
                    match client.encryption().recovery().recover(key.trim()).await {
                        Ok(()) => {
                            ev.status("Recovery done: this device is now verified and can read backed-up history");
                            report_verified(&client, &ev).await;
                        }
                        Err(e) => ev.error(format!("Recovery failed: {e}")),
                    }
                });
            }
            Cmd::JoinCall(room_id) => {
                let Some(client) = st.lock().await.client.clone() else { continue };
                tokio::spawn(async move { calls.join(client, room_id).await });
            }
            Cmd::LeaveCall => {
                tokio::spawn(async move { calls.leave().await });
            }
            Cmd::SetMuted(m) => {
                tokio::spawn(async move { calls.set_muted(m).await });
            }
            Cmd::StartScreenShare(settings, choice) => {
                tokio::spawn(async move { calls.start_screen_share(settings, choice).await });
            }
            Cmd::StopScreenShare => {
                tokio::spawn(async move { calls.stop_screen_share().await });
            }
            Cmd::SetWatching { identity, screen, watching } => {
                tokio::spawn(async move { calls.set_watching(identity, screen, watching).await });
            }
        }
    }
}

async fn restore(saved: &session::Saved) -> Result<Client> {
    let client = session::build_client(&saved.homeserver, &saved.db_passphrase).await?;
    client
        .matrix_auth()
        .restore_session(saved.session.clone(), RoomLoadSettings::default())
        .await
        .context("restoring session")?;
    Ok(client)
}

async fn login(homeserver: &str, user: &str, password: &str) -> Result<Client> {
    // Never send a password over plain HTTP (except to a server on this machine, for testing).
    let lower = homeserver.to_ascii_lowercase();
    if lower.starts_with("http://")
        && !["http://localhost", "http://127.0.0.1", "http://[::1]"].iter().any(|p| lower.starts_with(p))
    {
        anyhow::bail!("refusing to sign in over unencrypted http://; use https://");
    }
    // A fresh login gets a fresh store (new device, new crypto identity).
    session::clear();
    let passphrase = session::random_passphrase();
    let client = session::build_client(homeserver, &passphrase).await?;
    client
        .matrix_auth()
        .login_username(user, password)
        .initial_device_display_name("matrix-client (Rust)")
        .send()
        .await
        .context("login")?;
    let session: MatrixSession = client.matrix_auth().session().context("no session after login")?;
    session::save(&session::Saved {
        homeserver: client.homeserver().to_string(),
        db_passphrase: passphrase,
        session,
    })?;
    Ok(client)
}

async fn start(state: &Arc<Mutex<State>>, client: Client, ev: &EvSender, calls: &CallManager) {
    let user_id = client.user_id().map(|u| u.to_string()).unwrap_or_default();
    let device_id = client.device_id().map(|d| d.to_string()).unwrap_or_default();
    info!("logged in as {user_id} ({device_id})");
    // Keep the stored session in step with refreshed tokens; sign out cleanly if the server
    // revokes ours (e.g. the device was removed from another client).
    {
        let mut changes = client.subscribe_to_session_changes();
        let (c, ev) = (client.clone(), ev.clone());
        tokio::spawn(async move {
            while let Ok(change) = changes.recv().await {
                match change {
                    matrix_sdk::SessionChange::TokensRefreshed => {
                        if let (Some(mut saved), Some(new)) = (session::load(), c.matrix_auth().session()) {
                            saved.session = new;
                            if let Err(e) = session::save(&saved) {
                                warn!("saving refreshed session: {e:#}");
                            }
                        }
                    }
                    matrix_sdk::SessionChange::UnknownToken(_) => {
                        warn!("access token rejected by the server; signing out");
                        session::clear();
                        ev.send(Ev::NeedLogin { error: Some("This session was signed out by the server.".into()) });
                        break;
                    }
                }
            }
        });
    }
    ev.send(Ev::LoggedIn { user_id, device_id });

    install_handlers(&client, ev);
    calls.install_handlers(&client);

    let ev2 = ev.clone();
    let c2 = client.clone();
    let calls2 = calls.clone();
    let task = tokio::spawn(async move {
        ev2.status("Syncing…");
        let first = std::sync::atomic::AtomicBool::new(true);
        let res = c2
            .sync_with_callback(SyncSettings::default(), |resp| {
                let ev = ev2.clone();
                let c = c2.clone();
                let calls = calls2.clone();
                let was_first = first.swap(false, std::sync::atomic::Ordering::Relaxed);
                async move {
                    ev.send(Ev::Rooms(room_entries(&c).await));
                    calls.on_sync(&c, &resp.to_device).await;
                    if was_first {
                        ev.status("Synced");
                        report_verified(&c, &ev).await;
                    }
                    LoopCtrl::Continue
                }
            })
            .await;
        if let Err(e) = res {
            error!("sync stopped: {e}");
            ev2.error(format!("Sync stopped: {e}"));
        }
    });

    let mut s = state.lock().await;
    s.client = Some(client);
    if let Some(old) = s.sync_task.replace(task) {
        old.abort();
    }
}

async fn report_verified(client: &Client, ev: &EvSender) {
    if let Ok(Some(dev)) = client.encryption().get_own_device().await {
        ev.send(Ev::Verified(dev.is_cross_signed_by_owner()));
    }
}

fn install_handlers(client: &Client, ev: &EvSender) {
    let tx = ev.clone();
    client.add_event_handler(move |e: OriginalSyncRoomMessageEvent, room: Room| {
        let tx = tx.clone();
        async move {
            let msg = message_to_msg(&room, &e).await;
            tx.send(Ev::NewMsg { room: room.room_id().to_owned(), msg });
        }
    });
    let tx = ev.clone();
    client.add_event_handler(move |e: OriginalSyncRoomEncryptedEvent, room: Room| {
        let tx = tx.clone();
        async move {
            let msg = Msg {
                event_id: Some(e.event_id.to_string()),
                sender: e.sender.to_string(),
                sender_name: display_name(&room, e.sender.as_str()).await,
                body: "🔒 Unable to decrypt this message yet".into(),
                ts_ms: e.origin_server_ts.0.into(),
                kind: MsgKind::Utd,
            };
            tx.send(Ev::NewMsg { room: room.room_id().to_owned(), msg });
        }
    });
}

async fn display_name(room: &Room, user_id: &str) -> String {
    let Ok(uid) = matrix_sdk::ruma::UserId::parse(user_id) else { return user_id.to_owned() };
    match room.get_member_no_sync(&uid).await {
        Ok(Some(m)) => m.name().to_owned(),
        _ => user_id.to_owned(),
    }
}

async fn message_to_msg(room: &Room, e: &OriginalSyncRoomMessageEvent) -> Msg {
    let (mut body, kind) = match &e.content.msgtype {
        MessageType::Text(t) => (t.body.clone(), MsgKind::Text),
        MessageType::Notice(t) => (t.body.clone(), MsgKind::Notice),
        MessageType::Emote(t) => (t.body.clone(), MsgKind::Emote),
        MessageType::Image(i) => (format!("[image] {}", i.body), MsgKind::Other),
        MessageType::Video(i) => (format!("[video] {}", i.body), MsgKind::Other),
        MessageType::Audio(i) => (format!("[audio] {}", i.body), MsgKind::Other),
        MessageType::File(i) => (format!("[file] {}", i.body), MsgKind::Other),
        other => (other.body().to_owned(), MsgKind::Other),
    };
    if let Some(Relation::Replacement(r)) = &e.content.relates_to {
        body = format!("✎ {}", r.new_content.msgtype.body());
    }
    Msg {
        event_id: Some(e.event_id.to_string()),
        sender: e.sender.to_string(),
        sender_name: display_name(room, e.sender.as_str()).await,
        body,
        ts_ms: e.origin_server_ts.0.into(),
        kind,
    }
}

async fn paginate(st: &Arc<Mutex<State>>, room_id: &OwnedRoomId, ev: &EvSender, older: bool) -> Result<()> {
    let (client, from) = {
        let s = st.lock().await;
        let Some(c) = s.client.clone() else { return Ok(()) };
        let from = match s.back_tokens.get(room_id) {
            Some(Some(t)) if older => Some(t.clone()),
            Some(None) if older => return Ok(()), // start of the room reached
            _ => None,
        };
        (c, from)
    };
    let room = client.get_room(room_id).context("unknown room")?;
    let mut opts = MessagesOptions::backward();
    opts.from = from;
    opts.limit = UInt::from(50u32);
    let resp = room.messages(opts).await?;

    let mut msgs = Vec::new();
    for tev in resp.chunk.iter().rev() {
        let Ok(any) = tev.raw().deserialize() else { continue };
        match any {
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
                SyncMessageLikeEvent::Original(e),
            )) => msgs.push(message_to_msg(&room, &e).await),
            AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomEncrypted(
                SyncMessageLikeEvent::Original(e),
            )) => msgs.push(Msg {
                event_id: Some(e.event_id.to_string()),
                sender: e.sender.to_string(),
                sender_name: display_name(&room, e.sender.as_str()).await,
                body: "🔒 Unable to decrypt (enter your recovery key to read older history)".into(),
                ts_ms: e.origin_server_ts.0.into(),
                kind: MsgKind::Utd,
            }),
            _ => {}
        }
    }
    let has_more = resp.end.is_some();
    st.lock().await.back_tokens.insert(room_id.clone(), resp.end.clone());
    ev.send(Ev::History { room: room_id.clone(), msgs, older, has_more });
    Ok(())
}

pub async fn room_entries(client: &Client) -> Vec<RoomEntry> {
    let mut out = Vec::new();
    for room in client.rooms() {
        if room.state() != RoomState::Joined {
            continue;
        }
        let name = match room.display_name().await {
            Ok(n) => n.to_string(),
            Err(_) => room.room_id().to_string(),
        };
        let room_type = room.room_type().map(|t| t.to_string());
        let kind = if room.is_space() {
            RoomKind::Space
        } else if matches!(room_type.as_deref(), Some("org.matrix.msc3417.call" | "io.element.video")) {
            RoomKind::Video
        } else {
            RoomKind::Normal
        };
        let mut children = Vec::new();
        if kind == RoomKind::Space {
            if let Ok(evs) = room.get_state_events(StateEventType::SpaceChild).await {
                for raw in evs {
                    let Some(v) = rtc::raw_state_json(&raw) else { continue };
                    let via_ok = v["content"]["via"].as_array().is_some_and(|a| !a.is_empty());
                    if let (true, Some(key)) = (via_ok, v["state_key"].as_str()) {
                        if let Ok(id) = OwnedRoomId::try_from(key) {
                            children.push(id);
                        }
                    }
                }
            }
        }
        let in_call = rtc::active_call_members(&room).await;
        let mut bridge = None;
        for ty in ["m.bridge", "uk.half-shot.bridge"] {
            if bridge.is_some() {
                break;
            }
            if let Ok(evs) = room.get_state_events(StateEventType::from(ty)).await {
                bridge = evs.iter().filter_map(rtc::raw_state_json).find_map(|v| {
                    let p = &v["content"]["protocol"];
                    p["displayname"].as_str().or(p["id"].as_str()).map(String::from)
                });
            }
        }
        out.push(RoomEntry {
            id: room.room_id().to_owned(),
            name,
            kind,
            children,
            unread: room.num_unread_messages(),
            encrypted: room.encryption_state().is_encrypted(),
            in_call,
            bridge,
        });
    }
    out.sort_by_key(|r| r.name.to_lowercase());
    out
}
