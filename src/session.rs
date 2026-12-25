//! Persisting the login session between runs.
//!
//! Everything lives in `$XDG_DATA_HOME/matrix-client/` (usually `~/.local/share/matrix-client/`;
//! `%APPDATA%\\matrix-client` on Windows):
//! - `session.json` (mode 0600): homeserver, access token and the passphrase for the store.
//! - `store/`: matrix-sdk's sqlite state + crypto store, encrypted with that passphrase.

use std::{fs, io::Write, path::PathBuf};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use anyhow::{Context, Result};
use matrix_sdk::{Client, authentication::matrix::MatrixSession};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct Saved {
    pub homeserver: String,
    pub db_passphrase: String,
    pub session: MatrixSession,
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("matrix-client")
}

fn session_file() -> PathBuf {
    data_dir().join("session.json")
}

pub fn store_dir() -> PathBuf {
    data_dir().join("store")
}

pub fn load() -> Option<Saved> {
    let data = fs::read(session_file()).ok()?;
    serde_json::from_slice(&data).ok()
}

pub fn save(saved: &Saved) -> Result<()> {
    fs::create_dir_all(data_dir())?;
    let tmp = data_dir().join("session.json.tmp");
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600); // the file holds the access token
    let mut f = opts.open(&tmp).context("open session file")?;
    f.write_all(&serde_json::to_vec_pretty(saved)?)?;
    f.sync_all()?;
    fs::rename(tmp, session_file())?;
    Ok(())
}

pub fn clear() {
    let _ = fs::remove_file(session_file());
    let _ = fs::remove_dir_all(store_dir());
}

pub fn random_passphrase() -> String {
    use base64::Engine;
    let bytes: [u8; 32] = rand::random();
    base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes)
}

pub async fn build_client(homeserver: &str, passphrase: &str) -> Result<Client> {
    fs::create_dir_all(store_dir())?;
    let client = Client::builder()
        .server_name_or_homeserver_url(homeserver)
        .sqlite_store(store_dir(), Some(passphrase))
        .handle_refresh_tokens()
        .build()
        .await
        .context("building Matrix client")?;
    Ok(client)
}
