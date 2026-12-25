//! Async Matrix backend: owns the `matrix_sdk::Client`, runs sync and executes UI commands.

use std::sync::Arc;

use anyhow::{Context, Result};
use matrix_sdk::{
    Client, LoopCtrl, Room, RoomState,
    authentication::matrix::MatrixSession,
    config::SyncSettings,
    ruma::{
        OwnedEventId, OwnedRoomId,
        api::client::receipt::create_receipt::v3::ReceiptType,
        events::{
            StateEventType,
            room::message::{OriginalSyncRoomMessageEvent, Relation},
            typing::SyncTypingEvent,
        },
    },
    room::edit::EditedContent,
    store::RoomLoadSettings,
};
use tokio::sync::{Mutex, mpsc};
use tracing::{error, info, warn};

use crate::{
    call::CallManager,
    files, rtc, session,
    shared::Shared,
    timeline::{self, Timelines},
    types::{Cmd, Ev, Msg, RoomEntry, RoomKind},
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
    sync_task: Option<tokio::task::JoinHandle<()>>,
}

pub async fn run(
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    ev: EvSender,
    media: Arc<crate::media::Media>,
    shared: Arc<Shared>,
) {
    let state = Arc::new(Mutex::new(State { client: None, sync_task: None }));
    let calls = CallManager::new(ev.clone(), media);
    let timelines = Timelines::default();

    // Try to restore a previous session.
    match session::load() {
        Some(saved) => {
            ev.status("Restoring session…");
            match restore(&saved).await {
                Ok(client) => start(&state, client, &ev, &calls, &shared).await,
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
        let shared = shared.clone();
        let tls = timelines.clone();
        let client = st.lock().await.client.clone();
        match cmd {
            Cmd::Login { homeserver, user, password } => {
                ev.status("Logging in…");
                match login(&homeserver, &user, &password).await {
                    Ok(client) => start(&st, client, &ev, &calls, &shared).await,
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
                tls.clear().await;
                session::clear();
                ev.send(Ev::NeedLogin { error: None });
            }
            Cmd::PrepareVideo { key, file } => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    let result = async {
                        let path = files::fetch_for_playback(&client, &file, &shared).await?;
                        let p = path.clone();
                        let probe = tokio::task::spawn_blocking(move || crate::video::probe(&p))
                            .await?
                            .context("couldn't read the video")?;
                        anyhow::Ok((path, probe))
                    }
                    .await
                    .map_err(|e| format!("{e:#}"));
                    ev.send(Ev::VideoReady { key, result });
                });
            }
            Cmd::PrepareModel { key, file } => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    let result = async {
                        if file.size.is_some_and(|s| s > crate::model3d::MAX_BYTES) {
                            anyhow::bail!("too big to preview");
                        }
                        let path = files::fetch_for_playback(&client, &file, &shared).await?;
                        let name = file.name.clone();
                        let model = tokio::task::spawn_blocking(move || {
                            let bytes = std::fs::read(&path)?;
                            crate::model3d::load(&name, &bytes)
                        })
                        .await??;
                        anyhow::Ok(std::sync::Arc::new(model))
                    }
                    .await
                    .map_err(|e| format!("{e:#}"));
                    ev.send(Ev::ModelReady { key, result });
                });
            }
            Cmd::CreateRoom(spec) => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    match crate::rooms::create(&client, spec).await {
                        Ok(id) => {
                            ev.send(Ev::RoomActionDone(Ok("Room created".into())));
                            ev.send(Ev::Rooms(room_entries(&client).await));
                            ev.send(Ev::Select(id));
                        }
                        Err(e) => ev.send(Ev::RoomActionDone(Err(format!("{e:#}")))),
                    }
                });
            }
            Cmd::JoinRoom(addr) => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    match crate::rooms::join(&client, &addr).await {
                        Ok(id) => {
                            ev.send(Ev::RoomActionDone(Ok("Joined".into())));
                            ev.send(Ev::Rooms(room_entries(&client).await));
                            ev.send(Ev::Select(id));
                        }
                        Err(e) => ev.send(Ev::RoomActionDone(Err(format!("{e:#}")))),
                    }
                });
            }
            Cmd::StartDm(user) => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    match crate::rooms::start_dm(&client, &user).await {
                        Ok(id) => {
                            ev.send(Ev::RoomActionDone(Ok("Chat started".into())));
                            ev.send(Ev::Rooms(room_entries(&client).await));
                            ev.send(Ev::Select(id));
                        }
                        Err(e) => ev.send(Ev::RoomActionDone(Err(format!("{e:#}")))),
                    }
                });
            }
            Cmd::Invite { room, user } => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    ev.send(Ev::RoomActionDone(match crate::rooms::invite(&client, &room, &user).await {
                        Ok(uid) => Ok(format!("Invited {uid}")),
                        Err(e) => Err(format!("{e:#}")),
                    }));
                });
            }
            Cmd::AnswerInvite { room, accept } => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    match crate::rooms::answer_invite(&client, &room, accept).await {
                        Ok(()) => {
                            ev.send(Ev::Rooms(room_entries(&client).await));
                            if accept {
                                ev.send(Ev::Select(room));
                            }
                        }
                        Err(e) => ev.error(format!("Couldn't answer the invite: {e:#}")),
                    }
                });
            }
            Cmd::LeaveRoom(room) => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    match crate::rooms::leave(&client, &room).await {
                        Ok(()) => ev.send(Ev::Rooms(room_entries(&client).await)),
                        Err(e) => ev.error(format!("Couldn't leave: {e:#}")),
                    }
                });
            }
            Cmd::LinkInfo(room) => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    ev.send(Ev::LinkInfo(crate::rooms::link_info(&client, &room).await.map_err(|e| format!("{e:#}"))));
                });
            }
            Cmd::SetLinkOpen { room, open } => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    if let Err(e) = crate::rooms::set_link_open(&client, &room, open).await {
                        ev.send(Ev::RoomActionDone(Err(format!("{e:#}"))));
                    }
                    // The join rule arrives with the next sync; give it a moment.
                    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                    ev.send(Ev::LinkInfo(crate::rooms::link_info(&client, &room).await.map_err(|e| format!("{e:#}"))));
                });
            }
            Cmd::InvitePreview(link) => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    let result = crate::rooms::invite_preview(&client, &link).await.map_err(|e| format!("{e:#}"));
                    ev.send(Ev::InvitePreview { link, result });
                });
            }
            Cmd::SearchUsers(term) => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    let hits = crate::rooms::search_users(&client, &term).await;
                    ev.send(Ev::UserSearch { term, hits });
                });
            }
            Cmd::CheckUpdate { manual } => {
                tokio::spawn(async move {
                    use crate::types::UpdateState as U;
                    if manual {
                        ev.send(Ev::Update(U::Checking));
                    }
                    match crate::update::check().await {
                        Ok(Some(u)) => ev.send(Ev::Update(U::Available(u))),
                        Ok(None) if manual => ev.send(Ev::Update(U::UpToDate)),
                        Ok(None) => {}
                        Err(e) => {
                            warn!("update check: {e:#}");
                            if manual {
                                ev.send(Ev::Update(U::Failed(format!("{e:#}"))));
                            }
                        }
                    }
                });
            }
            Cmd::InstallUpdate(info) => {
                tokio::spawn(async move {
                    use crate::types::UpdateState as U;
                    let version = info.version.clone();
                    ev.send(Ev::Update(U::Downloading { version: version.clone(), progress: 0.0 }));
                    let last = std::sync::atomic::AtomicU8::new(0);
                    let r = crate::update::install(&info, |p| {
                        let pct = (p * 100.0) as u8;
                        if last.swap(pct, std::sync::atomic::Ordering::Relaxed) != pct {
                            ev.send(Ev::Update(U::Downloading { version: version.clone(), progress: p }));
                        }
                    })
                    .await;
                    ev.send(Ev::Update(match r {
                        Ok(crate::update::Installed::InstallerRunning) => U::InstallerRunning,
                        Ok(crate::update::Installed::Restart(p)) => U::Restart(p),
                        Ok(crate::update::Installed::OpenedPage) => U::OpenedPage,
                        Err(e) => {
                            warn!("update: {e:#}");
                            U::Failed(format!("{e:#}"))
                        }
                    }));
                });
            }
            Cmd::CheckBridges => {
                let Some(client) = client else { continue };
                tokio::spawn(async move { ev.send(Ev::Bridges(check_bridges(&client).await)) });
            }
            Cmd::BridgeCommand { bot, text } => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    match bridge_command(&client, &bot, &text).await {
                        Ok(room) => {
                            ev.send(Ev::Select(room));
                            ev.send(Ev::Bridges(check_bridges(&client).await));
                        }
                        Err(e) => ev.error(format!("Couldn't reach the bridge: {e:#}")),
                    }
                });
            }
            Cmd::OpenRoom(room_id) => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    if let Err(e) = tls.open(&client, &room_id, &ev).await {
                        ev.error(format!("Opening the room failed: {e:#}"));
                    }
                });
            }
            Cmd::LoadOlder(room_id) => {
                tokio::spawn(async move {
                    let Some(tl) = tls.get(&room_id).await else { return };
                    if let Err(e) = tl.paginate_backwards(40).await {
                        ev.error(format!("Loading history failed: {e}"));
                    }
                });
            }
            Cmd::Send { room, body, reply_to } => {
                tokio::spawn(async move {
                    let Some(tl) = tls.get(&room).await else { return };
                    let content = timeline::compose(&body);
                    let res = match reply_to.and_then(|r| OwnedEventId::try_from(r).ok()) {
                        Some(r) => tl.send_reply(content, r).await.map(|_| ()),
                        None => tl.send(content.with_relation(None).into()).await.map(|_| ()),
                    };
                    if let Err(e) = res {
                        ev.error(format!("Send failed: {e}"));
                    }
                    let _ = tl.room().typing_notice(false).await;
                });
            }
            Cmd::Edit { room, event_id, body } => {
                tokio::spawn(async move {
                    let (Some(tl), Some(id)) = (tls.get(&room).await, timeline::event_item_id(&event_id)) else { return };
                    if let Err(e) = tl.edit(&id, EditedContent::RoomMessage(timeline::compose(&body))).await {
                        ev.error(format!("Edit failed: {e}"));
                    }
                });
            }
            Cmd::Redact { room, event_id } => {
                tokio::spawn(async move {
                    let (Some(tl), Some(id)) = (tls.get(&room).await, timeline::event_item_id(&event_id)) else { return };
                    if let Err(e) = tl.redact(&id, None).await {
                        ev.error(format!("Delete failed: {e}"));
                    }
                });
            }
            Cmd::React { room, event_id, key } => {
                tokio::spawn(async move {
                    let (Some(tl), Some(id)) = (tls.get(&room).await, timeline::event_item_id(&event_id)) else { return };
                    if let Err(e) = tl.toggle_reaction(&id, &key).await {
                        ev.error(format!("Reaction failed: {e}"));
                    }
                });
            }
            Cmd::Typing { room, typing } => {
                let Some(client) = client else { continue };
                tokio::spawn(async move {
                    if let Some(r) = client.get_room(&room) {
                        let _ = r.typing_notice(typing).await;
                    }
                });
            }
            Cmd::MarkRead { room, public } => {
                tokio::spawn(async move {
                    if let Some(tl) = tls.get(&room).await {
                        let kind = if public { ReceiptType::Read } else { ReceiptType::ReadPrivate };
                        let _ = tl.mark_as_read(kind).await;
                    }
                });
            }
            Cmd::Upload { room, path, reply_to, compress } => {
                let Some(client) = client else { continue };
                let Some(r) = client.get_room(&room) else { continue };
                tokio::spawn(files::upload(client, r, path, reply_to, compress, shared));
            }
            Cmd::Download { file, open } => {
                let Some(client) = client else { continue };
                tokio::spawn(files::download(client, file, open, shared));
            }
            Cmd::FetchImage { key, source, thumb, size, max_side } => {
                let Some(client) = client else { continue };
                tokio::spawn(files::fetch_image(client, shared, key, source, thumb, size, max_side));
            }
            Cmd::FetchPreview(url) => {
                let Some(client) = client else { continue };
                tokio::spawn(files::fetch_preview(client, shared, url));
            }
            Cmd::PickFiles(room) => {
                tokio::spawn(async move {
                    if let Some(files) = rfd::AsyncFileDialog::new().set_title("Upload files").pick_files().await {
                        let paths = files.iter().map(|f| f.path().to_path_buf()).collect();
                        ev.send(Ev::Picked { room, paths });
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
            Cmd::SetCamera { on, settings } => {
                tokio::spawn(async move { calls.set_camera(on, settings).await });
            }
            Cmd::SetWatching { identity, screen, watching } => {
                tokio::spawn(async move { calls.set_watching(identity, screen, watching).await });
            }
            Cmd::SetVideoQuality { sid, quality } => {
                tokio::spawn(async move { calls.set_video_quality(sid, quality).await });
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
        .initial_device_display_name("Kite")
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

async fn start(state: &Arc<Mutex<State>>, client: Client, ev: &EvSender, calls: &CallManager, shared: &Arc<Shared>) {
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

    install_handlers(&client, ev, shared);
    calls.install_handlers(&client);
    {
        let (c, shared) = (client.clone(), shared.clone());
        tokio::spawn(async move {
            files::part_size(&c, &shared).await;
        });
    }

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

fn install_handlers(client: &Client, ev: &EvSender, shared: &Arc<Shared>) {
    // Desktop notifications (the timelines themselves come from matrix-sdk-ui).
    let tx = ev.clone();
    client.add_event_handler(move |e: OriginalSyncRoomMessageEvent, room: Room| {
        let tx = tx.clone();
        async move {
            if matches!(e.content.relates_to, Some(Relation::Replacement(_))) {
                return;
            }
            let msg = Msg {
                sender: e.sender.to_string(),
                sender_name: display_name(&room, e.sender.as_str()).await,
                body: timeline::msgtype_summary(&e.content.msgtype),
                ts_ms: e.origin_server_ts.0.into(),
            };
            tx.send(Ev::Notify { room: room.room_id().to_owned(), msg });
        }
    });
    let shared = shared.clone();
    client.add_event_handler(move |e: SyncTypingEvent, room: Room, c: Client| {
        let shared = shared.clone();
        async move {
            let me = c.user_id().map(|u| u.to_owned());
            let mut names = Vec::new();
            for u in e.content.user_ids.iter().filter(|u| Some(*u) != me.as_ref()) {
                names.push(display_name(&room, u.as_str()).await);
            }
            shared.typing.lock().insert(room.room_id().to_owned(), names);
            shared.repaint();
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

pub async fn room_entries(client: &Client) -> Vec<RoomEntry> {
    let mut out = Vec::new();
    for room in client.rooms() {
        let invite = match room.state() {
            RoomState::Joined => None,
            RoomState::Invited => Some(crate::rooms::inviter_name(&room).await.unwrap_or_default()),
            _ => continue,
        };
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
            dm: room.is_direct().await.unwrap_or(false),
            invite,
            topic: room.topic(),
        });
    }
    out.sort_by_key(|r| r.name.to_lowercase());
    out
}

fn bot_id(client: &Client, bot: &str) -> Result<matrix_sdk::ruma::OwnedUserId> {
    let me = client.user_id().context("not logged in")?;
    Ok(matrix_sdk::ruma::UserId::parse(format!("@{bot}:{}", me.server_name()))?)
}

async fn check_bridges(client: &Client) -> Vec<crate::bridges::Status> {
    let mut out = Vec::new();
    for b in crate::bridges::BRIDGES {
        let Ok(uid) = bot_id(client, b.bot) else { continue };
        let available = client.account().fetch_user_profile_of(&uid).await.is_ok();
        let chat = client.get_dm_room(&uid).map(|r| r.room_id().to_owned());
        out.push(crate::bridges::Status { bot: b.bot.to_owned(), available, chat });
    }
    out
}

/// Only the known bridge bots can be messaged this way, and only with short commands.
async fn bridge_command(client: &Client, bot: &str, text: &str) -> Result<OwnedRoomId> {
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    if !crate::bridges::BRIDGES.iter().any(|b| b.bot == bot) || text.len() > 200 || text.contains('\n') {
        anyhow::bail!("not a bridge command");
    }
    let uid = bot_id(client, bot)?;
    let room = match client.get_dm_room(&uid) {
        Some(r) => r,
        // Encrypted like any other DM: the login QR code is as good as a password.
        None => client.create_dm(&uid).await.context("creating the chat")?,
    };
    room.send(RoomMessageEventContent::text_plain(text)).await.context("sending")?;
    Ok(room.room_id().to_owned())
}
