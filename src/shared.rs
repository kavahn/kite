//! Chat-side state shared between the backend and the UI without going through the event
//! channel: decoded images, link previews, file transfers and who is typing.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use eframe::egui::{self, ColorImage};
use matrix_sdk::ruma::OwnedRoomId;
use parking_lot::Mutex;

pub enum ImageState {
    Loading,
    /// Decoded; the UI takes the pixels out when it makes the texture.
    Ready(Option<ColorImage>),
    Failed(String),
}

#[derive(Clone, Debug, Default)]
pub struct Preview {
    pub site: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    /// `mxc://` URI of the preview image (served by the homeserver, not the linked site).
    pub image: Option<String>,
    pub image_w: Option<u32>,
    pub image_h: Option<u32>,
}

pub enum PreviewState {
    Loading,
    /// The server has no preview for this link (or previews are off on the server).
    None,
    Ready(Preview),
}

#[derive(Clone, Debug, PartialEq)]
pub enum TransferState {
    Running,
    Done,
    Failed(String),
    Cancelled,
}

pub struct Transfer {
    pub id: u64,
    pub upload: bool,
    pub room: Option<OwnedRoomId>,
    pub name: String,
    pub done: u64,
    pub total: u64,
    pub state: TransferState,
    /// Extra line under the progress bar (e.g. "sent in 4 parts").
    pub note: Option<String>,
    /// Where a finished download was saved.
    pub path: Option<PathBuf>,
    /// Downloaded only to be opened: hide the toast once it's done.
    pub auto_dismiss: bool,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct Shared {
    pub images: Mutex<HashMap<String, ImageState>>,
    pub previews: Mutex<HashMap<String, PreviewState>>,
    pub transfers: Mutex<Vec<Transfer>>,
    /// Display names of people typing, per room.
    pub typing: Mutex<HashMap<OwnedRoomId, Vec<String>>>,
    /// The homeserver's `m.upload.size`.
    pub server_max_upload: Mutex<Option<u64>>,
    /// The server answered that link previews are turned off; stop asking.
    pub previews_off: AtomicBool,
    next_id: AtomicU64,
    pub ctx: OnceLock<egui::Context>,
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn repaint(&self) {
        if let Some(ctx) = self.ctx.get() {
            ctx.request_repaint();
        }
    }

    /// Register a transfer and return its id and cancel flag.
    pub fn add_transfer(&self, upload: bool, room: Option<OwnedRoomId>, name: String, total: u64) -> (u64, Arc<AtomicBool>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        self.transfers.lock().push(Transfer {
            id,
            upload,
            room,
            name,
            done: 0,
            total,
            state: TransferState::Running,
            note: None,
            path: None,
            auto_dismiss: false,
            cancel: cancel.clone(),
        });
        self.repaint();
        (id, cancel)
    }

    pub fn remove_transfer(&self, id: u64) {
        self.transfers.lock().retain(|t| t.id != id);
        self.repaint();
    }

    pub fn update_transfer(&self, id: u64, f: impl FnOnce(&mut Transfer)) {
        if let Some(t) = self.transfers.lock().iter_mut().find(|t| t.id == id) {
            f(t);
        }
        self.repaint();
    }
}
