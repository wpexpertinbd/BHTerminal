//! The update rules, including the lookalike hosts the allow-list exists for.

use bhterm_core::update::{self, Asset, Release};

fn asset(name: &str) -> Asset {
    serde_json::from_value(serde_json::json!({
        "name": name,
        "browser_download_url": format!("https://github.com/wpexpertinbd/BHTerminal/releases/download/v2.1.0/{name}"),
    }))
    .unwrap()
}

fn release(tag: &str, names: &[&str]) -> Release {
    Release {
        tag_name: tag.into(),
        assets: names.iter().map(|n| asset(n)).collect(),
        html_url: format!("https://github.com/wpexpertinbd/BHTerminal/releases/tag/{tag}"),
    }
}

#[test]
fn version_compare_is_numeric() {
    assert!(update::is_newer("1.10.0", "1.9.3"), "a string compare gets this backwards");
    assert!(update::is_newer("2.0.0", "1.3.2"));
    assert!(update::is_newer("v2.0.1", "2.0.0"), "a leading v is tolerated");
    assert!(!update::is_newer("2.0.0", "2.0.0"));
    assert!(!update::is_newer("1.3.2", "2.0.0"));
    // Shorter is not newer: 2.0 == 2.0.0.
    assert!(!update::is_newer("2.0", "2.0.0"));
    assert!(update::is_newer("2.0.1", "2.0"));
}

#[test]
fn only_githubs_own_hosts_over_https() {
    assert!(update::is_trusted_download("https://github.com/x/y/releases/download/v1/a.pkg"));
    assert!(update::is_trusted_download("https://objects.githubusercontent.com/a"));
    assert!(update::is_trusted_download("https://release-assets.githubusercontent.com/a"));

    assert!(!update::is_trusted_download("http://github.com/a"), "plain http");
    assert!(!update::is_trusted_download("https://github.com.evil.example/a"), "suffix lookalike");
    assert!(!update::is_trusted_download("https://notgithub.com/a"));
    assert!(!update::is_trusted_download("https://evil.example/github.com/a"));
    assert!(!update::is_trusted_download("https://github.com@evil.example/a"), "userinfo");
    assert!(!update::is_trusted_download("https://93.184.216.34/a"), "bare IP");
    assert!(!update::is_trusted_download("file:///tmp/a.pkg"));
    assert!(!update::is_trusted_download("https:///a"), "empty host");
    // A port is allowed as long as the host still matches.
    assert!(update::is_trusted_download("https://github.com:443/a"));
}

const V: &str = "2.1.0";

/// What CI attaches to a release, each with its signature file.
const SHIPPED: [&str; 9] = [
    "BHTerminal-2.1.0-1.aarch64.rpm",
    "BHTerminal-2.1.0-1.x86_64.rpm",
    "BHTerminal-2.1.0-universal.pkg",
    "BHTerminal_2.1.0_aarch64.dmg",
    "BHTerminal_2.1.0_amd64.deb",
    "BHTerminal_2.1.0_arm64-setup.exe",
    "BHTerminal_2.1.0_arm64.deb",
    "BHTerminal_2.1.0_x64-setup.exe",
    "BHTerminal_2.1.0_x64.dmg",
];

fn signed(tag: &str, names: &[&str]) -> Release {
    let with: Vec<String> = names.iter().flat_map(|n| [n.to_string(), format!("{n}.sig")]).collect();
    release(tag, &with.iter().map(String::as_str).collect::<Vec<_>>())
}

fn pick(r: &Release, os: &str, arch: &str, rpm: bool) -> Option<String> {
    update::pick_installer(r, V, os, arch, rpm).map(|i| i.name)
}

#[test]
fn picks_this_machines_installer() {
    let r = signed("v2.1.0", &SHIPPED);
    let name = |os, arch, rpm| pick(&r, os, arch, rpm).unwrap();

    // The .pkg can quit and relaunch the app; a .dmg cannot, and is never taken.
    assert_eq!(name("macos", "aarch64", false), "BHTerminal-2.1.0-universal.pkg");
    assert_eq!(name("macos", "x86_64", false), "BHTerminal-2.1.0-universal.pkg");
    assert_eq!(name("windows", "aarch64", false), "BHTerminal_2.1.0_arm64-setup.exe");
    assert_eq!(name("windows", "x86_64", false), "BHTerminal_2.1.0_x64-setup.exe");
    assert_eq!(name("linux", "x86_64", false), "BHTerminal_2.1.0_amd64.deb");
    assert_eq!(name("linux", "aarch64", false), "BHTerminal_2.1.0_arm64.deb");
    assert_eq!(name("linux", "x86_64", true), "BHTerminal-2.1.0-1.x86_64.rpm");
    assert_eq!(name("linux", "aarch64", true), "BHTerminal-2.1.0-1.aarch64.rpm");

    let found = update::pick_installer(&r, V, "macos", "aarch64", false).unwrap();
    assert!(found.signature_url.ends_with("/BHTerminal-2.1.0-universal.pkg.sig"));
}

#[test]
fn an_installer_without_its_signature_is_not_offered() {
    assert_eq!(pick(&release("v2.1.0", &SHIPPED), "macos", "aarch64", false), None);
    // Another file's signature does not count.
    let other = release("v2.1.0", &["BHTerminal-2.1.0-universal.pkg", "BHTerminal_2.1.0_x64.dmg.sig"]);
    assert_eq!(pick(&other, "macos", "aarch64", false), None);
}

#[test]
fn the_wrong_architecture_is_never_offered() {
    let r = signed("v2.1.0", &["BHTerminal_2.1.0_x64-setup.exe", "BHTerminal_2.1.0_amd64.deb"]);
    assert_eq!(pick(&r, "windows", "aarch64", false), None);
    assert_eq!(pick(&r, "linux", "aarch64", false), None);
}

#[test]
fn an_old_signed_installer_cannot_pose_as_a_new_release() {
    let old = ["BHTerminal-2.0.17-universal.pkg", "BHTerminal_2.0.17_x64-setup.exe", "BHTerminal-2.0.17-1.x86_64.rpm"];
    for tag in ["v9.9.9", "v64", "v17", "v2.0.17.1", "v2.0.17-1", "v86_64", "v"] {
        for (os, rpm) in [("macos", false), ("windows", false), ("linux", true)] {
            let found = update::evaluate(&signed(tag, &old), "2.0.16", os, "x86_64", rpm);
            assert!(found.is_none_or(|f| f.installer.is_none()), "{tag} on {os}");
        }
    }
    // The same files under their own tag are offered, so the loop can fail.
    let real = update::evaluate(&signed("v2.0.17", &old), "2.0.16", "windows", "x86_64", false).unwrap();
    assert_eq!(real.installer.unwrap().name, "BHTerminal_2.0.17_x64-setup.exe");
}

#[test]
fn only_this_repositorys_releases_count() {
    let good = "https://github.com/wpexpertinbd/BHTerminal/releases/download/v2.1.0/BHTerminal-2.1.0-universal.pkg";
    assert!(update::is_official_asset(good));
    for bad in [
        "https://github.com/someone/else/releases/download/v2.1.0/BHTerminal-2.1.0-universal.pkg",
        "https://github.com/wpexpertinbd/BHTerminalX/releases/download/v2.1.0/a.pkg",
        "https://github.com/wpexpertinbd/BHTerminal/releases/download/../../../evil/x/a.pkg",
        "https://github.com/wpexpertinbd/BHTerminal/releases/download/%2e%2e/a.pkg",
        "https://github.com/wpexpertinbd/BHTerminal/releases/download/v1/a.pkg?x=1",
        "https://objects.githubusercontent.com/a.pkg",
        "http://github.com/wpexpertinbd/BHTerminal/releases/download/v2.1.0/a.pkg",
    ] {
        assert!(!update::is_official_asset(bad), "{bad}");
    }

    // A foreign installer, and a foreign signature, both take the offer away.
    for foreign in [0, 1] {
        let mut r = signed("v2.1.0", &["BHTerminal-2.1.0-universal.pkg"]);
        r.assets[foreign].url = r.assets[foreign].url.replace("wpexpertinbd", "evil");
        assert_eq!(pick(&r, "macos", "aarch64", false), None);
    }
}

#[test]
fn a_download_cannot_leave_its_folder() {
    assert_eq!(update::safe_file_name("BHTerminal_2.1.0_x64-setup.exe"), "BHTerminal_2.1.0_x64-setup.exe");
    assert_eq!(update::safe_file_name("../../etc/x y.pkg"), "_.._etc_x_y.pkg");
    assert_eq!(update::safe_file_name(".."), "BHTerminal-update");
}

#[test]
fn evaluate_reports_only_a_genuinely_newer_release() {
    let r = signed("v2.1.0", &["BHTerminal-2.1.0-universal.pkg"]);
    let found = update::evaluate(&r, "2.0.0", "macos", "aarch64", false).unwrap();
    assert_eq!(found.version, "2.1.0");
    assert_eq!(found.installer.unwrap().name, "BHTerminal-2.1.0-universal.pkg");

    assert!(update::evaluate(&r, "2.1.0", "macos", "aarch64", false).is_none());
    assert!(update::evaluate(&r, "2.2.0", "macos", "aarch64", false).is_none());
}

#[test]
fn a_release_with_no_matching_asset_still_offers_the_page() {
    let r = signed("v2.1.0", &["BHTerminal_2.1.0_x64-setup.exe"]);
    let found = update::evaluate(&r, "2.0.0", "macos", "aarch64", false).unwrap();
    assert_eq!(found.installer, None);
    assert_eq!(found.page_url, "https://github.com/wpexpertinbd/BHTerminal/releases/tag/v2.1.0");
}

#[test]
fn a_tampered_page_url_is_replaced_not_followed() {
    for bad in ["https://evil.example/pwn", "https://github.com/evil/BHTerminal/releases/tag/v2.1.0"] {
        let mut r = release("v2.1.0", &[]);
        r.html_url = bad.into();
        let found = update::evaluate(&r, "2.0.0", "linux", "x86_64", false).unwrap();
        assert_eq!(found.page_url, update::RELEASES_PAGE);
    }
}
