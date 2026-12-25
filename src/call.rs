//! Placeholder; the real implementation comes in stage 3.

use matrix_sdk::{Client, ruma::OwnedRoomId};

use crate::backend::EvSender;

#[derive(Clone)]
pub struct CallManager {
    ev: EvSender,
}

impl CallManager {
    pub fn new(ev: EvSender) -> Self {
        Self { ev }
    }
    pub fn install_handlers(&self, _client: &Client) {}
    pub async fn on_sync(&self, _client: &Client) {}
    pub async fn join(&self, _client: Client, _room: OwnedRoomId) {
        self.ev.error("Calls are not implemented yet");
    }
    pub async fn leave(&self) {}
    pub async fn set_muted(&self, _m: bool) {}
    pub async fn start_screen_share(&self) {}
    pub async fn stop_screen_share(&self) {}
}
