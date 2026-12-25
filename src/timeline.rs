//! Room timelines from `matrix-sdk-ui`: it aggregates edits, reactions, replies and redactions,
//! retries decryption and keeps local echoes. Each open room gets one `Timeline`; every change is
//! flattened into `Vec<Item>` for the UI.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use anyhow::{Context, Result};
use eyeball_im::{Vector, VectorDiff};
use futures_util::StreamExt;
use matrix_sdk::{
    Client,
    ruma::{
        OwnedEventId, OwnedRoomId, UserId,
        events::{
            room::{
                MediaSource,
                message::{MessageType, RoomMessageEventContentWithoutRelation},
            },
            sticker::StickerMediaSource,
        },
    },
};
use matrix_sdk_ui::timeline::{
    EventSendState, EventTimelineItem, MembershipChange, MsgLikeKind, Timeline, TimelineBuilder, TimelineDetails,
    TimelineEventItemId, TimelineItem, TimelineItemContent, TimelineItemKind, VirtualTimelineItem,
};
use tokio::sync::Mutex;
use tracing::warn;

use crate::{
    backend::EvSender,
    types::{Attachment, Body, Ev, Item, Reaction, ReplyPreview, SendState, TextKind},
};

/// Custom content field listing every upload of a file this app split into parts.
pub const PARTS_FIELD: &str = "com.kavahn.parts";

#[derive(Clone, Default)]
pub struct Timelines {
    inner: Arc<Mutex<HashMap<OwnedRoomId, Arc<Timeline>>>>,
    tasks: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Timelines {
    pub async fn get(&self, room: &OwnedRoomId) -> Option<Arc<Timeline>> {
        self.inner.lock().await.get(room).cloned()
    }

    pub async fn clear(&self) {
        self.inner.lock().await.clear();
        for t in self.tasks.lock().await.drain(..) {
            t.abort();
        }
    }

    /// Open (or return) the timeline of a room and start streaming it to the UI.
    pub async fn open(&self, client: &Client, room_id: &OwnedRoomId, ev: &EvSender) -> Result<Arc<Timeline>> {
        let mut map = self.inner.lock().await;
        if let Some(t) = map.get(room_id) {
            return Ok(t.clone());
        }
        let room = client.get_room(room_id).context("unknown room")?;
        let timeline = Arc::new(TimelineBuilder::new(&room).build().await.context("opening timeline")?);
        map.insert(room_id.clone(), timeline.clone());
        drop(map);

        let me = client.user_id().map(|u| u.to_owned());
        let (tl, ev, rid) = (timeline.clone(), ev.clone(), room_id.clone());
        let task = tokio::spawn(async move {
            let (items, mut stream) = tl.subscribe().await;
            let mut items: Vector<Arc<TimelineItem>> = items;
            let (status, mut status_stream) = match tl.live_back_pagination_status().await {
                Some((s, st)) => (s, Some(Box::pin(st))),
                None => (matrix_sdk::event_cache::PaginationStatus::Idle { hit_timeline_start: false }, None),
            };
            let mut status = status;
            let mut asked_details: HashSet<OwnedEventId> = HashSet::new();
            let publish = |items: &Vector<Arc<TimelineItem>>,
                           status: &matrix_sdk::event_cache::PaginationStatus,
                           asked: &mut HashSet<OwnedEventId>| {
                let (out, missing) = flatten(items, me.as_deref());
                let (at_start, paginating) = match status {
                    matrix_sdk::event_cache::PaginationStatus::Idle { hit_timeline_start } => (*hit_timeline_start, false),
                    matrix_sdk::event_cache::PaginationStatus::Paginating => (false, true),
                };
                ev.send(Ev::Timeline { room: rid.clone(), items: out, at_start, paginating });
                for id in missing {
                    if asked.insert(id.clone()) {
                        let tl = tl.clone();
                        tokio::spawn(async move {
                            let _ = tl.fetch_details_for_event(&id).await;
                        });
                    }
                }
            };
            publish(&items, &status, &mut asked_details);
            // Display names and a first screenful of history.
            {
                let tl = tl.clone();
                tokio::spawn(async move {
                    tl.fetch_members().await;
                });
            }
            if items.len() < 30 {
                let tl = tl.clone();
                tokio::spawn(async move {
                    if let Err(e) = tl.paginate_backwards(40).await {
                        warn!("initial pagination: {e}");
                    }
                });
            }
            loop {
                tokio::select! {
                    diffs = stream.next() => {
                        let Some(diffs) = diffs else { break };
                        for d in diffs {
                            apply(&mut items, d);
                        }
                    }
                    s = async {
                        match status_stream.as_mut() {
                            Some(st) => st.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match s {
                            Some(s) => status = s,
                            None => status_stream = None,
                        }
                    }
                }
                publish(&items, &status, &mut asked_details);
            }
        });
        self.tasks.lock().await.push(task);
        Ok(timeline)
    }
}

fn apply(v: &mut Vector<Arc<TimelineItem>>, d: VectorDiff<Arc<TimelineItem>>) {
    d.apply(v);
}

/// Text or markdown → message content; `/me …` becomes an emote.
pub fn compose(body: &str) -> RoomMessageEventContentWithoutRelation {
    match body.strip_prefix("/me ") {
        Some(rest) => RoomMessageEventContentWithoutRelation::emote_markdown(rest),
        None => RoomMessageEventContentWithoutRelation::text_markdown(body),
    }
}

pub fn event_item_id(event_id: &str) -> Option<TimelineEventItemId> {
    OwnedEventId::try_from(event_id).ok().map(TimelineEventItemId::EventId)
}

/// Flatten the timeline; also returns replied-to events whose details still need fetching.
fn flatten(items: &Vector<Arc<TimelineItem>>, me: Option<&UserId>) -> (Vec<Item>, Vec<OwnedEventId>) {
    let mut out = Vec::with_capacity(items.len());
    let mut missing = Vec::new();
    for it in items.iter() {
        match it.kind() {
            TimelineItemKind::Virtual(VirtualTimelineItem::DateDivider(ts)) => out.push(Item {
                id: format!("day-{}", u64::from(ts.0)),
                event_id: None,
                sender: String::new(),
                sender_name: String::new(),
                ts_ms: ts.0.into(),
                own: false,
                body: Body::DayDivider,
                edited: false,
                reply: None,
                reactions: Vec::new(),
                send: SendState::Sent,
                can_edit: false,
                can_reply: false,
                thread_replies: 0,
                big_emoji: false,
            }),
            TimelineItemKind::Virtual(_) => {}
            TimelineItemKind::Event(e) => {
                if let Some(item) = map_event(e, me, &mut missing) {
                    out.push(item);
                }
            }
        }
    }
    (out, missing)
}

fn name_of(profile: &TimelineDetails<matrix_sdk_ui::timeline::Profile>, user: &UserId) -> String {
    match profile {
        TimelineDetails::Ready(p) => p.display_name.clone().unwrap_or_else(|| user.localpart().to_owned()),
        _ => user.localpart().to_owned(),
    }
}

fn map_event(e: &EventTimelineItem, me: Option<&UserId>, missing: &mut Vec<OwnedEventId>) -> Option<Item> {
    let sender_name = name_of(e.sender_profile(), e.sender());
    let mut reply = None;
    let mut reactions = Vec::new();
    let mut thread_replies = 0;
    let mut edited = false;
    let body = match e.content() {
        TimelineItemContent::MsgLike(ml) => {
            if let Some(r) = &ml.in_reply_to {
                let (name, text) = match &r.event {
                    TimelineDetails::Ready(emb) => (name_of(&emb.sender_profile, &emb.sender), summary(&emb.content)),
                    TimelineDetails::Unavailable => {
                        missing.push(r.event_id.clone());
                        (String::new(), "Loading…".into())
                    }
                    TimelineDetails::Pending => (String::new(), "Loading…".into()),
                    TimelineDetails::Error(_) => (String::new(), "Original message not found".into()),
                };
                reply = Some(ReplyPreview { event_id: r.event_id.to_string(), sender_name: name, text });
            }
            for (key, senders) in e.reactions().iter() {
                reactions.push(Reaction {
                    key: key.clone(),
                    count: senders.len(),
                    mine: me.is_some_and(|m| senders.contains_key(m)),
                    names: senders.keys().map(|u| u.localpart().to_owned()).collect(),
                });
            }
            thread_replies = ml.thread_summary.as_ref().map(|s| s.num_replies).unwrap_or(0);
            match &ml.kind {
                MsgLikeKind::Message(m) => {
                    edited = m.is_edited();
                    let parts = parts_of(e);
                    from_msgtype(m.msgtype(), parts)
                }
                MsgLikeKind::Sticker(s) => match &s.content().source {
                    StickerMediaSource::Plain(u) => Body::Sticker {
                        file: Attachment {
                            name: s.content().body.clone(),
                            mime: s.content().info.mimetype.clone(),
                            size: s.content().info.size.map(u64::from),
                            source: MediaSource::Plain(u.clone()),
                            thumb: None,
                            parts: Vec::new(),
                        },
                    },
                    #[allow(unreachable_patterns)]
                    _ => Body::Info(format!("{sender_name} sent a sticker")),
                },
                MsgLikeKind::Poll(_) => Body::Info(format!("{sender_name} started a poll (open Element to vote)")),
                MsgLikeKind::Redacted => Body::Redacted,
                MsgLikeKind::UnableToDecrypt(_) => Body::Utd,
                MsgLikeKind::Other(_) => return None,
                MsgLikeKind::LiveLocation(_) => Body::Info(format!("{sender_name} is sharing their live location")),
            }
        }
        TimelineItemContent::MembershipChange(c) => {
            let who = c.display_name().unwrap_or_else(|| c.user_id().localpart().to_owned());
            let what = match c.change()? {
                MembershipChange::Joined | MembershipChange::InvitationAccepted => "joined the room",
                MembershipChange::Left => "left the room",
                MembershipChange::Invited => "was invited",
                MembershipChange::Kicked => "was removed",
                MembershipChange::Banned | MembershipChange::KickedAndBanned => "was banned",
                _ => return None,
            };
            Body::Info(format!("{who} {what}"))
        }
        TimelineItemContent::RtcNotification { .. } | TimelineItemContent::CallInvite => {
            Body::Info(format!("{sender_name} started a call"))
        }
        _ => return None,
    };
    let send = match e.send_state() {
        Some(EventSendState::NotSentYet { .. }) => SendState::Sending,
        Some(EventSendState::SendingFailed { error, .. }) => SendState::Failed(error.to_string()),
        _ => SendState::Sent,
    };
    let id = match e.identifier() {
        TimelineEventItemId::EventId(id) => id.to_string(),
        TimelineEventItemId::TransactionId(t) => format!("txn-{t}"),
    };
    let is_text = matches!(body, Body::Text { .. });
    Some(Item {
        id,
        event_id: e.event_id().map(|x| x.to_string()),
        sender: e.sender().to_string(),
        sender_name,
        ts_ms: e.timestamp().0.into(),
        own: e.is_own(),
        can_edit: e.is_own() && e.is_editable() && is_text && e.event_id().is_some(),
        can_reply: e.can_be_replied_to() && e.event_id().is_some(),
        big_emoji: is_text && e.contains_only_emojis(),
        body,
        edited,
        reply,
        reactions,
        send,
        thread_replies,
    })
}

/// The `com.kavahn.parts` list of a multi-part upload, if any.
fn parts_of(e: &EventTimelineItem) -> Vec<String> {
    let Some(raw) = e.latest_json().or(e.original_json()) else { return Vec::new() };
    let Ok(v) = raw.deserialize_as::<serde_json::Value>() else { return Vec::new() };
    let content = &v["content"];
    let list = if content["m.new_content"].is_object() { &content["m.new_content"][PARTS_FIELD] } else { &content[PARTS_FIELD] };
    list.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str()).filter(|s| s.starts_with("mxc://")).map(String::from).collect())
        .unwrap_or_default()
}

/// `filename` + a different `body` means the body is a caption.
fn caption(body: &str, filename: Option<&String>) -> (String, Option<String>) {
    match filename {
        Some(f) if !f.is_empty() && f != body => (f.clone(), Some(body.to_owned()).filter(|b| !b.is_empty())),
        _ => (body.to_owned(), None),
    }
}

fn from_msgtype(m: &MessageType, parts: Vec<String>) -> Body {
    match m {
        MessageType::Text(t) => Body::Text { text: t.body.clone(), kind: TextKind::Text },
        MessageType::Notice(t) => Body::Text { text: t.body.clone(), kind: TextKind::Notice },
        MessageType::Emote(t) => Body::Text { text: t.body.clone(), kind: TextKind::Emote },
        MessageType::Image(i) => {
            let (name, cap) = caption(&i.body, i.filename.as_ref());
            let info = i.info.as_deref();
            Body::Image {
                file: Attachment {
                    name,
                    mime: info.and_then(|x| x.mimetype.clone()),
                    size: info.and_then(|x| x.size).map(u64::from),
                    source: i.source.clone(),
                    thumb: info.and_then(|x| x.thumbnail_source.clone()),
                    parts,
                },
                caption: cap,
                w: info.and_then(|x| x.width).map(|v| u64::from(v) as u32),
                h: info.and_then(|x| x.height).map(|v| u64::from(v) as u32),
            }
        }
        MessageType::Video(v) => {
            let (name, cap) = caption(&v.body, v.filename.as_ref());
            let info = v.info.as_deref();
            Body::Video {
                file: Attachment {
                    name,
                    mime: info.and_then(|x| x.mimetype.clone()),
                    size: info.and_then(|x| x.size).map(u64::from),
                    source: v.source.clone(),
                    thumb: info.and_then(|x| x.thumbnail_source.clone()),
                    parts,
                },
                caption: cap,
            }
        }
        MessageType::Audio(a) => {
            let (name, cap) = caption(&a.body, a.filename.as_ref());
            let info = a.info.as_deref();
            Body::Audio {
                file: Attachment {
                    name,
                    mime: info.and_then(|x| x.mimetype.clone()),
                    size: info.and_then(|x| x.size).map(u64::from),
                    source: a.source.clone(),
                    thumb: None,
                    parts,
                },
                caption: cap,
            }
        }
        MessageType::File(f) => {
            let (name, cap) = caption(&f.body, f.filename.as_ref());
            let info = f.info.as_deref();
            Body::File {
                file: Attachment {
                    name,
                    mime: info.and_then(|x| x.mimetype.clone()),
                    size: info.and_then(|x| x.size).map(u64::from),
                    source: f.source.clone(),
                    thumb: info.and_then(|x| x.thumbnail_source.clone()),
                    parts,
                },
                caption: cap,
            }
        }
        other => Body::Text { text: other.body().to_owned(), kind: TextKind::Text },
    }
}

/// One-line description of a message (reply previews, notifications).
pub fn summary(c: &TimelineItemContent) -> String {
    match c {
        TimelineItemContent::MsgLike(ml) => match &ml.kind {
            MsgLikeKind::Message(m) => msgtype_summary(m.msgtype()),
            MsgLikeKind::Sticker(_) => "Sticker".into(),
            MsgLikeKind::Redacted => "Message deleted".into(),
            MsgLikeKind::UnableToDecrypt(_) => "Encrypted message".into(),
            _ => "Message".into(),
        },
        _ => "Event".into(),
    }
}

pub fn msgtype_summary(m: &MessageType) -> String {
    let first_line = |s: &str| s.lines().next().unwrap_or("").chars().take(140).collect::<String>();
    match m {
        MessageType::Image(_) => "Image".into(),
        MessageType::Video(_) => "Video".into(),
        MessageType::Audio(_) => "Audio".into(),
        MessageType::File(f) => format!("File: {}", f.filename.as_deref().unwrap_or(&f.body)),
        other => first_line(other.body()),
    }
}
