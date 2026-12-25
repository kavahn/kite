//! MatrixRTC membership parsing (call presence).
//!
//! Element Call 0.30 in its default "Compatibility" mode publishes membership as **state events**
//! of type `org.matrix.msc3401.call.member` with state key `_{user}_{device}_m.call` and a
//! "session" content (`application`, `call_id`, `device_id`, `membershipID`, `expires`,
//! `created_ts`, `foci_preferred`, …). A left member has empty content.
//!
//! Not handled (yet): sticky `org.matrix.msc4143.rtc.member` events, which Element Call only sends
//! in its opt-in "Matrix 2.0" mode.

use std::time::{SystemTime, UNIX_EPOCH};

use matrix_sdk::{
    Room,
    deserialized_responses::RawAnySyncOrStrippedState,
    ruma::events::StateEventType,
};
use serde_json::Value;

use crate::types::CallMember;

pub const CALL_MEMBER_TYPE: &str = "org.matrix.msc3401.call.member";
/// js-sdk `DEFAULT_EXPIRE_DURATION`.
pub const DEFAULT_EXPIRES_MS: u64 = 4 * 60 * 60 * 1000;

/// One active membership in the room-wide `m.call` session.
#[derive(Debug, Clone)]
pub struct Membership {
    pub user_id: String,
    pub device_id: String,
    /// `membershipID`, or `{user}:{device}` when absent (what js-sdk does).
    pub member_id: String,
    /// `created_ts ?? origin_server_ts`; changes when a member re-joins.
    pub created_ts: u64,
    /// `foci_preferred` (transports) as raw JSON.
    pub foci: Vec<Value>,
}

impl Membership {
    /// The identities this member may have on the LiveKit SFU (see js-sdk `CallMembership.backendIdentities`).
    pub fn backend_identities(&self) -> Vec<String> {
        let is_lk = |t: &&Value| matches!(t["type"].as_str(), Some("livekit" | "m.livekit"));
        let mut ids = Vec::new();
        if self.foci.iter().filter(is_lk).any(|t| t.get("url").is_some()) {
            ids.push(hashed_identity(&self.user_id, &self.member_id));
        }
        if self.foci.iter().filter(is_lk).any(|t| t.get("livekit_service_url").is_some()) {
            ids.push(format!("{}:{}", self.user_id, self.device_id));
        }
        if ids.is_empty() {
            // Be lenient: an unknown transport shape still most likely means the CS-API flow.
            ids.push(hashed_identity(&self.user_id, &self.member_id));
        }
        ids
    }
}

/// lk-jwt-service / js-sdk `computeRtcIdentityRaw`: unpadded base64 of sha256(JSON `[user_id, member_id]`).
pub fn hashed_identity(user_id: &str, member_id: &str) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let json = serde_json::to_string(&[user_id, member_id]).expect("strings serialize");
    base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(json.as_bytes()))
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn raw_state_json(raw: &RawAnySyncOrStrippedState) -> Option<Value> {
    let s = match raw {
        RawAnySyncOrStrippedState::Sync(r) => r.json().get(),
        RawAnySyncOrStrippedState::Stripped(r) => r.json().get(),
    };
    serde_json::from_str(s).ok()
}

/// All non-expired memberships of the room-wide Element Call session.
pub async fn memberships(room: &Room) -> Vec<Membership> {
    let Ok(evs) = room.get_state_events(StateEventType::from(CALL_MEMBER_TYPE)).await else {
        return Vec::new();
    };
    let now = now_ms();
    let mut out: Vec<Membership> = Vec::new();
    for raw in evs {
        let Some(ev) = raw_state_json(&raw) else { continue };
        let Some(sender) = ev["sender"].as_str() else { continue };
        let origin_ts = ev["origin_server_ts"].as_u64().unwrap_or(0);
        let c = &ev["content"];
        if c.as_object().is_none_or(|o| o.is_empty()) {
            continue; // left
        }
        // Very old format: `{"memberships": [ {...}, ... ]}` (Element Call < 0.5). Each entry
        // carries `expires_ts`.
        if let Some(list) = c["memberships"].as_array() {
            for m in list {
                if m["application"] != "m.call" || m["call_id"].as_str().is_some_and(|s| !s.is_empty()) {
                    continue;
                }
                if m["expires_ts"].as_u64().is_some_and(|t| t <= now) {
                    continue;
                }
                let Some(dev) = m["device_id"].as_str() else { continue };
                out.push(Membership {
                    user_id: sender.into(),
                    device_id: dev.into(),
                    member_id: format!("{sender}:{dev}"),
                    created_ts: origin_ts,
                    foci: m["foci_active"].as_array().cloned().unwrap_or_default(),
                });
            }
            continue;
        }
        // Session format (current compat mode).
        if c["application"] != "m.call" {
            continue;
        }
        // Room-wide call only: call_id "" (or "ROOM").
        if !matches!(c["call_id"].as_str(), Some("" | "ROOM")) {
            continue;
        }
        let Some(dev) = c["device_id"].as_str() else { continue };
        let created = c["created_ts"].as_u64().unwrap_or(origin_ts);
        let expires = c["expires"].as_u64().unwrap_or(DEFAULT_EXPIRES_MS);
        if created + expires <= now {
            continue;
        }
        out.push(Membership {
            user_id: sender.into(),
            device_id: dev.into(),
            member_id: c["membershipID"].as_str().map(String::from).unwrap_or_else(|| format!("{sender}:{dev}")),
            created_ts: created,
            foci: c["foci_preferred"].as_array().cloned().unwrap_or_default(),
        });
    }
    out.sort_by_key(|m| m.created_ts);
    out.dedup_by(|a, b| a.user_id == b.user_id && a.device_id == b.device_id);
    out
}

/// Call presence for the room list.
pub async fn active_call_members(room: &Room) -> Vec<CallMember> {
    let mut out = Vec::new();
    for m in memberships(room).await {
        let name = match matrix_sdk::ruma::UserId::parse(&m.user_id) {
            Ok(uid) => match room.get_member_no_sync(&uid).await {
                Ok(Some(mem)) => mem.name().to_owned(),
                _ => m.user_id.clone(),
            },
            Err(_) => m.user_id.clone(),
        };
        out.push(CallMember { user_id: m.user_id, device_id: m.device_id, name });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_matches_js_sdk_format() {
        // JSON.stringify(["@a:b", "@a:b:DEV"]) == serde_json::to_string(&[..])
        let json = serde_json::to_string(&["@a:b", "@a:b:DEV"]).unwrap();
        assert_eq!(json, r#"["@a:b","@a:b:DEV"]"#);
        assert_eq!(hashed_identity("@a:b", "@a:b:DEV").len(), 43);
    }
}
