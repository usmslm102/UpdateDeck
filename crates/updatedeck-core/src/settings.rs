//! User settings, stored next to the scan cache. A missing file means
//! defaults (first launch). A file that exists but can't be read means the
//! person's choices are unknown, so every online check stays off until
//! settings are saved again: a damaged file must never turn network
//! access back on. In a file that can be read, a switch it doesn't mention
//! (one added by a later version, or removed by hand) is off.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Which checks may contact the network. Every request is metadata only
/// (feeds, store listings, registry versions) over HTTPS; UpdateDeck never
/// downloads an installer and sends no account or machine identifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default = "OnlineChecks::none")]
pub struct OnlineChecks {
    /// Sparkle appcasts and Electron update files declared by installed apps.
    pub app_feeds: bool,
    /// Apple's public App Store lookup for apps with an App Store receipt.
    pub app_store: bool,
    /// Homebrew's public cask catalog (one file, downloaded whole). Ranks
    /// below an app's own feed, the App Store and the installing package
    /// manager. Nothing about installed apps is sent.
    pub app_catalog: bool,
    /// npm, pnpm, crates.io and the Rust release servers for developer
    /// packages and toolchains. npm and pnpm use the person's own registry
    /// settings; cargo and rustup ask their public servers.
    pub dev_registries: bool,
    /// Also look up Python tools (uv, pipx) on PyPI and Bun packages on the
    /// npm registry by name. Those tools can be installed from private
    /// indexes UpdateDeck can't always see, so their names could reach a
    /// public registry: off until the person turns it on. Needs
    /// `dev_registries`.
    pub package_names: bool,
    /// WinGet (Windows): `winget list` refreshes WinGet's catalogs from the
    /// network when they are older than a few minutes.
    pub winget: bool,
    /// UpdateDeck's own releases on GitHub (the public releases feed), read
    /// once per launch to say when a newer UpdateDeck is out. Nothing about
    /// installed apps is sent, and UpdateDeck never updates itself.
    pub app_updates: bool,
}

impl Default for OnlineChecks {
    fn default() -> Self {
        Self {
            app_feeds: true,
            app_store: true,
            app_catalog: true,
            dev_registries: true,
            package_names: false,
            winget: true,
            app_updates: true,
        }
    }
}

impl OnlineChecks {
    /// Every online check off.
    pub fn none() -> Self {
        Self {
            app_feeds: false,
            app_store: false,
            app_catalog: false,
            dev_registries: false,
            package_names: false,
            winget: false,
            app_updates: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    /// A file without this section turns every online check off.
    #[serde(default = "OnlineChecks::none")]
    pub online: OnlineChecks,
    /// The one-time notice about online checks has been dismissed.
    pub online_notice_seen: bool,
    /// Apps the person linked to a GitHub repository: lowercased bundle
    /// identifier → `owner/repo`. Checked with the app-feed switch.
    pub github_repos: BTreeMap<String, String>,
    /// A newer UpdateDeck version the person chose to hear about later: its
    /// notice stays hidden until an even newer one is out.
    pub skipped_app_update: Option<String>,
}

/// `<data dir>/UpdateDeck/settings.json` (or under `UPDATEDECK_DATA_DIR`).
pub fn default_path() -> Option<PathBuf> {
    crate::cache::default_path().and_then(|p| p.parent().map(|d| d.join("settings.json")))
}

/// Settings from `path`, and a problem to show when the file exists but
/// couldn't be read (then online checks are off).
pub fn load(path: &Path) -> (Settings, Option<String>) {
    let bytes = match crate::files::read_limited(path, 4 * 1024 * 1024) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Settings::default(), None),
        Err(e) => return (fail_closed(), Some(format!("Couldn't read {} ({e}).", path.display()))),
    };
    match serde_json::from_slice(&bytes) {
        Ok(s) => (s, None),
        Err(e) => (fail_closed(), Some(format!("{} is damaged ({e}).", path.display()))),
    }
}

/// Defaults with every online check off: for a damaged settings file, or
/// when there is nowhere to keep settings.
pub fn fail_closed() -> Settings {
    Settings {
        online: OnlineChecks::none(),
        online_notice_seen: true,
        ..Settings::default()
    }
}

/// Write atomically and owner-only ([`crate::files::write_private`]).
pub fn save(path: &Path, settings: &Settings) -> std::io::Result<()> {
    crate::files::write_private(path, &serde_json::to_vec_pretty(settings).map_err(std::io::Error::other)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_partial_files() {
        assert!(Settings::default().online.app_feeds);
        assert!(!Settings::default().online.package_names);
        assert!(Settings::default().online.app_updates, "on for a first launch");
        assert!(!OnlineChecks::none().app_updates);
        // A switch the file doesn't mention is off.
        let s: Settings = serde_json::from_str(r#"{"online":{"app_feeds":true}}"#).unwrap();
        assert!(s.online.app_feeds && !s.online.app_store && !s.online.dev_registries && !s.online.winget);
        assert!(!s.online_notice_seen);
        let s: Settings = serde_json::from_str(r#"{"github_repos":{}}"#).unwrap();
        assert_eq!(s.online, OnlineChecks::none());
    }

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("updatedeck-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        s.online.dev_registries = false;
        s.online_notice_seen = true;
        s.github_repos.insert("io.example.app".into(), "example/app".into());
        save(&path, &s).unwrap();
        assert_eq!(load(&path), (s, None));
        assert_eq!(load(&dir.join("missing.json")), (Settings::default(), None));
        // A damaged file turns online checks off, and says so.
        std::fs::write(&path, b"{ not json").unwrap();
        let (damaged, problem) = load(&path);
        assert_eq!(damaged.online, OnlineChecks::none());
        assert!(problem.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }
}
