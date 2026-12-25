//! Update checks against this project's GitHub releases, and installing them.
//!
//! Kite asks GitHub for the latest release and compares it with its own version. When you
//! choose to update, it downloads the build for this platform, checks it against the release's
//! `SHA256SUMS.txt`, and installs it:
//! - Windows: runs `Kite-setup.exe` silently; the installer starts the new version when done.
//! - Linux: swaps the running binary for the new one (if we're allowed to write it), then
//!   offers a restart. Installs we can't write (system packages) get the download page instead.
//! - Anything else: opens the release page.
//!
//! Everything goes over HTTPS to github.com and GitHub's download hosts only.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tracing::info;

pub const REPO: &str = "kavahn/kite";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const SUMS: &str = "SHA256SUMS.txt";
/// Refuse anything bigger than this (the builds are ~40–100 MB).
const MAX_DOWNLOAD: u64 = 600 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct UpdateInfo {
    pub version: String,
    /// Release page, for "What's new" and as a fallback.
    pub page: String,
    /// This platform's build: (file name, URL).
    pub asset: Option<(String, String)>,
    pub sums_url: Option<String>,
}

#[derive(Debug)]
pub enum Installed {
    /// The installer is running and will start the new version; Kite should quit now.
    InstallerRunning,
    /// The new binary is in place; restart to use it.
    Restart(PathBuf),
    /// No automatic install for this platform; the release page was opened.
    OpenedPage,
}

#[derive(serde::Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(serde::Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

/// The release file this build updates itself from.
pub fn asset_name() -> Option<&'static str> {
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some("Kite-setup.exe")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("Kite-linux-x64.tar.gz")
    } else {
        None
    }
}

fn trusted_host(host: &str) -> bool {
    host == "github.com" || host == "api.github.com" || host.ends_with(".githubusercontent.com")
}

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .https_only(true)
        .user_agent(concat!("Kite/", env!("CARGO_PKG_VERSION"), " (update check)"))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() >= 5 {
                a.error("too many redirects")
            } else if a.url().host_str().is_some_and(trusted_host) {
                a.follow()
            } else {
                a.stop()
            }
        }))
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()?)
}

fn parse_version(v: &str) -> Option<semver::Version> {
    semver::Version::parse(v.trim().trim_start_matches('v')).ok()
}

/// Whether `latest` is a newer version than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// Download URLs must point at this repository's releases.
fn release_url_ok(url: &str) -> bool {
    url.starts_with(&format!("https://github.com/{REPO}/releases/download/"))
}

fn pick(release: Release, current: &str) -> Option<UpdateInfo> {
    if release.draft || release.prerelease || !is_newer(&release.tag_name, current) {
        return None;
    }
    let find = |name: &str| {
        release
            .assets
            .iter()
            .find(|a| a.name == name && release_url_ok(&a.browser_download_url))
            .map(|a| a.browser_download_url.clone())
    };
    let asset = asset_name().and_then(|n| find(n).map(|u| (n.to_string(), u)));
    Some(UpdateInfo {
        version: release.tag_name.trim_start_matches('v').to_string(),
        page: release.html_url.clone(),
        sums_url: find(SUMS),
        asset,
    })
}

/// Ask GitHub whether there's a newer release than `current`.
pub async fn check_against(current: &str) -> Result<Option<UpdateInfo>> {
    let resp = http()?
        .get(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("couldn't reach GitHub")?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None); // no releases yet
    }
    let release: Release = resp.error_for_status()?.json().await.context("unexpected reply from GitHub")?;
    Ok(pick(release, current))
}

pub async fn check() -> Result<Option<UpdateInfo>> {
    check_against(CURRENT).await
}

/// Find `name`'s hash in a `sha256sum` listing.
fn expected_hash(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hash.to_ascii_lowercase())
    })
}

/// A private folder for downloads in progress.
fn work_dir() -> Result<PathBuf> {
    let dir = dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join(crate::theme::APP_ID).join("update");
    crate::session::private_dir(&dir)?;
    Ok(dir)
}

/// Download this platform's build into `dir` and check its hash. Returns the file's path.
pub async fn download_verified(info: &UpdateInfo, dir: &Path, progress: impl Fn(f32)) -> Result<PathBuf> {
    let (name, url) = info.asset.as_ref().context("this release has no build for your system")?;
    let sums_url = info.sums_url.as_ref().context("this release has no checksums, so it can't be verified")?;
    let client = http()?;
    let sums = client.get(sums_url).send().await?.error_for_status()?.text().await?;
    let want = expected_hash(&sums, name).context("the checksum list doesn't include this download")?;

    let resp = client.get(url).send().await.context("download failed")?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    if total > MAX_DOWNLOAD {
        bail!("download is unexpectedly large ({total} bytes)");
    }
    let path = dir.join(name);
    let partial = dir.join(format!("{name}.part"));
    let mut file = std::fs::File::create(&partial)?;
    let mut hasher = Sha256::new();
    let mut done = 0u64;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("download interrupted")?;
        done += chunk.len() as u64;
        if done > MAX_DOWNLOAD {
            drop(file);
            let _ = std::fs::remove_file(&partial);
            bail!("download is unexpectedly large");
        }
        hasher.update(&chunk);
        file.write_all(&chunk)?;
        if total > 0 {
            progress(done as f32 / total as f32);
        }
    }
    file.sync_all()?;
    drop(file);
    let got: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got != want {
        let _ = std::fs::remove_file(&partial);
        bail!("the download didn't match its checksum, so it was deleted");
    }
    std::fs::rename(&partial, &path)?;
    info!("downloaded and verified {name} ({done} bytes)");
    Ok(path)
}

/// Pull the `kite` binary out of the Linux release tarball.
fn extract_binary(tarball: &Path, out: &Path) -> Result<()> {
    let gz = flate2::read::GzDecoder::new(std::fs::File::open(tarball)?);
    let mut archive = tar::Archive::new(gz);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let is_bin = path.file_name().is_some_and(|n| n == "kite") && path.components().count() <= 2;
        if !is_bin || !entry.header().entry_type().is_file() {
            continue;
        }
        if entry.header().size()? > MAX_DOWNLOAD {
            bail!("binary in the archive is unexpectedly large");
        }
        let mut f = std::fs::File::create(out)?;
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        f.write_all(&buf)?;
        f.sync_all()?;
        return Ok(());
    }
    bail!("the archive doesn't contain Kite")
}

/// Replace the running binary with `new_bin` (same folder, then an atomic rename).
#[cfg(unix)]
fn replace_running_binary(new_bin: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let exe = std::env::current_exe()?.canonicalize()?;
    let dir = exe.parent().context("no folder for the running program")?;
    let staged = dir.join(format!(".kite-update-{}", std::process::id()));
    std::fs::copy(new_bin, &staged).context("can't write next to the installed program")?;
    std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    if let Err(e) = std::fs::rename(&staged, &exe) {
        let _ = std::fs::remove_file(&staged);
        return Err(e).context("couldn't replace the installed program");
    }
    Ok(exe)
}

/// Whether this copy of Kite can update itself in place (Linux: we own the binary).
pub fn can_self_update() -> bool {
    if asset_name().is_none() {
        return false;
    }
    if cfg!(windows) {
        return true;
    }
    let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) else { return false };
    let Some(dir) = exe.parent() else { return false };
    if exe.starts_with("/usr") || exe.starts_with("/opt") || exe.starts_with("/nix") {
        return false; // managed by a package manager
    }
    let probe = dir.join(format!(".kite-write-test-{}", std::process::id()));
    let ok = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Download, verify and install `info`.
pub async fn install(info: &UpdateInfo, progress: impl Fn(f32)) -> Result<Installed> {
    if info.asset.is_none() || !can_self_update() {
        open::that_detached(&info.page)?;
        return Ok(Installed::OpenedPage);
    }
    let dir = work_dir()?;
    let file = download_verified(info, &dir, progress).await?;
    if cfg!(windows) {
        std::process::Command::new(&file)
            .args(["/SP-", "/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
            .spawn()
            .context("couldn't start the installer")?;
        return Ok(Installed::InstallerRunning);
    }
    #[cfg(unix)]
    {
        let bin = dir.join("kite.new");
        extract_binary(&file, &bin)?;
        let exe = replace_running_binary(&bin)?;
        let _ = std::fs::remove_file(&bin);
        let _ = std::fs::remove_file(&file);
        return Ok(Installed::Restart(exe));
    }
    #[allow(unreachable_code)]
    {
        bail!("automatic updates aren't supported here")
    }
}

/// Start the (updated) program again; the caller then closes this window.
pub fn restart(exe: &Path) -> Result<()> {
    std::process::Command::new(exe).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, assets: &[&str]) -> Release {
        Release {
            tag_name: tag.into(),
            html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
            draft: false,
            prerelease: false,
            assets: assets
                .iter()
                .map(|n| Asset { name: (*n).into(), browser_download_url: format!("https://github.com/{REPO}/releases/download/{tag}/{n}") })
                .collect(),
        }
    }

    #[test]
    fn versions_compare() {
        assert!(is_newer("v0.3.0", "0.2.0"));
        assert!(is_newer("0.2.1", "0.2.0"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("0.2.0-beta.1", "0.2.0"));
        assert!(!is_newer("nonsense", "0.2.0"));
    }

    #[test]
    fn picks_this_platforms_asset() {
        let all = ["Kite-setup.exe", "Kite-linux-x64.tar.gz", "Kite-macos-arm64.zip", SUMS];
        let u = pick(release("v9.0.0", &all), "0.2.0").expect("newer");
        assert_eq!(u.version, "9.0.0");
        assert!(u.sums_url.is_some());
        assert_eq!(u.asset.as_ref().map(|a| a.0.as_str()), asset_name());
        assert!(pick(release("v0.2.0", &all), "0.2.0").is_none());
        let mut pre = release("v9.0.0", &all);
        pre.prerelease = true;
        assert!(pick(pre, "0.2.0").is_none());
    }

    #[test]
    fn ignores_assets_from_elsewhere() {
        let mut r = release("v9.0.0", &["Kite-setup.exe", "Kite-linux-x64.tar.gz", SUMS]);
        for a in &mut r.assets {
            a.browser_download_url = format!("https://evil.example/{}", a.name);
        }
        let u = pick(r, "0.2.0").unwrap();
        assert!(u.asset.is_none() && u.sums_url.is_none());
        assert!(trusted_host("objects.githubusercontent.com"));
        assert!(!trusted_host("githubusercontent.com.evil.example"));
        assert!(!trusted_host("evilgithub.com"));
    }

    #[test]
    fn reads_checksum_lists() {
        let h = "a".repeat(64);
        let sums = format!("{h}  Kite-setup.exe\n{}  *Kite-linux-x64.tar.gz\nbad  x\n", "B".repeat(64));
        assert_eq!(expected_hash(&sums, "Kite-setup.exe"), Some(h));
        assert_eq!(expected_hash(&sums, "Kite-linux-x64.tar.gz"), Some("b".repeat(64)));
        assert_eq!(expected_hash(&sums, "x"), None);
        assert_eq!(expected_hash(&sums, "missing"), None);
    }

    #[test]
    fn extracts_the_binary_from_a_tarball() {
        let dir = std::env::temp_dir().join(format!("kite-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tgz = dir.join("t.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(std::fs::File::create(&tgz).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            for (path, body) in [("Kite-linux-x64/kite.desktop", &b"[Desktop Entry]"[..]), ("Kite-linux-x64/kite", &b"\x7fELF new"[..])] {
                let mut h = tar::Header::new_gnu();
                h.set_size(body.len() as u64);
                h.set_mode(0o755);
                h.set_cksum();
                b.append_data(&mut h, path, body).unwrap();
            }
            b.into_inner().unwrap().finish().unwrap();
        }
        let out = dir.join("kite.new");
        extract_binary(&tgz, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"\x7fELF new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Talks to GitHub: `cargo test update -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn live_check_and_verified_download() {
        let u = check_against("0.0.1").await.unwrap().expect("a release newer than 0.0.1");
        println!("latest: {u:?}");
        if u.asset.is_some() {
            let dir = std::env::temp_dir().join(format!("kite-live-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let p = download_verified(&u, &dir, |_| {}).await.unwrap();
            println!("verified {}", p.display());
            if p.extension().is_some_and(|e| e == "gz") {
                extract_binary(&p, &dir.join("kite.new")).unwrap();
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
