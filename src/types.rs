//! Messages passed between the UI thread and the async backend.

use matrix_sdk::ruma::{OwnedRoomId, events::room::MediaSource};

/// UI → backend.
#[derive(Debug)]
pub enum Cmd {
    Login { homeserver: String, user: String, password: String },
    Logout,
    /// Load the latest page of history for a room (no-op if already loaded).
    OpenRoom(OwnedRoomId),
    /// Load an older page of history.
    LoadOlder(OwnedRoomId),
    /// Send markdown text, optionally as a reply.
    Send { room: OwnedRoomId, body: String, reply_to: Option<String> },
    /// Replace the text of one of our messages.
    Edit { room: OwnedRoomId, event_id: String, body: String },
    Redact { room: OwnedRoomId, event_id: String },
    /// Add the reaction if we haven't sent it, remove it if we have.
    React { room: OwnedRoomId, event_id: String, key: String },
    Typing { room: OwnedRoomId, typing: bool },
    /// `public` = a normal read receipt; otherwise a private one only our own devices see.
    MarkRead { room: OwnedRoomId, public: bool },
    /// Upload a file from disk and post it (the size gate has already been passed in the UI).
    /// `compress`: re-encode a video so it fits in one upload first.
    Upload { room: OwnedRoomId, path: std::path::PathBuf, reply_to: Option<String>, compress: bool },
    /// Save an attachment into the Downloads folder (`open` = open it afterwards).
    Download { file: Attachment, open: bool },
    /// Decode an image (thumbnail or full size) into the shared image cache.
    FetchImage { key: String, source: MediaSource, thumb: Option<MediaSource>, size: Option<u64>, max_side: u32 },
    /// Ask the homeserver for a link preview.
    FetchPreview(String),
    /// Open the system file picker; the result comes back as `Ev::Picked`.
    PickFiles(OwnedRoomId),
    /// Use the recovery key (Security Key) to fetch cross-signing secrets and key backup.
    Recover { key: String },
    JoinCall(OwnedRoomId),
    LeaveCall,
    SetMuted(bool),
    /// `None` source = let the OS dialog pick (Wayland portal).
    StartScreenShare(crate::screen::ShareSettings, Option<crate::screen::SourceChoice>),
    StopScreenShare,
    SetCamera { on: bool, settings: crate::camera::CameraSettings },
    /// Stop or resume receiving someone's video. `screen` = their screen share (and its audio),
    /// otherwise their camera. Stopped streams are unsubscribed, so they cost no bandwidth.
    SetWatching { identity: String, screen: bool, watching: bool },
    /// Simulcast layer for one remote video track.
    SetVideoQuality { sid: String, quality: crate::media::ReceiveQuality },
    /// Look up which bridge bots exist on our server; answered with `Ev::Bridges`.
    CheckBridges,
    /// Look for a newer release (`manual`: report "up to date" and errors too).
    CheckUpdate { manual: bool },
    CreateRoom(crate::rooms::NewRoom),
    /// Fetch a video for the in-chat player (`key`: the timeline item id).
    PrepareVideo { key: String, file: Attachment },
    PrepareModel { key: String, file: Attachment },
    /// Room address, id or matrix.to link.
    JoinRoom(String),
    /// Matrix ID (or bare name on your own server).
    StartDm(String),
    Invite { room: OwnedRoomId, user: String },
    AnswerInvite { room: OwnedRoomId, accept: bool },
    LeaveRoom(OwnedRoomId),
    SearchUsers(String),
    LinkInfo(OwnedRoomId),
    SetLinkOpen { room: OwnedRoomId, open: bool },
    InvitePreview(String),
    InstallUpdate(crate::update::UpdateInfo),
    /// Send a command to a bridge bot in our private chat with it (created if needed), then
    /// switch to that chat.
    BridgeCommand { bot: String, text: String },
}

/// Backend → UI.
#[derive(Debug)]
pub enum Ev {
    Status(String),
    Error(String),
    NeedLogin { error: Option<String> },
    LoggedIn { user_id: String, device_id: String },
    Rooms(Vec<RoomEntry>),
    /// The whole visible timeline of a room, rebuilt after every change.
    Timeline { room: OwnedRoomId, items: Vec<Item>, at_start: bool, paginating: bool },
    /// A new message arrived (for desktop notifications).
    Notify { room: OwnedRoomId, msg: Msg },
    Verified(bool),
    Call(CallUi),
    /// Files chosen in the system picker, to be checked against the upload limit.
    Picked { room: OwnedRoomId, paths: Vec<std::path::PathBuf> },
    Bridges(Vec<crate::bridges::Status>),
    Update(UpdateState),
    UserSearch { term: String, hits: Vec<crate::rooms::UserHit> },
    LinkInfo(Result<crate::rooms::LinkInfo, String>),
    InvitePreview { link: String, result: Result<crate::rooms::InvitePreview, String> },
    ModelReady { key: String, result: Result<std::sync::Arc<crate::model3d::Model>, String> },
    VideoReady { key: String, result: Result<(std::path::PathBuf, crate::video::Probe), String> },
    /// A room action finished (shown in the dialog that started it).
    RoomActionDone(Result<String, String>),
    /// Show this room (e.g. the chat with a bridge bot we just messaged).
    Select(OwnedRoomId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomKind {
    Normal,
    Space,
    /// Element Call video room (`org.matrix.msc3417.call`) or legacy `io.element.video`.
    Video,
}

#[derive(Debug, Clone)]
pub struct RoomEntry {
    pub id: OwnedRoomId,
    pub name: String,
    pub kind: RoomKind,
    /// For spaces: the joined child rooms (by `m.space.child`).
    pub children: Vec<OwnedRoomId>,
    pub unread: u64,
    pub encrypted: bool,
    /// People currently in this room's MatrixRTC call (display names).
    pub in_call: Vec<CallMember>,
    /// Bridged network (from `m.bridge` / `uk.half-shot.bridge` state), e.g. "Discord".
    pub bridge: Option<String>,
    /// A direct chat (`m.direct`).
    pub dm: bool,
    /// We're invited but haven't joined: who invited us (if known).
    pub invite: Option<String>,
    pub topic: Option<String>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CallMember {
    pub user_id: String,
    pub device_id: String,
    pub name: String,
}

/// A message, summarised for desktop notifications.
#[derive(Debug, Clone)]
pub struct Msg {
    pub sender: String,
    pub sender_name: String,
    pub body: String,
    pub ts_ms: u64,
}

/// One row of a room timeline.
#[derive(Debug, Clone)]
pub struct Item {
    /// Stable id for UI state (event id, or transaction id for our own unsent messages).
    pub id: String,
    pub event_id: Option<String>,
    pub sender: String,
    pub sender_name: String,
    pub ts_ms: u64,
    pub own: bool,
    pub body: Body,
    pub edited: bool,
    pub reply: Option<ReplyPreview>,
    pub reactions: Vec<Reaction>,
    pub send: SendState,
    pub can_edit: bool,
    pub can_reply: bool,
    pub thread_replies: u32,
    /// Message is only emoji (drawn larger).
    pub big_emoji: bool,
}

#[derive(Debug, Clone)]
pub enum Body {
    Text { text: String, kind: TextKind },
    Image { file: Attachment, caption: Option<String>, w: Option<u32>, h: Option<u32> },
    Video { file: Attachment, caption: Option<String> },
    Audio { file: Attachment, caption: Option<String> },
    File { file: Attachment, caption: Option<String> },
    Sticker { file: Attachment },
    Redacted,
    /// Unable to decrypt (yet).
    Utd,
    /// Something we don't draw, described in a line (polls, membership changes, …).
    Info(String),
    DayDivider,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Text,
    Notice,
    Emote,
}

/// Everything needed to fetch an attachment.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub name: String,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub source: MediaSource,
    pub thumb: Option<MediaSource>,
    /// For files this app split into several uploads (`com.kavahn.parts`): every part, in order.
    pub parts: Vec<String>,
}

impl Attachment {
    /// Key for the shared image cache.
    pub fn key(&self) -> String {
        match &self.source {
            MediaSource::Plain(u) => u.to_string(),
            MediaSource::Encrypted(f) => f.url.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReplyPreview {
    pub event_id: String,
    pub sender_name: String,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Reaction {
    pub key: String,
    pub count: usize,
    pub mine: bool,
    pub names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SendState {
    Sent,
    Sending,
    Failed(String),
}

/// State of our own call, for the UI.
#[derive(Debug, Clone, Default)]
pub struct CallUi {
    pub room: Option<OwnedRoomId>,
    pub phase: CallPhase,
    pub muted: bool,
    pub sharing: bool,
    /// Our camera is on.
    pub camera: bool,
    pub detail: String,
    pub participants: Vec<CallParticipant>,
}

#[derive(Debug, Clone)]
pub struct CallParticipant {
    /// LiveKit identity.
    pub identity: String,
    pub name: String,
    pub speaking: bool,
    pub muted: bool,
    pub sharing: bool,
    pub has_screen_audio: bool,
    pub has_camera: bool,
    /// We chose not to watch their screen share / camera.
    pub screen_stopped: bool,
    pub camera_stopped: bool,
    pub is_local: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CallPhase {
    #[default]
    Idle,
    Joining,
    Connected,
    Leaving,
}

#[derive(Debug, Clone)]
pub enum UpdateState {
    Checking,
    UpToDate,
    Available(crate::update::UpdateInfo),
    Downloading { version: String, progress: f32 },
    /// Windows: the installer took over; Kite closes and the installer starts the new version.
    InstallerRunning,
    /// The new version is in place; restart to use it.
    Restart(std::path::PathBuf),
    OpenedPage,
    Failed(String),
}
