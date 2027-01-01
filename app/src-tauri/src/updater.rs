//! The in-app update: what is offered, the download, and the signature check.
//!
//! The CHECK is fetched by the frontend (the GitHub API is CORS-readable and
//! the webview already has an HTTP stack), but the reply is parsed and judged
//! here. The DOWNLOAD happens here too, because an installer is only ever
//! opened after BiswasHost's signature on it has been verified, and that needs
//! the bytes. A file without a valid signature is deleted, whoever uploaded it.
//!
//! The webview never names a URL: it can ask for "the update that was found"
//! or "its page", and nothing else.
//!
//! ⚠️ `connect-src` in tauri.conf.json names `https://api.github.com` for the
//! check. That one origin is the whole network reach of the webview.

use bhterm_core::signature::signature_ok;
use bhterm_core::update::{self, Available, Installer, Release};
use sha2::Digest;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri_plugin_opener::OpenerExt;

/// The repository the check reads. Not configurable at runtime: a settable
/// update source is a way to redirect someone's installer.
pub const RELEASES_API: &str = "https://api.github.com/repos/wpexpertinbd/BHTerminal/releases/latest";

/// Our installers are a few megabytes.
const MAX_INSTALLER: u64 = 200_000_000;

#[derive(Default)]
pub struct UpdateState {
    found: Mutex<Option<Available>>,
    /// Kept until the app quits: on Windows an open file cannot be replaced
    /// between the check and the moment the installer runs.
    checked: Mutex<Option<Checked>>,
    busy: AtomicBool,
}

/// A downloaded installer whose signature is good.
struct Checked {
    path: PathBuf,
    file: std::fs::File,
}

impl Checked {
    fn discard(self) {
        // Windows does not delete a file that is still open.
        drop(self.file);
        remove_download(&self.path);
    }
}

/// Only what a download makes: the one file, then its folder if that is empty.
fn remove_download(path: &Path) {
    let _ = std::fs::remove_file(path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir(dir);
    }
}

const DOWNLOAD_PREFIX: &str = "bhterminal-update-";

/// Downloads left behind: an installer that was run, or a quit half-way. Not
/// the recent ones, since an installer may still be reading its file.
fn sweep_old_downloads(temp: &Path, older_than: Duration) {
    for entry in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let ours = name
            .to_str()
            .and_then(|n| n.strip_prefix(DOWNLOAD_PREFIX))
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok());
        // Not following a link: `DirEntry::metadata` describes the link itself.
        let old = entry.metadata().is_ok_and(|m| {
            m.is_dir() && m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|age| age > older_than))
        });
        if ours && old {
            for file in std::fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                let _ = std::fs::remove_file(file.path());
            }
            let _ = std::fs::remove_dir(entry.path());
        }
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateQuery {
    pub url: String,
    pub current_version: String,
}

/// Where to look and what version we are, so the frontend holds neither.
#[tauri::command]
pub fn update_query() -> UpdateQuery {
    UpdateQuery { url: RELEASES_API.into(), current_version: env!("CARGO_PKG_VERSION").into() }
}

/// `None` means there is nothing newer. A check that FAILED is an error, which
/// the caller must not report as up to date.
#[tauri::command]
pub fn update_evaluate(state: tauri::State<'_, UpdateState>, body: String) -> Result<Option<Available>, String> {
    let release: Release =
        serde_json::from_str(&body).map_err(|_| "GitHub's reply was not a release".to_string())?;
    let found = update::evaluate(
        &release,
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        uses_rpm(),
    );
    *state.found.lock().unwrap() = found.clone();
    Ok(found)
}

fn uses_rpm() -> bool {
    cfg!(target_os = "linux") && !Path::new("/usr/bin/dpkg").exists() && Path::new("/usr/bin/rpm").exists()
}

/// The release's own page, in the browser.
#[tauri::command]
pub fn update_open_page(app: tauri::AppHandle, state: tauri::State<'_, UpdateState>) -> Result<(), String> {
    let page = state.found.lock().unwrap().as_ref().map(|f| f.page_url.clone());
    app.opener()
        .open_url(page.as_deref().unwrap_or(update::RELEASES_PAGE), None::<&str>)
        .map_err(|e| format!("could not open the browser: {e}"))
}

/// Downloads the update that was found, checks its signature and opens it.
/// Returns what the user should do next. Nothing is installed silently: the
/// system's installer asks, and it is the one that closes BHTerminal.
#[tauri::command]
pub async fn update_install(app: tauri::AppHandle, state: tauri::State<'_, UpdateState>) -> Result<String, String> {
    let installer = state
        .found
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|f| f.installer.clone())
        .ok_or("This release has no signed installer for this computer.")?;
    if state.busy.swap(true, Ordering::SeqCst) {
        return Err("The update is already downloading.".into());
    }
    sweep_old_downloads(&std::env::temp_dir(), Duration::from_secs(24 * 60 * 60));
    let result = match download(&installer).await {
        Ok(checked) => match open(&app, &checked.path) {
            // On Linux the message names the file, so it has to stay.
            Err(e) if !cfg!(target_os = "linux") => {
                checked.discard();
                Err(e)
            }
            said => {
                *state.checked.lock().unwrap() = Some(checked);
                said
            }
        },
        Err(e) => Err(e),
    };
    state.busy.store(false, Ordering::SeqCst);
    result
}

/// Hands the checked installer to the system.
fn open(app: &tauri::AppHandle, path: &Path) -> Result<String, String> {
    if cfg!(target_os = "macos") {
        // Its preinstall quits this copy and its postinstall starts the new one.
        match std::process::Command::new("/usr/bin/open").arg(path).status() {
            Ok(status) if status.success() => Ok("The installer is open. Follow it to finish the update.".into()),
            Ok(_) => Err("macOS could not open the installer.".into()),
            Err(e) => Err(format!("Could not open the installer: {e}")),
        }
    } else if cfg!(windows) {
        // A per-user install, so no administrator prompt. Its own window asks
        // before anything happens, because it has to close the open sessions.
        std::process::Command::new(path)
            .spawn()
            .map(|_| "The installer is open. Follow it to finish the update.".into())
            .map_err(|e| format!("Could not start the installer: {e}"))
    } else {
        // Installing a package needs root, and every desktop does it its own
        // way, so the checked file is shown instead.
        app.opener()
            .reveal_item_in_dir(path)
            .map(|()| "Downloaded and checked. Open the file to install it.".into())
            .map_err(|e| format!("Downloaded and checked, but the folder did not open ({e}): {}", path.display()))
    }
}

fn client() -> Result<reqwest::Client, String> {
    // Without a provider rustls panics; a second call is refused, which is fine.
    #[cfg(target_os = "linux")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    // A release download redirects to GitHub's file host, and nowhere else.
    let only_github = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 || !update::is_trusted_download(attempt.url().as_str()) {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    reqwest::Client::builder()
        .https_only(true)
        .redirect(only_github)
        .user_agent(concat!("BHTerminal/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| e.to_string())
}

async fn get(client: &reqwest::Client, url: &str, what: &str) -> Result<reqwest::Response, String> {
    // Checked when the asset was chosen as well, but this is the call that
    // acts on the URL, so this is where it has to hold.
    if !update::is_official_asset(url) {
        return Err("That download is not a BHTerminal release, so it was refused.".into());
    }
    let reply = client.get(url).send().await.map_err(|e| format!("Could not download {what}: {e}"))?;
    if !reply.status().is_success() {
        return Err(format!("Could not download {what} (HTTP {}).", reply.status().as_u16()));
    }
    Ok(reply)
}

async fn download(installer: &Installer) -> Result<Checked, String> {
    let client = client()?;
    // The signature first: there is no point in an installer we cannot check.
    let mut reply = get(&client, &installer.signature_url, "the update's signature").await?;
    let mut signature = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(|e| format!("The download stopped: {e}"))? {
        signature.extend_from_slice(&chunk);
        if signature.len() > 1024 {
            return Err("The update's signature file is not valid.".into());
        }
    }
    download_checked(&client, installer, &String::from_utf8_lossy(&signature)).await
}

async fn download_checked(client: &reqwest::Client, installer: &Installer, signature: &str) -> Result<Checked, String> {
    let dir = private_dir()?;
    let path = dir.join(update::safe_file_name(&installer.name));
    let result = match save(client, installer, &path).await {
        Ok(()) => check(&path, &installer.name, signature),
        Err(e) => Err(e),
    };
    match result {
        Ok(file) => Ok(Checked { path, file }),
        Err(e) => {
            remove_download(&path);
            Err(e)
        }
    }
}

async fn save(client: &reqwest::Client, installer: &Installer, path: &Path) -> Result<(), String> {
    let mut reply = get(client, &installer.url, "the update").await?;
    let unsaved = |e: std::io::Error| format!("Could not save the download: {e}");
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(unsaved)?;
    let limit = if installer.size > 0 { installer.size.min(MAX_INSTALLER) } else { MAX_INSTALLER };
    let mut size = 0u64;
    while let Some(chunk) = reply.chunk().await.map_err(|e| format!("The download stopped: {e}"))? {
        size += chunk.len() as u64;
        if size > limit {
            return Err("The download is larger than it should be, so it was deleted.".into());
        }
        out.write_all(&chunk).map_err(unsaved)?;
    }
    out.sync_all().map_err(unsaved)?;
    if installer.size > 0 && size != installer.size {
        return Err("The download was incomplete. Try again.".into());
    }
    Ok(())
}

/// Checks the file as it lies on the disk now, and keeps it open from then on.
fn check(path: &Path, name: &str, signature: &str) -> Result<std::fs::File, String> {
    let unread = |e: std::io::Error| format!("Could not read the download: {e}");
    let mut options = std::fs::OpenOptions::new();
    // FILE_SHARE_READ only: nobody can write to it or replace it while open.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 1);
    let mut file = options.read(true).open(path).map_err(unread)?;
    let mut hasher = sha2::Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(unread)?;
    if !signature_ok(name, &hasher.finalize().into(), signature) {
        return Err("This update is not signed by BiswasHost. It was deleted and not opened.".into());
    }
    Ok(file)
}

/// A new folder only this user can enter; never one that is already there.
fn private_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("{DOWNLOAD_PREFIX}{}", uuid::Uuid::new_v4()));
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir).map_err(|e| format!("Could not make a folder for the download: {e}"))?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_without_our_signature_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("BHTerminal-9.9.9-universal.pkg");
        std::fs::write(&path, b"not ours").unwrap();
        let refused = check(&path, "BHTerminal-9.9.9-universal.pkg", "AAAA").unwrap_err();
        assert!(refused.contains("not signed by BiswasHost"), "{refused}");
    }

    #[test]
    fn only_our_own_old_downloads_are_swept() {
        let temp = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            let dir = temp.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("a.pkg"), b"x").unwrap();
            dir
        };
        let ours = make(&format!("{DOWNLOAD_PREFIX}{}", uuid::Uuid::new_v4()));
        let others = [make(&format!("{DOWNLOAD_PREFIX}notes")), make("someone-elses")];

        sweep_old_downloads(temp.path(), Duration::from_secs(3600));
        assert!(ours.exists(), "a recent one may still be in use");

        std::thread::sleep(Duration::from_millis(20));
        sweep_old_downloads(temp.path(), Duration::ZERO);
        assert!(!ours.exists());
        assert!(others.iter().all(|d| d.join("a.pkg").exists()));
    }

    /// The real download, from GitHub, through its redirect. The signature is
    /// made by hand for a published file (`release_sign sign-sums`):
    ///
    ///   BHTERM_LIVE_VERSION=2.0.17 BHTERM_LIVE_SIG=<base64> \
    ///     cargo test -p bhterminal --lib live_ -- --ignored
    #[test]
    #[ignore = "downloads from GitHub and needs a signature"]
    fn live_a_signed_download_is_kept_and_a_wrong_signature_leaves_nothing() {
        let version = std::env::var("BHTERM_LIVE_VERSION").unwrap();
        let signature = std::env::var("BHTERM_LIVE_SIG").unwrap();
        let name = format!("BHTerminal-{version}-universal.pkg");
        let url = format!("{}v{version}/{name}", update::ASSET_PREFIX);
        let installer = Installer { name, size: 0, signature_url: format!("{url}.sig"), url };
        let leftovers = || {
            std::fs::read_dir(std::env::temp_dir())
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(DOWNLOAD_PREFIX))
                .count()
        };
        tauri::async_runtime::block_on(async {
            let client = client().unwrap();
            let before = leftovers();
            let good = download_checked(&client, &installer, &signature).await.unwrap();
            assert!(good.path.metadata().unwrap().len() > 1_000_000);
            assert_eq!(leftovers(), before + 1);
            good.discard();
            assert_eq!(leftovers(), before);

            let other = format!("B{}", &signature[1..]);
            let wrong = if other == signature { format!("C{}", &signature[1..]) } else { other };
            let refused = download_checked(&client, &installer, &wrong).await.err().unwrap();
            assert!(refused.contains("not signed by BiswasHost"), "{refused}");
            assert_eq!(leftovers(), before, "a refused download must be gone");

            // 2.0.17 and older have no .sig on GitHub: refused before the installer is fetched.
            if version == "2.0.17" {
                let unsigned = download(&installer).await.err().unwrap();
                assert!(unsigned.contains("signature (HTTP 404)"), "{unsigned}");
            }
        });
    }
}
