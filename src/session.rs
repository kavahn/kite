//! Persisting the login session between runs.
//!
//! Secrets (access/refresh token and the passphrase that encrypts the local store) go into the
//! OS credential store: Windows Credential Manager, macOS Keychain, or the Secret Service on
//! Linux (KWallet / GNOME Keyring). Only if that is unavailable do they fall back to a file
//! readable by the user alone.
//!
//! Files live in the per-user data dir (`~/.local/share/kite/`,
//! `%APPDATA%\kite` on Windows, `~/Library/Application Support/kite` on macOS):
//! - `session.json`: either `{"in_keyring": true, "homeserver": …}` (no secrets) or, in the
//!   fallback case, the full session.
//! - `store/`: matrix-sdk's sqlite state + crypto store, encrypted with the passphrase.

use std::{fs, io::Write, path::PathBuf};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use anyhow::{Context, Result};
use matrix_sdk::{Client, authentication::matrix::MatrixSession};
use serde::{Deserialize, Serialize};
use tracing::warn;

const KEYRING_SERVICE: &str = "kite";
/// The app was called matrix-client before; its data and keychain entry are moved over once.
const OLD_NAME: &str = "matrix-client";
const KEYRING_USER: &str = "session";

#[derive(Serialize, Deserialize)]
pub struct Saved {
    pub homeserver: String,
    pub db_passphrase: String,
    pub session: MatrixSession,
}

/// What `session.json` holds when the secrets are in the OS credential store.
#[derive(Serialize, Deserialize)]
struct Marker {
    in_keyring: bool,
    homeserver: String,
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("kite")
}

/// Move data from the old app name, so existing logins and history carry over.
pub fn migrate_old_name() {
    let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    let (old, new) = (base.join(OLD_NAME), data_dir());
    if old.is_dir() && !new.exists() {
        match fs::rename(&old, &new) {
            Ok(()) => tracing::info!("moved {} to {}", old.display(), new.display()),
            Err(e) => warn!("couldn't move old data folder: {e}"),
        }
    }
    let Ok(old_entry) = keyring::Entry::new(OLD_NAME, KEYRING_USER) else { return };
    let Ok(secret) = old_entry.get_password() else { return };
    let Some(new_entry) = entry() else { return };
    if new_entry.get_password().is_err() && new_entry.set_password(&secret).is_ok() {
        let _ = old_entry.delete_credential();
    }
}

/// Create `dir` readable only by the current user (0700 on Unix; Windows profile folders are
/// already per-user).
pub fn private_dir(dir: &std::path::Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn session_file() -> PathBuf {
    data_dir().join("session.json")
}

pub fn store_dir() -> PathBuf {
    data_dir().join("store")
}

fn entry() -> Option<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|e| warn!("credential store unavailable: {e}")).ok()
}

pub fn load() -> Option<Saved> {
    let data = fs::read(session_file()).ok()?;
    if let Ok(m) = serde_json::from_slice::<Marker>(&data) {
        if m.in_keyring {
            let secret = entry()?.get_password().map_err(|e| warn!("reading session from credential store: {e}")).ok()?;
            return serde_json::from_str(&secret).ok();
        }
    }
    // Plain-file session (fallback, or written by an older version): move it into the keyring.
    let saved: Saved = serde_json::from_slice(&data).ok()?;
    if let Err(e) = save(&saved) {
        warn!("re-saving session: {e:#}");
    }
    Some(saved)
}

pub fn save(saved: &Saved) -> Result<()> {
    let secret = serde_json::to_string(saved)?;
    let in_keyring = match entry().map(|e| e.set_password(&secret)) {
        Some(Ok(())) => true,
        Some(Err(e)) => {
            warn!("could not store session in the OS credential store ({e}); using a private file");
            false
        }
        None => false,
    };
    let body = if in_keyring {
        serde_json::to_vec_pretty(&Marker { in_keyring: true, homeserver: saved.homeserver.clone() })?
    } else {
        serde_json::to_vec_pretty(saved)?
    };
    write_private(&session_file(), &body)
}

/// Atomically write a file only the current user can read (0600 on Unix; on Windows the
/// per-user profile directory is already private to the user).
fn write_private(path: &PathBuf, body: &[u8]) -> Result<()> {
    private_dir(&data_dir())?;
    let tmp = path.with_extension("json.tmp");
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut f = opts.open(&tmp).context("open session file")?;
    f.write_all(body)?;
    f.sync_all()?;
    fs::rename(tmp, path)?;
    Ok(())
}

pub fn clear() {
    if let Some(e) = entry() {
        let _ = e.delete_credential();
    }
    let _ = fs::remove_file(session_file());
    let _ = fs::remove_dir_all(store_dir());
}

pub fn random_passphrase() -> String {
    use base64::Engine;
    let bytes: [u8; 32] = rand::random();
    base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes)
}

pub async fn build_client(homeserver: &str, passphrase: &str) -> Result<Client> {
    private_dir(&data_dir())?;
    private_dir(&store_dir())?;
    let client = Client::builder()
        .server_name_or_homeserver_url(homeserver)
        .sqlite_store(store_dir(), Some(passphrase))
        .handle_refresh_tokens()
        .build()
        .await
        .context("building Matrix client")?;
    Ok(client)
}
