//! Deciding whether a GitHub release is an update, and which file to offer.
//!
//! The webview does the fetch — it already has an HTTP stack, and the GitHub
//! API allows cross-origin reads — but every decision made from the response
//! lives here, where it can be tested and where a tampered response cannot
//! reach past it: the version comparison, which asset belongs to this machine,
//! and the allow-list that keeps the download on this repository's releases.
//! An installer is offered only together with its signature file; what the
//! signature says is checked after the download (see `signature`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    #[serde(rename = "browser_download_url")]
    pub url: String,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub assets: Vec<Asset>,
    #[serde(default)]
    pub html_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Available {
    pub version: String,
    /// The installer for this machine, when the release has a signed one.
    pub installer: Option<Installer>,
    /// Always set: somewhere to send the user if there is no matching asset.
    pub page_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Installer {
    pub name: String,
    pub size: u64,
    /// Not sent to the webview, which has no use for them.
    #[serde(skip)]
    pub url: String,
    #[serde(skip)]
    pub signature_url: String,
}

/// Numeric, component-wise, so 1.10.0 is newer than 1.9.3 — which a string
/// comparison gets backwards.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parts = |s: &str| -> Vec<u64> {
        s.trim_start_matches(['v', 'V', ' '])
            .split(['.', '-', '+'])
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let (a, b) = (parts(candidate), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// The download must be HTTPS on one of GitHub's own hosts. A tampered or
/// man-in-the-middled API response must not be able to point the updater at
/// an arbitrary binary, and the lookalike cases are the ones to get right:
/// `github.com.evil.example` does not end with `.github.com`, and anything
/// carrying userinfo (`https://github.com@evil.example/`) is refused outright
/// rather than parsed.
pub fn is_trusted_download(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix("https://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    // Strip a port, and reject an IP-literal host outright.
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        Some(_) => return false,
        None => authority,
    }
    .to_ascii_lowercase();

    host == "github.com"
        || host == "objects.githubusercontent.com"
        || host.ends_with(".github.com")
        || host.ends_with(".githubusercontent.com")
}

pub const RELEASES_PAGE: &str = "https://github.com/wpexpertinbd/BHTerminal/releases/latest";

/// Where every official installer and signature lives.
pub const ASSET_PREFIX: &str = "https://github.com/wpexpertinbd/BHTerminal/releases/download/";

/// Being on GitHub is not enough: anyone can publish a release in a
/// repository of their own.
pub fn is_official_asset(url: &str) -> bool {
    is_trusted_download(url)
        && url.strip_prefix(ASSET_PREFIX).is_some_and(|rest| {
            !rest.contains("..") && !rest.contains(['?', '#', '%', '\\'])
        })
}

/// Which installer belongs to this machine. The app opens the file itself, so
/// only the kind that can replace a running copy is taken: a .pkg quits and
/// relaunches the app where a .dmg cannot. `rpm`: a Linux without dpkg.
fn wanted_extension(os: &str, rpm: bool) -> &'static str {
    match os {
        "macos" => ".pkg",
        "windows" => "-setup.exe",
        _ if rpm => ".rpm",
        _ => ".deb",
    }
}

/// Release assets name the same architecture several ways — `aarch64` in an
/// rpm, `arm64` in a deb, `x64` in a dmg, `amd64` in a deb.
fn arch_aliases(arch: &str) -> &'static [&'static str] {
    match arch {
        "aarch64" | "arm64" => &["aarch64", "arm64"],
        _ => &["x86_64", "amd64", "x64"],
    }
}

fn names_an_architecture(name: &str) -> bool {
    ["aarch64", "arm64", "x86_64", "amd64", "x64"].iter().any(|a| name.contains(a))
}

/// This machine's installer, if the release carries it AND its signature. The
/// name must hold the release's version: the name is part of what is signed,
/// so an old signed installer cannot be passed off as a new release.
pub fn pick_installer(release: &Release, version: &str, os: &str, arch: &str, rpm: bool) -> Option<Installer> {
    let aliases = arch_aliases(arch);
    let fits = |asset: &&Asset| {
        let name = asset.name.to_ascii_lowercase();
        name.ends_with(wanted_extension(os, rpm))
            && has_version(&name, version)
            && is_official_asset(&asset.url)
            // A name with no architecture in it (or "universal") fits every
            // machine; the wrong one never does.
            && (!names_an_architecture(&name) || aliases.iter().any(|a| name.contains(a)))
    };
    release.assets.iter().filter(fits).find_map(|asset| {
        let wanted = format!("{}.sig", asset.name);
        let signature = release.assets.iter().find(|s| s.name == wanted && is_official_asset(&s.url))?;
        Some(Installer {
            name: asset.name.clone(),
            size: asset.size,
            url: asset.url.clone(),
            signature_url: signature.url.clone(),
        })
    })
}

/// Our files are all called `BHTerminal_<version>_…` or `BHTerminal-<version>-…`,
/// and the version has to stand exactly there: merely containing it would let a
/// release tagged `v64` claim last year's `…_x64-setup.exe`.
fn has_version(name: &str, version: &str) -> bool {
    !version.is_empty()
        && name
            .strip_prefix("bhterminal")
            .and_then(|rest| rest.strip_prefix(['-', '_']))
            .and_then(|rest| rest.strip_prefix(version))
            .is_some_and(|rest| rest.starts_with(['-', '_']))
}

/// A file name from a release is reduced to plain characters before it becomes
/// part of a path.
pub fn safe_file_name(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let plain = plain.trim_start_matches('.');
    if plain.is_empty() { "BHTerminal-update".into() } else { plain.into() }
}

/// `None` means "not an update" — the only honest answers are "newer version,
/// here it is" and "nothing newer". A failed check is the caller's to report,
/// and must never be reported as up to date.
pub fn evaluate(release: &Release, current: &str, os: &str, arch: &str, rpm: bool) -> Option<Available> {
    let version = release.tag_name.trim_start_matches(['v', 'V', ' ']).to_string();
    if !is_newer(&version, current) {
        return None;
    }
    let installer = pick_installer(release, &version, os, arch, rpm);
    let page_url = if is_trusted_download(&release.html_url)
        && release.html_url.starts_with("https://github.com/wpexpertinbd/BHTerminal/releases/")
    {
        release.html_url.clone()
    } else {
        // A tampered html_url is replaced, not followed.
        RELEASES_PAGE.into()
    };
    Some(Available { version, installer, page_url })
}
