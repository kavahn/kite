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
        // In a space: anyone in the space can join, like a channel in a Discord server.
        if let Some(space) = &spec.space {
            req.initial_state.push(raw(json!({
                "type": "m.room.join_rules",
                "state_key": "",
                "content": { "join_rule": "restricted", "allow": [{ "type": "m.room_membership", "room_id": space }] }
            }))?);
        }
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

/// Reads `#alias:server`, `!id:server` or a matrix.to link (with its `via` servers).
pub fn parse_room_link(input: &str) -> Result<(OwnedRoomOrAliasId, Vec<OwnedServerName>)> {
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
    Ok((id, via))
}

/// Joins by `#alias:server`, `!id:server` or a matrix.to link. Joining a space also joins the
/// rooms in it that let you in, like joining a Discord server.
pub async fn join(client: &Client, input: &str) -> Result<OwnedRoomId> {
    let (id, via) = parse_room_link(input)?;
    let room = client.join_room_by_id_or_alias(&id, &via).await.context("joining")?;
    if room.is_space() {
        join_space_rooms(client, &room).await;
    }
    Ok(room.room_id().to_owned())
}

async fn join_space_rooms(client: &Client, space: &Room) {
    use matrix_sdk::ruma::events::StateEventType;
    let Ok(children) = space.get_state_events(StateEventType::SpaceChild).await else { return };
    for raw in children {
        let Some(v) = crate::rtc::raw_state_json(&raw) else { continue };
        let Some(key) = v["state_key"].as_str() else { continue };
        let via: Vec<OwnedServerName> = v["content"]["via"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| s.as_str().and_then(|s| OwnedServerName::try_from(s).ok())).collect())
            .unwrap_or_default();
        if via.is_empty() {
            continue; // removed from the space
        }
        let Ok(id) = OwnedRoomOrAliasId::try_from(key) else { continue };
        if client.get_room(&OwnedRoomId::try_from(key).unwrap_or_else(|_| space.room_id().to_owned())).is_some_and(|r| r.state() == matrix_sdk::RoomState::Joined) {
            continue;
        }
        if let Err(e) = client.join_room_by_id_or_alias(&id, &via).await {
            tracing::info!("not joining {key} from the space: {e}");
        }
    }
}

#[derive(Debug, Clone)]
pub struct LinkInfo {
    pub link: String,
    /// Anyone with the link can join (public join rule).
    pub open: bool,
    pub is_space: bool,
    /// You can change who can join.
    pub can_change: bool,
}

pub async fn link_info(client: &Client, room_id: &OwnedRoomId) -> Result<LinkInfo> {
    use matrix_sdk::ruma::events::{StateEventType, room::join_rules::JoinRule};
    let room = client.get_room(room_id).context("room not found")?;
    let server = client.user_id().map(|u| u.server_name().to_string()).unwrap_or_default();
    let target = room.canonical_alias().map(|a| a.to_string()).unwrap_or_else(|| room_id.to_string());
    let link = format!("https://matrix.to/#/{}?via={server}", target.replace('#', "%23"));
    let open = matches!(room.join_rule(), Some(JoinRule::Public));
    let can_change = match room.power_levels().await {
        Ok(pl) => client.user_id().is_some_and(|me| pl.user_can_send_state(me, StateEventType::RoomJoinRules)),
        Err(_) => false,
    };
    Ok(LinkInfo { link, open, is_space: room.is_space(), can_change })
}

/// Lets anyone with the link join (or makes it invite only again). For a space, its invite-only
/// rooms become open to space members, so joining the space brings them along.
pub async fn set_link_open(client: &Client, room_id: &OwnedRoomId, open: bool) -> Result<()> {
    use matrix_sdk::ruma::events::StateEventType;
    let room = client.get_room(room_id).context("room not found")?;
    let rule = if open { json!({ "join_rule": "public" }) } else { json!({ "join_rule": "invite" }) };
    room.send_state_event_raw("m.room.join_rules", "", rule).await.context("changing who can join")?;
    if open && room.is_space() {
        let children = room.get_state_events(StateEventType::SpaceChild).await.unwrap_or_default();
        for raw in children {
            let Some(v) = crate::rtc::raw_state_json(&raw) else { continue };
            let Some(child) = v["state_key"].as_str().and_then(|k| OwnedRoomId::try_from(k).ok()).and_then(|id| client.get_room(&id)) else {
                continue;
            };
            if matches!(child.join_rule(), Some(matrix_sdk::ruma::events::room::join_rules::JoinRule::Invite)) {
                let allow = json!({ "join_rule": "restricted", "allow": [{ "type": "m.room_membership", "room_id": room_id }] });
                if let Err(e) = child.send_state_event_raw("m.room.join_rules", "", allow).await {
                    tracing::info!("couldn't open {} to space members: {e}", child.room_id());
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct InvitePreview {
    pub name: String,
    pub topic: Option<String>,
    pub members: u64,
    pub is_space: bool,
    pub joined: bool,
    pub room: OwnedRoomId,
}

/// What a room link points at, for the invite card under a message.
pub async fn invite_preview(client: &Client, link: &str) -> Result<InvitePreview> {
    let (id, via) = parse_room_link(link)?;
    let p = client.get_room_preview(&id, via).await.context("looking up the room")?;
    Ok(InvitePreview {
        name: p.name.or(p.canonical_alias.map(|a| a.to_string())).unwrap_or_else(|| p.room_id.to_string()),
        topic: p.topic,
        members: p.num_joined_members,
        is_space: p.room_type.is_some_and(|t| t.to_string() == "m.space"),
        joined: p.state == Some(matrix_sdk::RoomState::Joined),
        room: p.room_id,
    })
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
