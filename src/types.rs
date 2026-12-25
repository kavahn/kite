//! Messages passed between the UI thread and the async backend.

use matrix_sdk::ruma::OwnedRoomId;

/// UI → backend.
#[derive(Debug)]
pub enum Cmd {
    Login { homeserver: String, user: String, password: String },
    Logout,
    /// Load the latest page of history for a room (no-op if already loaded).
    OpenRoom(OwnedRoomId),
    /// Load an older page of history.
    LoadOlder(OwnedRoomId),
    Send { room: OwnedRoomId, body: String },
    /// Use the recovery key (Security Key) to fetch cross-signing secrets and key backup.
    Recover { key: String },
    JoinCall(OwnedRoomId),
    LeaveCall,
    SetMuted(bool),
    /// `None` source = let the OS dialog pick (Wayland portal).
    StartScreenShare(crate::screen::ShareSettings, Option<crate::screen::SourceChoice>),
    StopScreenShare,
    /// Stop or resume receiving someone's video. `screen` = their screen share (and its audio),
    /// otherwise their camera. Stopped streams are unsubscribed, so they cost no bandwidth.
    SetWatching { identity: String, screen: bool, watching: bool },
}

/// Backend → UI.
#[derive(Debug)]
pub enum Ev {
    Status(String),
    Error(String),
    NeedLogin { error: Option<String> },
    LoggedIn { user_id: String, device_id: String },
    Rooms(Vec<RoomEntry>),
    /// A page of history; `older` = prepend.
    History { room: OwnedRoomId, msgs: Vec<Msg>, older: bool, has_more: bool },
    NewMsg { room: OwnedRoomId, msg: Msg },
    Verified(bool),
    Call(CallUi),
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
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CallMember {
    pub user_id: String,
    pub device_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MsgKind {
    Text,
    Notice,
    Emote,
    /// Unable to decrypt.
    Utd,
    Other,
}

#[derive(Debug, Clone)]
pub struct Msg {
    pub event_id: Option<String>,
    pub sender: String,
    pub sender_name: String,
    pub body: String,
    pub ts_ms: u64,
    pub kind: MsgKind,
}

/// State of our own call, for the UI.
#[derive(Debug, Clone, Default)]
pub struct CallUi {
    pub room: Option<OwnedRoomId>,
    pub phase: CallPhase,
    pub muted: bool,
    pub sharing: bool,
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
