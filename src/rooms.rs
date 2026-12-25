//! Rooms, DMs and invites: creating and joining rooms, starting direct chats, inviting people,
//! answering invites and leaving. The backend half runs on the tokio side; the dialogs are drawn
//! from `App`.

use anyhow::{Context, Result, bail};
use matrix_sdk::{
    Client, Room,
    ruma::{
        OwnedRoomId, OwnedRoomOrAliasId, OwnedServerName, OwnedUserId, RoomOrAliasId, UserId,
        api::client::room::{Visibility, create_room::v3::{Request as CreateRoomRequest, RoomPreset}},
        serde::Raw,
    },
};
use serde_json::json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NewRoomKind {
    #[default]
    Text,
    Voice,
}

#[derive(Debug, Clone, Default)]
pub struct NewRoom {
    pub name: String,
    pub topic: String,
    pub kind: NewRoomKind,
    /// Anyone can find and join it (otherwise invite only, and end-to-end encrypted).
    pub public: bool,
    /// Add it to this space.
    pub space: Option<OwnedRoomId>,
}

#[derive(Debug, Clone)]
pub struct UserHit {
    pub user_id: String,
    pub name: String,
}

fn raw<T>(v: serde_json::Value) -> Result<Raw<T>> {
    Ok(Raw::from_json(serde_json::value::to_raw_value(&v)?))
}

/// Accepts `@user:server`, `user:server` or (on your own server) just `user`.
pub fn parse_user(client: &Client, input: &str) -> Result<OwnedUserId> {
    let s = input.trim().trim_start_matches("https://matrix.to/#/");
    let s = if s.starts_with('@') { s.to_owned() } else { format!("@{s}") };
    let s = if s.contains(':') {
        s
    } else {
        let me = client.user_id().context("not signed in")?;
        format!("{s}:{}", me.server_name())
    };
    UserId::parse(&s).with_context(|| format!("\"{}\" isn't a Matrix ID like @name:server", input.trim()))
}

pub async fn create(client: &Client, spec: NewRoom) -> Result<OwnedRoomId> {
    let name = spec.name.trim();
    if name.is_empty() {
        bail!("give the room a name");
    }
    let mut req = CreateRoomRequest::new();
    req.name = Some(name.to_owned());
    if !spec.topic.trim().is_empty() {
        req.topic = Some(spec.topic.trim().to_owned());
    }
    if spec.public {
        req.preset = Some(RoomPreset::PublicChat);
        req.visibility = Visibility::Public;
    } else {
        req.preset = Some(RoomPreset::PrivateChat);
        req.initial_state = vec![raw(json!({
            "type": "m.room.encryption",
            "state_key": "",
            "content": { "algorithm": "m.megolm.v1.aes-sha2" }
        }))?];
    }
    if spec.kind == NewRoomKind::Voice {
        // Element Call video room: Element and Kite both show it as a voice/video channel.
        req.creation_content = Some(raw(json!({ "type": "org.matrix.msc3417.call" }))?);
    }
    let room = client.create_room(req).await.context("creating the room")?;
    if let Some(space_id) = spec.space {
        if let Some(space) = client.get_room(&space_id) {
            let server = client.user_id().map(|u| u.server_name().to_string()).unwrap_or_default();
            space
                .send_state_event_raw("m.space.child", room.room_id().as_str(), json!({ "via": [server] }))
                .await
                .context("the room was created, but adding it to the space failed (you may need more permissions there)")?;
            let _ = room
                .send_state_event_raw("m.space.parent", space_id.as_str(), json!({ "via": [server], "canonical": true }))
                .await;
        }
    }
    Ok(room.room_id().to_owned())
}

/// Joins by `#alias:server`, `!id:server` or a matrix.to link.
pub async fn join(client: &Client, input: &str) -> Result<OwnedRoomId> {
    let mut s = input.trim();
    let mut via: Vec<OwnedServerName> = Vec::new();
    if let Some(rest) = s.strip_prefix("https://matrix.to/#/") {
        let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
        s = id;
        for pair in query.split('&') {
            if let Some(v) = pair.strip_prefix("via=") {
                if let Ok(sn) = OwnedServerName::try_from(v) {
                    via.push(sn);
                }
            }
        }
    }
    let decoded = s.replace("%23", "#").replace("%21", "!").replace("%3A", ":");
    let id: OwnedRoomOrAliasId = RoomOrAliasId::parse(&decoded)
        .or_else(|_| RoomOrAliasId::parse(format!("#{decoded}")))
        .with_context(|| format!("\"{}\" isn't a room address like #room:server", input.trim()))?;
    if via.is_empty() {
        if let Some(server) = id.server_name() {
            via.push(server.to_owned());
        }
    }
    let room = client.join_room_by_id_or_alias(&id, &via).await.context("joining")?;
    Ok(room.room_id().to_owned())
}

/// Opens the existing direct chat with someone, or starts an encrypted one.
pub async fn start_dm(client: &Client, input: &str) -> Result<OwnedRoomId> {
    let uid = parse_user(client, input)?;
    if Some(uid.as_ref()) == client.user_id() {
        bail!("that's you");
    }
    client.account().fetch_user_profile_of(&uid).await.with_context(|| format!("couldn't find {uid}"))?;
    let room = match client.get_dm_room(&uid) {
        Some(r) => r,
        None => client.create_dm(&uid).await.context("starting the chat")?,
    };
    Ok(room.room_id().to_owned())
}

pub async fn invite(client: &Client, room_id: &OwnedRoomId, input: &str) -> Result<OwnedUserId> {
    let uid = parse_user(client, input)?;
    let room = client.get_room(room_id).context("room not found")?;
    room.invite_user_by_id(&uid).await.with_context(|| format!("inviting {uid}"))?;
    Ok(uid)
}

pub async fn answer_invite(client: &Client, room_id: &OwnedRoomId, accept: bool) -> Result<()> {
    let room = client.get_room(room_id).context("invite not found")?;
    if accept {
        room.join().await.context("joining")?;
    } else {
        room.leave().await.context("declining")?;
    }
    Ok(())
}

pub async fn leave(client: &Client, room_id: &OwnedRoomId) -> Result<()> {
    let room = client.get_room(room_id).context("room not found")?;
    room.leave().await.context("leaving")?;
    Ok(())
}

pub async fn search_users(client: &Client, term: &str) -> Vec<UserHit> {
    let Ok(resp) = client.search_users(term.trim(), 8).await else { return Vec::new() };
    resp.results
        .into_iter()
        .map(|u| UserHit { name: u.display_name.unwrap_or_else(|| u.user_id.localpart().to_owned()), user_id: u.user_id.to_string() })
        .collect()
}

/// Who invited us, for the invite row.
pub async fn inviter_name(room: &Room) -> Option<String> {
    let details = room.invite_details().await.ok()?;
    details.inviter.map(|m| m.name().to_owned())
}
